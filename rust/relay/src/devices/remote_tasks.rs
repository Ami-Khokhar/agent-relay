use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

fn state_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("AGENT_RELAY_STATE_DIR").or_else(|| std::env::var_os("A2A_RELAY_STATE_DIR")).unwrap_or_else(|| ".".into()))
}

pub struct Store {
    db: Mutex<Connection>,
}
impl Store {
    pub fn open(dir: &Path) -> Result<Self, String> {
        let path = dir.join(crate::stores::REMOTE_TASKS);
        std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&path).map_err(|e| e.to_string())?;
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NOFOLLOW).map_err(|e| e.to_string())?;
        let sql: String = db.query_row("SELECT sql FROM sqlite_master WHERE type='table' AND name='submissions'", [], |r| r.get(0)).optional().map_err(|e| e.to_string())?.unwrap_or_default();
        if sql.contains("request_id TEXT PRIMARY KEY") {
            db.execute_batch("CREATE TABLE submissions_v2 (peer_id TEXT NOT NULL, request_id TEXT NOT NULL, owner_device TEXT NOT NULL, local_task_id TEXT, remote_task_id TEXT, status TEXT NOT NULL, stale INTEGER NOT NULL DEFAULT 0, projection TEXT NOT NULL, PRIMARY KEY (peer_id, request_id)); INSERT INTO submissions_v2 SELECT peer_id, request_id, owner_device, local_task_id, remote_task_id, status, stale, projection FROM submissions; DROP TABLE submissions; ALTER TABLE submissions_v2 RENAME TO submissions;").map_err(|e| e.to_string())?;
        } else {
            db.execute_batch("CREATE TABLE IF NOT EXISTS submissions (peer_id TEXT NOT NULL, request_id TEXT NOT NULL, owner_device TEXT NOT NULL, local_task_id TEXT, remote_task_id TEXT, status TEXT NOT NULL, stale INTEGER NOT NULL DEFAULT 0, projection TEXT NOT NULL, PRIMARY KEY (peer_id, request_id));").map_err(|e| e.to_string())?;
        }
        Ok(Self { db: Mutex::new(db) })
    }
    fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
        Ok(json!({"requestId": r.get::<_, String>(0)?, "peerId": r.get::<_, String>(1)?, "ownerDevice": r.get::<_, String>(2)?, "localTaskId": r.get::<_, Option<String>>(3)?, "remoteTaskId": r.get::<_, Option<String>>(4)?, "status": r.get::<_, String>(5)?, "stale": r.get::<_, i64>(6)? != 0, "projection": serde_json::from_str::<Value>(&r.get::<_, String>(7)?).unwrap_or(Value::Null)}))
    }
    pub fn get(&self, peer_id: &str, request_id: &str) -> Result<Option<Value>, String> {
        self.db.lock().map_err(|e| e.to_string())?.query_row("SELECT request_id, peer_id, owner_device, local_task_id, remote_task_id, status, stale, projection FROM submissions WHERE peer_id=?1 AND request_id=?2", params![peer_id, request_id], Self::row).optional().map_err(|e| e.to_string())
    }
    pub fn get_outbound(&self, request_id: &str) -> Result<Option<Value>, String> {
        self.db.lock().map_err(|e| e.to_string())?.query_row("SELECT request_id, peer_id, owner_device, local_task_id, remote_task_id, status, stale, projection FROM submissions WHERE request_id=?1 AND local_task_id IS NULL", [request_id], Self::row).optional().map_err(|e| e.to_string())
    }
    pub fn put(&self, request_id: &str, peer_id: &str, owner: &str, local: Option<&str>, remote: Option<&str>, status: &str, projection: &Value) -> Result<(), String> {
        self.db.lock().map_err(|e| e.to_string())?.execute("INSERT INTO submissions (peer_id, request_id, owner_device, local_task_id, remote_task_id, status, projection) VALUES (?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(peer_id, request_id) DO UPDATE SET local_task_id=COALESCE(excluded.local_task_id, submissions.local_task_id), remote_task_id=COALESCE(excluded.remote_task_id, submissions.remote_task_id), status=CASE WHEN submissions.status IN ('completed','failed','timed_out','cancelled') THEN submissions.status ELSE excluded.status END, projection=excluded.projection", params![peer_id, request_id, owner, local, remote, status, projection.to_string()]).map_err(|e| e.to_string())?;
        Ok(())
    }
    pub fn set_stale(&self, peer_id: &str, request_id: &str, stale: bool) -> Result<(), String> {
        self.db.lock().map_err(|e| e.to_string())?.execute("UPDATE submissions SET stale=?1 WHERE peer_id=?2 AND request_id=?3", params![stale as i64, peer_id, request_id]).map_err(|e| e.to_string())?;
        Ok(())
    }
    pub fn stale_count(&self) -> Result<i64, String> {
        self.db.lock().map_err(|e| e.to_string())?.query_row("SELECT COUNT(*) FROM submissions WHERE stale=1 OR status='pending'", [], |r| r.get(0)).map_err(|e| e.to_string())
    }
    /// Whether this peer submitted the local task, which entitles it to the task's events.
    pub fn submitted_by(&self, peer_id: &str, task_id: &str) -> Result<bool, String> {
        self.db.lock().map_err(|e| e.to_string())?.query_row("SELECT EXISTS(SELECT 1 FROM submissions WHERE peer_id=?1 AND local_task_id=?2)", params![peer_id, task_id], |r| r.get(0)).map_err(|e| e.to_string())
    }
    pub fn by_remote(&self, remote_id: &str) -> Result<Option<(String, String)>, String> {
        self.db.lock().map_err(|e| e.to_string())?.query_row("SELECT peer_id, request_id FROM submissions WHERE local_task_id IS NULL AND remote_task_id=?1", [remote_id], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(|e| e.to_string())
    }
}

