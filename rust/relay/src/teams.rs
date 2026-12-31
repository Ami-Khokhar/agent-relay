use rusqlite::{types::ValueRef, Connection};
use serde_json::{json, Map, Value};
use std::path::PathBuf;

fn rows(db: &Connection, sql: &str, id: Option<&str>) -> Result<Vec<Value>, String> {
    let mut stmt = db.prepare(sql).map_err(|e| e.to_string())?;
    let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let mut cursor = match id {
        Some(id) => stmt.query([id]),
        None => stmt.query([]),
    }
    .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    while let Some(row) = cursor.next().map_err(|e| e.to_string())? {
        let mut obj = Map::new();
        for (i, name) in names.iter().enumerate() {
            let value = match row.get_ref(i).map_err(|e| e.to_string())? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => json!(n),
                ValueRef::Real(n) => json!(n),
                ValueRef::Text(s) => json!(String::from_utf8_lossy(s).to_string()),
                ValueRef::Blob(_) => Value::Null,
            };
            obj.insert(name.clone(), value);
        }
        out.push(Value::Object(obj));
    }
    Ok(out)
}
/// Author-supplied #950 metadata: evidence is stored as a compact JSON string,
/// and a verification classification is only ever author-reported.
pub(crate) fn shape_event(obj: &mut Map<String, Value>) {
    if let Some(Value::String(s)) = obj.get("evidence").cloned() {
        let parsed = serde_json::from_str::<Value>(&s).unwrap_or(Value::Null);
        obj.insert("evidence".into(), parsed);
    }
    if let Some(v) = obj.remove("verification_status") {
        obj.insert("verificationStatus".into(), v);
    }
}

/// Link each corrected event to its correcting events, within the events given.
pub(crate) fn link_corrections(events: &mut [Value]) {
    let links: Vec<(String, String)> = events
        .iter()
        .filter_map(|e| match (e["id"].as_str(), e["corrects"].as_str()) {
            (Some(id), Some(target)) if !target.is_empty() => Some((id.to_owned(), target.to_owned())),
            _ => None,
        })
        .collect();
    for e in events.iter_mut() {
        let Some(obj) = e.as_object_mut() else { continue };
        obj.remove("correctedBy");
        if let Some(id) = obj.get("id").and_then(Value::as_str).map(str::to_owned) {
            let correctors: Vec<String> = links.iter().filter(|(_, t)| *t == id).map(|(c, _)| c.clone()).collect();
            if !correctors.is_empty() {
                obj.insert("correctedBy".into(), json!(correctors));
            }
        }
    }
}

