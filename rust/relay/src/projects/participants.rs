//! Explicit project participants, by-reference links and deliveries (#1009).
//!
//! Membership is independent of team roles and lineage: add/remove touches only
//! membership, credential, link and delivery rows. A project credential reaches
//! only its own project; linking a team run or session grants no access to that
//! resource or to sibling projects.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path, time::{SystemTime, UNIX_EPOCH}};

const DDL: &str = "CREATE TABLE IF NOT EXISTS project_participants(project_id TEXT NOT NULL, participant_id TEXT NOT NULL, kind TEXT NOT NULL, created REAL NOT NULL, PRIMARY KEY(project_id, participant_id));
CREATE TABLE IF NOT EXISTS project_credentials(token_hash TEXT PRIMARY KEY, project_id TEXT NOT NULL, participant_id TEXT NOT NULL, created REAL NOT NULL);
CREATE INDEX IF NOT EXISTS project_credentials_member ON project_credentials(project_id, participant_id);
CREATE TABLE IF NOT EXISTS project_links(project_id TEXT NOT NULL, kind TEXT NOT NULL, ref_id TEXT NOT NULL, created REAL NOT NULL, PRIMARY KEY(project_id, kind, ref_id));
CREATE TABLE IF NOT EXISTS project_deliveries(id TEXT PRIMARY KEY, project_id TEXT NOT NULL, sender TEXT NOT NULL, recipient_id TEXT NOT NULL, body TEXT NOT NULL, created REAL NOT NULL);
CREATE INDEX IF NOT EXISTS project_deliveries_inbox ON project_deliveries(project_id, recipient_id, created, id);";

fn err(status: u16, code: &str) -> (u16, Value) { (status, json!({"error": code})) }
fn now() -> Result<f64, (u16, Value)> {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).map_err(|_| err(500, "internal_error"))
}
fn valid_segment(v: &str) -> bool {
    !v.is_empty() && v.len() <= 128 && v.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.~:-".contains(&c))
}
fn valid_identity(v: &str) -> bool { valid_segment(v) && v != "owner" }
fn token_hash(t: &str) -> String { format!("{:x}", Sha256::digest(t.as_bytes())) }
fn table_exists(db: &Connection, name: &str) -> bool {
    db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)", [name], |r| r.get(0)).unwrap_or(false)
}
fn open_read(state: &Path) -> Option<Connection> { crate::projects::open_database(state, false).ok().flatten() }
pub(crate) fn open_write(state: &Path) -> Result<Connection, (u16, Value)> {
    let db = crate::projects::open_database(state, true)?.ok_or_else(|| err(500, "project_store_unavailable"))?;
    db.execute_batch(DDL).map_err(|_| err(500, "project_store_unavailable"))?;
    Ok(db)
}
fn in_tx(db: &Connection, body: impl FnOnce() -> Result<(u16, Value), (u16, Value)>) -> (u16, Value) {
    if db.execute_batch("BEGIN IMMEDIATE").is_err() { return err(500, "project_store_unavailable"); }
    match body() {
        Ok(response) => {
            if db.execute_batch("COMMIT").is_ok() { response } else { let _ = db.execute_batch("ROLLBACK"); err(500, "project_store_unavailable") }
        }
        Err(e) => { let _ = db.execute_batch("ROLLBACK"); e }
    }
}
fn project_exists(state: &Path, id: &str) -> bool {
    valid_segment(id) && crate::projects::route("GET", &format!("/v1/projects/{id}"), &json!({}), true, state).0 == 200
}
pub(crate) fn member(state: &Path, token: &str) -> Result<Option<(String, String)>, (u16, Value)> {
    match crate::projects::open_database(state, false)? {
        Some(db) => member_in(&db, token),
        None => Ok(None),
    }
}
pub(crate) fn member_in(db: &Connection, token: &str) -> Result<Option<(String, String)>, (u16, Value)> {
    scope(db, token).map_err(|_| err(500, "project_store_unavailable"))
}
fn token_scope(db: &Connection, token: &str) -> Option<(String, String)> { scope(db, token).ok().flatten() }
fn scope(db: &Connection, token: &str) -> rusqlite::Result<Option<(String, String)>> {
    let used: bool = db.query_row("SELECT count(*)=2 FROM sqlite_master WHERE type='table' AND name IN ('project_credentials','project_participants')", [], |r| r.get(0))?;
    if !used { return Ok(None); }
    db.query_row("SELECT c.project_id,c.participant_id FROM project_credentials c JOIN project_participants p ON p.project_id=c.project_id AND p.participant_id=c.participant_id WHERE c.token_hash=?1", [token_hash(token)], |r| Ok((r.get(0)?, r.get(1)?))).optional()
}

