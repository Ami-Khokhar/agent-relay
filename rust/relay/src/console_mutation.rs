//! Opt-in owner mutations, committed atomically and guarded by revisions.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Debug)]
pub(crate) enum Error {
    Invalid,
    NotFound,
    Conflict,
    Unavailable,
}
fn equal(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |x, (a, b)| x | (a ^ b)) == 0
}
fn time() -> Result<i64, Error> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Unavailable)?
        .as_secs() as i64)
}
pub(crate) fn mutate(inbox: &Path, local: &Path, path: &str, data: &Value) -> Result<Value, Error> {
    let obj = data.as_object().ok_or(Error::Invalid)?;
    if path == "/jobs/deny" {
        if obj.len() != 1 {
            return Err(Error::Invalid);
        }
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| crate::doorway_read::name(s))
            .ok_or(Error::Invalid)?;
        crate::doorway_read::state(local).map_err(|_| Error::Unavailable)?;
        let db = crate::doorway_read::database(local, true).map_err(|_| Error::Unavailable)?;
        let changed = db
            .execute(
                "UPDATE jobs SET status='denied' WHERE id=? AND status='pending' AND expires>?",
                params![id, time()?],
            )
            .map_err(|_| Error::Unavailable)?;
        return if changed == 1 {
            Ok(json!({"ok":true}))
        } else {
            Err(Error::Conflict)
        };
    }
    let expected = match path {
        "/keys" => 3,
        "/keys/replace" => 3,
        "/keys/revoke" => 2,
        _ => return Err(Error::Invalid),
    };
    if obj.len() != expected {
        return Err(Error::Invalid);
    }
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| crate::doorway_read::name(s))
        .ok_or(Error::Invalid)?;
    crate::doorway_read::state(inbox).map_err(|_| Error::Unavailable)?;
    let mut db = crate::doorway_read::database(inbox, true).map_err(|_| Error::Unavailable)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Error::Unavailable)?;
    let row: Option<(String, String)> = tx
        .query_row(
            "SELECT id,scopes FROM keys WHERE name=? AND active=1",
            [name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|_| Error::Unavailable)?;
    if path != "/keys" {
        let revision = obj
            .get("revision")
            .and_then(Value::as_str)
            .filter(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            .ok_or(Error::Invalid)?;
        let current = row.as_ref().ok_or(Error::Conflict)?;
        if !equal(
            &crate::doorway_read::fingerprint(&json!(current.0)).map_err(|_| Error::Unavailable)?,
            revision,
        ) {
            return Err(Error::Conflict);
        }
    } else if row.is_some() {
        return Err(Error::Conflict);
    }
    if path == "/keys/revoke" {
        tx.execute(
            "UPDATE keys SET active=0,name=NULL WHERE name=? AND active=1",
            [name],
        )
        .map_err(|_| Error::Unavailable)?;
        tx.commit().map_err(|_| Error::Unavailable)?;
        return Ok(json!({"ok":true}));
    }
    let ttl = obj
        .get("ttlSeconds")
        .and_then(Value::as_i64)
        .filter(|n| (300..=3600).contains(n))
        .ok_or(Error::Invalid)?;
    let visible = crate::doorway_authority::advertised(inbox).map_err(|_| Error::Unavailable)?;
    let values = if path == "/keys/replace" {
        serde_json::from_str::<Value>(&row.as_ref().ok_or(Error::Conflict)?.1)
            .map_err(|_| Error::Unavailable)?
    } else {
        obj.get("profiles").cloned().ok_or(Error::Invalid)?
    };
    let profiles = values
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= visible.as_object().map_or(0, |o| o.len()))
        .ok_or(Error::Invalid)?;
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    for p in profiles {
        let p = p
            .as_str()
            .filter(|s| crate::doorway_read::name(s) && visible.get(s).is_some())
            .ok_or(Error::Invalid)?;
        if !seen.insert(p) {
            return Err(Error::Invalid);
        }
        names.push(p.to_owned());
    }
    names.sort();
    let id = crate::doorway_lifecycle::random::<16>()
        .map_err(|_| Error::Unavailable)?
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let secret = URL_SAFE_NO_PAD
        .encode(crate::doorway_lifecycle::random::<32>().map_err(|_| Error::Unavailable)?);
    let digest = format!("{:x}", Sha256::digest(secret.as_bytes()));
    let expiry = time()?.checked_add(ttl).ok_or(Error::Unavailable)?;
    if path == "/keys/replace" {
        tx.execute(
            "UPDATE keys SET active=0,name=NULL WHERE name=? AND active=1",
            [name],
        )
        .map_err(|_| Error::Unavailable)?;
    }
    tx.execute(
        "INSERT INTO keys(id,name,digest,scopes) VALUES(?,?,?,?)",
        params![
            id,
            name,
            digest,
            serde_json::to_string(&names).map_err(|_| Error::Unavailable)?
        ],
    )
    .map_err(|_| Error::Unavailable)?;
    tx.execute("INSERT INTO key_expiry VALUES(?,?)", params![id, expiry])
        .map_err(|_| Error::Unavailable)?;
    let revision = crate::doorway_read::fingerprint(&json!(id)).map_err(|_| Error::Unavailable)?;
    tx.commit().map_err(|_| Error::Unavailable)?;
    Ok(
        json!({"name":name,"key":format!("relay_{id}.{secret}"),"profiles":names,"expiresAt":expiry,"revision":revision}),
    )
}

