use chrono::{SecondsFormat, Utc};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

static LOCK: Mutex<()> = Mutex::new(());
fn path() -> PathBuf {
    PathBuf::from(
        std::env::var_os("AGENT_RELAY_STATE_DIR")
            .or_else(|| std::env::var_os("A2A_RELAY_STATE_DIR"))
            .unwrap_or_else(|| ".".into()),
    )
    .join("named-sessions.json")
}
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-' || c == b'.')
}
/// A named session's ID as src/named_sessions.py accepts it: unlike `valid_id`, without dots.
fn valid_named_id(id: &str) -> bool {
    valid_id(id) && !id.contains('.')
}
fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}
fn load() -> BTreeMap<String, Value> {
    let data = std::fs::read(path())
        .ok()
        .and_then(|s| serde_json::from_slice::<BTreeMap<String, Value>>(&s).ok())
        .unwrap_or_default();
    data.into_iter()
        .filter(|(id, v)| {
            let stamp = |s: Option<&str>| {
                s.map(|s| {
                    chrono::DateTime::parse_from_rfc3339(s).is_ok()
                        || chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f").is_ok()
                })
                .unwrap_or(false)
            };
            valid_named_id(id)
                && v.get("name").and_then(Value::as_str).is_some()
                && stamp(v.get("createdAt").and_then(Value::as_str))
                && stamp(
                    v.get("lastActivityAt")
                        .or_else(|| v.get("createdAt"))
                        .and_then(Value::as_str),
                )
        })
        .collect()
}
fn save(data: &BTreeMap<String, Value>) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let p = path();
    let dir = p.parent().ok_or("invalid path")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| e.to_string())?;
    let tmp = dir.join(format!(".sessions-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        serde_json::to_writer(&mut f, data)?;
        f.flush()?;
        f.sync_all()?;
        std::fs::rename(&tmp, &p)?;
        Ok::<(), Box<dyn std::error::Error>>(())
    })();
    let _ = std::fs::remove_file(tmp);
    result.map_err(|e| e.to_string())
}
fn render(id: &str, v: &Value, tasks: &[Value]) -> Value {
    let related = tasks.iter().filter(|t| t["sessionId"].as_str() == Some(id));
    let active = related
        .clone()
        .filter(|t| matches!(t["status"].as_str(), Some("queued" | "running")))
        .count();
    let latest = related
        .filter_map(|t| t["finishedAt"].as_str().or_else(|| t["createdAt"].as_str()))
        .fold(
            v.get("lastActivityAt")
                .and_then(Value::as_str)
                .or_else(|| v["createdAt"].as_str())
                .unwrap_or(""),
            |a, b| a.max(b),
        );
    json!({"sessionId":id,"name":v["name"],"activeTasks":active,"createdAt":v["createdAt"],"lastActivityAt":latest})
}
pub fn exists(session_id: &str) -> bool {
    valid_id(session_id) && load().contains_key(session_id)
}
pub fn name(session_id: &str) -> Option<String> {
    load()
        .get(session_id)
        .and_then(|v| v["name"].as_str())
        .map(str::to_owned)
}
pub fn touch(session_id: &str) -> Result<(), String> {
    let _guard = LOCK.lock().map_err(|e| e.to_string())?;
    let mut data = load();
    if let Some(record) = data.get_mut(session_id) {
        record["lastActivityAt"] = json!(now());
        save(&data)?;
    }
    Ok(())
}
pub fn route(
    method: &str,
    path: &str,
    query: &BTreeMap<String, String>,
    body: &Value,
    tasks: &[Value],
) -> (u16, Value) {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut data = load();
    if path == "/v1/sessions" && method == "GET" {
        // Python lists in creation order; this map is keyed by id.
        let mut records: Vec<_> = data.iter().filter(|(_,v)| query.get("name").map(|n| v["name"].as_str().unwrap_or("").to_lowercase() == n.to_lowercase()).unwrap_or(true)).collect();
        records.sort_by_key(|(_, v)| v["createdAt"].as_str());
        // Interactive sessions come only from a live `list` on the owner
        // session-service socket; discovery never starts a process.
        let interactive = crate::session_capability::interactive_items(&crate::session_capability::live_sessions());
        let mut out = json!({"sessions": records.into_iter().map(|(id,v)| render(id,v,tasks)).collect::<Vec<_>>() });
        // Keep the existing Python-compatible listing shape when there are no live service sessions.
        if !interactive.is_empty() {
            out["interactive"] = json!(interactive);
            out["recovery"] = crate::session_capability::recovery();
        }
        return (200, out);
    }
    let rename = path
        .strip_prefix("/v1/sessions/")
        .and_then(|s| s.strip_suffix("/rename"))
        .filter(|s| !s.is_empty() && !s.contains('/'));
    if path != "/v1/sessions" && rename.is_none() {
        return (404, json!({"error":"not_found"}));
    }
    if method != "POST" {
        return (405, json!({"error":"method_not_allowed"}));
    }
    if body
        .as_object()
        .map(|o| o.len() == 1 && o.contains_key("name"))
        != Some(true)
    {
        return (400, json!({"error":"invalid_request"}));
    }
    if let Some(id) = rename {
        if !valid_named_id(id) {
            return (400, json!({"error":"invalid_session_id"}));
        }
    }
    let name = body["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 100);
    let Some(name) = name else {
        return (
            400,
            json!({"error":"invalid_name","message":"name must contain 1 to 100 characters"}),
        );
    };
    let id = rename
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let status = if rename.is_some() {
        if !data.contains_key(&id) {
            return (404, json!({"error":"unknown_session"}));
        }
        200
    } else {
        201
    };
    let stamp = now();
    if status == 201 {
        data.insert(
            id.clone(),
            json!({"name":name,"createdAt":stamp,"lastActivityAt":stamp}),
        );
    } else {
        data.get_mut(&id).unwrap()["name"] = json!(name);
        data.get_mut(&id).unwrap()["lastActivityAt"] = json!(stamp);
    }
    if save(&data).is_err() {
        return (500, json!({"error":"internal_error"}));
    }
    (status, render(&id, &data[&id], tasks))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ids() {
        assert!(valid_id("a_B-1"));
        assert!(!valid_id("../x"));
        assert!(!valid_id(""));
    }
}
