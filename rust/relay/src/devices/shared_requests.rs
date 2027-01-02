//! Owner-only sharing of explicitly selected request text (#945).
//!
//! Only the explicit POSTs below create records. Nothing here hooks
//! messages or conversations, so a conversation is never published
//! automatically. Agent-supplied transcriptions stay ordinary team
//! messages attributed to that agent; they are never promoted here.
//! Text is stored byte-for-byte in the immutable revision table: no
//! trimming, normalization, or escaping is applied on write or read.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn err(status: u16, code: &str) -> (u16, Value) {
    (status, json!({"error": code}))
}

pub(crate) const DDL: &str = "CREATE TABLE IF NOT EXISTS shared_requests(
    id TEXT PRIMARY KEY, run_id TEXT NOT NULL, author TEXT NOT NULL,
    author_kind TEXT NOT NULL, artifact_id TEXT NOT NULL,
    current_revision_id TEXT NOT NULL, created REAL NOT NULL);
CREATE TABLE IF NOT EXISTS shared_request_revisions(
    id TEXT PRIMARY KEY, request_id TEXT NOT NULL, run_id TEXT NOT NULL,
    revision INTEGER NOT NULL, text TEXT NOT NULL, author TEXT NOT NULL,
    author_kind TEXT NOT NULL, previous_revision_id TEXT,
    artifact_id TEXT NOT NULL, created REAL NOT NULL,
    UNIQUE(request_id, revision));";

fn reference(run: &str, id: &str) -> String {
    format!("relay://teams/{run}/shared-requests/{id}")
}

/// Accept only `{"text": ...}`. Identity is derived from auth, so any
/// other field (author, actor, runId, transcript, ...) is refused.
fn validated_text(body: &Value) -> Result<String, (u16, Value)> {
    let Some(obj) = body.as_object() else {
        return Err(err(400, "invalid_request"));
    };
    if obj.keys().any(|k| k != "text") {
        return Err(err(400, "invalid_request"));
    }
    let Some(text) = obj.get("text").and_then(Value::as_str) else {
        return Err(err(400, "invalid_request"));
    };
    if text.is_empty() {
        return Err(err(400, "invalid_request"));
    }
    Ok(text.to_owned())
}

fn run_closed(db: &Connection, run: &str) -> Result<Option<bool>, rusqlite::Error> {
    let closed: Option<i64> = db
        .query_row("SELECT closed FROM runs WHERE id=?", [run], |r| r.get(0))
        .optional()?;
    Ok(closed.map(|c| c != 0))
}

fn record_artifact_event(
    db: &Connection,
    run: &str,
    request_id: &str,
    artifact_id: &str,
    revision: i64,
    t: f64,
) -> Result<(), rusqlite::Error> {
    // The artifact/event carry only the compact reference, never the text.
    db.execute(
        "INSERT INTO artifacts VALUES(?,?,?,?,?,?,?)",
        params![
            artifact_id,
            run,
            "owner",
            "owner_request",
            if revision == 1 {
                "Shared owner request"
            } else {
                "Shared owner request revision"
            },
            reference(run, request_id),
            t
        ],
    )?;
    let body = json!({
        "id": artifact_id,
        "run_id": run,
        "actor": "owner",
        "kind": "owner_request",
        "title": if revision == 1 {
            "Shared owner request"
        } else {
            "Shared owner request revision"
        },
        "uri": reference(run, request_id),
        "created": t,
        "sharedRequestId": request_id,
        "revision": revision,
    })
    .to_string();
    db.execute(
        "INSERT INTO events(id,run_id,kind,actor,body,created) \
         VALUES(?,?,'artifact','owner',?,?)",
        params![uuid::Uuid::new_v4().simple().to_string(), run, body, t],
    )?;
    Ok(())
}

struct Revision {
    id: String,
    revision: i64,
    text: String,
    created: f64,
    previous: Option<String>,
}

fn revision_json(r: &Revision) -> Value {
    json!({
        "id": r.id,
        "revision": r.revision,
        "text": r.text,
        "author": "owner",
        "authorKind": "owner",
        "createdAt": r.created,
        "previousRevisionId": r.previous,
    })
}

fn load_revisions(
    db: &Connection,
    run: &str,
    request_id: &str,
) -> Result<Vec<Revision>, rusqlite::Error> {
    let mut stmt = db.prepare(
        "SELECT id,revision,text,created,previous_revision_id \
         FROM shared_request_revisions WHERE run_id=? AND request_id=? \
         ORDER BY revision",
    )?;
    let rows = stmt.query_map(params![run, request_id], |r| {
        Ok(Revision {
            id: r.get(0)?,
            revision: r.get(1)?,
            text: r.get(2)?,
            created: r.get(3)?,
            previous: r.get(4)?,
        })
    })?;
    rows.collect()
}

