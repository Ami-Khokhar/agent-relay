use clap::{Args, Subcommand};
use serde_json::{json, Value};

#[derive(Args)]
pub struct Team {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Show the current team and the participants you can message
    Status,
    /// Read pending messages addressed to you without acknowledging them
    Inbox,
    /// Send a new message tied to your assignment
    Send {
        #[arg(help = "Who gets it: an ID from team status")]
        participant_id: String,
        #[arg(allow_hyphen_values = true, help = "The message")]
        text: String,
    },
    /// Answer a tracked request; use the request's id from the inbox
    Reply {
        #[arg(help = "ID of the request")]
        request_event_id: String,
        #[arg(allow_hyphen_values = true, help = "Your answer")]
        text: String,
    },
    #[command(about = "Mark a message as handled without a reply, so that it starts no further run")]
    Ack {
        #[arg(help = "ID of the message")]
        event_id: String,
    },
}

struct WorkerContext {
    team: String,
    participant: String,
}

fn required(name: &str) -> Result<String, String> {
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => Ok(v),
        _ => Err(format!(
            "missing or invalid {name}; run this command inside a team worker launched by Relay"
        )),
    }
}

fn invalid(name: &str) -> String {
    format!("invalid {name}; use the context provided to a team worker launched by Relay")
}

impl WorkerContext {
    fn from_env() -> Result<Self, String> {
        let url = required("AGENT_RELAY_URL")?;
        let team = required("AGENT_RELAY_TEAM_ID")?;
        let participant = required("AGENT_RELAY_TEAM_PARTICIPANT_ID")?;
        let token = required("AGENT_RELAY_TEAM_TOKEN")?;
        crate::client::validate_base_url(&url).map_err(|_| invalid("AGENT_RELAY_URL"))?;
        if team.len() > 128
            || team == "."
            || team == ".."
            || !team
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-~.".contains(&b))
        {
            return Err(invalid("AGENT_RELAY_TEAM_ID"));
        }
        if participant.chars().any(char::is_control) || participant.trim() != participant {
            return Err(invalid("AGENT_RELAY_TEAM_PARTICIPANT_ID"));
        }
        if !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(invalid("AGENT_RELAY_TEAM_TOKEN"));
        }
        if ["AGENT_RELAY_WORKER_TOKEN", "AGENT_RELAY_PARENT_TASK_ID", crate::client::PROJECT_TOKEN]
            .iter()
            .any(|name| std::env::var_os(name).is_some())
        {
            return Err(
                "conflicting worker context; run this command inside a team worker launched by Relay"
                    .into(),
            );
        }
        Ok(Self { team, participant })
    }
}

fn array<'a>(value: &'a Value, key: &str) -> Result<&'a Vec<Value>, String> {
    value[key]
        .as_array()
        .ok_or_else(|| "invalid team response from Relay".to_owned())
}

impl Team {
    pub fn run(self) -> Result<Value, String> {
        self.execute().map(redact_value).map_err(|e| redact(&e, &secrets()))
    }

