use crate::{client, decisions, status::{quoted, render_decisions}};
use clap::Args;
use serde_json::{json, Value};
use std::{io::IsTerminal, thread, time::Duration};

const WAIT_MS: u64 = 60_000;
const RETRY: Duration = Duration::from_secs(1);
pub(crate) const OLDER_RELAY: &str = "the running Relay is older than this command; restart it";

#[derive(Args)]
pub struct Ask {
    #[arg(help = "The whole question, in quotes, with what the owner needs to know to decide")]
    question: String,
    #[arg(short = 'o', long = "option", value_name = "CHOICE", help = "A choice to offer, once for each: -o yes -o no. The owner can also answer something else")]
    choices: Vec<String>,
    #[arg(short = 'r', long = "reference", value_name = "PLACE", help = "A link, a file or a task ID that shows the background, once for each")]
    references: Vec<String>,
    #[arg(long, value_name = "ID", help = "Put this question, with its choices and references, in the place of your open question ID. An answer to the earlier one is then refused")]
    revises: Option<String>,
    #[arg(long, help = "Wait for the answer and print only its exact words. A worker that repeats the command does not ask twice")]
    wait: bool,
}

#[derive(Args)]
pub struct Answer {
    #[arg(help = "The ID that agent-relay status shows with the question")]
    id: String,
    #[arg(allow_hyphen_values = true, help = "Your answer, in quotes. Relay keeps your exact words")]
    answer: String,
    #[arg(long, value_name = "PLACE", help = "For an agent that passes the answer on: where the owner said it, such as a link to the chat")]
    source: Option<String>,
    #[arg(long, value_name = "TEXT", help = "For an agent that passes the answer on: what it takes the words to mean. Shown apart from them")]
    interpretation: Option<String>,
}

fn typed_by_a_person() -> bool {
    std::io::stdin().is_terminal()
}

pub(crate) fn explained(error: client::RequestError) -> String {
    if error.transport && error.reply.is_some() {
        return error.message;
    }
    if error.transport {
        let address = client::base_url().map(|url| url.to_string()).unwrap_or_default();
        return format!("Relay did not answer at {address}. agent-relay diagnose says why. You can run the same command again.");
    }
    match &error.reply {
        Some(reply) if ["not_found", "unknown_field"].iter().any(|code| reply["error"] == *code) => OLDER_RELAY.into(),
        Some(reply) if reply["error"] == "unauthorized" && !client::is_owner() => "Relay does not know this credential. The one of a task ends with the task, and the one of a project ends when the owner removes the agent or adds it again.".into(),
        Some(reply) => reply["message"].as_str().unwrap_or(&error.message).to_owned(),
        None if client::role().is_err() && std::env::var_os(client::PROJECT_TOKEN).is_none() && std::env::var_os(client::PARENT_TASK).is_some() => "This task has no access to Relay, as every read-only task without a team. Write your question into your result.".into(),
        None => error.message,
    }
}

pub(crate) fn path_of(id: &str) -> Result<String, String> {
    if !crate::tasks::cli::valid_task_id(id) {
        return Err(format!("There is no question {id:?}. agent-relay status shows the open ones."));
    }
    Ok(format!("/v1/decisions/{id}"))
}

fn send(method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
    client::decision_request(method, path, body, 0).map_err(|error| printable(&explained(error)))
}

fn printable(text: &str) -> String {
    text.chars().map(|c| if c.is_control() && c != '\n' { ' ' } else { c }).collect()
}