pub(crate) fn snapshot(db: &Connection, id: &str, full: bool) -> Result<Option<Value>, String> {
    let Some(mut run) = rows(db, "SELECT * FROM runs WHERE id=?", Some(id))?.pop() else {
        return Ok(None);
    };
    let o = run.as_object_mut().unwrap();
    for key in ["approved", "closed"] {
        let b = o[key].as_i64().unwrap_or(0) != 0;
        o.insert(key.into(), json!(b));
    }
    parse(o, "limits")?;
    let mut participants = rows(
        db,
        "SELECT * FROM participants WHERE run_id=? ORDER BY id",
        Some(id),
    )?;
    for p in &mut participants {
        let p = p.as_object_mut().unwrap();
        if let Some(v) = p.remove("agent_id") {
            p.insert("agentId".into(), v);
        }
    }
    let mut assignments = rows(
        db,
        "SELECT * FROM assignments WHERE run_id=? ORDER BY updated,id",
        Some(id),
    )?;
    for a in &mut assignments {
        let a = a.as_object_mut().unwrap();
        parse(a, "dependencies")?;
        parse(a, "dependency_revisions")?;
    }
    let mut events = rows(
        db,
        "SELECT * FROM events WHERE run_id=? ORDER BY seq",
        Some(id),
    )?;
    for e in &mut events { shape_event(e.as_object_mut().unwrap()); }
    link_corrections(&mut events);
    o.insert("participants".into(), json!(participants));
    o.insert("assignments".into(), json!(assignments));
    o.insert(
        "artifacts".into(),
        json!(rows(
            db,
            "SELECT * FROM artifacts WHERE run_id=? ORDER BY created,id",
            Some(id)
        )?),
    );
    o.insert("provenance".into(), json!(rows(db, "SELECT * FROM dispatch_provenance WHERE run_id=? ORDER BY created,assignment_id,assignment_revision", Some(id))?));
    if full {
        let summary = events
            .iter()
            .rev()
            .find(|e| e["kind"] == "summary")
            .map(|e| json!({"text":e["body"],"updated":e["created"]}));
        let questions: Vec<Value> = events
            .iter()
            .filter(|e| {
                e["kind"] == "user_question"
                    && !events
                        .iter()
                        .any(|a| a["kind"] == "user_answer" && a["thread_id"] == e["id"])
            })
            .map(|e| {
                let mut e = e.clone();
                e["pending"] = json!(true);
                e
            })
            .collect();
        let mut attempts = rows(
            db,
            "SELECT * FROM attempts WHERE run_id=? ORDER BY created,id",
            Some(id),
        )?;
        for a in &mut attempts {
            let a = a.as_object_mut().unwrap();
            if !a["result"].is_null() {
                parse(a, "result")?;
            }
            for k in ["degraded", "role_unresolved"] {
                if let Some(v) = a.remove(k) {
                    a.insert(
                        if k == "role_unresolved" {
                            "roleUnresolved"
                        } else {
                            k
                        }
                        .into(),
                        json!(v.as_i64().unwrap_or(0) != 0),
                    );
                }
            }
        }
        let mut inbox = Map::new();
        for p in &participants {
            inbox.insert(p["id"].as_str().unwrap_or("").into(), json!([]));
        }
        for mut e in rows(db, "SELECT e.*, d.acknowledged, d.recipient AS delivery_recipient FROM deliveries d JOIN events e ON e.id=d.event_id WHERE e.run_id=? ORDER BY e.seq", Some(id))? {
            shape_event(e.as_object_mut().unwrap());
            let recipient = e.as_object_mut().unwrap().remove("delivery_recipient").unwrap();
            inbox.entry(recipient.as_str().unwrap_or("").to_owned()).or_insert(json!([])).as_array_mut().unwrap().push(e);
        }
        o.insert("summary".into(), json!(summary));
        o.insert("questions".into(), json!(questions));
        o.insert("attempts".into(), json!(attempts));
        o.insert("inbox".into(), json!(inbox));
    }
    o.insert("events".into(), json!(events));
    Ok(Some(run))
}
fn parse(o: &mut Map<String, Value>, key: &str) -> Result<(), String> {
    if let Some(Value::String(s)) = o.get(key) {
        let v = serde_json::from_str(s).map_err(|e| format!("{e}"))?;
        o.insert(key.into(), v);
    }
    Ok(())
}
pub fn route(method: &str, path: &str) -> (u16, Value) {
    if method != "GET" {
        return (405, json!({"error":"method_not_allowed"}));
    }
    let id = path.strip_prefix("/v1/teams/");
    if id.is_some_and(|s| s.is_empty() || s.contains('/')) {
        return (404, json!({"error":"not_found"}));
    }
    if id.is_some_and(|s| s.trim().is_empty()) {
        return (
            400,
            json!({"error":"invalid_id","message":"Run, actor, participant, assignment, and thread IDs must be nonempty strings"}),
        );
    }
    let dir = std::env::var_os("AGENT_RELAY_STATE_DIR")
        .or_else(|| std::env::var_os("A2A_RELAY_STATE_DIR"))
        .map(PathBuf::from)
        .unwrap_or_default();
    let path = dir.join("teams.sqlite3");
    if std::fs::symlink_metadata(&path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return if id.is_some() {
            (
                404,
                json!({"error":"run_not_found","message":"Team run was not found"}),
            )
        } else {
            (200, json!({"teams":[]}))
        };
    }
    let result = (|| -> Result<Value, String> {
        let db = crate::team_db::open_read(path).map_err(|e| e.to_string())?;
        db.execute_batch("BEGIN").map_err(|e| e.to_string())?;
        if let Some(id) = id {
            Ok(snapshot(&db, id, true)?.unwrap_or(Value::Null))
        } else {
            let mut teams = Vec::new();
            for r in rows(&db, "SELECT id FROM runs ORDER BY created,id", None)? {
                if let Some(v) = snapshot(&db, r["id"].as_str().unwrap_or(""), false)? {
                    teams.push(v);
                }
            }
            Ok(json!({"teams":teams}))
        }
    })();
    match result {
        Ok(Value::Null) => (
            404,
            json!({"error":"run_not_found","message":"Team run was not found"}),
        ),
        Ok(v) if id.is_some() => (200, json!({"team":v})),
        Ok(v) => (200, v),
        Err(_) => (500, json!({"error":"internal_error"})),
    }
}

