use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_EVENTS: i64 = 10_000;
const MAX_PAYLOAD: usize = 4096;
const DEFAULT_LEASE: f64 = 300.0;

pub struct Store {
    _lock: File,
    db: Mutex<Connection>,
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}
fn stamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
fn state_dir() -> PathBuf {
    PathBuf::from(
        std::env::var_os("AGENT_RELAY_STATE_DIR")
            .or_else(|| std::env::var_os("A2A_RELAY_STATE_DIR"))
            .unwrap_or_else(|| ".".into()),
    )
}
fn origin() -> String {
    fs::read_to_string(state_dir().join("device-id"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .unwrap_or_else(|| "local".into())
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
}
fn custom_kind(kind: &str) -> bool {
    kind.starts_with("custom.")
        && kind.len() <= 72
        && kind
            .as_bytes()
            .get(7)
            .is_some_and(|c| c.is_ascii_lowercase())
        && kind[7..]
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c))
}
fn runtime_kind(kind: &str) -> bool {
    matches!(
        kind,
        "task.queued"
            | "task.running"
            | "task.completed"
            | "task.failed"
            | "task.timed_out"
            | "task.cancelled"
            | "task.interrupted"
    )
}
fn expired(lifetime: &str, lease: Option<f64>, done: i64) -> bool {
    (lifetime == "session" && lease.unwrap_or(0.0) <= now()) || (lifetime == "task" && done != 0)
}

