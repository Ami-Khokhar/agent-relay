use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};
use std::{
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_OUTBOUND: i64 = 2_000;
const RETAIN_ACKED_SECS: f64 = 7.0 * 24.0 * 3600.0;
const RETAIN_RECEIPT_SECS: f64 = 30.0 * 24.0 * 3600.0;

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}
fn state_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("AGENT_RELAY_STATE_DIR").or_else(|| std::env::var_os("A2A_RELAY_STATE_DIR")).unwrap_or_else(|| ".".into()))
}

pub struct Store {
    db: Mutex<Connection>,
}
impl Store {
    pub fn open(dir: &Path) -> Result<Self, String> {
        let path = dir.join(crate::stores::PEER_DELIVERY);
        std::fs::OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(&path).map_err(|e| e.to_string())?;
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NOFOLLOW).map_err(|e| e.to_string())?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS outbound (id INTEGER PRIMARY KEY AUTOINCREMENT, peer_id TEXT NOT NULL, origin TEXT NOT NULL, event_id TEXT NOT NULL, stream TEXT NOT NULL, stream_seq INTEGER NOT NULL, body TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, next_attempt REAL NOT NULL, acked_at REAL, UNIQUE(peer_id, origin, event_id)); CREATE TABLE IF NOT EXISTS receipts (origin TEXT NOT NULL, event_id TEXT NOT NULL, received_at REAL NOT NULL, handled_at REAL, PRIMARY KEY(origin, event_id));").map_err(|e| e.to_string())?;
        Ok(Self { db: Mutex::new(db) })
    }
    pub fn enqueue(&self, peer_id: &str, event: &Value) -> Result<(), String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let count: i64 = db.query_row("SELECT COUNT(*) FROM outbound WHERE acked_at IS NULL", [], |r| r.get(0)).map_err(|e| e.to_string())?;
        if count >= MAX_OUTBOUND {
            return Err("storage_full".into());
        }
        db.execute("INSERT OR IGNORE INTO outbound (peer_id, origin, event_id, stream, stream_seq, body, next_attempt) VALUES (?1,?2,?3,?4,?5,?6,?7)", params![peer_id, event["origin"].as_str().unwrap_or(""), event["eventId"].as_str().unwrap_or(""), event["stream"].as_str().unwrap_or(""), event["streamSeq"].as_i64().unwrap_or(0), event.to_string(), now()]).map_err(|e| e.to_string())?;
        Ok(())
    }
    pub fn due(&self) -> Result<Vec<(i64, String, String, String)>, String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let mut stmt = db.prepare("SELECT id, peer_id, body, origin FROM outbound WHERE acked_at IS NULL AND next_attempt<=?1 ORDER BY stream, stream_seq, id LIMIT 20").map_err(|e| e.to_string())?;
        let rows = stmt.query_map([now()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }
    pub fn backoff(&self, id: i64) -> Result<(), String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let attempts: i64 = db.query_row("SELECT attempts FROM outbound WHERE id=?1", [id], |r| r.get(0)).unwrap_or(0) + 1;
        let delay = (1u64 << attempts.min(5) as u32).min(30) as f64;
        db.execute("UPDATE outbound SET attempts=?1, next_attempt=?2 WHERE id=?3", params![attempts, now() + delay, id]).map_err(|e| e.to_string())?;
        Ok(())
    }
    pub fn ack_outbound(&self, peer_id: &str, origin: &str, event_id: &str) -> Result<(), String> {
        self.db.lock().map_err(|e| e.to_string())?.execute("UPDATE outbound SET acked_at=?1 WHERE peer_id=?2 AND origin=?3 AND event_id=?4", params![now(), peer_id, origin, event_id]).map_err(|e| e.to_string())?;
        Ok(())
    }
    pub fn seen(&self, origin: &str, event_id: &str) -> Result<bool, String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM receipts WHERE origin=?1 AND event_id=?2",
                params![origin, event_id],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(count > 0)
    }
    pub fn receive(&self, event: &Value) -> Result<bool, String> {
        let origin = event["origin"].as_str().unwrap_or("");
        let event_id = event["eventId"].as_str().unwrap_or("");
        if origin.is_empty() || event_id.is_empty() { return Err("invalid_event".into()); }
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let inserted = db.execute("INSERT OR IGNORE INTO receipts (origin, event_id, received_at) VALUES (?1,?2,?3)", params![origin, event_id, now()]).map_err(|e| e.to_string())?;
        Ok(inserted > 0)
    }
    pub fn pending_count(&self) -> Result<i64, String> {
        self.db.lock().map_err(|e| e.to_string())?.query_row("SELECT COUNT(*) FROM outbound WHERE acked_at IS NULL", [], |r| r.get(0)).map_err(|e| e.to_string())
    }
    pub fn prune(&self) -> Result<(), String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        db.execute("DELETE FROM outbound WHERE acked_at IS NOT NULL AND acked_at<?1", [now() - RETAIN_ACKED_SECS]).map_err(|e| e.to_string())?;
        db.execute("DELETE FROM receipts WHERE received_at<?1 AND handled_at IS NOT NULL", [now() - RETAIN_RECEIPT_SECS]).map_err(|e| e.to_string())?;
        Ok(())
    }
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);
pub fn store() -> Result<std::sync::MutexGuard<'static, Option<Store>>, String> {
    let mut guard = STORE.lock().map_err(|e| e.to_string())?;
    if guard.is_none() { *guard = Some(Store::open(&state_dir())?); }
    Ok(guard)
}

