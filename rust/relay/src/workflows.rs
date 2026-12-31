use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

/// Runs that may be unfinished at once.
pub(crate) const MAX_ACTIVE: usize = 100;
type Run = Arc<Mutex<Value>>;
static ADMISSION: Mutex<()> = Mutex::new(());
static LIVE: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
fn live() -> &'static Mutex<HashSet<String>> {
    LIVE.get_or_init(|| Mutex::new(HashSet::new()))
}
pub(crate) fn live_guard() -> std::sync::MutexGuard<'static, HashSet<String>> {
    live().lock().unwrap_or_else(|e| e.into_inner())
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
    write_snapshot(run)?;
    crate::workflow_events::record(run);
    Ok(())
}
fn write_snapshot(run: &Value) -> Result<(), String> {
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
fn read_python_journal(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::io::{Error, ErrorKind, Read};
    const MAX_JOURNAL: u64 = 16 * 1024 * 1024;
    #[cfg(unix)]
    let file = {
        use std::{
            ffi::CString,
            os::unix::{ffi::OsStrExt, io::FromRawFd},
        };
        let parent = CString::new(path.parent().unwrap().as_os_str().as_bytes())
            .map_err(|_| ErrorKind::InvalidInput)?;
        let name = CString::new(path.file_name().unwrap().as_bytes())
            .map_err(|_| ErrorKind::InvalidInput)?;
        let fd = unsafe {
            libc::open(
                parent.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(Error::last_os_error());
        }
        let directory = unsafe { std::fs::File::from_raw_fd(fd) };
        let fd = unsafe {
            libc::openat(
                fd,
                name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        drop(directory);
        if fd < 0 {
            return Err(Error::last_os_error());
        }
        unsafe { std::fs::File::from_raw_fd(fd) }
    };
    #[cfg(not(unix))]
    let file = {
        let meta = std::fs::symlink_metadata(path)?;
        if !meta.file_type().is_file() {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "journal is not a regular file",
            ));
        }
        std::fs::File::open(path)?
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > MAX_JOURNAL {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "journal is not a regular file or exceeds 16 MiB",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_JOURNAL + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_JOURNAL {
        return Err(Error::new(ErrorKind::InvalidData, "journal exceeds 16 MiB"));
    }
    Ok(bytes)
}
// Python journals are evidence, not executable native snapshots. Parse every record
// before exposing any of it; a partial final write must not look like a completion.
fn python_history(id: &str) -> Result<Option<Value>, String> {
    if !valid_id(id) {
        return Ok(None);
    }
    let path = dir()
        .parent()
        .unwrap()
        .join("workflows")
        .join(format!("{id}.jsonl"));
    let bytes = match read_python_journal(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Cannot read Python workflow {id}: {e}")),
    };
    let text =
        std::str::from_utf8(&bytes).map_err(|e| format!("Invalid Python workflow {id}: {e}"))?;
    if !text.ends_with('\n') {
        return Err(format!("Incomplete Python workflow journal {id}"));
    }
    let mut run: Option<Value> = None;
    for line in text.lines() {
        let record: Value =
            serde_json::from_str(line).map_err(|e| format!("Invalid Python workflow {id}: {e}"))?;
        let kind = record["type"]
            .as_str()
            .ok_or_else(|| format!("Invalid Python workflow record {id}"))?;
        let at = record["at"]
            .as_str()
            .ok_or_else(|| format!("Missing timestamp in Python workflow {id}"))?;
        match kind {
            "created" if run.is_none() => {
                let spec = &record["spec"];
                let steps = spec["steps"]
                    .as_array()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("Invalid Python workflow spec {id}"))?;
                let mut ids = HashSet::new();
                let mut converted = Vec::new();
                for step in steps {
                    let sid = step["id"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| format!("Invalid Python workflow step {id}"))?;
                    if !ids.insert(sid) || step["agentId"].as_str().is_none() {
                        return Err(format!("Invalid Python workflow step {id}"));
                    }
                    converted.push(json!({"id":sid,"agentId":step["agentId"],"needs":step.get("needs").cloned().unwrap_or(json!([])),"needsPolicy":step.get("needsPolicy").cloned().unwrap_or(json!("all")),"status":"pending","attempts":0,"taskIds":[],"attemptTimes":[]}));
                }
                run = Some(
                    json!({"id":id,"name":spec.get("name").cloned().unwrap_or(json!("workflow")),"sessionId":spec.get("sessionId").cloned().unwrap_or(json!(id)),"createdAt":at,"status":"failed","error":"python_journal_incomplete","steps":converted,"_python_history":true}),
                );
            }
            "step" => {
                let v = run
                    .as_mut()
                    .ok_or_else(|| format!("Python workflow {id} has no creation record"))?;
                if record["status"] != "completed" || !record["output"].is_string() {
                    return Err(format!("Invalid Python workflow completion {id}"));
                }
                let step = v["steps"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|s| s["id"] == record["step"])
                    .ok_or_else(|| format!("Unknown Python workflow step {id}"))?;
                for key in [
                    "status",
                    "output",
                    "attempts",
                    "startedAt",
                    "finishedAt",
                    "attemptTimes",
                ] {
                    step[key] = record[key].clone();
                }
            }
            "finished" => {
                let v = run
                    .as_mut()
                    .ok_or_else(|| format!("Python workflow {id} has no creation record"))?;
                let status = record["status"]
                    .as_str()
                    .filter(|s| ["completed", "failed", "cancelled"].contains(s))
                    .ok_or_else(|| format!("Invalid Python workflow status {id}"))?;
                if status == "completed"
                    && v["steps"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|s| s["status"] != "completed")
                {
                    return Err(format!("Incomplete Python workflow completion {id}"));
                }
                v["status"] = json!(status);
                v["finishedAt"] = json!(at);
                v["error"] = record["error"].clone();
            }
            "resumed" => {
                let v = run
                    .as_mut()
                    .ok_or_else(|| format!("Python workflow {id} has no creation record"))?;
                v["status"] = json!("failed");
                v["finishedAt"] = Value::Null;
                v["error"] = json!("python_journal_incomplete");
            }
            _ => return Err(format!("Unexpected Python workflow record {id}")),
        }
    }
    run.map(Some)
        .ok_or_else(|| format!("Python workflow {id} has no creation record"))
}
fn err(code: &str, message: &str) -> Value {
    json!({"error":code,"message":message})
}
fn downstream_dependents(steps: &[Value], root_id: &str) -> Vec<String> {
    let mut visited: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    visited.insert(root_id.to_owned());
    loop {
        let mut added = false;
        for s in steps {
            let sid = s["id"].as_str().unwrap_or("");
            if sid.is_empty() || visited.contains(sid) {
                continue;
            }
            let depends = s["needs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .any(|dep| visited.contains(dep));
            if depends {
                visited.insert(sid.to_owned());
                out.push(sid.to_owned());
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    out
}

fn step_recovery(workflow_id: &str, step: &Value, all_steps: &[Value]) -> Value {
    let step_id = step["id"].as_str().unwrap_or("");
    let status = step["status"].as_str().unwrap_or("");
    let error = step["error"].as_str().unwrap_or("");
    let completed_preserved = all_steps.iter().filter(|s| s["status"] == "completed").count();
    let retry_path = format!("/v1/workflows/{workflow_id}/steps/{step_id}/retry");
    let affected_dependents: Vec<String> = downstream_dependents(all_steps, step_id)
        .into_iter()
        .filter(|dep_id| {
            all_steps
                .iter()
                .find(|s| s["id"] == dep_id.as_str())
                .is_some_and(|s| s["status"] != "completed")
        })
        .collect();
    let blocked_by: Vec<String> = step["needs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|dep_id| {
            all_steps
                .iter()
                .find(|s| s["id"] == *dep_id)
                .is_some_and(|s| s["status"] != "completed")
        })
        .map(str::to_owned)
        .collect();

    let permanent_input = error.contains("command_input_too_large")
        || error.contains("role_input_too_large")
        || error.contains("unresolved template reference");
    let permanent_config = error.contains("read_only_unsupported")
        || error.contains("cwd_not_allowed")
        || error.contains("cwd_required")
        || error.contains("unknown_agent")
        || error.contains("invalid_options");

    let (reason, retry_safe, next_action) = if status == "skipped" || error == "dependency_not_completed" {
        let hint = blocked_by
            .first()
            .map(|u| format!("Retry failed upstream step '{u}' first: POST /v1/workflows/{workflow_id}/steps/{u}/retry"))
            .unwrap_or_else(|| format!("POST /v1/workflows/{workflow_id}/resume"));
        ("dependency_not_completed", false, hint)
    } else if permanent_input {
        (
            if error.is_empty() { "input_error" } else { error },
            false,
            "Reduce input size or pass inputReferences; verify with POST /v1/workflows/preview".to_owned(),
        )
    } else if permanent_config {
        (
            if error.is_empty() { "config_error" } else { error },
            false,
            "Fix step restriction or agent config; verify with POST /v1/workflows/preview".to_owned(),
        )
    } else {
        (
            if error.is_empty() { status } else { error },
            true,
            format!("POST {retry_path}"),
        )
    };

    let mut rec = json!({
        "reason": reason,
        "retrySafe": retry_safe,
        "nextAction": next_action,
        "retryPath": retry_path,
        "completedStepsPreserved": completed_preserved,
        "affectedDependents": affected_dependents,
    });
    if !blocked_by.is_empty() {
        rec["blockedBy"] = json!(blocked_by);
    }
    rec
}

fn reset_step(s: &mut Value) {
    s["status"] = json!("pending");
    s["attempts"] = json!(0);
    s["_retries"] = json!(0);
    s["startedAt"] = Value::Null;
    s["finishedAt"] = Value::Null;
    s["attemptTimes"] = json!([]);
    s["taskIds"] = json!([]);
    s["_current"] = json!([]);
    s["_outputDeps"] = json!([]);
    s["output"] = Value::Null;
    s["error"] = Value::Null;
    s["errorDetail"] = Value::Null;
    s["waitReason"] = Value::Null;
    s["waitDetail"] = Value::Null;
    s["lastProgress"] = Value::Null;
    s["resources"] = Value::Null;
    s["timings"] = Value::Null;
    s["usage"] = Value::Null;
}

fn reset_step_and_dependents(v: &mut Value, step_id: &str) {
    v["status"] = json!("queued");
    v["finishedAt"] = Value::Null;
    v["error"] = Value::Null;
    v["_cancel"] = json!(false);
    let targets: HashSet<String> = {
        let steps = v["steps"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let mut set: HashSet<String> = downstream_dependents(steps, step_id).into_iter().collect();
        set.insert(step_id.to_owned());
        set
    };
    if let Some(steps) = v["steps"].as_array_mut() {
        for s in steps {
            let sid = s["id"].as_str().unwrap_or("");
            if targets.contains(sid) && s["status"] != "completed" {
                reset_step(s);
            }
        }
    }
}

fn public(v: &Value, detail: bool, summary: bool) -> Value {
    let wf_id = v["id"].as_str().unwrap_or("");
    let raw_steps = v["steps"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut out = json!({"id":v["id"],"name":v.get("name").filter(|x| !x.is_null()).cloned().unwrap_or(json!("workflow")),"status":v["status"],"sessionId":v["sessionId"],"createdAt":v["createdAt"],"startedAt":v["startedAt"],"finishedAt":v["finishedAt"]});
    if !v["error"].is_null() {
        out["error"] = v["error"].clone();
    }
    if !v["maxPressure"].is_null() {
        out["maxPressure"] = v["maxPressure"].clone();
    }
    let steps: Vec<Value> = raw_steps.iter().map(|s| {
        let status = s["status"].as_str().unwrap_or("pending");
        let mut x = json!({"id":s["id"],"agentId":s["agentId"],"needs":s.get("needs").cloned().unwrap_or(json!([])),"needsPolicy":s["needsPolicy"],"status":if status == "ready" { json!("pending") } else { s["status"].clone() },"attempts":s["attempts"],"startedAt":s["startedAt"],"finishedAt":s["finishedAt"]});
        if !s["error"].is_null() { x["error"] = s["error"].clone(); }
        if !s["waitReason"].is_null() { x["waitReason"] = s["waitReason"].clone(); }
        if !s["waitDetail"].is_null() { x["waitDetail"] = s["waitDetail"].clone(); }
        if summary { let output = s["output"].as_str().unwrap_or(""); let line = output.lines().next(); x["outputChars"] = json!(output.chars().count()); x["firstLine"] = line.map(|l| if l.chars().count() > 200 { format!("{}…",l.chars().take(199).collect::<String>()) } else { l.to_string() }).map_or(Value::Null, |l| json!(l)); x["attemptTimes"] = s["attemptTimes"].clone(); }
        else if detail { for key in ["taskIds","attemptTimes","output","errorDetail","lastProgress","resources","timings","usage"] { if !s[key].is_null() { x[key] = s[key].clone(); } } }
        if detail && matches!(status, "failed" | "skipped" | "cancelled") {
            x["recovery"] = step_recovery(wf_id, s, raw_steps);
        }
        x
    }).collect();
    out["steps"] = json!(steps);
    if detail && raw_steps.iter().any(|s| !s["timings"].is_null() || !s["usage"].is_null()) {
        let mut total_queue_ms: u64 = 0;
        let mut total_runtime_ms: u64 = 0;
        let mut has_queue = false;
        let mut has_runtime = false;
        let mut in_tok: u64 = 0;
        let mut out_tok: u64 = 0;
        let mut tot_tok: u64 = 0;
        let mut cost_usd: f64 = 0.0;
        let mut has_cost = false;
        let mut steps_with_usage: usize = 0;
        let mut steps_without_usage: usize = 0;
        for s in raw_steps {
            if let Some(q) = s["timings"]["queueMs"].as_u64() {
                total_queue_ms = total_queue_ms.saturating_add(q);
                has_queue = true;
            }
            if let Some(r) = s["timings"]["runtimeMs"].as_u64() {
                total_runtime_ms = total_runtime_ms.saturating_add(r);
                has_runtime = true;
            }
            if s["usage"]["available"] == true {
                steps_with_usage += 1;
                in_tok = in_tok.saturating_add(s["usage"]["inputTokens"].as_u64().unwrap_or(0));
                out_tok = out_tok.saturating_add(s["usage"]["outputTokens"].as_u64().unwrap_or(0));
                tot_tok = tot_tok.saturating_add(s["usage"]["totalTokens"].as_u64().unwrap_or(0));
                if let Some(c) = s["usage"]["costUsd"].as_f64() {
                    cost_usd += c;
                    has_cost = true;
                }
            } else if !s["usage"].is_null() {
                steps_without_usage += 1;
            }
        }
        let mut usage_summary = if steps_with_usage > 0 {
            json!({
                "available": true,
                "inputTokens": in_tok,
                "outputTokens": out_tok,
                "totalTokens": tot_tok,
                "stepsWithUsage": steps_with_usage,
                "stepsWithoutUsage": steps_without_usage,
            })
        } else {
            json!({
                "available": false,
                "reason": "provider_usage_unavailable",
                "stepsWithUsage": 0,
                "stepsWithoutUsage": steps_without_usage,
            })
        };
        if has_cost {
            usage_summary["costUsd"] = json!(cost_usd);
        }
        out["summary"] = json!({
            "queueMs": if has_queue { json!(total_queue_ms) } else { Value::Null },
            "runtimeMs": if has_runtime { json!(total_runtime_ms) } else { Value::Null },
            "usage": usage_summary,
        });
    }
    if detail && matches!(v["status"].as_str(), Some("failed" | "cancelled")) {
        let failed_steps: Vec<String> = raw_steps
            .iter()
            .filter(|s| s["status"] == "failed")
            .filter_map(|s| s["id"].as_str().map(str::to_owned))
            .collect();
        let skipped_steps: Vec<String> = raw_steps
            .iter()
            .filter(|s| s["status"] == "skipped")
            .filter_map(|s| s["id"].as_str().map(str::to_owned))
            .collect();
        let completed_preserved = raw_steps.iter().filter(|s| s["status"] == "completed").count();
        let resume_path = format!("/v1/workflows/{wf_id}/resume");
        let next_action = failed_steps
            .first()
            .map(|sid| format!("POST /v1/workflows/{wf_id}/steps/{sid}/retry"))
            .unwrap_or_else(|| format!("POST {resume_path}"));
        out["recovery"] = json!({
            "failedSteps": failed_steps,
            "skippedSteps": skipped_steps,
            "completedStepsPreserved": completed_preserved,
            "resumePath": resume_path,
            "nextAction": next_action,
        });
    }
    out
}
fn read_all() -> Result<(), String> {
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
    let source = dir().parent().unwrap().join("workflows");
    match std::fs::read_dir(source) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(|e| e.to_string())?;
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                    continue;
                }
                let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if !valid_id(id) || load(id).is_some() {
                    continue;
                }
                if let Some(v) = python_history(id)? {
                    runs()
                        .lock()
                        .unwrap()
                        .insert(id.to_string(), Arc::new(Mutex::new(v)));
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.to_string()),
    }
    Ok(())
}
pub fn active_count() -> usize {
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
                s["_outputDeps"] = json!([]);
                s["output"] = Value::Null;
                s["error"] = Value::Null;
                s["errorDetail"] = Value::Null;
                s["waitReason"] = Value::Null;
                s["waitDetail"] = Value::Null;
                s["lastProgress"] = Value::Null;
                s["resources"] = Value::Null;
                s["timings"] = Value::Null;
                s["usage"] = Value::Null;
            }
        }
    }
}
fn preview_workflow(engine: &Arc<crate::engine::Engine>, body: &Value) -> (u16, Value) {
    if let Err(e) = crate::workflow_spec::validate(body) {
        return (400, err("invalid_request", &e));
    }
    let steps = body["steps"].as_array().unwrap();
    let pressure_snap = crate::pressure::snapshot();
    let pressure_refusal = crate::pressure::should_refuse(&pressure_snap);
    let mut step_previews = Vec::with_capacity(steps.len());
    let mut blocked_steps: Vec<String> = Vec::new();
    let mut external_transfers: Vec<String> = Vec::new();
    let mut all_unknowns: Vec<String> = Vec::new();

    for (position, step) in steps.iter().enumerate() {
        let mut step_clone = step.clone();
        if let Err((code, message)) = crate::workflow_spec::step_fields(&mut step_clone, position) {
            return (400, err(code, &message));
        }
        let step_id = step["id"].as_str().unwrap_or("").to_owned();
        let agent_id = step["agentId"].as_str().unwrap_or("").to_owned();
        let raw_input = step["input"].as_str().unwrap_or("");
        let input_dynamic = raw_input.contains("{{");
        let foreach_count = step["foreach"].as_array().map_or(1, Vec::len);

        let mut task_body = json!({"agentId": agent_id, "input": raw_input});
        for key in ["cwd", "options", "readOnly", "timeoutMs"] {
            if let Some(v) = step.get(key).filter(|v| !v.is_null()) {
                task_body[key] = v.clone();
            }
        }
        let (st, pv) = crate::engine::preview_task(engine, &task_body, &None);
        if st == 404 {
            blocked_steps.push(step_id.clone());
            step_previews.push(json!({
                "stepId": step_id,
                "agentId": agent_id,
                "needs": step.get("needs").cloned().unwrap_or(json!([])),
                "foreachCount": foreach_count,
                "inputDynamic": input_dynamic,
                "canRun": false,
                "refusal": {
                    "code": "unknown_agent",
                    "message": format!("Step {step_id} names an agent that is not registered: {agent_id}")
                },
                "unknowns": ["agent"],
            }));
            if !all_unknowns.iter().any(|u| u == "agent") {
                all_unknowns.push("agent".to_owned());
            }
            continue;
        }
        let step_can_run = pv["canRun"] == true;
        if !step_can_run {
            blocked_steps.push(step_id.clone());
        }
        if pv["outbound"]["externalTransfer"] == true {
            external_transfers.push(step_id.clone());
        }
        let mut step_unknowns: Vec<String> = pv["unknowns"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        if input_dynamic && !step_unknowns.iter().any(|u| u == "templateExpandedSize") {
            step_unknowns.push("templateExpandedSize".to_owned());
        }
        for u in &step_unknowns {
            if !all_unknowns.iter().any(|x| x == u) {
                all_unknowns.push(u.clone());
            }
        }
        let mut entry = json!({
            "stepId": step_id,
            "agentId": agent_id,
            "needs": step.get("needs").cloned().unwrap_or(json!([])),
            "foreachCount": foreach_count,
            "inputDynamic": input_dynamic,
            "canRun": step_can_run,
            "adapter": pv["adapter"],
            "identity": pv["identity"],
            "actualBytes": pv["actualBytes"],
            "allowedBytes": pv["allowedBytes"],
            "overBy": pv["overBy"],
            "restrictions": pv["restrictions"],
            "outbound": pv["outbound"],
            "delivery": pv["delivery"],
            "supportedAlternatives": pv["supportedAlternatives"],
            "unknowns": step_unknowns,
        });
        if !pv["refusal"].is_null() {
            entry["refusal"] = pv["refusal"].clone();
        }
        step_previews.push(entry);
    }

    let can_run = blocked_steps.is_empty() && pressure_refusal.is_none();
    (
        200,
        json!({
            "canRun": can_run,
            "previewOnly": true,
            "name": body.get("name").filter(|v| !v.is_null()).cloned().unwrap_or(json!("workflow")),
            "stepCount": steps.len(),
            "blockedSteps": blocked_steps,
            "externalTransfers": external_transfers,
            "unknowns": all_unknowns,
            "pressure": {
                "verdict": pressure_snap["verdict"],
                "admitBelow": pressure_snap["admitBelow"],
                "maxPressure": body.get("maxPressure").cloned().unwrap_or(Value::Null),
                "wouldWait": body["maxPressure"].as_str().is_some_and(|mp| crate::pressure::exceeds_threshold(&pressure_snap, mp)),
                "wouldRefuse": pressure_refusal.is_some(),
                "refusal": pressure_refusal,
            },
            "steps": step_previews,
        }),
    )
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
        // As src/workflows.py compares replays: the real directory, no null cwd or options,
        // and no readOnly when false.
        let mut body = body.clone();
        for (position, s) in body["steps"].as_array_mut().unwrap().iter_mut().enumerate() {
            let Some(agent) = agents["agents"]
                .as_array()
                .and_then(|a| a.iter().find(|x| x["id"] == s["agentId"]))
            else {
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
            };
            if let Err((code, message)) = crate::workflow_spec::step_fields(s, position) {
                return (400, err(code, &message));
            }
            if !s["cwd"].is_null() {
                match crate::engine::resolve_cwd(agent, &s["cwd"]) {
                    Ok(cwd) => s["cwd"] = json!(cwd),
                    Err((status, mut refusal)) => {
                        let id = s["id"].as_str().unwrap_or("");
                        let message = refusal["message"].as_str().unwrap_or("");
                        refusal["message"] = json!(match refusal["error"].as_str() {
                            Some("cwd_not_allowed") => format!(
                                "Step {id}: cwd is not inside an allowed root for agent {}",
                                s["agentId"].as_str().unwrap_or("")
                            ),
                            _ => format!("Step {id}: {message}"),
                        });
                        return (status, refusal);
                    }
                }
            }
            let fields = s.as_object_mut().unwrap();
            fields.retain(|key, v| match key.as_str() {
                "cwd" | "options" => !v.is_null(),
                "readOnly" => *v != false,
                _ => true,
            });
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
                                if saved["_requested_spec"] != body {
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
        if let Some(refusal) = crate::pressure::should_refuse(&crate::pressure::snapshot()) {
            return (503, refusal);
        }
        if active_count() >= MAX_ACTIVE {
            return (503, json!({"error":"workflow_capacity_reached"}));
        }
        let id = {
            let candidate = format!("wf-{}", uuid::Uuid::new_v4().simple());
            let native = dir().join(format!("{candidate}.json"));
            let legacy = dir()
                .parent()
                .unwrap()
                .join("workflows")
                .join(format!("{candidate}.jsonl"));
            // A failed metadata lookup other than absence is not safe to overwrite.
            let absent = |path| matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
            if !absent(native) || !absent(legacy) || runs().lock().unwrap().contains_key(&candidate)
            {
                return (
                    500,
                    err(
                        "persistence_error",
                        "Workflow ID collision or inaccessible history; retry the request",
                    ),
                );
            }
            candidate
        };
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
        if let Err(e) = read_all() {
            return (500, err("python_workflow_import_error", &e));
        }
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
    // Ahead of the id routes, which would read "preview" as a run id.
    if path == "/v1/workflows/preview" {
        return if method == "POST" {
            preview_workflow(engine, body)
        } else {
            (405, json!({"error":"method_not_allowed"}))
        };
    }
    // Ahead of the id routes, which would read "events" as a run id.
    if path == "/v1/workflows/events" {
        return if method == "GET" {
            crate::workflow_events::route(query)
        } else {
            (405, json!({"error":"method_not_allowed"}))
        };
    }
    let Some(id) = path.strip_prefix("/v1/workflows/") else {
        return (404, err("not_found", "Workflow not found"));
    };
    if let Some((wf_id, step_rest)) = id.split_once("/steps/") {
        let Some(step_id) = step_rest.strip_suffix("/retry") else {
            return (404, err("not_found", "Workflow step route not found"));
        };
        if step_id.is_empty() || step_id.contains('/') {
            return (404, err("not_found", "Step not found"));
        }
        if method != "POST" {
            return (405, json!({"error":"method_not_allowed"}));
        }
        let run = match load(wf_id) {
            Some(run) => run,
            None => match python_history(wf_id) {
                Ok(Some(v)) => {
                    let run = Arc::new(Mutex::new(v));
                    runs().lock().unwrap().insert(wf_id.to_string(), run.clone());
                    run
                }
                Ok(None) => return (404, err("not_found", "Workflow not found")),
                Err(e) => return (500, err("python_workflow_import_error", &e)),
            },
        };
        if run.lock().unwrap()["_python_history"] == true {
            return (
                409,
                err(
                    "python_workflow_read_only",
                    "Python workflow history cannot be resumed or changed by the native relay",
                ),
            );
        }
        let _admission = ADMISSION.lock().unwrap();
        if live().lock().unwrap().contains(wf_id) {
            return (
                409,
                err(
                    "workflow_active",
                    "The workflow is still running; cancel it before retrying a step",
                ),
            );
        }
        let v = run.lock().unwrap();
        if ["queued", "running"].contains(&v["status"].as_str().unwrap_or("")) {
            return (
                409,
                err(
                    "workflow_active",
                    "The workflow is still running; cancel it before retrying a step",
                ),
            );
        }
        let step_info = v["steps"]
            .as_array()
            .and_then(|steps| steps.iter().find(|s| s["id"] == step_id))
            .map(|s| {
                (
                    s["status"].as_str().unwrap_or("").to_owned(),
                    s["needsPolicy"] == "any",
                    s["needs"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>(),
                )
            });
        let Some((step_status, any_policy, needs)) = step_info else {
            return (404, err("not_found", "Step not found"));
        };
        if step_status == "completed" {
            return (
                409,
                err(
                    "step_already_completed",
                    "Step is already completed and does not need retry",
                ),
            );
        }
        let dep_statuses: Vec<(&str, &str)> = needs
            .iter()
            .filter_map(|dep_id| {
                v["steps"]
                    .as_array()
                    .and_then(|steps| steps.iter().find(|s| s["id"] == dep_id.as_str()))
                    .map(|s| (dep_id.as_str(), s["status"].as_str().unwrap_or("")))
            })
            .collect();
        let deps_satisfied = if any_policy {
            dep_statuses.iter().any(|(_, st)| *st == "completed")
        } else {
            dep_statuses.iter().all(|(_, st)| *st == "completed")
        };
        if !needs.is_empty() && !deps_satisfied {
            let dep = dep_statuses
                .iter()
                .find(|(_, st)| *st != "completed")
                .map(|(id, _)| *id)
                .unwrap_or("upstream");
            return (
                409,
                err(
                    "dependency_not_completed",
                    &format!(
                        "Step {step_id} depends on unfinished step {dep}; retry {dep} first or resume the workflow"
                    ),
                ),
            );
        }
        drop(v);
        if let Some(refusal) = crate::pressure::should_refuse(&crate::pressure::snapshot()) {
            return (503, refusal);
        }
        if active_count() >= MAX_ACTIVE {
            return (503, json!({"error":"workflow_capacity_reached"}));
        }
        let mut v = run.lock().unwrap();
        reset_step_and_dependents(&mut v, step_id);
        if let Err(e) = persist(&v) {
            return (500, err("persistence_error", &e));
        }
        let response = public(&v, true, false);
        drop(v);
        spawn(engine.clone(), run.clone(), wf_id.to_string());
        return (202, response);
    }
    let resume = id.ends_with("/resume");
    if resume && method != "POST" {
        return (404, err("not_found", "Workflow not found"));
    }
    let id = id.strip_suffix("/resume").unwrap_or(id);
    let id = id.strip_suffix("/wait").unwrap_or(id);
    let run = match load(id) {
        Some(run) => run,
        None => match python_history(id) {
            Ok(Some(v)) => {
                let run = Arc::new(Mutex::new(v));
                runs().lock().unwrap().insert(id.to_string(), run.clone());
                run
            }
            Ok(None) => return (404, err("not_found", "Workflow not found")),
            Err(e) => return (500, err("python_workflow_import_error", &e)),
        },
    };
    if run.lock().unwrap()["_python_history"] == true && (resume || method == "DELETE") {
        return (
            409,
            err(
                "python_workflow_read_only",
                "Python workflow history cannot be resumed or changed by the native relay",
            ),
        );
    }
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
        if active_count() >= MAX_ACTIVE {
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
        let max_wait = crate::engine::max_wait_ms();
        if let Some(wait) = query.get("waitMs") {
            if !wait
                .parse::<u64>()
                .is_ok_and(|n| (1..=max_wait).contains(&n))
            {
                let message = format!("waitMs must be an integer from 1 to {max_wait}; GET /v1/tasks/:id?waitMs= waits on an existing task");
                return (400, err("invalid_wait", &message));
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
                        .min(max_wait),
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

pub fn kill_all(reason: &str) -> Vec<Value> {
    let mut killed = Vec::new();
    let snapshot: Vec<(String, Run)> = runs()
        .lock()
        .unwrap()
        .iter()
        .map(|(id, run)| (id.clone(), run.clone()))
        .collect();
    for (id, run) in snapshot {
        let mut v = run.lock().unwrap();
        if ["completed", "failed", "cancelled"].contains(&v["status"].as_str().unwrap_or("")) {
            continue;
        }
        v["_cancel"] = json!(true);
        v["status"] = json!("cancelled");
        v["error"] = json!(reason);
        let _ = persist(&v);
        killed.push(json!(id));
    }
    killed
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