fn scoped_request_id(peer_id: &str, request_id: &str) -> String {
    Sha256::digest(format!("{peer_id}\n{request_id}").as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);
pub fn store() -> Result<std::sync::MutexGuard<'static, Option<Store>>, String> {
    let mut guard = STORE.lock().map_err(|e| e.to_string())?;
    if guard.is_none() { *guard = Some(Store::open(&state_dir())?); }
    Ok(guard)
}

fn send_peer(peer_id: &str, path: &str, body: &Value) -> Result<Value, String> {
    let url = {
        let guard = crate::devices::peers::store()?;
        let peers = guard.as_ref().ok_or("peers_unavailable")?;
        let view = peers.view(peer_id)?;
        if view["revoked"] == true { return Err("revoked".into()); }
        view["url"].as_str().ok_or("missing url")?.to_owned()
    };
    let raw = body.to_string();
    let secret = crate::devices::peers::peer_secret(peer_id)?;
    let local = crate::devices::peers::device_id(&state_dir())?;
    ureq::post(&format!("{}{path}", url.trim_end_matches('/'))).timeout(std::time::Duration::from_secs(3)).set("Content-Type", "application/json").set("Authorization", &crate::devices::peers::peer_header(&local, &secret, "POST", path, &raw)).send_string(&raw).map_err(|e| e.to_string())?.into_json().map_err(|e| e.to_string())
}

fn dispatch(peer_id: &str, body: &Value, request_id: &str) -> (u16, Value) {
    let local = crate::devices::peers::device_id(&state_dir()).unwrap_or_default();
    match send_peer(peer_id, "/v1/peer/tasks", body) {
        Ok(remote) => {
            if let Ok(guard) = store() {
                if let Some(db) = guard.as_ref() {
                    let _ = db.put(request_id, peer_id, peer_id, None, remote["id"].as_str(), remote["status"].as_str().unwrap_or("queued"), &remote);
                    let _ = db.set_stale(peer_id, request_id, false);
                }
            }
            // An event that overtook this answer found no row with its task ID.
            recorded_events(remote["id"].as_str().unwrap_or("")).iter().for_each(refresh_from_event);
            (200, remote)
        }
        Err(e) => {
            if let Ok(guard) = store() {
                if let Some(db) = guard.as_ref() {
                    let _ = db.set_stale(peer_id, request_id, true);
                }
            }
            (202, json!({"requestId": request_id, "status":"pending", "ownerDevice": peer_id, "stale": true, "error": e, "localDevice": local}))
        }
    }
}

pub fn submit_remote(peer_id: &str, body: &Value) -> (u16, Value) {
    let request_id = body.get("requestId").and_then(Value::as_str).unwrap_or("");
    if request_id.is_empty() { return (400, json!({"error":"invalid_request"})); }
    let Ok(guard) = store() else { return (500, json!({"error":"remote_unavailable"})); };
    let Some(db) = guard.as_ref() else { return (500, json!({"error":"remote_unavailable"})); };
    if let Ok(Some(existing)) = db.get(peer_id, request_id) {
        if existing["status"] != "pending" {
            return (200, existing);
        }
        drop(guard);
        return dispatch(peer_id, body, request_id);
    }
    let _ = db.put(request_id, peer_id, peer_id, None, None, "pending", &json!({"status":"pending"}));
    drop(guard);
    dispatch(peer_id, body, request_id)
}

