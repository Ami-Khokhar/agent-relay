use crate::{client::{decision_request, Role}, decisions::cli as decision_cli, decisions, tasks::cli as tasks, teams::tools as team_tools};
use serde_json::{json, Map, Value};
use std::sync::OnceLock;

static CONNECTED_CLIENT: OnceLock<String> = OnceLock::new();

pub fn tools(role: Role) -> Vec<Value> {
    let annotations = json!({"destructiveHint":false,"openWorldHint":false});
    let mut ask = json!({
        "name": "request_decision",
        "description": "Ask the owner what only the owner can decide. The question gets an id and waits in Relay, also after you stop. To read the answer, call again with only that id.",
        "inputSchema": {"type":"object","additionalProperties":false,"properties":{
            "question": {"type":"string","description":"All the owner needs to decide"},
            "choices": {"type":"array","items":{"type":"string"}},
            "references": {"type":"array","items":{"type":"string"},"description":"Links, files or task IDs that show the background"},
            "revises": {"type":"string","description":"ID of your open question that this one replaces, with its choices and references"},
            "requestId": {"type":"string","description":"Your own key. A repeat with it asks only once"},
            "id": {"type":"string","description":"Instead of question"},
            "waitMs": {"type":"integer","minimum":1,"description":"With id: wait for the answer, if nothing else can go on"},
        }},
        "annotations": annotations,
    });
    if matches!(role, Role::Worker | Role::TeamMember) {
        return vec![ask];
    }
    if role == Role::Owner {
        ask["inputSchema"]["properties"]["teamId"] = json!({"type":"string","description":"If you ask as its lead"});
    }
    let settle = json!({
        "name": "settle_decision",
        "description": "Record what the owner answered in your chat to any open question. Never your own view, a guess or a summary. It is final and shown as your report.",
        "inputSchema": {"type":"object","required":["id","answer"],"additionalProperties":false,"properties":{
            "id": {"type":"string"},
            "answer": {"type":"string","description":"The owner's exact words, not shortened"},
            "source": {"type":"string","description":"Where the owner said it, such as a link to the chat"},
            "interpretation": {"type":"string","description":"What you take the words to mean, if they leave it open"},
        }},
        "annotations": annotations,
    });
    vec![ask, settle]
}

pub fn successor(name: &str) -> Option<String> {
    let now = match name {
        "ask_team_user_question" => "request_decision with teamId and question",
        "answer_team_user_question" => "settle_decision with id and answer",
        "get_team_questions" => "get_relay_status for all questions, or request_decision with id for one",
        _ => return None,
    };
    Some(format!("{name} is gone. Use {now}."))
}

fn client_name(params: &Value) -> Option<&str> {
    [&params["_meta"]["io.modelcontextprotocol/clientInfo"], &params["clientInfo"]]
        .into_iter()
        .find_map(|client| client["name"].as_str())
        .filter(|name| decisions::names_an_agent(name))
}

pub fn remember_client(initialize: &Value) {
    if let Some(name) = client_name(initialize) {
        CONNECTED_CLIENT.get_or_init(|| name.to_owned());
    }
}

fn ask(args: &Map<String, Value>, role: Role, by: Option<&str>) -> Result<Value, String> {
    let mut body = Value::Object(args.clone());
    if role == Role::Owner && !args.contains_key("teamId") {
        let folder = std::env::current_dir().map_err(|e| format!("cannot tell which project this is: {e}"))?;
        body["cwd"] = json!(folder.to_string_lossy());
        if let Some(by) = by {
            body["by"] = json!(by);
        }
    }
    decision_request("POST", "/v1/decisions", Some(&body), 0).map_err(decision_cli::explained)
}

fn read(id: &str, wait: Option<u64>) -> Result<Value, String> {
    let path = decision_cli::path_of(id)?;
    let read = match wait {
        Some(mut wait) => tasks::waiting(&mut wait, |ms| decision_request("GET", &format!("{path}?waitMs={ms}"), None, ms)),
        None => decision_request("GET", &path, None, 0),
    };
    let mut found = read.map_err(decision_cli::explained)?;
    found["decision"].as_object_mut().and_then(|decision| decision.remove("earlier"));
    Ok(found)
}

fn settle(id: &str, args: &Map<String, Value>, by: Option<&str>) -> Result<Value, String> {
    let mut body = json!(args);
    body.as_object_mut().and_then(|fields| fields.remove("id"));
    if let Some(by) = by {
        body["by"] = json!(by);
    }
    decision_request("POST", &format!("{}/answer", decision_cli::path_of(id)?), Some(&body), 0).map_err(decision_cli::explained)
}

pub fn call(name: &str, params: &Value, args: &Map<String, Value>, schema: &Value, role: Role) -> Result<Value, (i32, String)> {
    team_tools::check_arguments(args, schema)?;
    let by = client_name(params).or(CONNECTED_CLIENT.get().map(String::as_str));
    let id = args.get("id").and_then(Value::as_str);
    let takes: &[&str] = match id {
        Some(_) => &["id", "answer", "source", "interpretation", "waitMs"],
        None => &["question", "choices", "references", "revises", "requestId", "teamId"],
    };
    if !args.contains_key(takes[0]) || args.keys().any(|key| !takes.contains(&key.as_str())) {
        return Err((-32602, "Give either question, to ask it, with revises to replace an open one, or id, to read one, with waitMs to wait for its answer".into()));
    }
    let reply = match id {
        Some(id) if name == "settle_decision" => settle(id, args, by.filter(|_| role == Role::Owner)),
        Some(id) => read(id, args.get("waitMs").and_then(Value::as_u64)),
        None => ask(args, role, by),
    };
    Ok(reply.map_or_else(tasks::error, |found| tasks::result(found, None)))
}
