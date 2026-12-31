//! Project participants and project-scoped decisions (#1004).
//!
//! Records live in `teams.sqlite3` beside projects. Author identity comes from
//! the authenticated caller, never the body. Text is stored exactly as supplied.

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const OWNER: &str = "owner";
const MAX_TEXT_BYTES: usize = 65536;
const MAX_ITEMS: usize = 100;
const DDL: &str = "CREATE TABLE IF NOT EXISTS project_participants(project_id TEXT NOT NULL, participant_id TEXT NOT NULL, kind TEXT NOT NULL, created REAL NOT NULL, PRIMARY KEY(project_id, participant_id));
CREATE TABLE IF NOT EXISTS project_credentials(token_hash TEXT PRIMARY KEY, project_id TEXT NOT NULL, participant_id TEXT NOT NULL, created REAL NOT NULL);
CREATE INDEX IF NOT EXISTS project_credentials_member ON project_credentials(project_id, participant_id);
CREATE TABLE IF NOT EXISTS project_decisions(project_id TEXT NOT NULL, id TEXT NOT NULL, question TEXT NOT NULL, options TEXT, context_refs TEXT NOT NULL, author TEXT NOT NULL, author_kind TEXT NOT NULL, created REAL NOT NULL, revision INTEGER NOT NULL DEFAULT 1, status TEXT NOT NULL DEFAULT 'pending', PRIMARY KEY(project_id, id));";

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64()
}
fn error(status: u16, code: &str) -> (u16, Value) {
    (status, json!({"error": code}))
}
fn valid_segment(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128
        && value.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.~:-".contains(&c))
}
fn valid_identity(value: &str) -> bool {
    valid_segment(value) && value != OWNER
}
fn token_hash(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}
fn table_exists(db: &Connection, table: &str) -> bool {
    db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)", [table], |r| r.get(0)).unwrap_or(false)
}
fn open_read(state: &Path) -> Option<Connection> {
    crate::team_db::open_read(state.join("teams.sqlite3")).ok()
}
fn open_write(state: &Path) -> Result<Connection, (u16, Value)> {
    let db = crate::team_db::open_write(state.join("teams.sqlite3")).map_err(|_| error(500, "project_store_unavailable"))?;
    db.execute_batch(DDL).map_err(|_| error(500, "project_store_unavailable"))?;
    Ok(db)
}
fn project_exists(state: &Path, project_id: &str) -> bool {
    crate::projects::route("GET", &format!("/v1/projects/{project_id}"), &json!({}), true, state).0 == 200
}

#[derive(Clone)]
struct Actor {
    id: String,
    kind: &'static str,
}
fn authenticate(state: &Path, is_owner: bool, auth: Option<&str>, project_id: &str) -> Result<Actor, (u16, Value)> {
    if is_owner {
        return if valid_segment(project_id) && project_exists(state, project_id) {
            Ok(Actor { id: OWNER.to_owned(), kind: "human" })
        } else {
            Err(error(404, "project_not_found"))
        };
    }
    let Some(token) = auth.filter(|t| !t.is_empty()) else { return Err(error(403, "forbidden")) };
    let Some(db) = open_read(state) else { return Err(error(403, "forbidden")) };
    if !table_exists(&db, "project_credentials") || !table_exists(&db, "project_participants") {
        return Err(error(403, "forbidden"));
    }
    let member: Option<String> = db.query_row(
        "SELECT c.participant_id FROM project_credentials c JOIN project_participants p ON p.project_id=c.project_id AND p.participant_id=c.participant_id WHERE c.token_hash=?1 AND c.project_id=?2",
        params![token_hash(token), project_id], |r| r.get(0),
    ).optional().ok().flatten();
    match member {
        Some(id) if project_exists(state, project_id) => Ok(Actor { id, kind: "agent" }),
        _ => Err(error(403, "forbidden")),
    }
}