fn add_participant(state: &Path, project_id: &str, body: &Value) -> (u16, Value) {
    if !project_exists(state, project_id) { return crate::projects::not_found(project_id); }
    let Some(obj) = body.as_object() else { return err(400, "invalid_request"); };
    if obj.keys().any(|k| !["participantId", "kind"].contains(&k.as_str())) { return err(400, "invalid_request"); }
    let Some(participant_id) = obj.get("participantId").and_then(Value::as_str).filter(|s| valid_identity(s) && *s != "lead") else {
        return err(400, "invalid_participant");
    };
    if obj.get("kind").is_some_and(|k| !k.is_null() && k.as_str() != Some("agent")) { return err(400, "invalid_request"); }
    let db = match open_write(state) { Ok(db) => db, Err(e) => return e };
    in_tx(&db, || {
        let t = now()?;
        db.execute("INSERT INTO project_participants(project_id,participant_id,kind,created) VALUES(?1,?2,'agent',?3) ON CONFLICT(project_id,participant_id) DO NOTHING", params![project_id, participant_id, t]).map_err(|_| err(500, "project_store_unavailable"))?;
        db.execute("DELETE FROM project_credentials WHERE project_id=?1 AND participant_id=?2", params![project_id, participant_id]).map_err(|_| err(500, "project_store_unavailable"))?;
        let token = format!("project_{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
        db.execute("INSERT INTO project_credentials(token_hash,project_id,participant_id,created) VALUES(?1,?2,?3,?4)", params![token_hash(&token), project_id, participant_id, t]).map_err(|_| err(500, "project_store_unavailable"))?;
        Ok((201, json!({"projectId":project_id,"participantId":participant_id,"kind":"agent","token":token})))
    })
}

fn list_participants(state: &Path, project_id: &str) -> (u16, Value) {
    if !project_exists(state, project_id) { return crate::projects::not_found(project_id); }
    let Some(db) = open_read(state) else { return (200, json!({"participants": []})); };
    if !table_exists(&db, "project_participants") { return (200, json!({"participants": []})); }
    let result = (|| -> Result<Vec<Value>, rusqlite::Error> {
        let mut stmt = db.prepare("SELECT participant_id,kind,created FROM project_participants WHERE project_id=?1 ORDER BY created,participant_id")?;
        let rows = stmt.query_map([project_id], |r| Ok(json!({"participantId": r.get::<_, String>(0)?, "kind": r.get::<_, String>(1)?, "createdAt": r.get::<_, f64>(2)?})))?;
        rows.collect()
    })();
    result.map_or_else(|_| err(500, "project_store_unavailable"), |participants| (200, json!({"participants": participants})))
}

fn remove_participant(state: &Path, project_id: &str, participant_id: &str) -> (u16, Value) {
    if !project_exists(state, project_id) { return crate::projects::not_found(project_id); }
    if !valid_identity(participant_id) { return err(404, "participant_not_found"); }
    let db = match open_write(state) { Ok(db) => db, Err(e) => return e };
    in_tx(&db, || {
        let removed = db.execute("DELETE FROM project_participants WHERE project_id=?1 AND participant_id=?2", params![project_id, participant_id]).map_err(|_| err(500, "project_store_unavailable"))?;
        if removed == 0 { return Err(err(404, "participant_not_found")); }
        db.execute("DELETE FROM project_credentials WHERE project_id=?1 AND participant_id=?2", params![project_id, participant_id]).map_err(|_| err(500, "project_store_unavailable"))?;
        Ok((200, json!({"ok":true,"projectId":project_id,"participantId":participant_id,"removed":true})))
    })
}

fn add_link(state: &Path, project_id: &str, body: &Value) -> (u16, Value) {
    if !project_exists(state, project_id) { return crate::projects::not_found(project_id); }
    let Some(obj) = body.as_object() else { return err(400, "invalid_request"); };
    if obj.len() != 2 || obj.keys().any(|k| !["kind", "refId"].contains(&k.as_str())) { return err(400, "invalid_request"); }
    let kind = obj.get("kind").and_then(Value::as_str).unwrap_or("");
    let ref_id = obj.get("refId").and_then(Value::as_str).unwrap_or("");
    if !["team", "session"].contains(&kind) || !valid_segment(ref_id) { return err(400, "invalid_request"); }
    let db = match open_write(state) { Ok(db) => db, Err(e) => return e };
    if kind == "team" {
        let exists = db.query_row("SELECT EXISTS(SELECT 1 FROM runs WHERE id=?1)", [ref_id], |r| r.get::<_, bool>(0)).unwrap_or(false);
        if !exists { return err(404, "team_not_found"); }
    } else if !crate::sessions::exists(ref_id) {
        return err(404, "session_not_found");
    }
    in_tx(&db, || {
        let changed = db.execute("INSERT OR IGNORE INTO project_links(project_id,kind,ref_id,created) VALUES(?1,?2,?3,?4)", params![project_id, kind, ref_id, now()?]).map_err(|_| err(500, "project_store_unavailable"))?;
        let created: f64 = db.query_row("SELECT created FROM project_links WHERE project_id=?1 AND kind=?2 AND ref_id=?3", params![project_id, kind, ref_id], |r| r.get(0)).map_err(|_| err(500, "project_store_unavailable"))?;
        Ok((if changed == 1 { 201 } else { 200 }, json!({"link":{"projectId":project_id,"kind":kind,"refId":ref_id,"createdAt":created}})))
    })
}

fn list_links(state: &Path, project_id: &str) -> (u16, Value) {
    if !project_exists(state, project_id) { return crate::projects::not_found(project_id); }
    let Some(db) = open_read(state) else { return (200, json!({"links": []})); };
    if !table_exists(&db, "project_links") { return (200, json!({"links": []})); }
    let result = (|| -> Result<Vec<Value>, rusqlite::Error> {
        let mut stmt = db.prepare("SELECT kind,ref_id,created FROM project_links WHERE project_id=?1 ORDER BY kind,created,ref_id")?;
        let rows = stmt.query_map([project_id], |r| Ok(json!({"projectId":project_id,"kind":r.get::<_,String>(0)?,"refId":r.get::<_,String>(1)?,"createdAt":r.get::<_,f64>(2)?})))?;
        rows.collect()
    })();
    result.map_or_else(|_| err(500, "project_store_unavailable"), |links| (200, json!({"links": links})))
}

fn remove_link(state: &Path, project_id: &str, kind: &str, ref_id: &str) -> (u16, Value) {
    if !project_exists(state, project_id) { return crate::projects::not_found(project_id); }
    if !["team", "session"].contains(&kind) || !valid_segment(ref_id) { return err(400, "invalid_request"); }
    let db = match open_write(state) { Ok(db) => db, Err(e) => return e };
    in_tx(&db, || {
        let removed = db.execute("DELETE FROM project_links WHERE project_id=?1 AND kind=?2 AND ref_id=?3", params![project_id, kind, ref_id]).map_err(|_| err(500, "project_store_unavailable"))?;
        if removed == 0 { return Err(err(404, "link_not_found")); }
        Ok((200, json!({"ok":true,"projectId":project_id,"kind":kind,"refId":ref_id,"removed":true})))
    })
}

fn send_delivery(state: &Path, project_id: &str, body: &Value) -> (u16, Value) {
    if !project_exists(state, project_id) { return crate::projects::not_found(project_id); }
    let Some(obj) = body.as_object() else { return err(400, "invalid_request"); };
    if obj.keys().any(|k| !["recipientId", "body"].contains(&k.as_str())) { return err(400, "invalid_request"); }
    let Some(text) = obj.get("body").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty() && s.chars().count() <= 2000) else {
        return err(400, "invalid_request");
    };
    let recipient = match obj.get("recipientId") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) if valid_identity(id) => Some(id.as_str()),
        Some(_) => return err(400, "invalid_request"),
    };
    let db = match open_write(state) { Ok(db) => db, Err(e) => return e };
    in_tx(&db, || {
        let recipients: Vec<String> = if let Some(id) = recipient {
            let active: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM project_participants WHERE project_id=?1 AND participant_id=?2)", params![project_id, id], |r| r.get(0)).map_err(|_| err(500, "project_store_unavailable"))?;
            if !active { return Err(err(404, "participant_not_found")); }
            vec![id.to_owned()]
        } else {
            let mut stmt = db.prepare("SELECT participant_id FROM project_participants WHERE project_id=?1 ORDER BY participant_id").map_err(|_| err(500, "project_store_unavailable"))?;
            let rows = stmt.query_map([project_id], |r| r.get::<_, String>(0)).map_err(|_| err(500, "project_store_unavailable"))?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|_| err(500, "project_store_unavailable"))?
        };
        if recipients.is_empty() { return Err(err(409, "no_participants")); }
        let t = now()?;
        let mut ids = Vec::new();
        for recipient_id in &recipients {
            let id = uuid::Uuid::new_v4().simple().to_string();
            db.execute("INSERT INTO project_deliveries(id,project_id,sender,recipient_id,body,created) VALUES(?1,?2,'owner',?3,?4,?5)", params![id, project_id, recipient_id, text, t]).map_err(|_| err(500, "project_store_unavailable"))?;
            ids.push(id);
        }
        Ok((201, json!({"projectId":project_id,"deliveredTo":recipients,"deliveryIds":ids})))
    })
}