fn shared_table(db: &Connection) -> bool {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' \
         AND name='shared_requests')",
        [],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

fn parse_path(path: &str) -> Option<(String, Option<String>, bool)> {
    // (run, request_id, is_revisions)
    let rest = path.strip_prefix("/v1/teams/")?;
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        [run, "shared-requests"] if !run.is_empty() => {
            Some((run.to_string(), None, false))
        }
        [run, "shared-requests", id] if !run.is_empty() && !id.is_empty() => {
            Some((run.to_string(), Some(id.to_string()), false))
        }
        [run, "shared-requests", id, "revisions"]
            if !run.is_empty() && !id.is_empty() =>
        {
            Some((run.to_string(), Some(id.to_string()), true))
        }
        _ => None,
    }
}

pub fn route_owner(method: &str, path: &str, body: &Value, state: &Path) -> (u16, Value) {
    let Some((run, request_id, is_revisions)) = parse_path(path) else {
        return err(404, "not_found");
    };
    match (method, request_id.as_deref(), is_revisions) {
        ("POST", None, false) => create(&run, body, state),
        ("POST", Some(_), true) => revise(&run, request_id.as_deref().unwrap(), body, state),
        ("GET", Some(_), _) => read(&run, request_id.as_deref().unwrap(), is_revisions, state),
        _ => err(405, "method_not_allowed"),
    }
}

/// Participant reads reuse the owner read; the caller in service.rs has
/// already bound the token to `run`, so a foreign run never reaches here.
pub fn route_read(method: &str, path: &str, state: &Path) -> (u16, Value) {
    if method != "GET" {
        return err(405, "method_not_allowed");
    }
    let Some((run, Some(id), is_revisions)) = parse_path(path) else {
        return err(404, "not_found");
    };
    read(&run, &id, is_revisions, state)
}

fn open(state: &Path, write: bool) -> Result<Connection, (u16, Value)> {
    let path = state.join(crate::stores::TEAMS);
    if write {
        crate::teams::db::open_write(&path).map_err(|_| err(404, "run_not_found"))
    } else {
        crate::teams::db::open_read(&path).map_err(|_| err(404, "run_not_found"))
    }
}

fn create(run: &str, body: &Value, state: &Path) -> (u16, Value) {
    let text = match validated_text(body) {
        Ok(t) => t,
        Err(e) => return e,
    };
    let db = match open(state, true) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let result = (|| -> Result<(u16, Value), (u16, Value)> {
        db.execute_batch("BEGIN IMMEDIATE").map_err(|_| err(500, "internal_error"))?;
        let guard = || {
            let _ = db.execute_batch("ROLLBACK");
        };
        db.execute_batch(DDL).map_err(|_| {
            guard();
            err(500, "internal_error")
        })?;
        match run_closed(&db, run) {
            Ok(Some(false)) => {}
            Ok(Some(true)) => {
                guard();
                return Err(err(409, "run_closed"));
            }
            Ok(None) => {
                guard();
                return Err(err(404, "run_not_found"));
            }
            Err(_) => {
                guard();
                return Err(err(500, "internal_error"));
            }
        }
        let t = now();
        let id = uuid::Uuid::new_v4().simple().to_string();
        let revision_id = uuid::Uuid::new_v4().simple().to_string();
        let artifact_id = uuid::Uuid::new_v4().simple().to_string();
        let inserted = db.execute(
            "INSERT INTO shared_requests VALUES(?,?,?,?,?, ?,?)",
            params![id, run, "owner", "owner", artifact_id, revision_id, t],
        );
        if inserted.is_err() {
            guard();
            return Err(err(500, "internal_error"));
        }
        let inserted = db.execute(
            "INSERT INTO shared_request_revisions VALUES(?,?,?,?,?,?,?,?,?,?)",
            params![
                revision_id, id, run, 1_i64, text, "owner", "owner",
                Option::<String>::None, artifact_id, t
            ],
        );
        if inserted.is_err() {
            guard();
            return Err(err(500, "internal_error"));
        }
        if record_artifact_event(&db, run, &id, &artifact_id, 1, t).is_err() {
            guard();
            return Err(err(500, "internal_error"));
        }
        let _ = db.execute("UPDATE runs SET updated=? WHERE id=?", params![t, run]);
        db.execute_batch("COMMIT").map_err(|_| err(500, "internal_error"))?;
        Ok((
            201,
            json!({
                "id": id,
                "runId": run,
                "revision": 1,
                "revisionId": revision_id,
                "artifactId": artifact_id,
                "reference": reference(run, &id),
            }),
        ))
    })();
    result.unwrap_or_else(|e| e)
}

