use rusqlite::{params, Connection, OpenFlags};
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
        let role = match item.get("role") {
            Some(v) => match v.as_str() {
                Some(s) if !s.trim().is_empty() && s != "lead" => s,
                _ => return (400, json!({"error":"invalid_role"})),
            },
            None => "worker",
        };
        if role != "worker"
            || agent
                .get("roles")
                .and_then(Value::as_array)
                .is_some_and(|v| !v.is_empty())
        {
            return error(
                "unsupported_role",
                "Registry role resolution is unavailable",
            );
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
    let mut db = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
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
        json!({"id":id,"objective":objective,"lead":"lead","phase":"exploration","spec":null,"approved":false,"closed":false,"limits":limits,"created":now,"updated":now,"window_started":now,"participants":roster,"assignments":[],"events":[{"seq":seq,"id":event_id,"run_id":id,"kind":"created","actor":"lead","recipient":null,"thread_id":null,"assignment_id":null,"body":objective,"created":now}],"artifacts":[],"provenance":[]}),
    )
}