pub fn enqueue_local(event: &Value) {
    // An event of another device, or of a process without a device id, is not ours to send.
    if event["origin"].as_str() != crate::devices::peers::device_id(&state_dir()).ok().as_deref() {
        return;
    }
    let Ok(peers) = crate::devices::peers::store() else { return; };
    let Some(peers) = peers.as_ref() else { return; };
    let Ok(list) = peers.list() else { return; };
    let Ok(guard) = store() else { return; };
    let Some(store) = guard.as_ref() else { return; };
    let of_task = event["kind"].as_str().is_some_and(|kind| kind.starts_with("task."));
    let required = event["projectId"].as_str().filter(|_| !of_task);
    for peer in list {
        if peer["revoked"] == true || peer["confirmed"] != true || peer["remoteConfirmed"] != true { continue; }
        if !crate::devices::peers::Store::allows(&peer, "events.read", required) { continue; }
        if required.is_none() && peer["projects"].as_array().is_some_and(|rows| !rows.is_empty()) && !submitted(&peer, event) { continue; }
        let mut event = event.clone();
        if !event["projectId"].as_str().is_some_and(|project| crate::devices::peers::Store::lists(&peer, project)) {
            event["projectId"] = Value::Null;
        }
        if let Err(e) = store.enqueue(peer["deviceId"].as_str().unwrap_or(""), &event) {
            log!("outbound enqueue failed: {e}");
        }
    }
}

fn submitted(peer: &Value, event: &Value) -> bool {
    let (Some(peer_id), Some(task_id)) = (peer["deviceId"].as_str(), event["taskId"].as_str()) else { return false; };
    crate::devices::remote_tasks::store().ok().is_some_and(|g| g.as_ref().is_some_and(|s| s.submitted_by(peer_id, task_id).unwrap_or(false)))
}