const MAX_ANSWER_CHARS: usize = 2000;

fn now_f64() -> Result<f64, Error> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Unavailable)?
        .as_secs_f64())
}

pub(crate) fn team_writer(path: &Path) -> Result<Connection, Error> {
    if path.file_name().and_then(|s| s.to_str()) != Some("teams.sqlite3") {
        return Err(Error::Unavailable);
    }
    let parent = path.parent().ok_or(Error::Unavailable)?;
    let p = fs::symlink_metadata(parent).map_err(|_| Error::Unavailable)?;
    if !p.is_dir() || p.uid() != unsafe { libc::geteuid() } || p.mode() & 0o077 != 0 {
        return Err(Error::Unavailable);
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| Error::Unavailable)?;
    let m = file.metadata().map_err(|_| Error::Unavailable)?;
    if !m.is_file() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o022 != 0 {
        return Err(Error::Unavailable);
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NOFOLLOW
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| Error::Unavailable)?;
    db.busy_timeout(Duration::from_secs(10))
        .map_err(|_| Error::Unavailable)?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF;")
        .map_err(|_| Error::Unavailable)?;
    let after = fs::symlink_metadata(path).map_err(|_| Error::Unavailable)?;
    if !after.is_file() || after.dev() != m.dev() || after.ino() != m.ino() {
        return Err(Error::Unavailable);
    }
    Ok(db)
}