    fn execute(self) -> Result<Value, String> {
        let context = WorkerContext::from_env()?;
        let path = format!("/v1/teams/{}", context.team);
        // The participant view identifies the authenticated participant through its single inbox.
        let response = crate::client::team_request("GET", &path, None)?;
        let team = &response["team"];
        let scoped = team.get("provenance").is_none()
            && team["inbox"]
                .as_object()
                .is_some_and(|inbox| inbox.len() == 1 && inbox.contains_key(&context.participant));
        let participants = array(team, "participants")?;
        if team["id"] != context.team
            || !scoped
            || team["lead"] == context.participant
            || !participants.iter().any(|p| p["id"] == context.participant)
        {
            return Err(
                "worker context does not match a team participant; use the context provided by Relay"
                    .into(),
            );
        }
        let messages = format!("{path}/messages");
        let (body, recipient, reply_to) = match self.action {
            Action::Status => {
                let others: Vec<Value> = participants
                    .iter()
                    .filter(|p| p["id"] != context.participant)
                    .map(|p| p["id"].clone())
                    .collect();
                return Ok(json!({
                    "teamId": context.team,
                    "objective": team["objective"],
                    "phase": team["phase"],
                    "participantId": context.participant,
                    "participants": others,
                }));
            }
            Action::Inbox => {
                let response = crate::client::team_request(
                    "GET",
                    &format!("{path}/inbox?unreadOnly=true"),
                    None,
                )?;
                let events: Vec<Value> = array(&response, "events")?
                    .iter()
                    .filter(|e| {
                        e["recipient"] == context.participant && e["acknowledged"].is_null()
                    })
                    .cloned()
                    .collect();
                return Ok(json!({"events": events}));
            }
            Action::Ack { event_id } => {
                let body = json!({"eventId": event_id});
                return Ok(crate::client::team_request("POST", &format!("{path}/ack"), Some(&body))?);
            }
            Action::Send {
                participant_id,
                text,
            } => {
                let assignments: Vec<&Value> = array(team, "assignments")?
                    .iter()
                    .filter(|a| a["participant_id"] == context.participant)
                    .collect();
                let assignment = match assignments.as_slice() {
                    [a] => a["id"]
                        .as_str()
                        .ok_or("invalid team response from Relay")?,
                    _ => {
                        return Err(
                            "sending a new message requires one assignment for this participant"
                                .into(),
                        )
                    }
                };
                (
                    json!({"recipientId":participant_id,"body":text,"assignmentId":assignment}),
                    participant_id,
                    None,
                )
            }
            Action::Reply {
                request_event_id,
                text,
            } => {
                let target = array(team, "events")?
                    .iter()
                    .find(|e| e["id"] == request_event_id && e["request_kind"].is_string())
                    .ok_or(
                        "tracked request not found; read `agent-relay team inbox` for the request id",
                    )?;
                let author = target["actor"]
                    .as_str()
                    .ok_or("invalid team response from Relay")?
                    .to_owned();
                (
                    json!({"recipientId":author,"body":text,"replyTo":request_event_id}),
                    author,
                    Some(request_event_id),
                )
            }
        };
        let response = crate::client::team_request("POST", &messages, Some(&body))?;
        if response["ok"] != true {
            return Err("invalid team response from Relay".into());
        }
        let mut result = json!({
            "ok": true,
            "teamId": context.team,
            "participantId": context.participant,
            "recipientId": recipient,
        });
        if let Some(id) = reply_to {
            result["replyTo"] = json!(id);
        }
        Ok(result)
    }
}

fn secrets() -> Vec<String> {
    let mut secrets = Vec::new();
    for name in [
        "AGENT_RELAY_TEAM_TOKEN",
        "AGENT_RELAY_TOKEN",
        "A2A_RELAY_TOKEN",
        "AGENT_RELAY_WORKER_TOKEN",
    ] {
        if let Some(value) = std::env::var_os(name) {
            let value = value.to_string_lossy().into_owned();
            let trimmed = value.trim().to_owned();
            if !trimmed.is_empty() {
                secrets.push(trimmed);
            }
            if !value.is_empty() {
                secrets.push(value);
            }
        }
    }
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    secrets.dedup();
    secrets
}

fn redact(text: &str, secrets: &[String]) -> String {
    secrets.iter().fold(text.to_owned(), |out, secret| {
        out.replace(secret, "[redacted]")
    })
}

fn redact_value(value: Value) -> Value {
    fn walk(value: Value, secrets: &[String]) -> Value {
        match value {
            Value::String(s) => Value::String(redact(&s, secrets)),
            Value::Array(a) => Value::Array(a.into_iter().map(|v| walk(v, secrets)).collect()),
            Value::Object(o) => Value::Object(
                o.into_iter()
                    .map(|(k, v)| (redact(&k, secrets), walk(v, secrets)))
                    .collect(),
            ),
            other => other,
        }
    }
    walk(value, &secrets())
}
