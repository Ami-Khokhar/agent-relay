use rusqlite::params;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

fn error(code: &str, message: &str) -> (u16, Value) {
    (400, json!({"error":code,"message":message}))
}

/// The registry role a participant works under, as `_team_role_for` in src/server.py resolves it.
/// `None` means the registry holds no instructions for this role (`roleUnresolved`).
pub(crate) fn role_for<'a>(
    agent: &'a Value,
    role_id: &str,
    allow_unresolved: bool,
) -> Result<Option<&'a Value>, (&'static str, String)> {
    if role_id.trim().is_empty() {
        return Err(("invalid_role", "Participant role must be a nonempty string".into()));
    }
    let agent_id = agent["id"].as_str().unwrap_or("");
    let declared: Vec<&str> = agent["roles"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !declared.is_empty() && !declared.contains(&role_id) {
        let declared = declared.join(", ");
        return Err(("role_not_supported", format!("Participant role {role_id} is not one agent {agent_id} declares ({declared})")));
    }
    let Some(role) = agent["_roles"].get(role_id) else {
        if allow_unresolved {
            return Ok(None);
        }
        // Only an agent that declares no role gets here, and it holds the whole registry map.
        let defined: Vec<&str> = agent["_roles"].as_object().into_iter().flat_map(|r| r.keys().map(String::as_str)).collect();
        let defined = if defined.is_empty() { "none".to_owned() } else { defined.join(", ") };
        return Err(("unknown_role", format!("The registry defines no role {role_id} ({defined})")));
    };
    if role["delivery"] == "adapter" && agent["type"] == "command" {
        return Err(("role_delivery_unsupported", format!("Role {role_id} uses adapter delivery, and command agent {agent_id} receives its input on the command line")));
    }
    Ok(Some(role))
}

/// The fields a team view adds to each worker from the current registry.
pub(crate) fn describe(team: &mut Value, registry: &[Value]) {
    let participants = team.get_mut("participants").and_then(Value::as_array_mut);
    for p in participants.into_iter().flatten() {
        let Some(agent) = registry.iter().find(|a| a["id"] == p["agentId"]) else {
            continue;
        };
        if p["role"] == "lead" {
            continue;
        }
        let role = role_for(agent, p["role"].as_str().unwrap_or(""), true);
        p["roleUnresolved"] = json!(matches!(role, Ok(None)));
        p["roles"] = agent.get("roles").cloned().unwrap_or_else(|| json!([]));
        p["communication"] = agent["communication"].clone();
    }
}

pub fn create(body: &Value, registry: &[Value], state: &Path) -> (u16, Value) {
    let Some(objective) = body
        .get("objective")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    else {
        return error("invalid_request", "objective and participants are required");
    };
    let Some(items) = body.get("participants").and_then(Value::as_array) else {
        return error("invalid_request", "objective and participants are required");
    };
    let mut seen = HashSet::new();
    let mut roster = Vec::new();
    for item in items {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            return (400, json!({"error":"invalid_participant"}));
        };
        let agent_id = match item.get("agentId") {
            Some(v) => match v.as_str() {
                Some(s) => s,
                None => return (400, json!({"error":"invalid_participant"})),
            },
            None => id,
        };
        let Some(agent) = registry
            .iter()
            .find(|a| a.get("id").and_then(Value::as_str) == Some(agent_id))
        else {
            return (400, json!({"error":"unknown_agent","agentId":agent_id}));
        };
        if id == "lead" || !seen.insert(id) {
            return (
                400,
                json!({"error":"duplicate_participant","participantId":id}),
            );
        }
        if id.trim().is_empty() {
            return error(
                "invalid_roster",
                "Participants need unique IDs distinct from the lead",
            );
        }
        let declared = agent["roles"].as_array();
        let role = match item.get("role") {
            Some(v) => v.as_str(),
            None => declared.map_or(Some("worker"), |r| r.first().and_then(Value::as_str)),
        };
        let Some(role) = role.filter(|r| !r.trim().is_empty() && *r != "lead") else {
            return (400, json!({"error":"invalid_role"}));
        };
        // A role nobody asked for and the registry does not define is no error.
        let allow_unresolved = agent.get("_roles").is_none()
            || (item.get("role").is_none() && declared.is_none());
        if let Err((code, message)) = role_for(agent, role, allow_unresolved) {
            return error(code, &message);
        }
        roster.push(json!({"run_id":"", "id":id,"role":role,"harness":agent.get("type"),"model":agent.get("model"),"agentId":agent_id}));
    }
    let mut limits = json!({"max_messages":100,"max_concurrency":4,"max_elapsed_seconds":3600});
    if let Some(v) = body.get("limits").filter(|v| !v.is_null()) {
        let Some(map) = v.as_object() else {
            return error("invalid_limits", "Limits must be an object");
        };
        for (k, v) in map {
            if ![
                "max_messages",
                "max_elapsed_seconds",
                "max_concurrency",
                "max_resumes",
                "auto_resume",
            ]
            .contains(&k.as_str())
            {
                return error("invalid_limits", "Unknown limit");
            }
            if k == "auto_resume" {
                if !v.is_boolean() {
                    return error("invalid_limits", "auto_resume must be a boolean");
                }
            } else if v.as_f64().is_none_or(|n| !n.is_finite() || n <= 0.0)
                || (k != "max_elapsed_seconds" && !v.is_i64() && !v.is_u64())
            {
                return error(
                    "invalid_limits",
                    "Configured limits must be positive numbers",
                );
            }
            limits[k] = v.clone();
        }
    }
    match persist(state, objective.trim(), &mut roster, &limits) {
        Ok(team) => (201, json!({"team":team})),
        Err(_) => (
            500,
            json!({"error":"team_store_unavailable","message":"Team storage is unavailable or incompatible"}),
        ),
    }
}