fn revise(run: &str, request_id: &str, body: &Value, state: &Path) -> (u16, Value) {
    let text = match validated_text(body) {
        Ok(t) => t,
        Err(e) => return e,
    };
    let db = match open(state, true) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let result = (|| -> Result<(u16, Value), (u16, Value)> {
        db.execute_batch("BEGIN IMMEDIATE").map_err(|_| err(500, "internal_error"))?;
        let guard = || {
            let _ = db.execute_batch("ROLLBACK");
        };
        db.execute_batch(DDL).map_err(|_| {
            guard();
            err(500, "internal_error")
        })?;
        match run_closed(&db, run) {
            Ok(Some(false)) => {}
            Ok(Some(true)) => {
                guard();
                return Err(err(409, "run_closed"));
            }
            Ok(None) => {
                guard();
                return Err(err(404, "run_not_found"));
            }
            Err(_) => {
                guard();
                return Err(err(500, "internal_error"));
            }
        }
        // Scoped by run: an id from another run is indistinguishable from absent.
        let prior: Option<(String, i64)> = db
            .query_row(
                "SELECT current_revision_id, \
                 (SELECT COALESCE(MAX(revision),0) FROM shared_request_revisions \
                  WHERE request_id=?1 AND run_id=?2) \
                 FROM shared_requests WHERE id=?1 AND run_id=?2",
                params![request_id, run],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|_| {
                guard();
                err(500, "internal_error")
            })?;
        let Some((previous_id, max_rev)) = prior else {
            guard();
            return Err(err(404, "request_not_found"));
        };
        let t = now();
        let revision_id = uuid::Uuid::new_v4().simple().to_string();
        let artifact_id = uuid::Uuid::new_v4().simple().to_string();
        let next = max_rev + 1;
        // The prior revision row is never updated or deleted.
        if db
            .execute(
                "INSERT INTO shared_request_revisions VALUES(?,?,?,?,?,?,?,?,?,?)",
                params![
                    revision_id, request_id, run, next, text, "owner", "owner",
                    previous_id, artifact_id, t
                ],
            )
            .is_err()
        {
            guard();
            return Err(err(500, "internal_error"));
        }
        if db
            .execute(
                "UPDATE shared_requests SET current_revision_id=? WHERE id=? AND run_id=?",
                params![revision_id, request_id, run],
            )
            .is_err()
        {
            guard();
            return Err(err(500, "internal_error"));
        }
        if record_artifact_event(&db, run, request_id, &artifact_id, next, t).is_err() {
            guard();
            return Err(err(500, "internal_error"));
        }
        let _ = db.execute("UPDATE runs SET updated=? WHERE id=?", params![t, run]);
        db.execute_batch("COMMIT").map_err(|_| err(500, "internal_error"))?;
        Ok((
            201,
            json!({
                "id": request_id,
                "runId": run,
                "revision": next,
                "revisionId": revision_id,
                "previousRevisionId": previous_id,
                "artifactId": artifact_id,
                "reference": reference(run, request_id),
            }),
        ))
    })();
    result.unwrap_or_else(|e| e)
}

fn read(run: &str, request_id: &str, revisions_only: bool, state: &Path) -> (u16, Value) {
    let db = match open(state, false) {
        Ok(d) => d,
        Err(e) => return e,
    };
    match run_closed(&db, run) {
        Ok(Some(_)) => {}
        Ok(None) => return err(404, "run_not_found"),
        Err(_) => return err(500, "internal_error"),
    }
    if !shared_table(&db) {
        return err(404, "request_not_found");
    }
    let head: Option<(String, String, f64)> = match db.query_row(
        "SELECT artifact_id,current_revision_id,created FROM shared_requests \
         WHERE id=? AND run_id=?",
        params![request_id, run],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ) {
        Ok(v) => Some(v),
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(_) => return err(500, "internal_error"),
    };
    let Some((artifact_id, _current, created)) = head else {
        return err(404, "request_not_found");
    };
    let revisions = match load_revisions(&db, run, request_id) {
        Ok(v) => v,
        Err(_) => return err(500, "internal_error"),
    };
    if revisions_only {
        return (
            200,
            json!({"revisions": revisions.iter().map(revision_json).collect::<Vec<_>>()}),
        );
    }
    let Some(current) = revisions.last() else {
        return err(404, "request_not_found");
    };
    (
        200,
        json!({
            "id": request_id,
            "runId": run,
            "artifactId": artifact_id,
            "reference": reference(run, request_id),
            "author": "owner",
            "authorKind": "owner",
            "createdAt": created,
            "currentRevision": revision_json(current),
            "revisions": revisions.iter().map(revision_json).collect::<Vec<_>>(),
        }),
    )
}