fn add_participant(state: &Path, is_owner: bool, project_id: &str, body: &Value) -> (u16, Value) {
    if !is_owner { return error(403, "forbidden"); }
    if !valid_segment(project_id) || !project_exists(state, project_id) { return error(404, "project_not_found"); }
    let Some(obj) = body.as_object() else { return error(400, "invalid_request") };
    if obj.keys().any(|k| !["participantId", "kind"].contains(&k.as_str())) { return error(400, "invalid_request"); }
    let Some(participant_id) = obj.get("participantId").and_then(Value::as_str).filter(|s| valid_identity(s)) else {
        return error(400, "invalid_participant");
    };
    if obj.get("kind").is_some_and(|k| k.as_str() != Some("agent")) { return error(400, "invalid_request"); }
    let db = match open_write(state) { Ok(db) => db, Err(e) => return e };
    let result = (|| -> Result<(u16, Value), rusqlite::Error> {
        db.execute_batch("BEGIN IMMEDIATE")?;
        let t = now();
        db.execute("INSERT INTO project_participants(project_id,participant_id,kind,created) VALUES(?1,?2,'agent',?3) ON CONFLICT(project_id,participant_id) DO NOTHING", params![project_id, participant_id, t])?;
        db.execute("DELETE FROM project_credentials WHERE project_id=?1 AND participant_id=?2", params![project_id, participant_id])?;
        let token = format!("project_{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
        db.execute("INSERT INTO project_credentials(token_hash,project_id,participant_id,created) VALUES(?1,?2,?3,?4)", params![token_hash(&token), project_id, participant_id, t])?;
        db.execute_batch("COMMIT")?;
        Ok((201, json!({"projectId": project_id, "participantId": participant_id, "kind": "agent", "token": token})))
    })();
    result.unwrap_or_else(|_| {
        let _ = db.execute_batch("ROLLBACK");
        error(500, "project_store_unavailable")
    })
}

fn list_participants(state: &Path, is_owner: bool, project_id: &str) -> (u16, Value) {
    if !is_owner { return error(403, "forbidden"); }
    if !valid_segment(project_id) || !project_exists(state, project_id) { return error(404, "project_not_found"); }
    let Some(db) = open_read(state) else { return (200, json!({"participants": []})) };
    if !table_exists(&db, "project_participants") { return (200, json!({"participants": []})); }
    let Ok(mut stmt) = db.prepare("SELECT participant_id,kind,created FROM project_participants WHERE project_id=?1 ORDER BY created,participant_id") else {
        return error(500, "project_store_unavailable");
    };
    let rows = stmt.query_map([project_id], |r| {
        Ok(json!({"participantId": r.get::<_, String>(0)?, "kind": r.get::<_, String>(1)?, "createdAt": r.get::<_, f64>(2)?}))
    });
    match rows.ok().and_then(|rows| rows.collect::<Result<Vec<_>, _>>().ok()) {
        Some(participants) => (200, json!({"participants": participants})),
        None => error(500, "project_store_unavailable"),
    }
}

fn parse_string_list(value: Option<&Value>, item_limit: usize) -> Result<Option<Value>, ()> {
    let Some(value) = value.filter(|v| !v.is_null()) else { return Ok(None) };
    let Some(items) = value.as_array() else { return Err(()) };
    if items.len() > MAX_ITEMS { return Err(()); }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(text) = item.as_str() else { return Err(()) };
        if text.len() > item_limit { return Err(()); }
        out.push(Value::String(text.to_owned()));
    }
    Ok(Some(Value::Array(out)))
}