fn member_project(state: &Path, token: &str, project_id: &str) -> (u16, Value) {
    let Some(db) = open_read(state) else { return err(403, "forbidden"); };
    let Some((scoped_project, _)) = token_scope(&db, token) else { return err(403, "forbidden"); };
    if scoped_project != project_id || !project_exists(state, project_id) { return err(403, "forbidden"); }
    let (code, body) = crate::projects::route("GET", &format!("/v1/projects/{project_id}"), &json!({}), true, state);
    if code == 200 { (200, json!({"project": without_folders(&body)})) } else { err(403, "forbidden") }
}

fn without_folders(body: &Value) -> Value {
    let mut project = body["project"].clone();
    if let Some(fields) = project.as_object_mut() { fields.remove("folders"); }
    project
}

fn member_list(state: &Path, token: &str) -> (u16, Value) {
    let Some(db) = open_read(state) else { return err(403, "forbidden"); };
    let Some((project, participant_id)) = token_scope(&db, token) else { return err(403, "forbidden"); };
    let (code, body) = crate::projects::route("GET", &format!("/v1/projects/{project}"), &json!({}), true, state);
    if code != 200 { return err(403, "forbidden"); }
    (200, json!({"projects":[without_folders(&body)],"participantId":participant_id}))
}

fn member_inbox(state: &Path, token: &str, project_id: &str) -> (u16, Value) {
    let Some(db) = open_read(state) else { return err(403, "forbidden"); };
    let Some((scoped_project, participant_id)) = token_scope(&db, token) else { return err(403, "forbidden"); };
    if scoped_project != project_id || !table_exists(&db, "project_deliveries") { return err(403, "forbidden"); }
    let result = (|| -> Result<Vec<Value>, rusqlite::Error> {
        let mut stmt = db.prepare("SELECT id,sender,body,created FROM project_deliveries WHERE project_id=?1 AND recipient_id=?2 ORDER BY created,id")?;
        let rows = stmt.query_map(params![project_id, participant_id], |r| Ok(json!({"id":r.get::<_,String>(0)?,"sender":r.get::<_,String>(1)?,"body":r.get::<_,String>(2)?,"createdAt":r.get::<_,f64>(3)?})))?;
        rows.collect()
    })();
    result.map_or_else(|_| err(500, "project_store_unavailable"), |deliveries| (200, json!({"projectId":project_id,"participantId":participant_id,"deliveries":deliveries})))
}

