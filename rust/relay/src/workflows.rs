use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

type Run = Arc<Mutex<Value>>;
static ADMISSION: Mutex<()> = Mutex::new(());
static LIVE: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
fn live() -> &'static Mutex<HashSet<String>> {
    LIVE.get_or_init(|| Mutex::new(HashSet::new()))
}
struct LiveGuard(String);
impl Drop for LiveGuard {
    fn drop(&mut self) {
        live().lock().unwrap().remove(&self.0);
    }
}
fn spawn(engine: Arc<crate::engine::Engine>, run: Run, id: String) {
    live().lock().unwrap().insert(id.clone());
    std::thread::spawn(move || {
        let _guard = LiveGuard(id);
        crate::workflow_run::run(engine, run);
    });
}
static RUNS: OnceLock<Mutex<HashMap<String, Run>>> = OnceLock::new();
fn runs() -> &'static Mutex<HashMap<String, Run>> {
    RUNS.get_or_init(|| Mutex::new(HashMap::new()))
}
fn dir() -> std::path::PathBuf {
    std::env::var_os("AGENT_RELAY_STATE_DIR")
        .or_else(|| std::env::var_os("A2A_RELAY_STATE_DIR"))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("agent-relay"))
        .join("workflows-native")
}
fn valid_id(id: &str) -> bool {
    id.len() == 35
        && id.starts_with("wf-")
        && id[3..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
pub fn persist(run: &Value) -> Result<(), String> {
    use std::io::Write;
    let id = run["id"]
        .as_str()
        .filter(|s| valid_id(s))
        .ok_or("invalid workflow id")?;
    let directory = dir();
    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::{
            ffi::CString,
            os::unix::{ffi::OsStrExt, io::FromRawFd},
        };
        let name = CString::new(directory.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        let fd = unsafe {
            libc::open(
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let directory_handle = unsafe { std::fs::File::from_raw_fd(fd) };
        if unsafe { libc::fchmod(fd, 0o700) } != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let temp = CString::new(format!(".{id}.{}.tmp", uuid::Uuid::new_v4())).unwrap();
        let target = CString::new(format!("{id}.json")).unwrap();
        let file_fd = unsafe {
            libc::openat(
                fd,
                temp.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        };
        if file_fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let mut file = unsafe { std::fs::File::from_raw_fd(file_fd) };
        let result = (|| {
            file.write_all(&serde_json::to_vec(run).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            if unsafe { libc::renameat(fd, temp.as_ptr(), fd, target.as_ptr()) } != 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            directory_handle.sync_all().map_err(|e| e.to_string())
        })();
        if result.is_err() {
            unsafe {
                libc::unlinkat(fd, temp.as_ptr(), 0);
            }
        }
        result
    }
    #[cfg(not(unix))]
    {
        let temp = directory.join(format!(".{id}.{}.tmp", uuid::Uuid::new_v4()));
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| e.to_string())?;
        f.write_all(&serde_json::to_vec(run).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
        std::fs::rename(temp, directory.join(format!("{id}.json"))).map_err(|e| e.to_string())
    }
}
fn load(id: &str) -> Option<Run> {
    if !valid_id(id) {
        return None;
    }
    let mut map = runs().lock().unwrap();
    if let Some(r) = map.get(id) {
        return Some(r.clone());
    }
    let mut v: Value =
        serde_json::from_slice(&std::fs::read(dir().join(format!("{id}.json"))).ok()?).ok()?;
    if ["queued", "running"].contains(&v["status"].as_str().unwrap_or("")) {
        v["status"] = json!("failed");
        v["error"] = json!("relay_restarted");
        let _ = persist(&v);
    }
    let r = Arc::new(Mutex::new(v));
    if map.len() >= 1000 {
        if let Some(key) = map
            .iter()
            .find(|(_, r)| {
                let v = r.lock().unwrap();
                !["queued", "running"].contains(&v["status"].as_str().unwrap_or(""))
            })
            .map(|(k, _)| k.clone())
        {
            map.remove(&key);
        }
    }
    map.insert(id.into(), r.clone());
    Some(r)
}
fn err(code: &str, message: &str) -> Value {
    json!({"error":code,"message":message})
}
fn public(v: &Value, detail: bool, summary: bool) -> Value {
    let mut out = json!({"id":v["id"],"name":v.get("name").filter(|x| !x.is_null()).cloned().unwrap_or(json!("workflow")),"status":v["status"],"sessionId":v["sessionId"],"createdAt":v["createdAt"],"startedAt":v["startedAt"],"finishedAt":v["finishedAt"]});
    if !v["error"].is_null() {
        out["error"] = v["error"].clone();
    }
    let steps: Vec<Value> = v["steps"].as_array().into_iter().flatten().map(|s| {
        let mut x = json!({"id":s["id"],"agentId":s["agentId"],"needs":s.get("needs").cloned().unwrap_or(json!([])),"needsPolicy":s["needsPolicy"],"status":if s["status"] == "ready" { json!("pending") } else { s["status"].clone() },"attempts":s["attempts"],"startedAt":s["startedAt"],"finishedAt":s["finishedAt"]});
        if !s["error"].is_null() { x["error"] = s["error"].clone(); }
        if summary { let output = s["output"].as_str().unwrap_or(""); let line = output.lines().next(); x["outputChars"] = json!(output.chars().count()); x["firstLine"] = line.map(|l| if l.chars().count() > 200 { format!("{}…",l.chars().take(199).collect::<String>()) } else { l.to_string() }).map_or(Value::Null, |l| json!(l)); x["attemptTimes"] = s["attemptTimes"].clone(); }
        else if detail { for key in ["taskIds","attemptTimes","output","errorDetail"] { if !s[key].is_null() { x[key] = s[key].clone(); } } }
        x
    }).collect();
    out["steps"] = json!(steps);
    out
}
fn read_all() {
    if let Ok(entries) = std::fs::read_dir(dir()) {
        for e in entries.flatten() {
            if let Some(id) = e
                .path()
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_owned)
            {
                let _ = load(&id);
            }
        }
    }
}
fn active_count() -> usize {
    runs()
        .lock()
        .unwrap()
        .values()
        .filter(|r| {
            let v = r.lock().unwrap();
            ["queued", "running"].contains(&v["status"].as_str().unwrap_or(""))
        })
        .count()
}
fn reset_unfinished(v: &mut Value) {
    v["status"] = json!("queued");
    v["startedAt"] = Value::Null;
    v["finishedAt"] = Value::Null;
    v["error"] = Value::Null;
    v["_cancel"] = json!(false);
    if let Some(steps) = v["steps"].as_array_mut() {
        for s in steps {
            if s["status"] != "completed" {
                s["status"] = json!("pending");
                s["attempts"] = json!(0);
                s["_retries"] = json!(0);
                s["startedAt"] = Value::Null;
                s["finishedAt"] = Value::Null;
                s["attemptTimes"] = json!([]);
                s["taskIds"] = json!([]);
                s["_current"] = json!([]);
                s["output"] = Value::Null;
                s["error"] = Value::Null;
                s["errorDetail"] = Value::Null;
            }
        }
    }
}
pub fn route(
    engine: &Arc<crate::engine::Engine>,
    method: &str,
    path: &str,
    query: &BTreeMap<String, String>,
    body: &Value,
) -> (u16, Value) {
    if path == "/v1/workflows" && method == "POST" {
        let _admission = ADMISSION.lock().unwrap();
        if let Err(e) = crate::workflow_spec::validate(body) {
            return (400, err("invalid_request", &e));
        }
        let (_, agents) = engine.route("GET", "/v1/agents", &BTreeMap::new(), Value::Null, None);
        for s in body["steps"].as_array().unwrap() {
            if !agents["agents"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x["id"] == s["agentId"]))
            {
                return (
                    400,
                    err(
                        "unknown_agent",
                        &format!(
                            "Step {} names an agent that is not registered: {}",
                            s["id"].as_str().unwrap_or(""),
                            s["agentId"].as_str().unwrap_or("")
                        ),
                    ),
                );
            }
        }
        if let Some(request) = body["requestId"].as_str() {
            if let Ok(entries) = std::fs::read_dir(dir()) {
                for e in entries.flatten() {
                    let path = e.path();
                    if path.extension().and_then(|x| x.to_str()) != Some("json") {
                        continue;
                    }
                    if let Ok(bytes) = std::fs::read(path) {
                        if let Ok(saved) = serde_json::from_slice::<Value>(&bytes) {
                            if saved["requestId"].as_str() == Some(request) {
                                if saved["_requested_spec"] != *body {
                                    return (409, json!({"error":"idempotency_conflict"}));
                                }
                                if let Some(id) = saved["id"].as_str() {
                                    if let Some(run) = load(id) {
                                        return (200, public(&run.lock().unwrap(), false, false));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if active_count() >= 100 {
            return (503, json!({"error":"workflow_capacity_reached"}));
        }
        let id = format!("wf-{}", uuid::Uuid::new_v4().simple());
        let mut v = body.clone();
        v["_requested_spec"] = body.clone();
        v["id"] = json!(id);
        if v["sessionId"].is_null() {
            v["sessionId"] = json!(id);
        }
        v["status"] = json!("queued");
        v["createdAt"] = json!(chrono::Utc::now().to_rfc3339());
        v["startedAt"] = Value::Null;
        v["finishedAt"] = Value::Null;
        for step in v["steps"].as_array_mut().unwrap() {
            step["status"] = json!("pending");
            step["attempts"] = json!(0);
            step["taskIds"] = json!([]);
            step["attemptTimes"] = json!([]);
        }
        if let Err(e) = persist(&v) {
            return (500, err("persistence_error", &e));
        }
        let run = Arc::new(Mutex::new(v.clone()));
        {
            let mut map = runs().lock().unwrap();
            if map.len() >= 1000 {
                if let Some(key) = map
                    .iter()
                    .find(|(_, r)| {
                        let v = r.lock().unwrap();
                        !["queued", "running"].contains(&v["status"].as_str().unwrap_or(""))
                    })
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&key);
                }
            }
            map.insert(id.clone(), run.clone());
        }
        spawn(engine.clone(), run, id);
        return (202, public(&v, false, false));
    }
    if path == "/v1/workflows" && method == "GET" {
        read_all();
        let mut list: Vec<Value> = runs()
            .lock()
            .unwrap()
            .values()
            .map(|r| r.lock().unwrap().clone())
            .filter(|v| {
                query.get("sessionId").is_none_or(|s| v["sessionId"] == *s)
                    && query.get("status").is_none_or(|s| v["status"] == *s)
            })
            .collect();
        list.sort_by(|a, b| b["createdAt"].as_str().cmp(&a["createdAt"].as_str()));
        list.truncate(
            query
                .get("limit")
                .and_then(|s| s.parse().ok())
                .unwrap_or(100),
        );
        return (
            200,
            json!({"workflows":list.iter().map(|v| public(v,false,false)).collect::<Vec<_>>() }),
        );
    }
    let Some(id) = path.strip_prefix("/v1/workflows/") else {
        return (404, err("not_found", "Workflow not found"));
    };
    let resume = id.ends_with("/resume");
    if resume && method != "POST" {
        return (404, err("not_found", "Workflow not found"));
    }
    let id = id.strip_suffix("/resume").unwrap_or(id);
    let id = id.strip_suffix("/wait").unwrap_or(id);
    let Some(run) = load(id) else {
        return (404, err("not_found", "Workflow not found"));
    };
    if resume && method == "POST" {
        let _admission = ADMISSION.lock().unwrap();
        if live().lock().unwrap().contains(id) {
            return (
                409,
                err(
                    "workflow_active",
                    "The workflow is still running; cancel it before resuming",
                ),
            );
        }
        let mut v = run.lock().unwrap();
        if ["queued", "running"].contains(&v["status"].as_str().unwrap_or("")) {
            return (
                409,
                err(
                    "workflow_active",
                    "The workflow is still running; cancel it before resuming",
                ),
            );
        }
        if v["steps"]
            .as_array()
            .is_some_and(|steps| steps.iter().all(|s| s["status"] == "completed"))
        {
            return (200, public(&v, true, false));
        }
        drop(v);
        if active_count() >= 100 {
            return (503, json!({"error":"workflow_capacity_reached"}));
        }
        v = run.lock().unwrap();
        reset_unfinished(&mut v);
        if let Err(e) = persist(&v) {
            return (500, err("persistence_error", &e));
        }
        let response = public(&v, false, false);
        drop(v);
        spawn(engine.clone(), run.clone(), id.to_string());
        return (202, response);
    }
    if method == "DELETE" {
        let mut v = run.lock().unwrap();
        if !["completed", "failed", "cancelled"].contains(&v["status"].as_str().unwrap_or("")) {
            v["_cancel"] = json!(true);
            v["status"] = json!("cancelled");
            let _ = persist(&v);
        }
        return (200, public(&v, true, false));
    }
    if method == "GET" {
        if let Some(wait) = query.get("waitMs") {
            if !wait.parse::<u64>().is_ok_and(|n| n > 0) {
                return (
                    400,
                    err("invalid_wait", "waitMs must be a positive integer"),
                );
            }
        }
        if path.ends_with("/wait") || query.contains_key("waitMs") {
            let deadline = Instant::now()
                + Duration::from_millis(
                    query
                        .get("waitMs")
                        .or_else(|| query.get("timeoutMs"))
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(30000)
                        .min(600000),
                );
            while Instant::now() < deadline {
                if ["completed", "failed", "cancelled"]
                    .contains(&run.lock().unwrap()["status"].as_str().unwrap_or(""))
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let mut v = run.lock().unwrap().clone();
        if let Some(id) = query.get("step") {
            if let Some(steps) = v["steps"].as_array_mut() {
                steps.retain(|s| s["id"] == *id);
                if steps.is_empty() {
                    return (404, err("not_found", "Step not found"));
                }
            }
        }
        return (
            200,
            public(&v, true, query.get("view").is_some_and(|s| s == "summary")),
        );
    }
    (404, err("not_found", "Workflow not found"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn public_projection_hides_prompts_and_private_fields() {
        let run = json!({"id":"wf-00000000000000000000000000000000","status":"running","sessionId":"s","steps":[{"id":"a","agentId":"x","input":"secret","status":"ready","attempts":0,"attemptTimes":[],"output":"hello\nworld","_current":["task"]}]});
        let view = public(&run, true, true);
        assert_eq!(view["steps"][0]["status"], "pending");
        assert_eq!(view["steps"][0]["firstLine"], "hello");
        assert_eq!(view["steps"][0]["outputChars"], 11);
        assert!(view["steps"][0].get("input").is_none());
        assert!(view["steps"][0].get("_current").is_none());
    }
    #[test]
    fn workflow_ids_reject_path_traversal() {
        assert!(valid_id("wf-00000000000000000000000000000000"));
        assert!(!valid_id("../wf-00000000000000000000000000000000"));
    }
}