pub(crate) fn resolve_decision(team_db: &Path, data: &Value) -> Result<Value, Error> {
    let obj = data.as_object().ok_or(Error::Invalid)?;
    if obj.len() != 3 {
        return Err(Error::Invalid);
    }
    let team_id = obj
        .get("teamId")
        .and_then(Value::as_str)
        .filter(|s| crate::doorway_read::name(s))
        .ok_or(Error::Invalid)?;
    let question_id = obj
        .get("questionId")
        .and_then(Value::as_str)
        .filter(|s| crate::doorway_read::name(s))
        .ok_or(Error::Invalid)?;
    let trimmed = obj
        .get("answer")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= MAX_ANSWER_CHARS)
        .ok_or(Error::Invalid)?;
    let mut db = team_writer(team_db)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Error::Unavailable)?;
    let run: Option<(String, i64, Option<String>, f64, Option<f64>)> = tx
        .query_row(
            "SELECT lead,closed,limits,created,window_started FROM runs WHERE id=?",
            [team_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(|_| Error::Unavailable)?;
    let Some((lead, closed, limits_raw, created, window_started)) = run else {
        return Err(Error::NotFound);
    };
    if !crate::doorway_read::name(&lead) {
        return Err(Error::NotFound);
    }
    let question: Option<Option<String>> = tx
        .query_row(
            "SELECT q.answer_event_id FROM user_questions q JOIN events e ON e.id=q.event_id WHERE q.event_id=? AND e.run_id=? AND e.kind='user_question'",
            params![question_id, team_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| Error::Unavailable)?;
    let Some(existing_id) = question else {
        return Err(Error::NotFound);
    };
    if closed != 0 {
        return Err(Error::Conflict);
    }
    let now = now_f64()?;
    if let Some(raw) = limits_raw.as_deref().filter(|s| !s.is_empty()) {
        let limits: Value = serde_json::from_str(raw).map_err(|_| Error::Unavailable)?;
        if limits["max_elapsed_seconds"]
            .as_f64()
            .is_some_and(|v| now - window_started.unwrap_or(created) >= v)
        {
            return Err(Error::Conflict);
        }
    }
    let lead_exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM participants WHERE run_id=? AND id=?)",
            params![team_id, &lead],
            |r| r.get(0),
        )
        .map_err(|_| Error::Unavailable)?;
    if !lead_exists {
        return Err(Error::Conflict);
    }
    if let Some(answer_id) = existing_id {
        let existing: Option<(String, i64, String)> = tx
            .query_row(
                "SELECT id,seq,body FROM events WHERE id=? AND run_id=? AND kind='user_answer'",
                params![answer_id, team_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|_| Error::Unavailable)?;
        if let Some((eid, seq, body)) = existing {
            if body == trimmed {
                tx.commit().map_err(|_| Error::Unavailable)?;
                return Ok(json!({"ok":true,"teamId":team_id,"questionId":question_id,"eventId":eid,"seq":seq,"idempotent":true}));
            }
        }
        return Err(Error::Conflict);
    }
    let event_id = uuid::Uuid::new_v4().simple().to_string();
    tx.execute(
        "INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created) VALUES(?,?,'user_answer',?,NULL,?,NULL,?,?)",
        params![event_id, team_id, lead, question_id, trimmed, now],
    )
    .map_err(|_| Error::Unavailable)?;
    let seq: i64 = tx
        .query_row("SELECT seq FROM events WHERE id=?", [&event_id], |r| r.get(0))
        .map_err(|_| Error::Unavailable)?;
    tx.execute(
        "UPDATE user_questions SET answer_event_id=? WHERE event_id=?",
        params![event_id, question_id],
    )
    .map_err(|_| Error::Unavailable)?;
    tx.execute("UPDATE runs SET updated=? WHERE id=?", params![now, team_id])
        .map_err(|_| Error::Unavailable)?;
    tx.commit().map_err(|_| Error::Unavailable)?;
    Ok(json!({"ok":true,"teamId":team_id,"questionId":question_id,"eventId":event_id,"seq":seq,"idempotent":false}))
}

const MESSAGE_KINDS_SQL: &str = "'message','question','proposal','challenge','request','advice','conclusion'";

pub(crate) fn send_team_message(team_db: &Path, data: &Value) -> Result<Value, Error> {
    let obj = data.as_object().ok_or(Error::Invalid)?;
    for key in obj.keys() {
        if !["teamId", "recipient", "body", "threadId", "assignmentId", "visibility"]
            .contains(&key.as_str())
        {
            return Err(Error::Invalid);
        }
    }
    let team_id = obj
        .get("teamId")
        .and_then(Value::as_str)
        .filter(|s| crate::doorway_read::name(s))
        .ok_or(Error::Invalid)?;
    let visibility = match obj.get("visibility") { None | Some(Value::Null) => "direct", Some(Value::String(s)) if s == "direct" || s == "team" => s.as_str(), _ => return Err(Error::Invalid) };
    let recipient = match (visibility, obj.get("recipient")) {
        ("team", None | Some(Value::Null)) => None,
        ("team", Some(_)) => return Err(Error::Invalid),
        (_, value) => Some(
            value
                .and_then(Value::as_str)
                .filter(|s| crate::doorway_read::name(s))
                .ok_or(Error::Invalid)?,
        ),
    };
    let trimmed = obj
        .get("body")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= MAX_ANSWER_CHARS)
        .ok_or(Error::Invalid)?;
    let thread_id = match obj.get("threadId") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if crate::doorway_read::name(s) => Some(s.as_str()),
        _ => return Err(Error::Invalid),
    };
    let assignment_id = match (visibility, obj.get("assignmentId")) {
        ("team", None | Some(Value::Null)) => None,
        ("team", Some(_)) => return Err(Error::Invalid),
        (_, None | Some(Value::Null)) => None,
        (_, Some(Value::String(s))) if crate::doorway_read::name(s) => Some(s.as_str()),
        _ => return Err(Error::Invalid),
    };
    let mut db = team_writer(team_db)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Error::Unavailable)?;
    let run: Option<(String, i64, Option<String>, f64, Option<f64>)> = tx
        .query_row(
            "SELECT lead,closed,limits,created,window_started FROM runs WHERE id=?",
            [team_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(|_| Error::Unavailable)?;
    let Some((lead, closed, limits_raw, created, window_started)) = run else {
        return Err(Error::NotFound);
    };
    if !crate::doorway_read::name(&lead) {
        return Err(Error::NotFound);
    }
    if closed != 0 {
        return Err(Error::Conflict);
    }
    let now = now_f64()?;
    if let Some(raw) = limits_raw.as_deref().filter(|s| !s.is_empty()) {
        let limits: Value = serde_json::from_str(raw).map_err(|_| Error::Unavailable)?;
        if limits["max_elapsed_seconds"]
            .as_f64()
            .is_some_and(|v| now - window_started.unwrap_or(created) >= v)
        {
            return Err(Error::Conflict);
        }
        if let Some(max_messages) = limits["max_messages"].as_i64() {
            let count: i64 = tx
                .query_row(
                    &format!("SELECT COUNT(*) FROM events WHERE run_id=? AND kind IN ({MESSAGE_KINDS_SQL})"),
                    [team_id],
                    |r| r.get(0),
                )
                .map_err(|_| Error::Unavailable)?;
            if count >= max_messages {
                return Err(Error::Conflict);
            }
        }
    }
    let lead_exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM participants WHERE run_id=? AND id=?)",
            params![team_id, &lead],
            |r| r.get(0),
        )
        .map_err(|_| Error::Unavailable)?;
    if !lead_exists {
        return Err(Error::Conflict);
    }
    let has_visibility: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('events') WHERE name='visibility')",
            [],
            |r| r.get(0),
        )
        .map_err(|_| Error::Unavailable)?;
    if !has_visibility {
        tx.execute(
            "ALTER TABLE events ADD COLUMN visibility TEXT NOT NULL DEFAULT 'direct'",
            [],
        )
        .map_err(|_| Error::Unavailable)?;
    }
    if let Some(recipient) = recipient {
        let exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM participants WHERE run_id=? AND id=?)",
                params![team_id, recipient],
                |r| r.get(0),
            )
            .map_err(|_| Error::Unavailable)?;
        if !exists {
            return Err(Error::NotFound);
        }
    }
    let mut eff_thread = thread_id.map(str::to_owned);
    if let Some(tid) = thread_id {
        if visibility == "team" {
            let canonical: Option<String> = tx
                .query_row(
                    "SELECT e.thread_id FROM events e JOIN events r ON r.run_id=e.run_id AND r.id=e.thread_id WHERE e.run_id=? AND (e.id=? OR e.thread_id=?) AND e.visibility='team' AND r.visibility='team' AND e.thread_id IS NOT NULL AND e.thread_id<>'' LIMIT 1",
                    params![team_id, tid, tid],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|_| Error::Unavailable)?;
            let Some(canonical) = canonical else { return Err(Error::NotFound); };
            eff_thread = Some(canonical);
        } else {
            let exists: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM events WHERE run_id=? AND (id=? OR thread_id=?))",
                    params![team_id, tid, tid],
                    |r| r.get(0),
                )
                .map_err(|_| Error::Unavailable)?;
            if !exists {
                return Err(Error::NotFound);
            }
        }
    }
    if let Some(aid) = assignment_id {
        let exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM assignments WHERE run_id=? AND id=?)",
                params![team_id, aid],
                |r| r.get(0),
            )
            .map_err(|_| Error::Unavailable)?;
        if !exists {
            return Err(Error::NotFound);
        }
    }
    let event_id = uuid::Uuid::new_v4().simple().to_string();
    let eff_thread = eff_thread.as_deref().unwrap_or(&event_id).to_owned();
    tx.execute(
        "INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created,visibility) VALUES(?,?,'message',?,?,?,?,?,?,?)",
        params![event_id, team_id, lead, recipient, eff_thread, assignment_id, trimmed, now, visibility],
    )
    .map_err(|_| Error::Unavailable)?;
    if let Some(recipient) = recipient {
        tx.execute(
            "INSERT INTO deliveries(event_id,recipient) VALUES(?,?)",
            params![event_id, recipient],
        )
        .map_err(|_| Error::Unavailable)?;
    }
    let seq: i64 = tx
        .query_row("SELECT seq FROM events WHERE id=?", [&event_id], |r| r.get(0))
        .map_err(|_| Error::Unavailable)?;
    tx.execute("UPDATE runs SET updated=? WHERE id=?", params![now, team_id])
        .map_err(|_| Error::Unavailable)?;
    tx.commit().map_err(|_| Error::Unavailable)?;
    Ok(json!({"ok":true,"teamId":team_id,"eventId":event_id,"seq":seq,"threadId":eff_thread,"recipient":recipient,"visibility":visibility}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fixture_team_db() -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("console-mut-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("teams.sqlite3");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE runs(id TEXT PRIMARY KEY, objective TEXT, lead TEXT, phase TEXT, spec TEXT,
                approved INTEGER, closed INTEGER, limits TEXT, created REAL, window_started REAL, updated REAL);
             CREATE TABLE participants(run_id TEXT, id TEXT, role TEXT, PRIMARY KEY(run_id, id));
             CREATE TABLE events(seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT UNIQUE NOT NULL, run_id TEXT NOT NULL,
                kind TEXT NOT NULL, actor TEXT NOT NULL, recipient TEXT, thread_id TEXT, assignment_id TEXT, body TEXT NOT NULL, created REAL NOT NULL);
             CREATE TABLE user_questions(event_id TEXT PRIMARY KEY, answer_event_id TEXT);
             CREATE TABLE deliveries(event_id TEXT NOT NULL, recipient TEXT NOT NULL, acknowledged REAL, PRIMARY KEY(event_id, recipient));
             INSERT INTO runs VALUES('team1','ship','lead','build',NULL,1,0,'{}',1,1,1);
             INSERT INTO runs VALUES('closed1','done','lead','complete',NULL,1,1,'{}',1,1,1);
             INSERT INTO participants VALUES('team1','lead','lead'),('team1','worker','worker'),('closed1','lead','lead');
             INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created)
                VALUES('q1','team1','user_question','lead',NULL,NULL,NULL,'Ship on Friday?',1),
                      ('qclosed','closed1','user_question','lead',NULL,NULL,NULL,'Closed?',1);
             INSERT INTO user_questions VALUES('q1',NULL),('qclosed',NULL);",
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        (dir, path)
    }

    #[test]
    fn resolve_decision_is_idempotent_and_rejects_stale_unknown_and_closed() {
        let (dir, path) = fixture_team_db();
        assert!(matches!(
            resolve_decision(&path, &json!({"teamId":"team1","questionId":"q1","answer":"   "})),
            Err(Error::Invalid)
        ));
        assert!(matches!(
            resolve_decision(&path, &json!({"teamId":"missing","questionId":"q1","answer":"ok"})),
            Err(Error::NotFound)
        ));
        assert!(matches!(
            resolve_decision(&path, &json!({"teamId":"team1","questionId":"missing","answer":"ok"})),
            Err(Error::NotFound)
        ));
        assert!(matches!(
            resolve_decision(&path, &json!({"teamId":"closed1","questionId":"qclosed","answer":"ok"})),
            Err(Error::Conflict)
        ));

        let first = resolve_decision(
            &path,
            &json!({"teamId":"team1","questionId":"q1","answer":"  Ship Friday  "}),
        )
        .unwrap();
        assert_eq!(first["ok"], true);
        assert_eq!(first["idempotent"], false);

        let retry = resolve_decision(
            &path,
            &json!({"teamId":"team1","questionId":"q1","answer":"Ship Friday"}),
        )
        .unwrap();
        assert_eq!(retry["idempotent"], true);
        assert_eq!(retry["eventId"], first["eventId"]);
        assert_eq!(retry["seq"], first["seq"]);

        assert!(matches!(
            resolve_decision(&path, &json!({"teamId":"team1","questionId":"q1","answer":"Hold"})),
            Err(Error::Conflict)
        ));

        let db = Connection::open(&path).unwrap();
        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM events WHERE kind='user_answer'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn send_team_message_records_event_and_delivery_and_rejects_invalid_or_closed() {
        let (dir, path) = fixture_team_db();
        assert!(matches!(
            send_team_message(&path, &json!({"teamId":"team1","recipient":"worker","body":"   "})),
            Err(Error::Invalid)
        ));
        assert!(matches!(
            send_team_message(&path, &json!({"teamId":"team1","recipient":"ghost","body":"hi"})),
            Err(Error::NotFound)
        ));
        assert!(matches!(
            send_team_message(&path, &json!({"teamId":"closed1","recipient":"lead","body":"hi"})),
            Err(Error::Conflict)
        ));
        let sent = send_team_message(
            &path,
            &json!({"teamId":"team1","recipient":"worker","body":"  Check status  "}),
        )
        .unwrap();
        assert_eq!(sent["ok"], true);
        assert_eq!(sent["recipient"], "worker");
        assert_eq!(sent["threadId"], sent["eventId"]);

        let db = Connection::open(&path).unwrap();
        let deliveries: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM deliveries WHERE event_id=? AND recipient='worker'",
                [sent["eventId"].as_str().unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(deliveries, 1);
        let _ = fs::remove_dir_all(dir);
    }
}