pub fn accept_peer_task(engine: &std::sync::Arc<crate::tasks::engine::Engine>, peer: &Value, body: &Value) -> (u16, Value) {
    if !crate::devices::peers::Store::allows(peer, "tasks.delegate", body.get("projectId").and_then(Value::as_str)) {
        return (403, json!({"error":"forbidden"}));
    }
    let request_id = body.get("requestId").and_then(Value::as_str).unwrap_or("");
    if request_id.is_empty() { return (400, json!({"error":"invalid_request"})); }
    let peer_id = peer["deviceId"].as_str().unwrap_or("");
    let Ok(guard) = store() else { return (500, json!({"error":"remote_unavailable"})); };
    let Some(db) = guard.as_ref() else { return (500, json!({"error":"remote_unavailable"})); };
    if let Ok(Some(existing)) = db.get(peer_id, request_id) {
        if let Some(local) = existing["localTaskId"].as_str() {
            drop(guard);
            let (status, task) = engine.route("GET", &format!("/v1/tasks/{local}"), &Default::default(), json!({}), None);
            return (status, task);
        }
    }
    drop(guard);
    let mut submit = json!({"agentId": body["agentId"], "input": body["input"], "requestId": scoped_request_id(peer_id, request_id)});
    if let Some(session) = body.get("sessionId") { submit["sessionId"] = session.clone(); }
    let (status, task) = engine.route("POST", "/v1/tasks", &Default::default(), submit, None);
    if matches!(status, 200 | 202) && task["id"].as_str().is_some() {
        if let Ok(guard) = store() {
            if let Some(db) = guard.as_ref() {
                let owner = crate::devices::peers::device_id(&state_dir()).unwrap_or_default();
                let _ = db.put(request_id, peer_id, &owner, task["id"].as_str(), task["id"].as_str(), task["status"].as_str().unwrap_or("queued"), &task);
            }
        }
        // Events recorded before the row existed were withheld from a peer limited to projects.
        // The outbound queue ignores the ones it already holds.
        recorded_events(task["id"].as_str().unwrap_or("")).iter().for_each(crate::devices::delivery::enqueue_local);
    }
    (status, task)
}

pub fn shown_to(peer: &Value, (status, mut task): (u16, Value)) -> (u16, Value) {
    if let Some(fields) = task.as_object_mut() {
        if status >= 400 {
            fields.retain(|key, _| key == "error");
        }
        fields.retain(|key, value| key != "projectId" || value.as_str().is_some_and(|project| crate::devices::peers::Store::lists(peer, project)));
    }
    (status, task)
}

fn recorded_events(task_id: &str) -> Vec<Value> {
    let events = crate::messages::events::store().and_then(|guard| guard.as_ref().map_or(Ok(vec![]), |s| s.for_task(task_id)));
    events.unwrap_or_else(|e| {
        log!("events of task {task_id} not read: {e}");
        vec![]
    })
}

pub fn cancel_remote(request_id: &str) -> (u16, Value) {
    let Ok(guard) = store() else { return (500, json!({"error":"remote_unavailable"})); };
    let Some(db) = guard.as_ref() else { return (500, json!({"error":"remote_unavailable"})); };
    let Ok(Some(row)) = db.get_outbound(request_id) else { return (404, json!({"error":"not_found"})); };
    if ["completed", "failed", "timed_out"].contains(&row["status"].as_str().unwrap_or("")) {
        return (200, row);
    }
    let peer = row["ownerDevice"].as_str().unwrap_or("").to_owned();
    drop(guard);
    match send_peer(&peer, "/v1/peer/cancel", &json!({"requestId": request_id})) {
        Ok(remote) => {
            if let Ok(guard) = store() {
                if let Some(db) = guard.as_ref() {
                    let status = remote["status"].as_str().unwrap_or("cancelled");
                    let _ = db.put(request_id, &peer, &peer, None, remote["id"].as_str(), status, &remote);
                    let _ = db.set_stale(&peer, request_id, false);
                }
            }
            (200, remote)
        }
        Err(e) => {
            if let Ok(guard) = store() {
                if let Some(db) = guard.as_ref() {
                    let _ = db.set_stale(&peer, request_id, true);
                }
            }
            (202, json!({"requestId": request_id, "status": row["status"], "stale": true, "error": e}))
        }
    }
}