struct Decision {
    id: String,
    project_id: String,
    question: String,
    options: Option<String>,
    context_refs: String,
    author: String,
    author_kind: String,
    created: f64,
    revision: i64,
    status: String,
}
fn row_decision(r: &Row<'_>) -> rusqlite::Result<Decision> {
    Ok(Decision {
        id: r.get(0)?, project_id: r.get(1)?, question: r.get(2)?, options: r.get(3)?,
        context_refs: r.get(4)?, author: r.get(5)?, author_kind: r.get(6)?,
        created: r.get(7)?, revision: r.get(8)?, status: r.get(9)?,
    })
}
impl Decision {
    fn json(&self) -> Value {
        json!({
            "id": self.id, "requestId": self.id, "projectId": self.project_id,
            "question": self.question,
            "options": self.options.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()),
            "contextRefs": serde_json::from_str::<Value>(&self.context_refs).unwrap_or_else(|_| json!([])),
            "author": self.author, "authorKind": self.author_kind,
            "status": self.status, "revision": self.revision, "createdAt": self.created,
        })
    }
}
const DECISION_COLUMNS: &str = "id,project_id,question,options,context_refs,author,author_kind,created,revision,status";
fn load_decision(db: &Connection, project_id: &str, id: &str) -> Option<Decision> {
    if !table_exists(db, "project_decisions") { return None; }
    db.query_row(&format!("SELECT {DECISION_COLUMNS} FROM project_decisions WHERE project_id=?1 AND id=?2"), params![project_id, id], row_decision).optional().ok().flatten()
}

fn create_decision(state: &Path, is_owner: bool, auth: Option<&str>, project_id: &str, body: &Value) -> (u16, Value) {
    let actor = match authenticate(state, is_owner, auth, project_id) { Ok(a) => a, Err(e) => return e };
    let Some(obj) = body.as_object() else { return error(400, "invalid_request") };
    if obj.keys().any(|k| !["requestId", "question", "options", "contextRefs"].contains(&k.as_str())) {
        return error(400, "invalid_request");
    }
    let Some(request_id) = obj.get("requestId").and_then(Value::as_str).filter(|s| valid_segment(s)) else {
        return error(400, "invalid_request");
    };
    let Some(question) = obj.get("question").and_then(Value::as_str).filter(|s| !s.trim().is_empty() && s.len() <= MAX_TEXT_BYTES) else {
        return error(400, "invalid_question");
    };
    let options = match parse_string_list(obj.get("options"), 4096) {
        Ok(items) => items, Err(()) => return error(400, "invalid_options"),
    };
    let context_refs = match parse_string_list(obj.get("contextRefs"), 2048) {
        Ok(Some(items)) => items, Ok(None) => json!([]), Err(()) => return error(400, "invalid_context_refs"),
    };
    let options_json = options.as_ref().map(Value::to_string);
    let context_json = context_refs.to_string();
    let db = match open_write(state) { Ok(db) => db, Err(e) => return e };
    let result = (|| -> Result<(u16, Value), rusqlite::Error> {
        db.execute_batch("BEGIN IMMEDIATE")?;
        if let Some(existing) = load_decision(&db, project_id, request_id) {
            db.execute_batch("COMMIT")?;
            let same = existing.question == question && existing.options == options_json
                && existing.context_refs == context_json && existing.author == actor.id
                && existing.author_kind == actor.kind;
            return Ok(if same { (200, json!({"decision": existing.json(), "idempotent": true})) } else { error(409, "request_id_conflict") });
        }
        let t = now();
        db.execute(
            "INSERT INTO project_decisions(project_id,id,question,options,context_refs,author,author_kind,created,revision,status) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,1,'pending')",
            params![project_id, request_id, question, options_json, context_json, actor.id, actor.kind, t],
        )?;
        let created = Decision {
            id: request_id.to_owned(), project_id: project_id.to_owned(), question: question.to_owned(),
            options: options_json, context_refs: context_json, author: actor.id, author_kind: actor.kind.to_owned(),
            created: t, revision: 1, status: "pending".to_owned(),
        };
        db.execute_batch("COMMIT")?;
        Ok((201, json!({"decision": created.json()})))
    })();
    result.unwrap_or_else(|_| {
        let _ = db.execute_batch("ROLLBACK");
        error(500, "project_store_unavailable")
    })
}