impl Ask {
    pub fn run(self) -> Result<(), String> {
        let mut body = json!({"question": self.question, "choices": self.choices});
        if !self.references.is_empty() {
            body["references"] = json!(self.references);
        }
        if let Some(id) = &self.revises {
            body["revises"] = json!(id);
        }
        if client::is_owner() {
            body["cwd"] = json!(std::env::current_dir().map_err(|e| e.to_string())?);
            if typed_by_a_person() {
                body["by"] = json!("owner");
            }
        }
        let asked = send("POST", "/v1/decisions", Some(&body))?["decision"].take();
        let id = asked["id"].as_str().ok_or(OLDER_RELAY)?;
        if asked["answer"].is_string() {
            eprintln!("You asked this before, and question {id} has an answer. For a new decision, ask in other words.");
            print_answer(&asked);
            return Ok(());
        }
        if self.wait {
            eprintln!("Question {id} waits for the owner. If this command is cut off, agent-relay status shows the answer.");
            let settled = wait_for_answer(id)?;
            if settled["id"] != id {
                let now = decisions::in_words(&settled);
                return Err(printable(&format!("This question was changed. It is now: {now}, and the answer to that is: \"{}\"", settled["answer"].as_str().unwrap_or(""))));
            }
            print_answer(&settled);
            return Ok(());
        }
        println!("The question waits for the owner{}:{}", place(&asked), quoted("", &self.question, 2));
        if !client::is_owner() {
            let wait = if client::role() == Ok(client::Role::Worker) { " The same command with --wait waits for it." } else { "" };
            println!("Go on with work that does not depend on the answer (question {id}).\nagent-relay status shows the answer.{wait}");
        } else {
            println!("Answer it with: agent-relay answer {id} \"...\"");
        }
        Ok(())
    }
}

fn print_answer(settled: &Value) {
    if settled["recordedBy"] != "owner" {
        let interpretation = settled["interpretation"].as_str().map(|text| quoted("It takes this to mean: ", text, 0));
        eprintln!("This answer was reported by {}.{}", settled["recordedBy"].as_str().unwrap_or("an agent"), interpretation.unwrap_or_default());
    }
    println!("{}", settled["answer"].as_str().unwrap_or(""));
}

fn place(decision: &Value) -> String {
    decision["project"]["name"].as_str().map_or(String::new(), |name| format!(" in the project {name}"))
}

fn wait_for_answer(id: &str) -> Result<Value, String> {
    let mut wait = WAIT_MS;
    let mut connected = true;
    loop {
        let heard = crate::tasks::cli::waiting(&mut wait, |ms| client::decision_request("GET", &format!("/v1/decisions/{id}?waitMs={ms}"), None, ms));
        match heard {
            Ok(mut found) if found["decision"]["answer"].is_string() => return Ok(found["decision"].take()),
            Ok(_) => connected = true,
            Err(e) if e.transport || e.code.as_deref() == Some("watch_capacity_exceeded") => {
                if e.transport && std::mem::take(&mut connected) {
                    eprintln!("Relay does not answer. This command waits until it is back.");
                }
                thread::sleep(RETRY);
            }
            Err(e) => return Err(format!("Cannot wait any longer: {}. The question stays with the owner.", explained(e).trim_end_matches('.'))),
        }
    }
}

impl Answer {
    pub fn run(self) -> Result<(), String> {
        let path = path_of(&self.id)?;
        let mut body = json!({"answer": self.answer});
        let typed = typed_by_a_person() && client::is_owner();
        if typed {
            body["by"] = json!("owner");
        }
        for (field, text) in [("source", &self.source), ("interpretation", &self.interpretation)] {
            if let Some(text) = text {
                body[field] = json!(text);
            }
        }
        let settled = send("POST", &format!("{path}/answer"), Some(&body))?;
        let decision = &settled["decision"];
        let text = |field: &str| decision[field].as_str().unwrap_or("");
        let told = match typed {
            true => "in your exact words".to_owned(),
            false if client::is_owner() => "as reported by an agent, because nobody typed it in a terminal".to_owned(),
            false => format!("as reported by {}", text("recordedBy")),
        };
        println!("Recorded{} {told}:{}{}", place(decision), quoted("", text("question"), 2), quoted("answer: ", text("answer"), 4));
        println!("{}", settled["message"].as_str().unwrap_or(""));
        Ok(())
    }
}

pub(crate) fn status(narrowed: bool, as_json: bool) -> Result<(), String> {
    if narrowed {
        return Err("you see every decision of your project; run agent-relay status without --project and --since".into());
    }
    let found = send("GET", "/v1/decisions", None)?;
    if as_json {
        println!("{found}");
    } else {
        print!("{}", render_decisions(&found));
    }
    Ok(())
}