impl Store {
    pub fn open(dir: &Path) -> Result<Self, String> {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .custom_flags(libc::O_NOFOLLOW)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(dir.join("events.lock"))
            .map_err(|e| e.to_string())?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let path = dir.join("events.sqlite3");
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .custom_flags(libc::O_NOFOLLOW)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| e.to_string())?;
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|e| e.to_string())?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS events (seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE, origin TEXT NOT NULL, stream TEXT NOT NULL, stream_seq INTEGER NOT NULL, kind TEXT NOT NULL, task_id TEXT, workflow_id TEXT, team_id TEXT, project_id TEXT, session_id TEXT, payload TEXT NOT NULL, created_at TEXT NOT NULL, UNIQUE(stream, stream_seq)); CREATE TABLE IF NOT EXISTS subscriptions (id TEXT PRIMARY KEY, subscriber TEXT NOT NULL, scope_kind TEXT NOT NULL, scope_id TEXT NOT NULL, lifetime TEXT NOT NULL, lease_until REAL, created_at TEXT NOT NULL, closed_at TEXT, final_delivered INTEGER NOT NULL DEFAULT 0); CREATE TABLE IF NOT EXISTS inbox (event_id TEXT NOT NULL, subscription_id TEXT NOT NULL, acknowledged_at TEXT, handled_at TEXT, PRIMARY KEY(event_id, subscription_id)); CREATE INDEX IF NOT EXISTS subscriptions_scope ON subscriptions (scope_kind, scope_id);").map_err(|e| e.to_string())?;
        Ok(Self {
            _lock: lock,
            db: Mutex::new(db),
        })
    }
    fn live(
        db: &Connection,
        id: &str,
    ) -> Result<Option<(String, String, Option<f64>, i64)>, String> {
        db.query_row("SELECT subscriber, lifetime, lease_until, final_delivered FROM subscriptions WHERE id=?1 AND closed_at IS NULL", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional().map_err(|e| e.to_string())
    }
    fn fanout(db: &Connection, event: &Value) -> Result<(), String> {
        for (kind, field) in [
            ("task", "taskId"),
            ("workflow", "workflowId"),
            ("team", "teamId"),
            ("project", "projectId"),
            ("session", "sessionId"),
        ] {
            let Some(scope) = event[field].as_str() else {
                continue;
            };
            let mut stmt = db.prepare("SELECT id, lifetime, lease_until, final_delivered FROM subscriptions WHERE closed_at IS NULL AND scope_kind=?1 AND scope_id=?2").map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![kind, scope], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<f64>>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                let (id, lifetime, lease, done) = row.map_err(|e| e.to_string())?;
                if expired(&lifetime, lease, done) {
                    continue;
                }
                db.execute(
                    "INSERT OR IGNORE INTO inbox (event_id, subscription_id) VALUES (?1, ?2)",
                    params![event["eventId"].as_str().unwrap_or(""), id],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
    #[allow(clippy::too_many_arguments)]
    pub fn append(
        &self,
        id: &str,
        kind: &str,
        stream: &str,
        payload: &Value,
        task_id: Option<&str>,
        workflow_id: Option<&str>,
        team_id: Option<&str>,
        project_id: Option<&str>,
        session_id: Option<&str>,
        runtime: bool,
        origin_id: Option<&str>,
    ) -> Result<Value, String> {
        let encoded = payload.to_string();
        if encoded.len() > MAX_PAYLOAD {
            return Err("payload_too_large".into());
        }
        let mut db = self.db.lock().map_err(|e| e.to_string())?;
        let tx = db.transaction().map_err(|e| e.to_string())?;
        if let Some((existing_id, existing_kind, existing_stream)) = tx
            .query_row(
                "SELECT id, kind, stream FROM events WHERE id=?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| e.to_string())?
        {
            if existing_stream != stream || existing_kind != kind {
                return Err("event_id_conflict".into());
            }
            return Ok(json!({"eventId": existing_id, "kind": existing_kind}));
        }
        let count: i64 = tx
            .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        if count >= MAX_EVENTS {
            if !runtime {
                return Err("storage_full".into());
            }
            tx.execute("DELETE FROM inbox WHERE event_id IN (SELECT id FROM events ORDER BY seq LIMIT 32)", []).map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM events WHERE seq IN (SELECT seq FROM events ORDER BY seq LIMIT 32)", []).map_err(|e| e.to_string())?;
            let count: i64 = tx
                .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
                .map_err(|e| e.to_string())?;
            if count >= MAX_EVENTS {
                return Err("storage_full".into());
            }
        }
        let seq: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(stream_seq),0)+1 FROM events WHERE stream=?1",
                [stream],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        let recorded_origin = origin_id
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(origin);
        tx.execute("INSERT INTO events (id, origin, stream, stream_seq, kind, task_id, workflow_id, team_id, project_id, session_id, payload, created_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)", params![id, recorded_origin, stream, seq, kind, task_id, workflow_id, team_id, project_id, session_id, encoded, stamp()]).map_err(|e| e.to_string())?;
        let event = json!({"eventId": id, "origin": recorded_origin, "stream": stream, "streamSeq": seq, "kind": kind, "taskId": task_id, "workflowId": workflow_id, "teamId": team_id, "projectId": project_id, "sessionId": session_id, "payload": payload});
        Self::fanout(&tx, &event)?;
        tx.commit().map_err(|e| e.to_string())?;
        crate::peer_delivery::enqueue_local(&event);
        Ok(event)
    }
    pub fn subscribe(
        &self,
        subscriber: &str,
        scope_kind: &str,
        scope_id: &str,
        lifetime: &str,
        lease_seconds: Option<f64>,
    ) -> Result<Value, String> {
        if !valid_id(subscriber) || !valid_id(scope_id) {
            return Err("invalid_request".into());
        }
        if !["task", "workflow", "team", "project", "session"].contains(&scope_kind) {
            return Err("invalid_scope".into());
        }
        if !["session", "task", "persistent"].contains(&lifetime) {
            return Err("invalid_lifetime".into());
        }
        let lease = (lifetime == "session")
            .then(|| now() + lease_seconds.unwrap_or(DEFAULT_LEASE).clamp(2.0, 3600.0));
        let id = uuid::Uuid::new_v4().to_string();
        self.db.lock().map_err(|e| e.to_string())?.execute("INSERT INTO subscriptions (id, subscriber, scope_kind, scope_id, lifetime, lease_until, created_at) VALUES (?1,?2,?3,?4,?5,?6,?7)", params![id, subscriber, scope_kind, scope_id, lifetime, lease, stamp()]).map_err(|e| e.to_string())?;
        Ok(
            json!({"subscriptionId": id, "subscriber": subscriber, "scopeKind": scope_kind, "scopeId": scope_id, "lifetime": lifetime, "leaseUntil": lease}),
        )
    }
    pub fn auto_subscribe(&self, task_id: &str, session_id: &str) -> Result<(), String> {
        self.db.lock().map_err(|e| e.to_string())?.execute("INSERT OR IGNORE INTO subscriptions (id, subscriber, scope_kind, scope_id, lifetime, created_at) VALUES (?1,?2,'task',?3,'task',?4)", params![format!("auto:{task_id}"), session_id, task_id, stamp()]).map_err(|e| e.to_string())?;
        Ok(())
    }
    pub fn renew(&self, id: &str, lease_seconds: Option<f64>) -> Result<Value, String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let Some((_, lifetime, _, _)) = Self::live(&db, id)? else {
            return Err("not_found".into());
        };
        if lifetime != "session" {
            return Err("invalid_lifetime".into());
        }
        let lease = now() + lease_seconds.unwrap_or(DEFAULT_LEASE).clamp(2.0, 3600.0);
        db.execute("UPDATE subscriptions SET lease_until=?1 WHERE id=?2 AND closed_at IS NULL AND lifetime='session'", params![lease, id]).map_err(|e| e.to_string())?;
        Ok(json!({"subscriptionId": id, "leaseUntil": lease}))
    }
    pub fn close(&self, id: &str) -> Result<bool, String> {
        self.db
            .lock()
            .map_err(|e| e.to_string())?
            .execute(
                "UPDATE subscriptions SET closed_at=COALESCE(closed_at, ?1) WHERE id=?2",
                params![stamp(), id],
            )
            .map(|n| n > 0)
            .map_err(|e| e.to_string())
    }
    pub fn subscriber(&self, id: &str) -> Result<Option<String>, String> {
        Ok(Self::live(&*self.db.lock().map_err(|e| e.to_string())?, id)?.map(|row| row.0))
    }
    pub fn list(&self, subscriber: Option<&str>) -> Result<Vec<Value>, String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let mut stmt = db.prepare("SELECT id, subscriber, scope_kind, scope_id, lifetime, lease_until, closed_at, final_delivered FROM subscriptions WHERE (?1 IS NULL OR subscriber=?1) ORDER BY created_at").map_err(|e| e.to_string())?;
        let rows = stmt.query_map(params![subscriber], |r| {
            let lifetime: String = r.get(4)?;
            let lease: Option<f64> = r.get(5)?;
            let closed: Option<String> = r.get(6)?;
            let done: i64 = r.get(7)?;
            Ok(json!({"subscriptionId": r.get::<_, String>(0)?, "subscriber": r.get::<_, String>(1)?, "scopeKind": r.get::<_, String>(2)?, "scopeId": r.get::<_, String>(3)?, "lifetime": lifetime, "leaseUntil": lease, "closed": closed.is_some() || expired(&lifetime, lease, done)}))
        }).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }
    fn event(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
        Ok(json!({"eventId": r.get::<_, String>(0)?, "origin": r.get::<_, String>(1)?, "stream": r.get::<_, String>(2)?, "streamSeq": r.get::<_, i64>(3)?, "kind": r.get::<_, String>(4)?, "taskId": r.get::<_, Option<String>>(5)?, "workflowId": r.get::<_, Option<String>>(6)?, "teamId": r.get::<_, Option<String>>(7)?, "projectId": r.get::<_, Option<String>>(8)?, "sessionId": r.get::<_, Option<String>>(9)?, "payload": serde_json::from_str::<Value>(&r.get::<_, String>(10)?).unwrap_or(Value::Null)}))
    }
    pub fn read(&self, subscription_id: &str, limit: usize) -> Result<Vec<Value>, String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let Some((_, lifetime, lease, done)) = Self::live(&db, subscription_id)? else {
            return Err("not_found".into());
        };
        if expired(&lifetime, lease, done) {
            return Err("subscription_expired".into());
        }
        let mut stmt = db.prepare("SELECT e.id, e.origin, e.stream, e.stream_seq, e.kind, e.task_id, e.workflow_id, e.team_id, e.project_id, e.session_id, e.payload FROM inbox i JOIN events e ON e.id=i.event_id WHERE i.subscription_id=?1 AND i.acknowledged_at IS NULL ORDER BY e.seq LIMIT ?2").map_err(|e| e.to_string())?;
        let rows = stmt.query_map(params![subscription_id, limit as i64], Self::event).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }
    pub fn for_task(&self, task_id: &str) -> Result<Vec<Value>, String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let mut stmt = db.prepare("SELECT id, origin, stream, stream_seq, kind, task_id, workflow_id, team_id, project_id, session_id, payload FROM events WHERE task_id=?1 ORDER BY seq").map_err(|e| e.to_string())?;
        let rows = stmt.query_map([task_id], Self::event).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }
    pub fn ack(&self, subscription_id: &str, event_id: &str) -> Result<bool, String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let Some((_, lifetime, lease, done)) = Self::live(&db, subscription_id)? else {
            return Ok(false);
        };
        if expired(&lifetime, lease, done) {
            return Err("subscription_expired".into());
        }
        if db.execute("UPDATE inbox SET acknowledged_at=COALESCE(acknowledged_at, ?1) WHERE subscription_id=?2 AND event_id=?3", params![stamp(), subscription_id, event_id]).map_err(|e| e.to_string())? == 0 {
            return Ok(false);
        }
        if lifetime == "task" {
            let scope: Option<(String, String)> = db
                .query_row(
                    "SELECT scope_kind, scope_id FROM subscriptions WHERE id=?1",
                    [subscription_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            if let Some((scope_kind, scope_id)) = scope {
                let unread: i64 = db
                    .query_row(
                        "SELECT COUNT(*) FROM inbox WHERE subscription_id=?1 AND acknowledged_at IS NULL",
                        [subscription_id],
                        |r| r.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                let terminal_acked: bool = db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM inbox i JOIN events e ON e.id=i.event_id WHERE i.subscription_id=?1 AND i.acknowledged_at IS NOT NULL AND e.task_id=?2 AND e.kind IN ('task.completed','task.failed','task.timed_out','task.cancelled','task.interrupted'))",
                        params![subscription_id, scope_id],
                        |r| r.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                if scope_kind == "task" && terminal_acked && unread == 0 {
                    db.execute(
                        "UPDATE subscriptions SET final_delivered=1 WHERE id=?1",
                        [subscription_id],
                    )
                    .map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(true)
    }
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);
pub fn store() -> Result<std::sync::MutexGuard<'static, Option<Store>>, String> {
    let mut guard = STORE.lock().map_err(|e| e.to_string())?;
    if guard.is_none() {
        *guard = Some(Store::open(&state_dir())?);
    }
    Ok(guard)
}

pub fn on_task(task: &Value, delegator: &str) {
    if std::env::var_os("AGENT_RELAY_STATE_DIR")
        .or_else(|| std::env::var_os("A2A_RELAY_STATE_DIR"))
        .is_none()
    {
        return;
    }
    let (Some(id), Some(status)) = (
        task.get("id").and_then(Value::as_str),
        task.get("status").and_then(Value::as_str),
    ) else {
        return;
    };
    let kind = format!("task.{status}");
    if !runtime_kind(&kind) {
        return;
    }
    let session = task
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|s| valid_id(s))
        .unwrap_or(delegator);
    let Ok(guard) = store() else {
        eprintln!("relay: event store unavailable");
        return;
    };
    let Some(store) = guard.as_ref() else {
        return;
    };
    if status == "queued" {
        if let Err(e) = store.auto_subscribe(id, session) {
            eprintln!("relay: auto subscribe failed: {e}");
        }
    }
    if let Err(e) = store.append(
        &format!("{kind}:{id}"),
        &kind,
        &format!("task:{id}"),
        &json!({"status": status, "taskId": id}),
        Some(id),
        task.get("workflowId").and_then(Value::as_str),
        task.get("teamId").and_then(Value::as_str),
        task.get("projectId").and_then(Value::as_str),
        task.get("sessionId").and_then(Value::as_str),
        true,
        None,
    ) {
        eprintln!("relay: failed to record task event: {e}");
    }
}

fn actor(is_owner: bool, auth: Option<&str>, engine: &crate::engine::Engine) -> Option<String> {
    if is_owner {
        Some("owner".into())
    } else {
        auth.and_then(|token| engine.delegator_for_token(token))
    }
}

pub fn route(
    method: &str,
    path: &str,
    query: &BTreeMap<String, String>,
    body: &Value,
    auth: Option<&str>,
    is_owner: bool,
    engine: &crate::engine::Engine,
) -> (u16, Value) {
    let Some(who) = actor(is_owner, auth, engine) else {
        return (401, json!({"error":"unauthorized"}));
    };
    let Ok(guard) = store() else {
        return (500, json!({"error":"events_unavailable"}));
    };
    let Some(store) = guard.as_ref() else {
        return (500, json!({"error":"events_unavailable"}));
    };
    let owned =
        |id: &str| is_owner || store.subscriber(id).ok().flatten().as_deref() == Some(who.as_str());
    if path == "/v1/events" && method == "POST" {
        let Some(kind) = body.get("kind").and_then(Value::as_str) else {
            return (400, json!({"error":"invalid_request"}));
        };
        if runtime_kind(kind) || !custom_kind(kind) {
            return (
                400,
                json!({"error":"reserved_event","message":"runtime events are reserved for Relay; publish custom.* only"}),
            );
        }
        let payload = body.get("payload").cloned().unwrap_or(json!({}));
        if !payload.is_object() {
            return (400, json!({"error":"invalid_payload"}));
        }
        let id = body
            .get("eventId")
            .and_then(Value::as_str)
            .filter(|s| {
                !s.is_empty()
                    && s.len() <= 160
                    && s.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_-.:".contains(&c))
            })
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{kind}:{}", uuid::Uuid::new_v4()));
        if id.starts_with("task.") {
            return (
                400,
                json!({"error":"reserved_event","message":"runtime events are reserved for Relay; publish custom.* only"}),
            );
        }
        let snapshot = engine.task_snapshot();
        let worker_task = (!is_owner)
            .then(|| {
                snapshot
                    .iter()
                    .find(|task| task["id"].as_str() == Some(who.as_str()))
            })
            .flatten();
        if !is_owner && worker_task.is_none() {
            return (403, json!({"error":"forbidden"}));
        }
        if let Some(task) = worker_task {
            if body
                .get("taskId")
                .and_then(Value::as_str)
                .is_some_and(|id| id != who)
                || body.get("workflowId").is_some()
                || body.get("teamId").is_some()
                || body.get("projectId").is_some()
                || body
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .is_some_and(|id| Some(id) != task["sessionId"].as_str())
            {
                return (403, json!({"error":"forbidden"}));
            }
        }
        let task_id = if is_owner {
            body.get("taskId").and_then(Value::as_str)
        } else {
            Some(who.as_str())
        };
        let workflow_id = if is_owner {
            body.get("workflowId").and_then(Value::as_str)
        } else {
            worker_task.and_then(|task| task["workflowId"].as_str())
        };
        let team_id = if is_owner {
            body.get("teamId").and_then(Value::as_str)
        } else {
            worker_task.and_then(|task| task["teamId"].as_str())
        };
        let project_id = if is_owner {
            body.get("projectId").and_then(Value::as_str)
        } else {
            None
        };
        let session_owned = if is_owner {
            body.get("sessionId")
                .and_then(Value::as_str)
                .or(Some(who.as_str()))
                .map(str::to_owned)
        } else {
            worker_task.and_then(|task| task["sessionId"].as_str().map(str::to_owned))
        };
        match store.append(
            &id,
            kind,
            &format!("custom:{who}"),
            &payload,
            task_id,
            workflow_id,
            team_id,
            project_id,
            session_owned.as_deref(),
            false,
            None,
        ) {
            Ok(event) => (200, event),
            Err(e) if e == "storage_full" => (507, json!({"error":"storage_full"})),
            Err(e) if e == "payload_too_large" => (400, json!({"error":"payload_too_large"})),
            Err(e) if e == "event_id_conflict" => (409, json!({"error":"event_id_conflict"})),
            Err(e) => (500, json!({"error":"events_unavailable","message":e})),
        }
    } else if path == "/v1/events" && method == "GET" {
        let Some(sub) = query.get("subscriptionId") else {
            return (400, json!({"error":"invalid_request"}));
        };
        if !owned(sub) {
            return (404, json!({"error":"not_found"}));
        }
        match store.read(sub, 50) {
            Ok(events) => (200, json!({"events": events})),
            Err(e) if e == "not_found" => (404, json!({"error":"not_found"})),
            Err(e) if e == "subscription_expired" => (410, json!({"error":"subscription_expired"})),
            Err(e) => (500, json!({"error":"events_unavailable","message":e})),
        }
    } else if path == "/v1/events/ack" && method == "POST" {
        match (
            body.get("subscriptionId").and_then(Value::as_str),
            body.get("eventId").and_then(Value::as_str),
        ) {
            (Some(sub), Some(event)) if owned(sub) => match store.ack(sub, event) {
                Ok(true) => (200, json!({"ok":true,"eventId":event,"acknowledged":true})),
                Ok(false) => (404, json!({"error":"not_found"})),
                Err(e) if e == "subscription_expired" => {
                    (410, json!({"error":"subscription_expired"}))
                }
                Err(e) => (500, json!({"error":"events_unavailable","message":e})),
            },
            (Some(_), Some(_)) => (404, json!({"error":"not_found"})),
            _ => (400, json!({"error":"invalid_request"})),
        }
    } else if path == "/v1/subscriptions" && method == "POST" {
        let scope_kind = body.get("scopeKind").and_then(Value::as_str).unwrap_or("");
        let scope_id = body.get("scopeId").and_then(Value::as_str).unwrap_or("");
        let lifetime =
            body.get("lifetime")
                .and_then(Value::as_str)
                .unwrap_or(if scope_kind == "task" {
                    "task"
                } else {
                    "session"
                });
        let subscriber = body
            .get("subscriber")
            .and_then(Value::as_str)
            .unwrap_or(who.as_str());
        if !is_owner && (subscriber != who || scope_kind != "task" || scope_id != who) {
            return (403, json!({"error":"forbidden"}));
        }
        match store.subscribe(
            subscriber,
            scope_kind,
            scope_id,
            lifetime,
            body.get("leaseSeconds").and_then(Value::as_f64),
        ) {
            Ok(v) => (200, v),
            Err(e) => (400, json!({"error": e})),
        }
    } else if path == "/v1/subscriptions" && method == "GET" {
        match store.list(if is_owner { None } else { Some(who.as_str()) }) {
            Ok(rows) => (200, json!({"subscriptions": rows})),
            Err(e) => (500, json!({"error":"events_unavailable","message":e})),
        }
    } else if let Some(rest) = path.strip_prefix("/v1/subscriptions/") {
        if let Some(id) = rest.strip_suffix("/renew") {
            if method != "POST" {
                return (405, json!({"error":"method_not_allowed"}));
            }
            if !owned(id) {
                return (404, json!({"error":"not_found"}));
            }
            match store.renew(id, body.get("leaseSeconds").and_then(Value::as_f64)) {
                Ok(v) => (200, v),
                Err(e) if e == "not_found" => (404, json!({"error":"not_found"})),
                Err(e) => (400, json!({"error": e})),
            }
        } else if method == "DELETE" {
            if !owned(rest) {
                return (404, json!({"error":"not_found"}));
            }
            match store.close(rest) {
                Ok(true) => (200, json!({"ok":true,"subscriptionId":rest})),
                Ok(false) => (404, json!({"error":"not_found"})),
                Err(e) => (500, json!({"error":"events_unavailable","message":e})),
            }
        } else {
            (405, json!({"error":"method_not_allowed"}))
        }
    } else {
        (404, json!({"error":"not_found"}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    fn dir() -> PathBuf {
        let p = crate::testing::temp_dir().join(format!(
            "relay-events-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }
    #[test]
    fn custom_events_are_data_and_runtime_kinds_are_reserved() {
        assert!(custom_kind("custom.note"));
        assert!(!custom_kind("task.completed") && !custom_kind("custom.Note"));
        assert!(runtime_kind("task.completed"));
    }
    #[test]
    fn delegator_auto_subscribe_receives_terminal_outcome() {
        let p = dir();
        let store = Store::open(&p).unwrap();
        store.auto_subscribe("t1", "sess-1").unwrap();
        store
            .append(
                "task.queued:t1",
                "task.queued",
                "task:t1",
                &json!({"status":"queued","taskId":"t1"}),
                Some("t1"),
                None,
                None,
                None,
                Some("sess-1"),
                true,
                None,
            )
            .unwrap();
        store
            .append(
                "task.completed:t1",
                "task.completed",
                "task:t1",
                &json!({"status":"completed","taskId":"t1"}),
                Some("t1"),
                None,
                None,
                None,
                Some("sess-1"),
                true,
                None,
            )
            .unwrap();
        let events = store.read("auto:t1", 10).unwrap();
        assert_eq!(
            events
                .iter()
                .map(|e| e["kind"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["task.queued", "task.completed"]
        );
        assert!(store.ack("auto:t1", "task.completed:t1").unwrap());
        assert_eq!(store.read("auto:t1", 10).unwrap().len(), 1);
        assert!(store.ack("auto:t1", "task.queued:t1").unwrap());
        assert_eq!(
            store.read("auto:t1", 10).unwrap_err(),
            "subscription_expired"
        );
        drop(store);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn expired_session_lease_stops_delivery() {
        let p = dir();
        let store = Store::open(&p).unwrap();
        let id = store
            .subscribe("owner", "session", "sess-2", "session", Some(2.0))
            .unwrap()["subscriptionId"]
            .as_str()
            .unwrap()
            .to_owned();
        store
            .append(
                "custom.note:1",
                "custom.note",
                "custom:owner",
                &json!({"text":"hello"}),
                None,
                None,
                None,
                None,
                Some("sess-2"),
                false,
                None,
            )
            .unwrap();
        assert_eq!(store.read(&id, 10).unwrap().len(), 1);
        std::thread::sleep(std::time::Duration::from_millis(2100));
        assert_eq!(store.read(&id, 10).unwrap_err(), "subscription_expired");
        drop(store);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn project_observer_does_not_see_other_project() {
        let p = dir();
        let store = Store::open(&p).unwrap();
        let sub = store
            .subscribe("owner", "project", "alpha", "persistent", None)
            .unwrap();
        store
            .append(
                "custom.note:a",
                "custom.note",
                "custom:owner",
                &json!({"n":1}),
                None,
                None,
                None,
                Some("beta"),
                None,
                false,
                None,
            )
            .unwrap();
        store
            .append(
                "custom.note:b",
                "custom.note",
                "custom:owner",
                &json!({"n":2}),
                None,
                None,
                None,
                Some("alpha"),
                None,
                false,
                None,
            )
            .unwrap();
        let events = store
            .read(sub["subscriptionId"].as_str().unwrap(), 10)
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["projectId"], "alpha");
        drop(store);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn runtime_events_are_pruned_when_the_store_is_full() {
        let p = dir();
        let store = Store::open(&p).unwrap();
        {
            let db = store.db.lock().unwrap();
            let tx = db.unchecked_transaction().unwrap();
            for i in 0..MAX_EVENTS {
                tx.execute(
                    "INSERT INTO events (id, origin, stream, stream_seq, kind, payload, created_at) VALUES (?1,'local',?2,1,'task.running','{}','t')",
                    params![format!("task.running:{i}"), format!("task:{i}")],
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }
        store
            .append(
                "task.completed:new",
                "task.completed",
                "task:new",
                &json!({"status":"completed","taskId":"new"}),
                Some("new"),
                None,
                None,
                None,
                None,
                true,
                None,
            )
            .unwrap();
        let count: i64 = store
            .db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
            .unwrap();
        assert!(count < MAX_EVENTS);
        drop(store);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn workflow_task_lifetime_survives_a_foreign_terminal_ack() {
        let p = dir();
        let store = Store::open(&p).unwrap();
        let sub = store
            .subscribe("owner", "workflow", "wf-1", "task", None)
            .unwrap();
        let id = sub["subscriptionId"].as_str().unwrap().to_owned();
        store
            .append(
                "task.completed:t9",
                "task.completed",
                "task:t9",
                &json!({"status":"completed","taskId":"t9"}),
                Some("t9"),
                Some("wf-1"),
                None,
                None,
                None,
                true,
                None,
            )
            .unwrap();
        assert!(store.ack(&id, "task.completed:t9").unwrap());
        assert!(store.read(&id, 10).is_ok());
        drop(store);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn duplicate_event_id_stays_with_its_publisher() {
        let p = dir();
        let store = Store::open(&p).unwrap();
        store
            .append(
                "custom.note:shared",
                "custom.note",
                "custom:owner",
                &json!({"n":1}),
                None,
                None,
                None,
                None,
                None,
                false,
                None,
            )
            .unwrap();
        let again = store
            .append(
                "custom.note:shared",
                "custom.note",
                "custom:owner",
                &json!({"n":1}),
                None,
                None,
                None,
                None,
                None,
                false,
                None,
            )
            .unwrap();
        assert_eq!(again["eventId"], "custom.note:shared");
        assert_eq!(
            store
                .append(
                    "custom.note:shared",
                    "custom.note",
                    "custom:worker-2",
                    &json!({"n":2}),
                    None,
                    None,
                    None,
                    None,
                    None,
                    false,
                    None,
                )
                .unwrap_err(),
            "event_id_conflict"
        );
        drop(store);
        fs::remove_dir_all(p).unwrap();
    }
}