fn send_one(peer_id: &str, body: &str) -> Result<(), String> {
    let url = {
        let guard = crate::devices::peers::store()?;
        let peers = guard.as_ref().ok_or("peers_unavailable")?;
        let view = peers.view(peer_id)?;
        if view["revoked"] == true {
            return Err("revoked".into());
        }
        view["url"].as_str().ok_or("missing url")?.to_owned()
    };
    let secret = crate::devices::peers::peer_secret(peer_id)?;
    let local = crate::devices::peers::device_id(&state_dir())?;
    ureq::post(&format!("{}/v1/peer/deliver", url.trim_end_matches('/')))
        .timeout(std::time::Duration::from_secs(2))
        .set("Content-Type", "application/json")
        .set(
            "Authorization",
            &crate::devices::peers::peer_header(&local, &secret, "POST", "/v1/peer/deliver", body),
        )
        .send_string(body)
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn flush() {
    let Ok(guard) = store() else { return; };
    let Some(db) = guard.as_ref() else { return; };
    let _ = db.prune();
    let Ok(rows) = db.due() else { return; };
    drop(guard);
    for (id, peer_id, body, origin) in rows {
        match send_one(&peer_id, &body) {
            Ok(()) => {
                if let Ok(guard) = store() {
                    if let Some(db) = guard.as_ref() {
                        let event_id = serde_json::from_str::<Value>(&body).ok().and_then(|v| v["eventId"].as_str().map(str::to_owned)).unwrap_or_default();
                        let _ = db.ack_outbound(&peer_id, &origin, &event_id);
                    }
                }
            }
            Err(e) => {
                log!("peer delivery failed: {e}");
                if let Ok(guard) = store() {
                    if let Some(db) = guard.as_ref() { let _ = db.backoff(id); }
                }
            }
        }
    }
}

pub fn start() {
    std::thread::spawn(|| loop {
        flush();
        std::thread::sleep(std::time::Duration::from_millis(200));
    });
}

pub fn deliver(peer: &Value, event: &Value) -> (u16, Value) {
    let hops = event["hops"].as_array().cloned().unwrap_or_default();
    let local = crate::devices::peers::device_id(&state_dir()).unwrap_or_default();
    if hops.iter().any(|h| h.as_str() == Some(local.as_str())) || hops.len() >= 2 {
        return (409, json!({"error":"forwarding_loop"}));
    }
    if event["origin"].as_str() == Some(local.as_str()) {
        return (409, json!({"error":"forwarding_loop"}));
    }
    let peer_id = peer["deviceId"].as_str().unwrap_or("");
    if event["origin"].as_str() != Some(peer_id) {
        return (403, json!({"error":"forbidden"}));
    }
    if !crate::devices::peers::Store::allows(peer, "events.read", event["projectId"].as_str()) {
        return (403, json!({"error":"forbidden"}));
    }
    let origin = event["origin"].as_str().unwrap_or("");
    let event_id = event["eventId"].as_str().unwrap_or("");
    let Ok(guard) = store() else { return (500, json!({"error":"delivery_unavailable"})); };
    let Some(delivery) = guard.as_ref() else { return (500, json!({"error":"delivery_unavailable"})); };
    match delivery.seen(origin, event_id) {
        Ok(true) => {
            return (200, json!({"ok":true,"duplicate": true, "origin": event["origin"], "eventId": event["eventId"]}));
        }
        Ok(false) => {}
        Err(e) => return (400, json!({"error": e})),
    }
    drop(guard);
    let Ok(event_guard) = crate::messages::events::store() else {
        return (500, json!({"error":"events_unavailable"}));
    };
    let Some(events) = event_guard.as_ref() else {
        return (500, json!({"error":"events_unavailable"}));
    };
    if let Err(e) = events.append(
        event_id,
        event["kind"].as_str().unwrap_or("custom.remote"),
        event["stream"].as_str().unwrap_or("remote"),
        &event["payload"],
        event["taskId"].as_str(),
        event["workflowId"].as_str(),
        event["teamId"].as_str(),
        event["projectId"].as_str(),
        event["sessionId"].as_str(),
        event["kind"].as_str().unwrap_or("").starts_with("task."),
        Some(origin),
    ) {
        return if e == "storage_full" {
            (507, json!({"error":"storage_full"}))
        } else if e == "event_id_conflict" {
            (409, json!({"error":"event_id_conflict"}))
        } else {
            (500, json!({"error":"events_unavailable","message": e}))
        };
    }
    drop(event_guard);
    crate::devices::remote_tasks::refresh_from_event(event);
    let Ok(guard) = store() else { return (500, json!({"error":"delivery_unavailable"})); };
    let Some(delivery) = guard.as_ref() else { return (500, json!({"error":"delivery_unavailable"})); };
    match delivery.receive(event) {
        Ok(fresh) => (200, json!({"ok":true,"duplicate": !fresh, "origin": event["origin"], "eventId": event["eventId"]})),
        Err(e) => (400, json!({"error": e})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_without_a_device_id_opens_no_peer_store() {
        enqueue_local(&json!({"origin":"local", "eventId":"event-1"}));
        assert!(STORE.lock().unwrap().is_none());
    }
}