pub fn accept_cancel(engine: &std::sync::Arc<crate::tasks::engine::Engine>, peer: &Value, body: &Value) -> (u16, Value) {
    if !crate::devices::peers::Store::allows(peer, "tasks.cancel", body.get("projectId").and_then(Value::as_str)) {
        return (403, json!({"error":"forbidden"}));
    }
    let request_id = body.get("requestId").and_then(Value::as_str).unwrap_or("");
    let Ok(guard) = store() else { return (500, json!({"error":"remote_unavailable"})); };
    let Some(db) = guard.as_ref() else { return (500, json!({"error":"remote_unavailable"})); };
    let Ok(Some(row)) = db.get(peer["deviceId"].as_str().unwrap_or(""), request_id) else { return (404, json!({"error":"not_found"})); };
    let Some(local) = row["localTaskId"].as_str().map(str::to_owned) else { return (404, json!({"error":"not_found"})); };
    drop(guard);
    let (status, task) = engine.route("GET", &format!("/v1/tasks/{local}"), &Default::default(), json!({}), None);
    if status == 200 && ["completed", "failed", "timed_out"].contains(&task["status"].as_str().unwrap_or("")) {
        return (200, task);
    }
    engine.route("DELETE", &format!("/v1/tasks/{local}"), &Default::default(), json!({}), None)
}

pub fn refresh_from_event(event: &Value) {
    let Some(task_id) = event["taskId"].as_str() else { return; };
    let Ok(guard) = store() else { return; };
    let Some(db) = guard.as_ref() else { return; };
    let Ok(Some((peer_id, request_id))) = db.by_remote(task_id) else { return; };
    let Ok(Some(row)) = db.get(&peer_id, &request_id) else { return; };
    if event["origin"].as_str() != Some(peer_id.as_str()) { return; }
    let status = event["payload"]["status"].as_str().or(event["kind"].as_str().and_then(|k| k.strip_prefix("task."))).unwrap_or("running");
    let _ = db.put(&request_id, &peer_id, row["ownerDevice"].as_str().unwrap_or(""), row["localTaskId"].as_str(), row["remoteTaskId"].as_str().or(Some(task_id)), status, event);
    let _ = db.set_stale(&peer_id, &request_id, false);
}

/// A task event carries only the status, so a finished task is asked for once more: the owner
/// answers a repeated submission with the task itself, output included.
fn read_remote(request_id: &str) -> Option<Value> {
    let outbound = || store().ok().and_then(|g| g.as_ref().and_then(|s| s.get_outbound(request_id).ok().flatten()));
    let row = outbound()?;
    let done = matches!(row["status"].as_str(), Some("completed" | "failed" | "timed_out" | "cancelled"));
    if !done || row["projection"]["id"].is_string() { return Some(row); }
    let peer = row["ownerDevice"].as_str()?;
    let Ok(task) = send_peer(peer, "/v1/peer/tasks", &json!({"requestId": request_id})) else { return Some(row); };
    if let Some(db) = store().ok()?.as_ref() {
        let _ = db.put(request_id, peer, peer, None, task["id"].as_str(), task["status"].as_str().unwrap_or(""), &task);
    }
    outbound()
}

pub fn route_owner(method: &str, path: &str, body: &Value, is_owner: bool) -> (u16, Value) {
    if !is_owner { return (403, json!({"error":"forbidden"})); }
    if path == "/v1/remote/tasks" && method == "POST" {
        let peer = body.get("peerId").and_then(Value::as_str).unwrap_or("");
        submit_remote(peer, body)
    } else if let Some(id) = path.strip_prefix("/v1/remote/tasks/") {
        if let Some(id) = id.strip_suffix("/cancel") {
            if method != "POST" { return (405, json!({"error":"method_not_allowed"})); }
            cancel_remote(id)
        } else if method == "GET" {
            match read_remote(id) {
                Some(row) => (200, row),
                None => (404, json!({"error":"not_found"})),
            }
        } else {
            (405, json!({"error":"method_not_allowed"}))
        }
    } else {
        (404, json!({"error":"not_found"}))
    }
}
