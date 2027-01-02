pub(crate) mod assign;
pub(crate) mod attempt;
pub(crate) mod auth;
pub(crate) mod board;
pub(crate) mod checkpoint;
pub(crate) mod cli;
pub(crate) mod create;
pub(crate) mod db;
pub(crate) mod dispatch;
pub(crate) mod execution;
pub(crate) mod history;
pub(crate) mod history_git;
pub(crate) mod lead_loss;
pub(crate) mod lifecycle;
pub(crate) mod messages;
pub(crate) mod prompt;
pub(crate) mod recovery;
pub(crate) mod resume;
pub(crate) mod snapshot;
pub(crate) mod tools;
pub(crate) mod wake;
pub(crate) mod worktree;

use rusqlite::{types::ValueRef, Connection};
use serde_json::{json, Map, Number, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

#[derive(Clone, Copy)]
enum ColKind {
    Raw,
    Bool,
    Json,
}

struct ColSpec {
    sql_idx: usize,
    name: String,
    kind: ColKind,
}

#[inline]
fn cell_raw(val: ValueRef<'_>) -> Value {
    match val {
        ValueRef::Null | ValueRef::Blob(_) => Value::Null,
        ValueRef::Integer(n) => Value::Number(n.into()),
        ValueRef::Real(n) => Number::from_f64(n).map_or(Value::Null, Value::Number),
        ValueRef::Text(s) => match std::str::from_utf8(s) {
            Ok(t) => Value::String(t.to_owned()),
            Err(_) => Value::String(String::from_utf8_lossy(s).into_owned()),
        },
    }
}

#[inline]
fn cell_value(val: ValueRef<'_>, kind: ColKind) -> Result<Value, String> {
    match kind {
        ColKind::Raw => Ok(cell_raw(val)),
        ColKind::Bool => Ok(Value::Bool(matches!(val, ValueRef::Integer(n) if n != 0))),
        ColKind::Json => match val {
            ValueRef::Text(s) => serde_json::from_slice(s).map_err(|e| e.to_string()),
            other => Ok(cell_raw(other)),
        },
    }
}

fn col_specs(
    stmt: &rusqlite::Statement<'_>,
    map_col: impl Fn(&str) -> (&str, ColKind),
) -> Vec<ColSpec> {
    let mut specs: Vec<ColSpec> = stmt
        .column_names()
        .iter()
        .enumerate()
        .map(|(sql_idx, name)| {
            let (out_name, kind) = map_col(name);
            ColSpec {
                sql_idx,
                name: out_name.to_owned(),
                kind,
            }
        })
        .collect();
    specs.sort_by(|a, b| a.name.cmp(&b.name));
    specs
}

#[inline]
fn row_to_map(row: &rusqlite::Row<'_>, specs: &[ColSpec]) -> Result<Map<String, Value>, String> {
    specs
        .iter()
        .map(|spec| {
            let raw = row.get_ref(spec.sql_idx).map_err(|e| e.to_string())?;
            Ok((spec.name.clone(), cell_value(raw, spec.kind)?))
        })
        .collect()
}

fn query_rows(
    db: &Connection,
    sql: &str,
    id: Option<&str>,
    map_col: impl Fn(&str) -> (&str, ColKind),
) -> Result<Vec<Value>, String> {
    let mut stmt = db.prepare(sql).map_err(|e| e.to_string())?;
    let specs = col_specs(&stmt, map_col);
    let mut cursor = match id {
        Some(id) => stmt.query([id]),
        None => stmt.query([]),
    }
    .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    while let Some(row) = cursor.next().map_err(|e| e.to_string())? {
        out.push(Value::Object(row_to_map(row, &specs)?));
    }
    Ok(out)
}

fn query_grouped(
    db: &Connection,
    sql: &str,
    map_col: impl Fn(&str) -> (&str, ColKind),
) -> Result<HashMap<String, Vec<Value>>, String> {
    let mut stmt = db.prepare(sql).map_err(|e| e.to_string())?;
    let run_id_idx = stmt
        .column_names()
        .iter()
        .position(|c| *c == "run_id")
        .ok_or_else(|| "missing run_id column".to_owned())?;
    let specs = col_specs(&stmt, map_col);
    let mut cursor = stmt.query([]).map_err(|e| e.to_string())?;
    let mut grouped: HashMap<String, Vec<Value>> = HashMap::new();
    while let Some(row) = cursor.next().map_err(|e| e.to_string())? {
        let val = Value::Object(row_to_map(row, &specs)?);
        let run_id_ref = match row.get_ref(run_id_idx).map_err(|e| e.to_string())? {
            ValueRef::Text(s) => std::str::from_utf8(s).ok(),
            _ => None,
        };
        if let Some(key) = run_id_ref {
            if let Some(bucket) = grouped.get_mut(key) {
                bucket.push(val);
            } else {
                grouped.insert(key.to_owned(), vec![val]);
            }
        } else {
            let key = match row.get_ref(run_id_idx).map_err(|e| e.to_string())? {
                ValueRef::Text(s) => String::from_utf8_lossy(s).into_owned(),
                _ => String::new(),
            };
            grouped.entry(key).or_default().push(val);
        }
    }
    Ok(grouped)
}

fn run_col(name: &str) -> (&str, ColKind) {
    match name {
        "approved" | "closed" => (name, ColKind::Bool),
        "limits" => (name, ColKind::Json),
        _ => (name, ColKind::Raw),
    }
}

fn participant_col(name: &str) -> (&str, ColKind) {
    match name {
        "agent_id" => ("agentId", ColKind::Raw),
        _ => (name, ColKind::Raw),
    }
}

fn assignment_col(name: &str) -> (&str, ColKind) {
    match name {
        "dependencies" | "dependency_revisions" => (name, ColKind::Json),
        _ => (name, ColKind::Raw),
    }
}

fn attempt_col(name: &str) -> (&str, ColKind) {
    match name {
        "result" => (name, ColKind::Json),
        "degraded" => (name, ColKind::Bool),
        "role_unresolved" => ("roleUnresolved", ColKind::Bool),
        _ => (name, ColKind::Raw),
    }
}

fn raw_col(name: &str) -> (&str, ColKind) {
    (name, ColKind::Raw)
}

fn snapshot_all(db: &Connection) -> Result<Vec<Value>, String> {
    let mut runs = query_rows(db, "SELECT * FROM runs ORDER BY created,id", None, run_col)?;
    if runs.is_empty() {
        return Ok(runs);
    }
    let mut participants = query_grouped(db, "SELECT * FROM participants ORDER BY id", participant_col)?;
    let mut assignments = query_grouped(db, "SELECT * FROM assignments ORDER BY updated,id", assignment_col)?;
    let mut events = query_grouped(db, "SELECT * FROM events ORDER BY seq", raw_col)?;
    let mut artifacts = query_grouped(db, "SELECT * FROM artifacts ORDER BY created,id", raw_col)?;
    let mut provenance = query_grouped(
        db,
        "SELECT * FROM dispatch_provenance ORDER BY created,assignment_id,assignment_revision",
        raw_col,
    )?;
    let mut projects = crate::projects::folders::run_projects(db).map_err(|e| e.to_string())?;

    for run in &mut runs {
        let o = run.as_object_mut().unwrap();
        let id = o.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
        o.insert("participants".into(), Value::Array(participants.remove(&id).unwrap_or_default()));
        o.insert("assignments".into(), Value::Array(assignments.remove(&id).unwrap_or_default()));
        o.insert("artifacts".into(), Value::Array(artifacts.remove(&id).unwrap_or_default()));
        o.insert("provenance".into(), Value::Array(provenance.remove(&id).unwrap_or_default()));
        o.insert("events".into(), Value::Array(events.remove(&id).unwrap_or_default()));
        if let Some(project) = projects.remove(&id) {
            o.insert("projectId".into(), json!(project));
        }
    }
    Ok(runs)
}

fn attempts_for_run(db: &Connection, id: &str) -> Result<Option<Vec<Value>>, String> {
    let exists: bool = db
        .query_row("SELECT EXISTS(SELECT 1 FROM runs WHERE id=?)", [id], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if !exists {
        return Ok(None);
    }
    query_rows(
        db,
        "SELECT * FROM attempts WHERE run_id=? ORDER BY created,id",
        Some(id),
        attempt_col,
    )
    .map(Some)
}

pub(crate) fn snapshot(db: &Connection, id: &str, full: bool) -> Result<Option<Value>, String> {
    let Some(mut run) = query_rows(db, "SELECT * FROM runs WHERE id=?", Some(id), run_col)?.pop()
    else {
        return Ok(None);
    };
    let o = run.as_object_mut().unwrap();
    let participants = query_rows(
        db,
        "SELECT * FROM participants WHERE run_id=? ORDER BY id",
        Some(id),
        participant_col,
    )?;
    let assignments = query_rows(
        db,
        "SELECT * FROM assignments WHERE run_id=? ORDER BY updated,id",
        Some(id),
        assignment_col,
    )?;
    let events = query_rows(
        db,
        "SELECT * FROM events WHERE run_id=? ORDER BY seq",
        Some(id),
        raw_col,
    )?;
    o.insert("participants".into(), Value::Array(participants));
    o.insert("assignments".into(), Value::Array(assignments));
    o.insert(
        "artifacts".into(),
        Value::Array(query_rows(
            db,
            "SELECT * FROM artifacts WHERE run_id=? ORDER BY created,id",
            Some(id),
            raw_col,
        )?),
    );
    o.insert(
        "provenance".into(),
        Value::Array(query_rows(
            db,
            "SELECT * FROM dispatch_provenance WHERE run_id=? ORDER BY created,assignment_id,assignment_revision",
            Some(id),
            raw_col,
        )?),
    );
    if full {
        let mut summary: Option<Value> = None;
        let mut answered_threads: HashSet<&str> = HashSet::new();
        let mut question_indices: Vec<usize> = Vec::new();
        let mut event_index: HashMap<&str, usize> = HashMap::with_capacity(events.len());
        for (idx, e) in events.iter().enumerate() {
            if let Some(eid) = e.get("id").and_then(Value::as_str) {
                event_index.insert(eid, idx);
            }
            match e.get("kind").and_then(Value::as_str) {
                Some("summary") => {
                    summary = Some(json!({"text": e["body"], "updated": e["created"]}));
                }
                Some("user_answer") => {
                    if let Some(tid) = e.get("thread_id").and_then(Value::as_str) {
                        answered_threads.insert(tid);
                    }
                }
                Some("user_question") => question_indices.push(idx),
                _ => {}
            }
        }
        let questions: Vec<Value> = question_indices
            .into_iter()
            .filter_map(|idx| {
                let e = &events[idx];
                let eid = e.get("id").and_then(Value::as_str);
                if eid.is_some_and(|id| answered_threads.contains(id)) {
                    return None;
                }
                let mut cloned = e.clone();
                if let Some(m) = cloned.as_object_mut() {
                    m.insert("pending".into(), Value::Bool(true));
                }
                Some(cloned)
            })
            .collect();
        let attempts = query_rows(
            db,
            "SELECT * FROM attempts WHERE run_id=? ORDER BY created,id",
            Some(id),
            attempt_col,
        )?;
        let mut inbox = Map::new();
        if let Some(parts) = o.get("participants").and_then(Value::as_array) {
            for p in parts {
                inbox.insert(
                    p.get("id").and_then(Value::as_str).unwrap_or("").to_owned(),
                    Value::Array(Vec::new()),
                );
            }
        }
        let mut stmt = db
            .prepare(
                "SELECT d.event_id, d.acknowledged, d.recipient                  FROM deliveries d JOIN events e ON e.id=d.event_id                  WHERE e.run_id=? ORDER BY e.seq",
            )
            .map_err(|e| e.to_string())?;
        let mut cursor = stmt.query([id]).map_err(|e| e.to_string())?;
        while let Some(row) = cursor.next().map_err(|e| e.to_string())? {
            let eid = match row.get_ref(0).map_err(|e| e.to_string())? {
                ValueRef::Text(s) => std::str::from_utf8(s).unwrap_or(""),
                _ => "",
            };
            let ack = cell_raw(row.get_ref(1).map_err(|e| e.to_string())?);
            let recipient = match row.get_ref(2).map_err(|e| e.to_string())? {
                ValueRef::Text(s) => std::str::from_utf8(s)
                    .map(str::to_owned)
                    .unwrap_or_else(|_| String::from_utf8_lossy(s).into_owned()),
                _ => String::new(),
            };
            if let Some(&idx) = event_index.get(eid) {
                let mut item = events[idx].clone();
                if let Some(m) = item.as_object_mut() {
                    m.insert("acknowledged".into(), ack);
                }
                inbox
                    .entry(recipient)
                    .or_insert_with(|| Value::Array(Vec::new()))
                    .as_array_mut()
                    .unwrap()
                    .push(item);
            }
        }
        o.insert("summary".into(), summary.unwrap_or(Value::Null));
        o.insert("questions".into(), Value::Array(questions));
        o.insert("attempts".into(), Value::Array(attempts));
        o.insert("inbox".into(), Value::Object(inbox));
    }
    o.insert("events".into(), Value::Array(events));
    if let Some((project, _)) = crate::projects::folders::run_project(db, id).map_err(|e| e.to_string())? {
        o.insert("projectId".into(), json!(project));
    }
    Ok(Some(run))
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
    let path = dir.join(crate::stores::TEAMS);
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
        let db = crate::teams::db::open_read(path).map_err(|e| e.to_string())?;
        db.execute_batch("BEGIN").map_err(|e| e.to_string())?;
        if let Some(id) = id {
            Ok(snapshot(&db, id, true)?.unwrap_or(Value::Null))
        } else {
            Ok(json!({"teams": snapshot_all(&db)?}))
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
            crate::teams::create::create(body, registry, state)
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
            crate::teams::messages::route(method, path, query, body, state)
        }
        [id, "shared-requests"] if !id.is_empty() => {
            crate::devices::shared_requests::route_owner(method, path, body, state)
        }
        [id, "shared-requests", req] if !id.is_empty() && !req.is_empty() => {
            crate::devices::shared_requests::route_owner(method, path, body, state)
        }
        [id, "shared-requests", req, "revisions"]
            if !id.is_empty() && !req.is_empty() =>
        {
            crate::devices::shared_requests::route_owner(method, path, body, state)
        }
        [id, action @ ("phase" | "close" | "reopen")] if !id.is_empty() => {
            crate::teams::lifecycle::route(method, id, action, body, state)
        }
        [id, "lead"] if !id.is_empty() => {
            crate::teams::lead_loss::route_owner(method, id, None, body, state)
        }
        [id, "lead", action @ ("disconnect" | "fail" | "reconnect" | "cancel" | "replace")]
            if !id.is_empty() =>
        {
            crate::teams::lead_loss::route_owner(method, id, Some(action), body, state)
        }
        [id, "lead-notices"] if !id.is_empty() => {
            crate::teams::lead_loss::route_notices(method, id, false, body, state)
        }
        [id, "lead-notices", "dismiss"] if !id.is_empty() => {
            crate::teams::lead_loss::route_notices(method, id, true, body, state)
        }
        [id, "history"] if !id.is_empty() => {
            if method == "POST" {
                crate::teams::history::export(id, state)
            } else {
                (405, json!({"error":"method_not_allowed"}))
            }
        }
        [id, "attempts"] if !id.is_empty() => {
            if method != "GET" {
                return (405, json!({"error":"method_not_allowed"}));
            }
            let db = crate::teams::db::open_read(state.join(crate::stores::TEAMS));
            match db {
                Ok(db) => match attempts_for_run(&db, id) {
                    Ok(Some(attempts)) => (200, json!({"attempts": attempts})),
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
            crate::teams::snapshot::route(method, path, body, state)
        }
        [id, "assignments"] if !id.is_empty() => {
            if method == "POST" {
                crate::teams::assign::assign(id, body, state)
            } else {
                (405, json!({"error":"method_not_allowed"}))
            }
        }
        [id, "summary" | "artifacts" | "conclusions"] if !id.is_empty() => {
            crate::teams::board::route(method, path, body, state)
        }
        [_, "questions"] => crate::decisions::moved_to("request_decision"),
        [_, "questions", _] => crate::decisions::moved_to("settle_decision"),
        _ => (404, json!({"error":"not_found"})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed_rich_db() -> (Connection, String) {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        let now = 1700000000.0_f64;
        let run_id = "run-alpha".to_owned();
        db.execute(
            "INSERT INTO runs VALUES(?,?,?,'exploration',NULL,1,0,'{\"max_messages\":100}',?,?,?)",
            rusqlite::params![&run_id, "build feature", "lead", now, now, now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO runs VALUES(?,?,?,'review','spec',0,1,'{}',?,?,?)",
            rusqlite::params!["run-beta", "review feature", "lead", now + 10.0, now + 10.0, Option::<f64>::None],
        )
        .unwrap();
        db.execute("INSERT INTO participants VALUES(?,?, 'lead', NULL, NULL, NULL)", [&run_id, "lead"]).unwrap();
        db.execute("INSERT INTO participants VALUES(?,?, 'implementation', 'codex', 'o3', 'echo')", [&run_id, "worker-1"]).unwrap();
        db.execute("INSERT INTO participants VALUES(?,?, 'lead', NULL, NULL, NULL)", ["run-beta", "lead"]).unwrap();
        db.execute(
            "INSERT INTO assignments(id,run_id,participant_id,text,dependencies,updated,purpose,revision,dependency_revisions) VALUES(?,?,?,?,?,?,?,?,?)",
            rusqlite::params!["asg-1", &run_id, "worker-1", "implement", "[\"dep-0\"]", now, "implementation", 2, "{\"dep-0\":1}"],
        )
        .unwrap();
        db.execute(
            "INSERT INTO artifacts(id,run_id,actor,kind,title,uri,created) VALUES(?,?,?,?,?,?,?)",
            rusqlite::params!["art-1", &run_id, "worker-1", "file", "spec", "file:///tmp/spec", now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO dispatch_provenance(run_id,assignment_id,assignment_revision,source_repo,base_commit,branch,worktree,after_seq,created) VALUES(?,?,?,?,?,?,?,?,?)",
            rusqlite::params![&run_id, "asg-1", 2, "/repo", "abc123", "main", "/wt", 0, now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,task_id,result,communication,degraded,role_unresolved,created,updated,worker,authorization_generation,outcome) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params!["att-1", &run_id, "asg-1", 2, "req-1", "do it", "implementation", "completed", "t-1", "{\"ok\":true}", "poll", 1, 1, now, now, "worker-1", 1, "succeeded"],
        )
        .unwrap();
        for (eid, run, kind, actor, recip, thread, body, ts) in [
            ("e1", run_id.as_str(), "summary", "lead", None, None, "old summary", now + 1.0),
            ("e2", run_id.as_str(), "user_question", "lead", None, None, "q answered", now + 2.0),
            ("e3", run_id.as_str(), "user_answer", "owner", None, Some("e2"), "a1", now + 3.0),
            ("e4", run_id.as_str(), "user_question", "lead", None, None, "q pending", now + 4.0),
            ("e5", run_id.as_str(), "summary", "lead", None, None, "latest summary", now + 5.0),
            ("e6", run_id.as_str(), "message", "lead", Some("worker-1"), Some("th1"), "hi", now + 6.0),
            ("e7", "run-beta", "message", "lead", None, Some("th2"), "beta msg", now + 7.0),
        ] {
            db.execute(
                "INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created) VALUES(?,?,?,?,?,?,?,?,?)",
                rusqlite::params![eid, run, kind, actor, recip, thread, Option::<String>::None, body, ts],
            )
            .unwrap();
        }
        db.execute("INSERT INTO deliveries(event_id,recipient,acknowledged) VALUES(?,?,?)", rusqlite::params!["e6", "worker-1", now + 8.0]).unwrap();
        (db, run_id)
    }

    #[test]
    fn snapshot_all_matches_per_run_snapshot_byte_for_byte() {
        let (db, _) = seed_rich_db();
        let bulk = json!({"teams": snapshot_all(&db).unwrap()});
        let mut per_run = Vec::new();
        let mut stmt = db.prepare("SELECT id FROM runs ORDER BY created,id").unwrap();
        let ids: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for id in ids {
            per_run.push(snapshot(&db, &id, false).unwrap().unwrap());
        }
        let expected = json!({"teams": per_run});
        assert_eq!(bulk.to_string(), expected.to_string());
    }

    #[test]
    fn snapshot_full_and_attempts_for_run_preserve_all_fields() {
        let (db, run_id) = seed_rich_db();
        let full = snapshot(&db, &run_id, true).unwrap().unwrap();
        assert_eq!(full["summary"]["text"], "latest summary");
        assert_eq!(full["questions"].as_array().unwrap().len(), 1);
        assert_eq!(full["questions"][0]["id"], "e4");
        assert_eq!(full["questions"][0]["pending"], true);
        assert_eq!(full["inbox"]["worker-1"].as_array().unwrap().len(), 1);
        assert_eq!(full["inbox"]["worker-1"][0]["id"], "e6");
        assert_eq!(full["inbox"]["worker-1"][0]["acknowledged"], 1700000008.0);

        let direct = attempts_for_run(&db, &run_id).unwrap().unwrap();
        assert_eq!(
            json!({"attempts": direct}).to_string(),
            json!({"attempts": full["attempts"]}).to_string()
        );
        assert_eq!(direct[0]["degraded"], true);
        assert_eq!(direct[0]["roleUnresolved"], true);
        assert_eq!(direct[0]["result"]["ok"], true);
        assert!(attempts_for_run(&db, "missing-run").unwrap().is_none());
    }

    #[test]
    fn attempts_for_run_does_not_read_events_or_deliveries() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE runs(id TEXT PRIMARY KEY);
             CREATE TABLE attempts(id TEXT PRIMARY KEY, run_id TEXT NOT NULL, result TEXT, degraded INTEGER NOT NULL DEFAULT 0, role_unresolved INTEGER NOT NULL DEFAULT 0, created REAL NOT NULL);
             INSERT INTO runs VALUES('r1');
             INSERT INTO attempts VALUES('a1','r1','{\"ok\":true}',1,0,1.0);",
        )
        .unwrap();
        let attempts = attempts_for_run(&db, "r1").unwrap().unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0]["id"], "a1");
        assert_eq!(attempts[0]["degraded"], true);
        assert_eq!(attempts[0]["roleUnresolved"], false);
        assert_eq!(attempts[0]["result"]["ok"], true);
    }
}