fn persist(
    state: &Path,
    objective: &str,
    roster: &mut Vec<Value>,
    limits: &Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(state)?;
    let path = state.join("teams.sqlite3");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)?;
    if !file.metadata()?.is_file() {
        return Err("invalid database".into());
    }
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    let mut db = crate::team_db::open_write(&path)?;
    let tx = db.transaction()?;
    tx.execute_batch(include_str!("team_schema.sql"))?;
    // Preparing these projections rejects legacy schemas before any records are written.
    tx.prepare("SELECT window_started FROM runs LIMIT 0")?;
    tx.prepare("SELECT agent_id FROM participants LIMIT 0")?;
    tx.prepare("SELECT receipt,lease_until,ack_receipt FROM deliveries LIMIT 0")?;
    tx.prepare("SELECT purpose,revision,dependency_revisions FROM assignments LIMIT 0")?;
    tx.prepare("SELECT communication,degraded,role_unresolved FROM attempts LIMIT 0")?;
    tx.prepare("SELECT after_seq FROM dispatch_provenance LIMIT 0")?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    let event_id = uuid::Uuid::new_v4().simple().to_string();
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
    tx.execute(
        "INSERT INTO runs VALUES(?,?,?,'exploration',NULL,0,0,?,?,?,?)",
        params![id, objective, "lead", limits.to_string(), now, now, now],
    )?;
    tx.execute(
        "INSERT INTO participants VALUES(?,?,'lead',NULL,NULL,NULL)",
        params![id, "lead"],
    )?;
    roster.push(
        json!({"run_id":id,"id":"lead","role":"lead","harness":null,"model":null,"agentId":null}),
    );
    for p in roster.iter_mut().filter(|p| p["id"] != "lead") {
        p["run_id"] = json!(id);
        tx.execute(
            "INSERT INTO participants VALUES(?,?,?,?,?,?)",
            params![
                id,
                p["id"].as_str(),
                p["role"].as_str(),
                p["harness"].as_str(),
                p["model"].as_str(),
                p["agentId"].as_str()
            ],
        )?;
    }
    tx.execute(
        "INSERT INTO events(id,run_id,kind,actor,body,created) VALUES(?,?,'created','lead',?,?)",
        params![event_id, id, objective, now],
    )?;
    let seq = tx.last_insert_rowid();
    tx.commit()?;
    roster.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    Ok(
        json!({"id":id,"objective":objective,"lead":"lead","phase":"exploration","spec":null,"approved":false,"closed":false,"limits":limits,"created":now,"updated":now,"window_started":now,"participants":roster,"assignments":[],"events":[{"seq":seq,"id":event_id,"run_id":id,"kind":"created","actor":"lead","recipient":null,"thread_id":null,"assignment_id":null,"body":objective,"created":now,"request_kind":null,"reply_to":null}],"artifacts":[],"provenance":[]}),
    )
}
