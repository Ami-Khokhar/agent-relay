//! Console terminal viewer bridge to the #944 session service.
//! The console only attaches to an already-live authorized session: it never
//! starts the session service or a process, stores no transcript, and keeps
//! only sessionId -> attachId in memory. Raw PTY bytes travel as JSON text.
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{Read, Write},
    os::unix::net::UnixStream,
    sync::Mutex,
    time::Duration,
};
pub(crate) struct Terminals {
    attachments: Mutex<HashMap<String, String>>,
}
impl Terminals {
    pub(crate) fn new() -> Self {
        Self { attachments: Mutex::new(HashMap::new()) }
    }
    pub(crate) fn active(&self, sid: &str, attach_id: &str) -> bool {
        self.attachments
            .lock()
            .unwrap()
            .get(sid)
            .is_some_and(|a| a == attach_id)
    }
    pub(crate) fn detach(&self, sid: &str, attach_id: &str) -> bool {
        let mut map = self.attachments.lock().unwrap();
        if map.get(sid).is_some_and(|a| a == attach_id) {
            map.remove(sid);
            return true;
        }
        false
    }
    /// Attach to a live service session. Returns (http code, body).
    pub(crate) fn attach(&self, token: Option<&str>, sid: &str, takeover: bool) -> (u16, Value) {
        let sessions = match list(token) {
            Ok(s) => s,
            Err(_) => return (503, json!({"error": "terminal_unavailable"})),
        };
        let Some(session) = sessions.iter().find(|s| s["sessionId"] == sid) else {
            return (404, json!({"error": "not_found"}));
        };
        if session["alive"] != true {
            return (404, json!({"error": "not_found"}));
        }
        let pid = session["pid"].clone();
        let mut map = self.attachments.lock().unwrap();
        if map.contains_key(sid) && !takeover {
            return (409, json!({"error": "writer_conflict"}));
        }
        let attach_id = format!("attach-{}", uuid::Uuid::new_v4());
        map.insert(sid.to_owned(), attach_id.clone());
        (200, json!({"ok": true, "sessionId": sid, "attachId": attach_id, "pid": pid}))
    }
}
/// One newline-JSON request to the session service; never starts it.
pub(crate) fn call(token: Option<&str>, mut req: Value) -> Result<Value, String> {
    let token = match token {
        Some(t) if !t.is_empty() => t.to_owned(),
        _ => crate::client::token()?,
    };
    req["token"] = json!(token);
    let socket = crate::session_service::default_socket();
    let mut stream = UnixStream::connect(&socket).map_err(|_| "terminal_unavailable".to_string())?;
    stream.set_read_timeout(Some(Duration::from_secs(3))).map_err(|_| "terminal_unavailable".to_string())?;
    stream.set_write_timeout(Some(Duration::from_secs(3))).map_err(|_| "terminal_unavailable".to_string())?;
    stream.write_all(format!("{req}\n").as_bytes()).map_err(|_| "terminal_unavailable".to_string())?;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut out = String::new();
    stream.read_to_string(&mut out).map_err(|_| "terminal_unavailable".to_string())?;
    serde_json::from_str(out.trim()).map_err(|_| "terminal_unavailable".to_string())
}
/// Views a console session can offer. Terminal-only until a harness proves
/// a documented same-session conversation binding (docs/session-views.md).
pub(crate) const AVAILABLE_VIEWS: [&str; 1] = ["terminal"];
pub(crate) fn list(token: Option<&str>) -> Result<Vec<Value>, String> {
    let reply = call(token, json!({"op": "list"}))?;
    if reply["ok"] != true {
        return Err("terminal_unavailable".into());
    }
    let pick = ["sessionId", "agentId", "pid", "cwd", "alive", "createdAt"];
    let project = |s: &Value| {
        let mut o: serde_json::Map<String, Value> =
            pick.iter().map(|k| (k.to_string(), s[*k].clone())).collect();
        let views: Vec<&str> = if s["transport"] == "acp-stdio" { vec!["chat"] } else { AVAILABLE_VIEWS.to_vec() };
        o.insert("availableViews".into(), json!(views));
        Value::Object(o)
    };
    Ok(reply["sessions"].as_array().cloned().unwrap_or_default().iter().map(project).collect())
}
