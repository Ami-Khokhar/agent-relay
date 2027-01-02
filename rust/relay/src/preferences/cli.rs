use clap::{Args, Subcommand};
use serde_json::{json, Value};
use std::io::{self, IsTerminal, Write};

#[derive(Args)]
pub struct Preferences {
    #[command(subcommand)]
    action: Option<Action>,
}
#[derive(Args, Default)]
struct Scope {
    #[arg(long, help = "For one project folder")]
    workspace: Option<String>,
    #[arg(long, help = "For one session, by its ID")]
    session: Option<String>,
    #[arg(long, help = "For one task, by its ID")]
    task: Option<String>,
}
#[derive(Subcommand)]
enum Action {
    #[command(about = "Show the preferences that hold here")]
    Show(Scope),
    #[command(about = "Change one preference, after your yes")]
    Set {
        #[command(flatten)]
        scope: Scope,
        #[arg(value_parser=["profile","mode","concurrency","maxTasks","maxDepth","timeoutMs","retries","reviewers","routing","guidance","notificationMode","recovery"], help = "What to change")]
        field: String,
        #[arg(help = "New value, as text or JSON")]
        value: String,
    },
    #[command(about = "Go back to the defaults, after your yes")]
    Reset(Scope),
    #[command(about = "List earlier changes")]
    History,
    #[command(about = "List the changes that agents propose")]
    Proposals,
    #[command(about = "Accept a proposed change, after your yes")]
    Approve {
        #[arg(help = "ID of the proposal")]
        proposal_id: String,
    },
    #[command(about = "Turn a proposed change down")]
    Dismiss {
        #[arg(help = "ID of the proposal")]
        proposal_id: String,
    },
    #[command(about = "Choose a profile step by step")]
    Configure,
    #[command(about = "The same as configure")]
    Wizard,
}
fn owner() -> Result<(), String> {
    if std::env::var_os("AGENT_RELAY_PARENT_TASK_ID").is_some()
        || std::env::var_os("AGENT_RELAY_TEAM_TOKEN").is_some()
        || std::env::var_os("AGENT_RELAY_WORKER_TOKEN").is_some()
    {
        Err("delegated agents cannot change owner preferences".into())
    } else {
        Ok(())
    }
}
fn read(prompt: &str) -> Result<String, String> {
    print!("{prompt}");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut s = String::new();
    if io::stdin().read_line(&mut s).map_err(|e| e.to_string())? == 0 {
        return Err("input ended".into());
    }
    let s = s.trim_end_matches(['\r', '\n']);
    if s.chars().any(char::is_control) {
        return Err("control characters are not allowed".into());
    }
    Ok(s.trim().to_owned())
}
fn agents() -> Vec<String> {
    let path = std::env::var_os("AGENT_RELAY_AGENTS_FILE")
        .or_else(|| std::env::var_os("A2A_AGENTS_FILE"))
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|h| std::path::PathBuf::from(h).join(".config/agent-relay/agents.json"))
        });
    let mut ids: Vec<String> = path
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.get("agents").and_then(Value::as_array).cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|a| a.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    ids.sort();
    ids
}
fn wizard() -> Result<(), String> {
    owner()?;
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("configuration requires an interactive owner terminal".into());
    }
    println!("Choose how readily to delegate. Limits are concurrency / tasks / depth; timeout, retries, reviewers:");
    println!("  Conservative: explicit delegation; 1 / 2 / 0; 5 min, 0 retries, 0 reviewers");
    println!("  Medium: balanced delegation; 3 / 6 / 1; 15 min, 1 retry, 1 reviewer");
    println!("  Aggressive: proactive delegation; 6 / 15 / 2; 30 min, 2 retries, 2 reviewers");
    let mut choice =
        read("Press Enter for Medium, or type conservative, aggressive, or customize: ")?
            .to_lowercase();
    let mut changes = json!({});
    if choice == "customize" {
        choice = read("Profile [medium]: ")?.to_lowercase();
        let registered = agents();
        print(&json!({"registeredAgents":registered}));
        let mut routing = json!({});
        for tier in ["light", "scoped", "review"] {
            let agent = read(&format!("Agent for {tier} (Enter to keep default): "))?;
            if !agent.is_empty() {
                if !registered.contains(&agent) {
                    return Err("agent must be registered".into());
                }
                routing[tier] = json!(agent);
            }
        }
        if !routing.as_object().unwrap().is_empty() {
            changes["routing"] = routing;
        }
        for (field, label, multiplier) in [
            ("concurrency", "Concurrent agents", 1_i64),
            ("maxTasks", "Maximum tasks", 1),
            ("maxDepth", "Maximum delegation depth", 1),
            ("timeoutMs", "Timeout in minutes", 60000),
            ("retries", "Retries", 1),
            ("reviewers", "Reviewers", 1),
        ] {
            let value = read(&format!("{label} (Enter for profile default): "))?;
            if !value.is_empty() {
                let n: i64 = value
                    .parse()
                    .map_err(|_| format!("{label} must be an integer"))?;
                changes[field] = json!(n
                    .checked_mul(multiplier)
                    .ok_or_else(|| format!("{label} must be an integer"))?);
            }
        }
        let guidance = read("Optional delegation guidance (Enter to skip): ")?;
        if !guidance.is_empty() {
            changes["guidance"] = json!(guidance);
        }
    }
    if choice.is_empty() {
        choice = "medium".into();
    }
    if !["conservative", "medium", "aggressive"].contains(&choice.as_str()) {
        return Err("profile must be conservative, medium, or aggressive".into());
    }
    changes["profile"] = json!(choice);
    print(&changes);
    let change = json!({"changes":changes});
    print_effect("set", &change)?;
    confirm()?;
    crate::preferences::execute("set", &change)?;
    println!("Delegation preferences saved.");
    Ok(())
}
fn confirm() -> Result<(), String> {
    if std::env::var_os("AGENT_RELAY_PARENT_TASK_ID").is_some()
        || std::env::var_os("AGENT_RELAY_TEAM_TOKEN").is_some()
        || std::env::var_os("AGENT_RELAY_WORKER_TOKEN").is_some()
    {
        return Err("delegated agents cannot change owner preferences".into());
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("changes require an interactive owner terminal".into());
    }
    print!("Type \"yes\" to confirm: ");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut s = String::new();
    io::stdin().read_line(&mut s).map_err(|e| e.to_string())?;
    if s.chars().any(|c| c.is_control() && c != '\n' && c != '\r') {
        return Err("control characters are not allowed".into());
    }
    if s.trim() != "yes" {
        return Err("change cancelled".into());
    }
    Ok(())
}
fn scope(s: &Scope) -> Value {
    json!({"workspace":s.workspace,"sessionId":s.session,"taskId":s.task})
}
fn print_effect(action: &str, change: &Value) -> Result<(), String> {
    let mut change = change.clone();
    change["action"] = json!(action);
    let compared = crate::preferences::execute("compare", &change)?;
    let (before, after) = (&compared["before"], &compared["after"]);
    let (held, holds) = (capped(before), capped(after));
    println!("What changes:");
    for (key, old) in before.as_object().into_iter().flatten().filter(|(key, _)| *key != "configured") {
        if old != &after[key] {
            let limit = if holds[key] == after[key] { "" } else { " (a limit of this computer allows no more)" };
            println!("  {key}: {} -> {}{limit}", value_or_unset(&held[key]), value_or_unset(&holds[key]));
        }
    }
    Ok(())
}
fn capped(policy: &Value) -> Value {
    let mut policy = policy.clone();
    crate::tasks::engine::cap_policy(&mut policy);
    policy
}
fn value_or_unset(v: &Value) -> String {
    match v {
        Value::Null => "not configured".into(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}
fn print_policy(v: &Value) {
    if v["configured"] == false {
        eprintln!("Delegation preferences are not configured. These limits of Relay hold:");
    }
    print(&capped(v));
}
fn print(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap());
}
pub fn run(p: Preferences) -> Result<(), String> {
    match p.action {
        None
        | Some(Action::Show(Scope {
            workspace: None,
            session: None,
            task: None,
        })) => print_policy(&crate::preferences::effective(None, None, None)?),
        Some(Action::Show(s)) => print_policy(&crate::preferences::effective(
            s.workspace.as_deref(),
            s.session.as_deref(),
            s.task.as_deref(),
        )?),
        Some(Action::History) => print(&crate::preferences::execute("history", &json!({}))?),
        Some(Action::Proposals) => print(&crate::preferences::execute("proposals", &json!({}))?),
        Some(Action::Set {
            scope: s,
            field,
            value,
        }) => {
            let mut a = scope(&s);
            let v: Value = serde_json::from_str(&value).unwrap_or(Value::String(value));
            a["changes"] = json!({field:v});
            print(&a);
            print_effect("set", &a)?;
            confirm()?;
            print(&crate::preferences::execute("set", &a)?);
        }
        Some(Action::Reset(s)) => {
            let a = scope(&s);
            print(&a);
            print_effect("reset", &a)?;
            confirm()?;
            print_policy(&crate::preferences::execute("reset", &a)?);
        }
        Some(Action::Approve { proposal_id }) => {
            let a = json!({"proposalId":proposal_id});
            print(&crate::preferences::execute("preview", &a)?);
            confirm()?;
            print(&crate::preferences::execute("approve", &a)?);
        }
        Some(Action::Dismiss { proposal_id }) => {
            let a = json!({"proposalId":proposal_id});
            print(&a);
            confirm()?;
            print(&crate::preferences::execute("dismiss", &a)?);
        }
        Some(Action::Configure | Action::Wizard) => wizard()?,
    }
    Ok(())
}