fn list_decisions(state: &Path, is_owner: bool, auth: Option<&str>, project_id: &str) -> (u16, Value) {
    if let Err(e) = authenticate(state, is_owner, auth, project_id) { return e; }
    let Some(db) = open_read(state) else { return (200, json!({"decisions": []})) };
    if !table_exists(&db, "project_decisions") { return (200, json!({"decisions": []})); }
    let Ok(mut stmt) = db.prepare(&format!("SELECT {DECISION_COLUMNS} FROM project_decisions WHERE project_id=?1 AND status='pending' ORDER BY created,id")) else {
        return error(500, "project_store_unavailable");
    };
    let rows = stmt.query_map([project_id], row_decision);
    match rows.ok().and_then(|rows| rows.collect::<Result<Vec<_>, _>>().ok()) {
        Some(items) => (200, json!({"decisions": items.iter().map(Decision::json).collect::<Vec<_>>()})),
        None => error(500, "project_store_unavailable"),
    }
}

fn get_decision(state: &Path, is_owner: bool, auth: Option<&str>, project_id: &str, decision_id: &str) -> (u16, Value) {
    if let Err(e) = authenticate(state, is_owner, auth, project_id) { return e; }
    if !valid_segment(decision_id) { return error(404, "decision_not_found"); }
    let Some(db) = open_read(state) else { return error(404, "decision_not_found") };
    match load_decision(&db, project_id, decision_id) {
        Some(decision) => (200, json!({"decision": decision.json()})),
        None => error(404, "decision_not_found"),
    }
}