fn member_route(method: &str, path: &str, auth: Option<&str>, state: &Path) -> (u16, Value) {
    let Some(token) = auth.filter(|t| !t.is_empty()) else { return err(403, "forbidden"); };
    if method != "GET" { return err(403, "forbidden"); }
    if path == "/v1/projects" { return member_list(state, token); }
    let Some(rest) = path.strip_prefix("/v1/projects/") else { return err(403, "forbidden"); };
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        [project] if !project.is_empty() => member_project(state, token, project),
        [project, "inbox"] if !project.is_empty() => member_inbox(state, token, project),
        _ => err(403, "forbidden"),
    }
}

pub(crate) fn route(method: &str, path: &str, _query: &BTreeMap<String, String>, body: &Value, auth: Option<&str>, is_owner: bool, state: &Path) -> (u16, Value) {
    if !is_owner { return member_route(method, path, auth, state); }
    let Some(rest) = path.strip_prefix("/v1/projects/") else {
        return crate::projects::route(method, path, body, true, state);
    };
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        [project, "participants"] if !project.is_empty() => match method {
            "GET" => list_participants(state, project),
            "POST" => add_participant(state, project, body),
            _ => err(405, "method_not_allowed"),
        },
        [project, "participants", participant] if !project.is_empty() && !participant.is_empty() => match method {
            "DELETE" => remove_participant(state, project, participant),
            _ => err(405, "method_not_allowed"),
        },
        [project, "links"] if !project.is_empty() => match method {
            "GET" => list_links(state, project),
            "POST" => add_link(state, project, body),
            _ => err(405, "method_not_allowed"),
        },
        [project, "links", kind, ref_id] if !project.is_empty() && !kind.is_empty() && !ref_id.is_empty() => match method {
            "DELETE" => remove_link(state, project, kind, ref_id),
            _ => err(405, "method_not_allowed"),
        },
        [project, "deliveries"] if !project.is_empty() => match method {
            "POST" => send_delivery(state, project, body),
            _ => err(405, "method_not_allowed"),
        },
        _ => crate::projects::route(method, path, body, true, state),
    }
}