/// Dispatch the supported owner team endpoints by their exact path components.
pub fn owner_route(
    method: &str,
    path: &str,
    query: &std::collections::BTreeMap<String, String>,
    body: &Value,
    registry: &[Value],
    state: &std::path::Path,
) -> (u16, Value) {
    if path == "/v1/teams" {
        return if method == "POST" {
            crate::team_create::create(body, registry, state)
        } else {
            route(method, path)
        };
    }
    let Some(rest) = path.strip_prefix("/v1/teams/") else {
        return (404, json!({"error":"not_found"}));
    };
    let parts: Vec<_> = rest.split('/').collect();
    match parts.as_slice() {
        [id] if !id.is_empty() => route(method, path),
        [id, "messages" | "inbox" | "ack" | "requests"] if !id.is_empty() => {
            crate::team_messages::route(method, path, query, body, state)
        }
        [id, "threads", thread, "messages"] if !id.is_empty() && !thread.is_empty() => {
            crate::team_messages::route(method, path, query, body, state)
        }
        [id, action @ ("phase" | "close" | "reopen")] if !id.is_empty() => {
            crate::team_lifecycle::route(method, id, action, body, state)
        }
        [id, "lead"] if !id.is_empty() => {
            crate::team_lead_loss::route_owner(method, id, None, body, state)
        }
        [id, "lead", action @ ("disconnect" | "fail" | "reconnect" | "cancel" | "replace")]
            if !id.is_empty() =>
        {
            crate::team_lead_loss::route_owner(method, id, Some(action), body, state)
        }
        [id, "lead-notices"] if !id.is_empty() => {
            crate::team_lead_loss::route_notices(method, id, false, body, state)
        }
        [id, "lead-notices", "dismiss"] if !id.is_empty() => {
            crate::team_lead_loss::route_notices(method, id, true, body, state)
        }
        [id, "history"] if !id.is_empty() => {
            if method == "POST" {
                crate::team_history::export(id, state)
            } else {
                (405, json!({"error":"method_not_allowed"}))
            }
        }
        [id, "attempts"] if !id.is_empty() => {
            if method != "GET" {
                return (405, json!({"error":"method_not_allowed"}));
            }
            let db = crate::team_db::open_read(state.join("teams.sqlite3"));
            match db {
                Ok(db) => match snapshot(&db, id, true) {
                    Ok(Some(v)) => (200, json!({"attempts":v["attempts"]})),
                    Ok(None) => (
                        404,
                        json!({"error":"run_not_found","message":"Team run was not found"}),
                    ),
                    Err(_) => (500, json!({"error":"internal_error"})),
                },
                Err(_) => (
                    404,
                    json!({"error":"run_not_found","message":"Team run was not found"}),
                ),
            }
        }
        [id, "snapshots"]
        | [id, "snapshots", "prune"]
        | [id, "snapshots", _, "pin" | "unpin" | "restore"]
            if !id.is_empty() =>
        {
            crate::team_snapshot::route(method, path, body, state)
        }
        [id, "assignments"] if !id.is_empty() => {
            if method == "POST" {
                crate::team_assign::assign(id, body, state)
            } else {
                (405, json!({"error":"method_not_allowed"}))
            }
        }
        [id, "summary" | "questions" | "artifacts" | "conclusions"] if !id.is_empty() => {
            crate::team_board::route(method, path, body, state)
        }
        [id, "questions", question] if !id.is_empty() && !question.is_empty() => {
            crate::team_board::route(method, path, body, state)
        }
        _ => (404, json!({"error":"not_found"})),
    }
}