pub(crate) fn route(
    method: &str, path: &str, _query: &BTreeMap<String, String>, body: &Value,
    auth: Option<&str>, is_owner: bool, state: &Path,
) -> (u16, Value) {
    let Some(rest) = path.strip_prefix("/v1/projects/") else {
        return crate::projects::route(method, path, body, is_owner, state);
    };
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        [project, "participants"] if !project.is_empty() => match method {
            "GET" => list_participants(state, is_owner, project),
            "POST" => add_participant(state, is_owner, project, body),
            _ => error(405, "method_not_allowed"),
        },
        [project, "decisions"] if !project.is_empty() => match method {
            "GET" => list_decisions(state, is_owner, auth, project),
            "POST" => create_decision(state, is_owner, auth, project, body),
            _ => error(405, "method_not_allowed"),
        },
        [project, "decisions", decision] if !project.is_empty() && !decision.is_empty() => match method {
            "GET" => get_decision(state, is_owner, auth, project, decision),
            _ => error(405, "method_not_allowed"),
        },
        _ => crate::projects::route(method, path, body, is_owner, state),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn state() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("project-decisions-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }
    fn project(state: &Path, name: &str) -> String {
        let (code, body) = crate::projects::route("POST", "/v1/projects", &json!({"name": name}), true, state);
        assert_eq!(code, 201, "{body}");
        body["project"]["id"].as_str().unwrap().to_owned()
    }
    fn post(state: &Path, project: &str, body: &Value) -> (u16, Value) {
        route("POST", &format!("/v1/projects/{project}/decisions"), &BTreeMap::new(), body, None, true, state)
    }
    fn participant(state: &Path, project: &str, id: &str) -> String {
        let body = json!({"participantId": id});
        let (code, out) = route("POST", &format!("/v1/projects/{project}/participants"), &BTreeMap::new(), &body, None, true, state);
        assert_eq!(code, 201, "{out}");
        out["token"].as_str().unwrap().to_owned()
    }

    #[test]
    fn solo_peer_and_owner_create_exact_pending_decisions_and_nonmembers_cannot_read() {
        let state = state();
        let a = project(&state, "A");
        let b = project(&state, "B");
        let solo = participant(&state, &a, "solo");
        let peer = participant(&state, &a, "peer");
        let outsider = participant(&state, &b, "outsider");
        let question = "  Line one\nLine two — café 🚀  ";
        let body = json!({"requestId": "req-1", "question": question, "options": ["Yes", "No"], "contextRefs": ["issue:1004"]});
        let (code, created) = route("POST", &format!("/v1/projects/{a}/decisions"), &BTreeMap::new(), &body, Some(&solo), false, &state);
        assert_eq!(code, 201, "{created}");
        assert_eq!(created["decision"]["question"], question);
        assert_eq!(created["decision"]["author"], "solo");
        assert_eq!(created["decision"]["authorKind"], "agent");
        assert_eq!(created["decision"]["options"], json!(["Yes", "No"]));
        assert_eq!(created["decision"]["contextRefs"], json!(["issue:1004"]));
        assert_eq!(created["decision"]["status"], "pending");
        assert_eq!(created["decision"]["revision"], 1);
        // An equal question with a different request ID survives independently.
        let other = json!({"requestId": "req-2", "question": question});
        assert_eq!(post(&state, &a, &other).0, 201);
        let (_, read) = route("GET", &format!("/v1/projects/{a}/decisions"), &BTreeMap::new(), &json!({}), Some(&peer), false, &state);
        assert_eq!(read["decisions"].as_array().unwrap().len(), 2);
        let (code, _) = route("GET", &format!("/v1/projects/{a}/decisions"), &BTreeMap::new(), &json!({}), Some(&outsider), false, &state);
        assert_eq!(code, 403);
        let (code, _) = route("POST", &format!("/v1/projects/{a}/decisions"), &BTreeMap::new(), &json!({"requestId": "x", "question": "q"}), Some(&outsider), false, &state);
        assert_eq!(code, 403);
        let (code, refused) = route("POST", &format!("/v1/projects/{a}/decisions"), &BTreeMap::new(), &json!({"requestId": "x", "question": "q", "author": "owner"}), Some(&solo), false, &state);
        assert_eq!(code, 400, "{refused}");
        // Owner decisions are attributed as direct human authors.
        let (code, owner) = post(&state, &b, &json!({"requestId": "owner-1", "question": "Choose"}));
        assert_eq!(code, 201, "{owner}");
        assert_eq!((owner["decision"]["author"].as_str(), owner["decision"]["authorKind"].as_str()), (Some("owner"), Some("human")));
        let _ = std::fs::remove_dir_all(state);
    }

    #[test]
    fn same_id_is_idempotent_conflicts_fail_and_pending_survives_reopen() {
        let state = state();
        let a = project(&state, "A");
        let solo = participant(&state, &a, "solo");
        let body = json!({"requestId": "same", "question": "Ship?\n", "options": ["Yes"], "contextRefs": []});
        let path = format!("/v1/projects/{a}/decisions");
        let (first_code, first) = route("POST", &path, &BTreeMap::new(), &body, Some(&solo), false, &state);
        assert_eq!(first_code, 201, "{first}");
        let (again_code, again) = route("POST", &path, &BTreeMap::new(), &body, Some(&solo), false, &state);
        assert_eq!(again_code, 200, "{again}");
        assert_eq!(again["idempotent"], true);
        assert_eq!(first["decision"], again["decision"]);
        let (conflict_code, conflict) = route("POST", &path, &BTreeMap::new(), &json!({"requestId": "same", "question": "Different"}), Some(&solo), false, &state);
        assert_eq!((conflict_code, conflict["error"].as_str()), (409, Some("request_id_conflict")));
        let (owner_conflict, _) = post(&state, &a, &json!({"requestId": "same", "question": "Ship?\n", "options": ["Yes"], "contextRefs": []}));
        assert_eq!(owner_conflict, 409);
        let (_, read) = route("GET", &format!("{path}/same"), &BTreeMap::new(), &json!({}), Some(&solo), false, &state);
        assert_eq!(read["decision"]["question"], "Ship?\n");
        assert_eq!(read["decision"]["author"], "solo");
        let (_, listed) = route("GET", &path, &BTreeMap::new(), &json!({}), Some(&solo), false, &state);
        assert_eq!(listed["decisions"].as_array().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(state);
    }
}
