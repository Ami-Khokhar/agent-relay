use crate::project_folders::{Joined, Place};
use sha2::{Digest, Sha256};
use serde_json::{json, Value};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap, HashMap, HashSet, VecDeque},
    sync::{
        atomic::AtomicBool,
        Arc, Condvar, Mutex, RwLock,
    },
    time::{Duration, Instant},
};

mod task_state;
use task_state::TaskData;

#[derive(Clone, Copy)]
pub struct TeamContext<'a> {
    pub run: &'a str,
    pub participant: &'a str,
    pub assignment: &'a str,
    pub attempt: &'a str,
    pub cwd: Option<&'a std::path::Path>,
    pub source_repo: Option<&'a std::path::Path>,
    pub role: Option<&'a Value>,
}

#[derive(Clone, Copy)]
enum RouteContext<'a> {
    Public,
    Workflow(&'a str, &'a str),
    Team(TeamContext<'a>),
}

/// What a team attempt was admitted with. Its prompt says so already, so a reload cannot change it.
struct TeamAdmission {
    role: Value,
    channel: bool,
}

struct Task {
    data: TaskData,
    request: Value,
    team: Option<TeamAdmission>,
    cancel: Arc<AtomicBool>,
    token: Option<String>,
    active: bool,
    pid: Option<u32>,
    /// Launched over HTTP. A reload can change the registry entry while the task runs.
    http: bool,
    team_revoked: bool,
    delegator: String,
    policy: Option<Value>,
    workspace: Option<String>,
    session_scope: Option<String>,
    stored_children: Vec<String>,
}
struct State {
    tasks: HashMap<String, Task>,
    queue: VecDeque<String>,
    active: usize,
    reserved: HashSet<String>,
}
pub struct Engine {
    pub(crate) update_gate: crate::update_gate::Gate,
    /// Swapped whole by a reload; a caller keeps the snapshot it took.
    agents: RwLock<Arc<Vec<Value>>>,
    pub(crate) journal: crate::journal::Journal,
    state: Mutex<State>,
    changed: Condvar,
    max_active: usize,
    team_writer: std::sync::mpsc::Sender<TeamWrite>,
    pub(crate) state_dir: std::path::PathBuf,
    pub(crate) intake: crate::intake_queue::IntakeQueue,
    intake_drain_lock: Mutex<()>,
    readiness: crate::readiness::Readiness,
    output_store: Arc<crate::output_store::OutputStore>,
    pub(crate) projects: crate::project_folders::ProjectFolders,
}
/// Keeps a session idle while a resume is dispatched into it. Its tasks are admitted
/// but stay queued, so no lock is held across the adapter call and other sessions run.
pub(crate) struct SessionReservation {
    engine: Arc<Engine>,
    session: String,
}
impl Drop for SessionReservation {
    fn drop(&mut self) {
        let mut s = self.engine.state.lock().unwrap_or_else(|e| e.into_inner());
        s.reserved.remove(&self.session);
        self.engine.drain(&mut s);
    }
}
enum TeamWrite {
    Transition(Value),
    Flush(String, std::sync::mpsc::Sender<()>),
}
struct PendingTeamWrite {
    message: TeamWrite,
    retry_at: Instant,
    delay: Duration,
}
fn team_writer(state: std::path::PathBuf) -> std::sync::mpsc::Sender<TeamWrite> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut pending: HashMap<String, VecDeque<PendingTeamWrite>> = HashMap::new();
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(message) => {
                    let id = match &message {
                        TeamWrite::Transition(task) => {
                            task["attemptId"].as_str().unwrap_or("").to_owned()
                        }
                        TeamWrite::Flush(id, _) => id.clone(),
                    };
                    pending.entry(id).or_default().push_back(PendingTeamWrite {
                        message,
                        retry_at: Instant::now(),
                        delay: Duration::from_secs(1),
                    });
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) if pending.is_empty() => break,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(Duration::from_millis(100))
                }
                Err(_) => {}
            }
            pending.retain(|attempt, queue| {
                let Some(item) = queue.front_mut() else {
                    return false;
                };
                if item.retry_at > Instant::now() {
                    return true;
                }
                let result = match &item.message {
                    TeamWrite::Flush(_, done) => {
                        let _ = done.send(());
                        Ok(())
                    }
                    TeamWrite::Transition(task) => persist_team_task(&state, task),
                };
                match result {
                    Ok(()) => {
                        queue.pop_front();
                    }
                    Err(e) => {
                        log!("failed to persist team attempt {attempt}; retrying: {e}");
                        item.retry_at = Instant::now() + item.delay;
                        item.delay = (item.delay * 2).min(Duration::from_secs(30));
                    }
                }
                !queue.is_empty()
            });
        }
    });
    tx
}
fn persist_team_task(state: &std::path::Path, task: &Value) -> Result<(), String> {
    let (Some(run), Some(attempt), Some(id), Some(status)) = (
        task["teamId"].as_str(),
        task["attemptId"].as_str(),
        task["id"].as_str(),
        task["status"].as_str(),
    ) else {
        return Err("team transition missing identity or status".into());
    };
    let result = if matches!(status, "queued" | "running") {
        None
    } else {
        let mut result = serde_json::Map::new();
        for key in ["output", "error", "outputTruncated", "outputObjectId", "finishedAt"] {
            if let Some(v) = task.get(key) {
                result.insert(key.to_owned(), v.clone());
            }
        }
        result.insert("task_status".to_owned(), json!(status));
        Some(Value::Object(result))
    };
    crate::team_dispatch::persist_with_timeout(
        state,
        run,
        attempt,
        Some(id),
        status,
        result.as_ref(),
        Duration::from_millis(100),
    )
}
fn limit(name: &str, legacy: &str, default: u64) -> u64 {
    std::env::var(name)
        .or_else(|_| std::env::var(legacy))
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
pub(crate) fn max_wait_setting() -> Result<u64, String> {
    let names = ["AGENT_RELAY_MAX_WAIT_MS", "A2A_RELAY_MAX_WAIT_MS"];
    let Some(raw) = crate::client::env_first(&names) else {
        return Ok(600_000);
    };
    let wait = raw.trim().parse().ok().filter(|n| *n > 0);
    wait.ok_or_else(|| format!("{} must be a positive integer", names[0]))
}
/// The longest wait one request may ask for. The daemon checks the setting before it serves.
pub(crate) fn max_wait_ms() -> u64 {
    max_wait_setting().unwrap_or(600_000)
}
pub(crate) fn invalid_wait() -> (u16, Value) {
    let message = format!("waitMs must be an integer from 1 to {}; GET /v1/tasks/:id?waitMs= waits on an existing task", max_wait_ms());
    (400, json!({"error":"invalid_wait","message":message}))
}
pub(crate) fn max_command_input() -> u64 {
    limit(
        "AGENT_RELAY_MAX_COMMAND_INPUT_BYTES",
        "A2A_RELAY_MAX_COMMAND_INPUT_BYTES",
        65536,
    )
    .max(1)
}
fn max_timeout() -> u64 {
    limit("AGENT_RELAY_MAX_TIMEOUT_MS", "A2A_RELAY_MAX_TIMEOUT_MS", 0)
}
fn max_stored_tasks() -> u64 {
    limit("AGENT_RELAY_MAX_TASKS", "A2A_RELAY_MAX_TASKS", 1000).max(1)
}
fn max_depth() -> u64 {
    limit(
        "AGENT_RELAY_MAX_DELEGATION_DEPTH",
        "A2A_RELAY_MAX_DELEGATION_DEPTH",
        2,
    )
}
fn max_tasks() -> u64 {
    limit(
        "AGENT_RELAY_MAX_DELEGATED_TASKS",
        "A2A_RELAY_MAX_DELEGATED_TASKS",
        20,
    )
    .max(1)
}
fn cap_policy(policy: &mut Value) {
    for (key, name, legacy) in [
        (
            "concurrency",
            "AGENT_RELAY_MAX_ACTIVE",
            "A2A_RELAY_MAX_ACTIVE",
        ),
        (
            "maxTasks",
            "AGENT_RELAY_MAX_DELEGATED_TASKS",
            "A2A_RELAY_MAX_DELEGATED_TASKS",
        ),
        (
            "maxDepth",
            "AGENT_RELAY_MAX_DELEGATION_DEPTH",
            "A2A_RELAY_MAX_DELEGATION_DEPTH",
        ),
        (
            "timeoutMs",
            "AGENT_RELAY_MAX_TIMEOUT_MS",
            "A2A_RELAY_MAX_TIMEOUT_MS",
        ),
    ] {
        if let Ok(raw) = std::env::var(name).or_else(|_| std::env::var(legacy)) {
            if let (Ok(cap), Some(n)) = (raw.parse::<u64>(), policy[key].as_u64()) {
                if key != "timeoutMs" || cap > 0 {
                    policy[key] = json!(n.min(cap));
                }
            }
        }
    }
}
fn make_room(s: &mut State, capacity: usize) -> bool {
    if s.tasks.len() < capacity {
        return true;
    }
    let mut trees: HashMap<&str, (bool, usize, Option<&str>)> = HashMap::new();
    for task in s.tasks.values() {
        if let Some(root) = task.data["rootTaskId"].as_str() {
            let (ended, size, last) = trees.entry(root).or_insert((true, 0, None));
            *ended &= terminal(&task.data) && !task.active;
            *size += 1;
            *last = (*last).max(task.data["finishedAt"].as_str());
        }
    }
    let mut oldest: BinaryHeap<_> = trees
        .into_iter()
        .filter(|(_, (ended, _, _))| *ended)
        .map(|(root, (_, size, last))| Reverse((last, root, size)))
        .collect();
    let mut left = s.tasks.len();
    let mut dropped = HashSet::new();
    while left >= capacity {
        let Some(Reverse((_, root, size))) = oldest.pop() else { break };
        left -= size;
        dropped.insert(root.to_owned());
    }
    let kept = |t: &Task| t.data["rootTaskId"].as_str().is_none_or(|root| !dropped.contains(root));
    s.tasks.retain(|_, t| kept(t));
    s.queue.retain(|id| s.tasks.contains_key(id));
    left < capacity
}
pub(crate) fn read_only_refusal(agent: &Value) -> Option<String> {
    let id = agent["id"].as_str().unwrap_or("");
    if !agent["readOnly"].is_object() {
        return Some(format!("agent {id} has no readOnly profile, so it cannot promise a read-only run (GET /v1/agents shows which agents support readOnly)"));
    }
    (agent["readOnly"]["sandbox"] == true && !crate::sandbox::available()).then(|| format!("agent {id} runs read-only tasks under sandbox-exec, which is available on macOS only"))
}
/// Why a sandboxed read-only task has no tree to protect.
pub(crate) fn cwd_required(agent: &Value, task_cwd: Option<&str>) -> Option<String> {
    let id = agent["id"].as_str().unwrap_or("");
    let cwd = task_cwd.filter(|c| !c.is_empty()).or_else(|| agent["cwd"].as_str());
    (agent["readOnly"]["sandbox"] == true && cwd.is_none_or(str::is_empty)).then(|| format!("agent {id} runs read-only tasks in a sandbox that protects the task's cwd; pass cwd, or set cwd on the agent"))
}
/// A team's channel opens the relay port, so the owner token must not be readable beside it.
pub(crate) fn team_token_refusal(agent: &Value) -> Option<String> {
    (agent["communication"] != "none"
        && agent["readOnly"]["sandbox"] == true
        && crate::sandbox::available()
        && crate::sandbox::owner_token_in_environment())
    .then(|| "The relay process has AGENT_RELAY_TOKEN or A2A_RELAY_TOKEN in its environment, so a sandboxed read-only team task could read the owner token now that the relay port is reachable. Start the relay with that variable unset and a token file, then retry.".to_owned())
}
pub(crate) const MAX_INPUT_REFERENCES: usize = 32;
/// Hard ceiling on a reference manifest's own size is the adapter limit
/// itself; each line is fixed-format with UUID-width ids.
pub(crate) fn manifest_for_bindings(bindings: &Value) -> String {
    let Some(arr) = bindings.as_array().filter(|a| !a.is_empty()) else { return String::new() };
    let mut out = String::from("\n\n[relay:granted-input-references]\n");
    for b in arr {
        out.push_str(&format!(
            "refId={} version={} byteLen={} truncated={} contentType={}\n",
            b["refId"].as_str().unwrap_or(""),
            b["version"].as_str().unwrap_or(""),
            b["byteLen"].as_u64().unwrap_or(0),
            b["truncated"].as_bool().unwrap_or(false),
            b["contentType"].as_str().unwrap_or(""),
        ));
    }
    out.push_str("Read each granted reference with inspect/read pages using your worker token before answering.\n[/relay:granted-input-references]");
    out
}
fn input_alternatives(agent: &Value, has_refs: bool) -> Value {
    let kind = agent["type"].as_str().unwrap_or("command");
    if kind == "http" {
        json!([{"kind":"inline","description":"send the full input inline in the request body to the HTTP adapter (external transfer)"}])
    } else if has_refs {
        json!([{"kind":"inline","description":"send the full text inline as input"},{"kind":"inputReferences","description":"shorten the input and pass selected reports as inputReferences"}])
    } else {
        json!([{"kind":"inputReferences","description":"store the large reports as task outputs, create references to them, and submit a short input with inputReferences (pages are read by the worker, never copied into the prompt)"},{"kind":"inline","description":"send the full text inline if it fits the adapter limit"}])
    }
}
fn overflow_body(error: &str, message: Option<String>, agent: &Value, size: usize, max: usize, has_refs: bool) -> Value {
    let mut v = json!({"error":error,
        "actualBytes": size, "allowedBytes": max, "overBy": size.saturating_sub(max),
        "limit": "AGENT_RELAY_MAX_COMMAND_INPUT_BYTES", "limitEnv": "AGENT_RELAY_MAX_COMMAND_INPUT_BYTES",
        "supportedAlternatives": input_alternatives(agent, has_refs)});
    if let Some(m) = message { v["message"] = json!(m); }
    v
}
/// The relay-generated reference manifest counts toward the actual encoded
/// input whenever bindings are present (dispatch) or preview bindings were
/// injected (admission). Fixed-width UUID ids keep preview == admission.
fn input_overflow(agent: &Value, role: Option<&Value>, body: &Value) -> Option<(u16, Value)> {
    let id = agent["id"].as_str().unwrap_or("");
    if agent["type"] != "command" {
        // References are never offered to HTTP adapters (no worker credential).
        if agent["type"] == "http" && body.get("inputReferenceBindings").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) {
            return Some((400, json!({"error":"input_references_unsupported_adapter","message":"HTTP adapters cannot receive input references: they hold no worker credential. Send the text inline, accepting the external transfer, or choose a local command/stdio agent."})));
        }
        return None;
    }
    let max = max_command_input() as usize;
    let input = body["input"].as_str()?;
    let manifest = body.get("inputReferenceBindings").map(manifest_for_bindings).unwrap_or_default();
    let has_refs = !manifest.is_empty();
    let full = format!("{input}{manifest}");
    let size = crate::adapter::composed_input(role, &full).len();
    if size <= max { return None; }
    if role.is_some() {
        let role_v = role.unwrap();
        let id_role = role_v["id"].as_str().unwrap_or("");
        let prompt = size - full.len();
        Some((413, overflow_body("role_input_too_large", Some(format!("agent {id} carries role {id_role} and takes its input on its command line: {prompt} bytes of instructions plus this input need {size} bytes, over AGENT_RELAY_MAX_COMMAND_INPUT_BYTES ({max})")), agent, size, max, has_refs)))
    } else {
        Some((413, overflow_body("command_input_too_large", None, agent, size, max, has_refs)))
    }
}
fn adapter_input_limit(agent: &Value) -> Option<u64> {
    (agent["type"] == "command").then(|| max_command_input())
}
/// Actual encoded bytes the adapter receives: role-prepended composed input
/// plus the manifest. stdio wraps it in its JSON request (fixed-width dummy
/// ids so preview equals admission); http reports the composed length.
fn actual_encoded_bytes(agent: &Value, role: Option<&Value>, input: &str, manifest: &str) -> u64 {
    let composed = crate::adapter::composed_input(role, &format!("{input}{manifest}"));
    match agent["type"].as_str().unwrap_or("command") {
        "stdio" => {
            let dummy = "00000000-0000-0000-0000-000000000000";
            json!({"protocolVersion":"relay.adapter/v1","task":{"id":dummy,"sessionId":dummy,"input":composed,"timeoutMs":900000}}).to_string().len() as u64
        }
        _ => composed.len() as u64,
    }
}
type RefError = (u16, Value);
fn ref_error(code: &str, status: u16, message: &str) -> RefError {
    (status, json!({"error":code,"message":message}))
}
/// Validate `inputReferences`: count/format, adapter support, and caller
/// authorization (owner, delegator of own task, task/<own>, worker/<own>).
/// Returns preview bindings (source refIds; same fixed width as the consumer
/// refIds minted at admission, so manifest bytes match).
fn resolve_input_references(this: &Engine, body: &Value, agent: &Value, principals: &[crate::output_store::Principal]) -> Result<Vec<Value>, RefError> {
    let Some(raw) = body.get("inputReferences") else { return Ok(vec![]) };
    let Some(arr) = raw.as_array() else {
        return Err(ref_error("invalid_input_references", 400, "inputReferences must be an array of reference id strings"));
    };
    if arr.len() > MAX_INPUT_REFERENCES {
        return Err(ref_error("invalid_input_references", 400, &format!("inputReferences accepts at most {MAX_INPUT_REFERENCES} references")));
    }
    let mut seen = std::collections::HashSet::new();
    let mut ids: Vec<String> = Vec::new();
    for v in arr {
        let Some(id) = v.as_str().filter(|s| !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')) else {
            return Err(ref_error("invalid_input_references", 400, "each inputReference must be a reference id string of at most 128 characters"));
        };
        if !seen.insert(id.to_owned()) {
            return Err(ref_error("invalid_input_references", 400, "duplicate inputReference"));
        }
        ids.push(id.to_owned());
    }
    if ids.is_empty() { return Ok(vec![]); }
    if agent["type"] == "http" {
        return Err(ref_error("input_references_unsupported_adapter", 400, "HTTP adapters cannot receive input references: they hold no worker credential. Send the text inline, accepting the external transfer, or choose a local command/stdio agent."));
    }
    let store = this.output_store();
    let mut out = Vec::new();
    for id in &ids {
        let mut resolved = None;
        let mut saw_expired = false;
        let mut saw_forbidden = false;
        for pr in principals {
            match store.inspect(id, pr) {
                Ok(pair) => { resolved = Some(pair); break; }
                Err(e) => {
                    if e.starts_with("expired") { saw_expired = true; }
                    else if e.starts_with("forbidden") { saw_forbidden = true; }
                }
            }
        }
        let Some((r, m)) = resolved else {
            if saw_expired {
                return Err(ref_error("expired", 410, "an input reference has expired; create a fresh reference or submit without it"));
            } else if saw_forbidden {
                return Err(ref_error("forbidden", 403, "the caller is not authorized for an input reference"));
            } else {
                return Err(ref_error("not_found", 404, "an input reference was not found"));
            }
        };
        out.push(json!({
            "refId": id, "sourceRefId": id,
            "objectId": m.object_id, "version": m.object_id,
            "byteLen": m.byte_len, "truncated": m.truncated, "complete": !m.truncated,
            "contentType": m.content_type,
            "expiresAt": r.to_json(&m)["expiresAt"].clone(), "expiresAtMs": r.expires_at_ms,
            "pinned": r.pinned, "scopeKind": r.scope_kind, "scopeId": r.scope_id,
            "sha256": m.sha256,
        }));
    }
    Ok(out)
}
fn caller_principals(worker_id: &Option<String>) -> Vec<crate::output_store::Principal> {
    match worker_id {
        Some(id) => {
            let mut v = Vec::new();
            for kind in ["task", "worker"] {
                if let Ok(pr) = crate::output_store::Principal::new(kind, id) { v.push(pr); }
            }
            v
        }
        None => vec![crate::output_store::Principal::owner()],
    }
}
/// Mint independent consumer references bound to the exact immutable object
/// versions, scoped to the admitted task as worker. Source expiry/revocation
/// cannot break them; they are revoked on the task's terminal transition.
fn mint_consumer_references(this: &Engine, preview: &[Value], task_id: &str) -> Result<Vec<Value>, RefError> {
    let store = this.output_store();
    let mut out = Vec::new();
    for b in preview {
        let oid = b["objectId"].as_str().unwrap_or("");
        match store.create_consumer_reference(oid, task_id) {
            Ok(r) => {
                let mut nb = b.clone();
                nb["refId"] = json!(r.ref_id);
                nb["consumerRefId"] = json!(r.ref_id);
                nb["scopeKind"] = json!("worker");
                nb["scopeId"] = json!(task_id);
                out.push(nb);
            }
            Err(e) => {
                let _ = store.revoke_references_for_scope("worker", task_id);
                let status = if e.starts_with("expired") { 410 } else if e.starts_with("forbidden") { 403 } else if e.starts_with("not_found") { 404 } else { 400 };
                return Err((status, json!({"error": e.split(':').next().unwrap_or("invalid_request"), "message": e})));
            }
        }
    }
    Ok(out)
}
fn revoke_consumer_references(this: &Engine, task_id: &str) {
    let _ = this.output_store().revoke_references_for_scope("worker", task_id);
}
fn start_refusal(agent: &Value, cwd: Option<&str>) -> Option<Value> {
    let mut effective = agent.clone();
    if let Some(cwd) = cwd {
        effective["cwd"] = json!(cwd);
    }
    let launch = launchability(&effective);
    (launch["status"] == "blocked").then(|| json!({"error":"agent_not_launchable","message":launch["message"],"launchability":launch}))
}
/// POST /v1/tasks/preview: same validation as admission, zero launches.
pub(crate) fn preview_task(this: &Engine, body: &Value, worker_id: &Option<String>) -> RefError {
    // Returns (status, value); 200 with canRun=false for refusals that are
    // the caller's to fix by choosing another delivery or fixing restrictions.
    let Some(obj) = body.as_object() else { return (400, json!({"error":"invalid_request"})); };
    for k in obj.keys() {
        if !["agentId","input","inputReferences","readOnly","options","cwd","sessionId","requestId","timeoutMs","parentTaskId","notify","urgency"].contains(&k.as_str()) {
            return (400, json!({"error":"unknown_field","message":format!("Unknown request field: {k}")}));
        }
    }
    let Some(agent_id) = body["agentId"].as_str() else { return (404, json!({"error":"unknown_agent"})); };
    let agents = this.agents();
    let Some(agent) = agents.iter().find(|a| a["id"] == agent_id).cloned() else { return (404, json!({"error":"unknown_agent"})); };
    let input = body["input"].as_str().unwrap_or("");
    let role = agent.get("_role").cloned();
    let principals = caller_principals(worker_id);
    let (preview_bindings, ref_err) = match resolve_input_references(this, body, &agent, &principals) {
        Ok(b) => (b, None),
        Err(e) => (vec![], Some(e)),
    };
    let manifest = manifest_for_bindings(&json!(preview_bindings));
    let actual = actual_encoded_bytes(&agent, role.as_ref(), input, &manifest);
    let allowed = adapter_input_limit(&agent);
    let effective = crate::agent_view::effective(&agent);
    let kind = agent["type"].as_str().unwrap_or("command").to_owned();
    let limit_name = if kind == "command" { "AGENT_RELAY_MAX_COMMAND_INPUT_BYTES" } else { "" };
    let mut can_run = true;
    let mut refusal_v = Value::Null;
    let mut set_refusal = |code: Value, message: Value| {
        can_run = false;
        if refusal_v.is_null() {
            refusal_v = json!({"code": code, "message": message});
        }
    };
    if let Some((st, v)) = ref_err {
        // Authorization/expiry problems are hard errors, matching admission.
        if st == 410 || st == 403 {
            let mut v = v;
            v["canRun"] = json!(false);
            v["actualBytes"] = json!(actual);
            v["allowedBytes"] = allowed.map_or(Value::Null, |n| json!(n));
            v["overBy"] = json!(allowed.map_or(0, |n| actual.saturating_sub(n)));
            return (st, v);
        }
        set_refusal(v["error"].clone(), v["message"].clone());
        let _ = st;
    }
    if input.is_empty() {
        set_refusal(json!("input_required"), json!("input must be a non-empty string"));
    }
    // Restrictions: readOnly, cwd, options, launchability — checked identically to admission.
    let read_only_bad_type = body.get("readOnly").is_some_and(|v| !v.is_null() && !v.is_boolean());
    let read_only_requested = body["readOnly"] == true;
    if read_only_bad_type {
        set_refusal(json!("invalid_read_only"), json!("readOnly must be a boolean"));
    }
    let cwd_requested = body.get("cwd").filter(|v| !v.is_null());
    let mut cwd_resolved: Option<String> = None;
    let mut cwd_allowed = true;
    let mut cwd_reason: Option<String> = None;
    if let Some(req_cwd) = cwd_requested {
        match resolve_cwd(&agent, req_cwd) {
            Ok(resolved) => cwd_resolved = Some(resolved),
            Err((_, v)) => {
                cwd_allowed = false;
                let msg = v["message"].as_str().unwrap_or("cwd not allowed").to_owned();
                cwd_reason = Some(msg.clone());
                set_refusal(v["error"].clone(), json!(msg));
            }
        }
    }
    let read_only_supported = read_only_refusal(&agent).is_none();
    let read_only_mode = if !read_only_supported {
        "unsupported"
    } else if agent["readOnly"]["sandbox"] == true {
        "sandbox"
    } else {
        "args"
    };
    let mut read_only_enforceable = true;
    let mut read_only_reason: Option<String> = None;
    let mut cwd_is_required = false;
    if read_only_requested {
        if let Some(msg) = read_only_refusal(&agent) {
            read_only_enforceable = false;
            read_only_reason = Some(msg.clone());
            set_refusal(json!("read_only_unsupported"), json!(msg));
        } else if let Some(msg) = cwd_required(&agent, cwd_resolved.as_deref().or_else(|| body["cwd"].as_str())) {
            read_only_enforceable = false;
            cwd_is_required = true;
            read_only_reason = Some(msg.clone());
            if cwd_reason.is_none() {
                cwd_reason = Some(msg.clone());
                cwd_allowed = false;
            }
            set_refusal(json!("cwd_required"), json!(msg));
        } else if let Some((_, v)) = option_like_input(&agent, role.as_ref(), input) {
            read_only_enforceable = false;
            let msg = v["message"].as_str().unwrap_or("invalid input").to_owned();
            read_only_reason = Some(msg.clone());
            set_refusal(v["error"].clone(), json!(msg));
        }
    } else if !read_only_supported {
        read_only_reason = read_only_refusal(&agent);
    }
    let options_requested = body.get("options").is_some_and(|v| !v.is_null());
    let mut options_valid = true;
    let mut options_reason: Option<String> = None;
    if options_requested {
        if let Err((_, v)) = crate::agent_options::resolve(&agent, &body["options"]) {
            options_valid = false;
            let msg = v["message"].as_str().unwrap_or("invalid options").to_owned();
            options_reason = Some(msg.clone());
            set_refusal(v["error"].clone(), json!(msg));
        }
    }
    if effective["launchability"]["status"] == "blocked" {
        let code = effective["launchability"]["reason"].as_str().unwrap_or("worker_not_launchable");
        let msg = effective["launchability"]["message"].as_str().unwrap_or("Worker cannot be launched.");
        set_refusal(json!(code), json!(msg));
    }
    // Adapter-limit check with preview bindings injected (same sizes).
    {
        let mut probe = body.clone();
        if !preview_bindings.is_empty() {
            probe["inputReferenceBindings"] = json!(preview_bindings);
        }
        if let Some((_, v)) = input_overflow(&agent, role.as_ref(), &probe) {
            set_refusal(v["error"].clone(), v.get("message").cloned().unwrap_or(Value::Null));
        }
    }
    if refusal_v.is_null() {
        let cwd = body.get("cwd").filter(|v| !v.is_null()).map(|requested| resolve_cwd(&agent, requested)).transpose();
        let refusal = match cwd {
            Ok(cwd) => start_refusal(&agent, cwd.as_deref()),
            Err((_, refusal)) => Some(refusal),
        };
        if let Some(refusal) = refusal {
            can_run = false;
            refusal_v = json!({"code": refusal["error"], "message": refusal["message"]});
        }
    }
    let over_by = allowed.map_or(0, |n| actual.saturating_sub(n));
    if allowed.is_some_and(|n| actual > n) {
        can_run = false;
    }
    let has_refs = !preview_bindings.is_empty() || body.get("inputReferences").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
    let delivery = if kind == "http" {
        json!({"mode":"inline","transfer":"external","location":"http_adapter_request_body","externalTransfer":true,"externalApprovalRequired":true,"workerCredential":false,"note":"Input is sent to the remote HTTP adapter; no worker credential is issued and input references are not offered."})
    } else if has_refs {
        json!({"mode":"input_references","transfer":"local","location":"local_worker_via_scoped_credential","externalTransfer":false,"externalApprovalRequired":false,"workerCredential":true,"note":"The local worker reads each granted reference with its scoped token; report bodies never enter the prompt or argv."})
    } else if kind == "command" {
        json!({"mode":"inline","transfer":"local","location":"command_argv","externalTransfer":false,"externalApprovalRequired":false,"workerCredential":true})
    } else {
        json!({"mode":"inline","transfer":"local","location":"stdio_stdin_json","externalTransfer":false,"externalApprovalRequired":false,"workerCredential":true})
    };
    let mut unknowns: Vec<&str> = Vec::new();
    if effective["identity"]["provider"].is_null() { unknowns.push("provider"); }
    if effective["identity"]["model"].is_null() { unknowns.push("model"); }
    if effective["identity"]["harness"].is_null() { unknowns.push("harness"); }
    if allowed.is_none() { unknowns.push("inputLimit"); }
    if effective["launchability"]["status"] == "unverified" { unknowns.push("launchability"); }
    if effective["communication"]["livePush"] == "unknown" { unknowns.push("livePush"); }
    let restrictions = json!({
        "readOnly": {
            "requested": read_only_requested,
            "supported": read_only_supported,
            "enforceable": read_only_enforceable,
            "mode": read_only_mode,
            "reason": read_only_reason,
        },
        "cwd": {
            "requested": cwd_requested.and_then(Value::as_str),
            "resolved": cwd_resolved,
            "allowed": cwd_allowed,
            "required": cwd_is_required,
            "reason": cwd_reason,
        },
        "options": {
            "requested": options_requested,
            "valid": options_valid,
            "reason": options_reason,
        },
    });
    let outbound = json!({
        "externalTransfer": kind == "http",
        "externalApprovalRequired": kind == "http",
        "rawInputsLocal": kind != "http" && has_refs,
        "fieldsForwarded": if kind == "http" {
            json!(["input"])
        } else if has_refs {
            json!(["input", "inputReferenceManifest"])
        } else {
            json!(["input"])
        },
    });
    let mut out = json!({
        "canRun": can_run,
        "agentId": agent_id,
        "adapter": kind,
        "identity": effective["identity"].clone(),
        "effective": {"adapter": effective["adapter"].clone(), "identity": effective["identity"].clone(), "limits": effective["limits"].clone(), "policy": effective["policy"].clone(), "readOnly": effective["policy"]["readOnly"].clone(), "launchability": effective["launchability"].clone()},
        "restrictions": restrictions,
        "unknowns": unknowns,
        "outbound": outbound,
        "actualBytes": actual,
        "allowedBytes": allowed.map_or(Value::Null, |n| json!(n)),
        "overBy": over_by,
        "limit": limit_name, "limitEnv": limit_name,
        "inputBytes": input.len(),
        "manifestBytes": manifest.len(),
        "references": preview_bindings,
        "referenceCount": preview_bindings.len(),
        "delivery": delivery,
        "supportedAlternatives": input_alternatives(&agent, has_refs),
        "previewOnly": true,
    });
    if !refusal_v.is_null() {
        out["refusal"] = refusal_v;
        out["error"] = out["refusal"]["code"].clone();
    }
    (200, out)
}

/// A read-only run's input must not be readable as an option that undoes its arguments.
fn option_like_input(agent: &Value, role: Option<&Value>, input: &str) -> Option<(u16, Value)> {
    let unsafe_input = agent["type"] == "command"
        && agent["readOnly"]["inputSeparator"].is_null()
        && agent["readOnly"]["args"].as_array().is_some_and(|a| !a.is_empty())
        && crate::adapter::composed_input(role, input).starts_with('-');
    let id = agent["id"].as_str().unwrap_or("");
    unsafe_input.then(|| (400, json!({"error":"invalid_input","message":format!("agent {id} takes its input as a command-line argument, and an input that starts with \"-\" could be read as an option that overrides its read-only arguments: start the input with another character, or ask the owner to set inputSeparator (for example \"--\") in the agent's readOnly profile")})))
}
/// Why a task accepted under an earlier registry must not start under this entry, as (code, message).
fn entry_refusal(agent: &Value, data: &Value) -> Option<(String, String)> {
    let coded = |(_, v): (u16, Value)| {
        let text = |key: &str| v[key].as_str().unwrap_or("").to_owned();
        (text("error"), text("message"))
    };
    let team = data.get("teamId").is_some();
    let role = agent.get("_role").filter(|_| !team);
    let input = data["input"].as_str().unwrap_or("");
    if team && data["readOnly"] == true {
        if let Some(message) = team_token_refusal(agent) {
            return Some(("team_owner_token_exposed".into(), message));
        }
    }
    if let Err(refusal) = crate::agent_options::resolve(agent, &data["options"]) {
        return Some(coded(refusal));
    }
    if let Some(name) = data["role"].as_str().filter(|_| !team && role.is_none()) {
        let id = agent["id"].as_str().unwrap_or("");
        return Some(("role_removed".into(), format!("agent {id} carried role {name} when this task was accepted and no longer does, so it would run without that role's instructions: restore the role and reload, or submit the task again")));
    }
    if let Some(refusal) = input_overflow(agent, role, data) {
        return Some(coded(refusal));
    }
    if data["readOnly"] == true {
        if let Some(message) = read_only_refusal(agent) {
            return Some(("read_only_unsupported".into(), message));
        }
        if let Some(message) = cwd_required(agent, data["cwd"].as_str()) {
            return Some(("cwd_required".into(), message));
        }
        if let Some(refusal) = option_like_input(agent, role, input) {
            return Some(coded(refusal));
        }
    }
    if !team && data["cwd"].is_string() {
        return resolve_cwd(agent, &data["cwd"]).err().map(coded);
    }
    None
}
fn record_role(data: &mut Value, role: &Value) {
    data["role"] = role["id"].clone();
    let digest = Sha256::digest(role["instructions"].as_str().unwrap_or("").as_bytes());
    data["rolePromptSha256"] = json!(format!("{digest:x}")[..12]);
}
/// `os.path.realpath`: symlinks resolve before `..` applies, and missing parts stay as written.
pub(crate) fn realpath(path: &std::path::Path) -> std::path::PathBuf {
    follow(std::env::current_dir().unwrap_or_default(), path, &mut 40)
}
/// A link whose target does not exist still names it: a sandbox must protect the target.
/// `links` counts down over the whole path, or links that name each other would never end.
fn follow(mut real: std::path::PathBuf, path: &std::path::Path, links: &mut u8) -> std::path::PathBuf {
    use std::path::Component;
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                real.pop();
            }
            part => {
                real.push(part);
                if let Ok(resolved) = std::fs::canonicalize(&real) {
                    real = resolved;
                } else if let Some(target) = std::fs::read_link(&real).ok().filter(|_| *links > 0) {
                    *links -= 1;
                    real.pop();
                    real = follow(real, &target, links);
                }
            }
        }
    }
    real
}
/// A requested cwd, as the real directory inside the agent's cwd or allowedRoots it names.
pub(crate) fn resolve_cwd(agent: &Value, requested: &Value) -> Result<String, (u16, Value)> {
    let refuse = |error: &str, message: String| Err((400, json!({"error":error,"message":message})));
    let not_directory = || {
        let text = requested.as_str().map_or_else(|| requested.to_string(), str::to_owned);
        refuse("invalid_cwd", format!("cwd is not a directory: {text}"))
    };
    let Some(path) = requested.as_str().filter(|s| !s.is_empty()) else {
        return not_directory();
    };
    if path.contains('\0') {
        return refuse("invalid_cwd", "cwd must be a UTF-8 path without NUL bytes or unpaired surrogates".into());
    }
    let real = realpath(path.as_ref());
    let roots = agent["allowedRoots"].as_array().into_iter().flatten().chain(agent.get("cwd"));
    // An empty cwd is no root: it would resolve to the directory the relay started in.
    let mut roots = roots.filter_map(Value::as_str).filter(|root| !root.is_empty());
    if !roots.any(|root| real.starts_with(realpath(root.as_ref()))) {
        let id = agent["id"].as_str().unwrap_or("");
        return refuse("cwd_not_allowed", format!("cwd is not inside an allowed root for agent {id}"));
    }
    match real.to_str().filter(|_| real.is_dir()) {
        Some(real) => Ok(real.to_owned()),
        None => not_directory(),
    }
}
/// The policy scope of a stored submission. A worker's child never takes one from its own cwd.
fn entry_workspace(entry: &crate::intake_queue::Entry, request: &Value) -> Option<String> {
    if !entry.workspace_id.is_empty() {
        return Some(entry.workspace_id.clone());
    }
    request["cwd"]
        .as_str()
        .filter(|_| !entry.submitter_id.starts_with("worker:"))
        .map(str::to_owned)
}
fn default_timeout() -> u64 {
    limit("AGENT_RELAY_TIMEOUT_MS", "A2A_RELAY_TIMEOUT_MS", 900000).max(1)
}
/// Why a command or stdio worker cannot start.
pub(crate) fn launchability(agent: &Value) -> Value {
    use std::os::unix::fs::PermissionsExt;
    let blocked = |reason: &str, message: &str| json!({"status":"blocked","reason":reason,"message":message});
    if agent["type"] == "http" {
        return json!({"status":"unverified","reason":"http_not_probed"});
    }
    let path_like = |s: &str| !s.is_empty() && !s.contains('\0');
    let command = agent["command"].as_str().unwrap_or("");
    if !path_like(command) {
        return blocked("invalid_worker_command", "Worker command is empty or malformed; check the registry.");
    }
    let cwd = agent["cwd"].as_str();
    if cwd.is_some_and(|c| !path_like(c)) {
        return blocked("invalid_worker_cwd", "Worker directory setting is empty or malformed; check the registry.");
    }
    let executable = |path: &std::path::Path| {
        std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    };
    let dir = std::env::current_dir().unwrap_or_default().join(cwd.unwrap_or(""));
    if !dir.is_dir() || !executable(&dir) {
        return blocked("worker_cwd_unavailable", "Worker directory is missing or inaccessible.");
    }
    let path = agent["env"]["PATH"]
        .as_str()
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    let found = |candidate: std::path::PathBuf| candidate.is_file() && executable(&candidate);
    if if command.contains('/') {
        found(dir.join(command))
    } else {
        std::env::split_paths(&path).any(|entry| found(dir.join(entry).join(command)))
    } {
        json!({"status":"launchable"})
    } else {
        blocked("worker_command_unavailable", "Worker command is not executable in its effective cwd and PATH.")
    }
}
/// The public view of a registry entry. Never add `command`, `args`, `env` or `url`: they can
/// carry secrets.
fn listing(agent: &Value) -> Value {
    let mut entry = json!({
        "id": agent["id"],
        "name": agent["name"].as_str().filter(|s| !s.is_empty()).map_or(agent["id"].clone(), |s| json!(s)),
        "adapter": agent["type"],
        "communication": agent["communication"],
        "launchability": launchability(agent),
        "timeoutMs": agent.get("timeoutMs").cloned().unwrap_or_else(|| json!(default_timeout())),
        "capabilities": agent["capabilities"],
    });
    entry["capabilities"]["cancellation"] =
        json!(if agent["type"] == "http" { "request_only" } else { "process_signal" });
    for key in ["description", "harness", "provider", "model", "tags", "cwd", "allowedRoots", "delegateTo"] {
        if let Some(value) = agent.get(key) {
            entry[key] = value.clone();
        }
    }
    for key in ["harness", "provider"] {
        match entry[key].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            Some(value) => entry[key] = json!(value),
            None => { entry.as_object_mut().unwrap().remove(key); }
        }
    }
    if let Some(options) = crate::agent_options::listing(agent) {
        entry["options"] = options;
    }
    if let Some(role) = agent.get("_role") {
        entry["roles"] = agent["roles"].clone();
        entry["role"] = role["id"].clone();
        entry["roleDescription"] = role["description"].clone();
    }
    if read_only_refusal(agent).is_none() {
        entry["readOnly"] = json!("supported");
        entry["readOnlySandboxed"] = json!(agent["readOnly"]["sandbox"] == true);
    } else {
        entry["readOnly"] = json!("unsupported");
    }
    entry
}
fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}
fn terminal(v: &Value) -> bool {
    !matches!(v["status"].as_str(), Some("queued" | "running"))
}
fn may_delegate(agents: &[Value], from: &Value, to: &str) -> bool {
    agents
        .iter()
        .find(|a| a["id"] == *from)
        .and_then(|a| a["delegateTo"].as_array())
        .is_some_and(|list| list.iter().any(|v| v == to || v == "*"))
}
fn delegation_refusal(
    tasks: &HashMap<String, Task>,
    agents: &[Value],
    parent: &str,
    agent: &str,
) -> Option<(u16, Value)> {
    if !tasks.get(parent).is_some_and(|t| may_delegate(agents, &t.data["agentId"], agent)) {
        return Some((403, json!({"error":"delegation_not_allowed"})));
    }
    let mut cursor = Some(parent);
    while let Some(task) = cursor.and_then(|id| tasks.get(id)) {
        if task.data["agentId"] == agent {
            return Some((409, json!({"error":"delegation_cycle"})));
        }
        cursor = task.data["parentTaskId"].as_str();
    }
    None
}
fn delegation_limit_refusal(
    tasks: &HashMap<String, Task>,
    parent: &Task,
    policy: Option<&Value>,
) -> Option<(u16, Value)> {
    let limit = |key: &str| policy.and_then(|p| p[key].as_u64());
    let root = &parent.data["rootTaskId"];
    if parent.data["depth"].as_u64().unwrap_or(0) >= limit("maxDepth").unwrap_or_else(max_depth) {
        return Some((409, json!({"error":"delegation_depth_exceeded"})));
    }
    let used = tasks
        .values()
        .filter(|t| t.data["rootTaskId"] == *root && t.data.get("parentTaskId").is_some())
        .count() as u64;
    (used >= limit("maxTasks").unwrap_or_else(max_tasks))
        .then(|| (429, json!({"error":"delegation_budget_exhausted"})))
}
fn submission_policy(
    workspace: Option<&str>,
    session: Option<&str>,
    parent: Option<(&str, &Task)>,
) -> Result<Option<Value>, (u16, Value)> {
    let mut policy = crate::preferences::resolved(workspace, session, parent.map(|(id, _)| id))
        .map_err(|message| (400, json!({"error":"invalid_policy","message":message})))?;
    if let Some(policy) = policy.as_mut() {
        cap_policy(policy);
    }
    if let Some(parent_policy) = parent.and_then(|(_, task)| task.policy.as_ref()) {
        let effective = policy.get_or_insert_with(|| parent_policy.clone());
        for key in ["concurrency", "maxTasks", "maxDepth", "timeoutMs"] {
            if let (Some(a), Some(b)) = (effective[key].as_u64(), parent_policy[key].as_u64()) {
                effective[key] = json!(a.min(b));
            }
        }
    }
    Ok(policy)
}

fn cancelled_ancestor<'a>(
    tasks: &'a HashMap<String, Task>,
    mut cursor: Option<&'a str>,
) -> Option<String> {
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = cursor {
        if !seen.insert(id.to_owned()) {
            return None;
        }
        let task = tasks.get(id)?;
        if task.data["status"] == "cancelled" {
            return Some(id.to_owned());
        }
        cursor = task.data["parentTaskId"].as_str();
    }
    None
}
fn subtree_ids(s: &State, root: &str) -> Vec<String> {
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    for task in s.tasks.values() {
        if let Some(parent) = task.data["parentTaskId"].as_str() {
            children
                .entry(parent.to_owned())
                .or_default()
                .push(task.data["id"].as_str().unwrap_or_default().to_owned());
        }
    }
    for ids in children.values_mut() {
        ids.sort_by(|a, b| {
            let created = |id: &String| {
                s.tasks
                    .get(id)
                    .and_then(|t| t.data["createdAt"].as_str())
                    .unwrap_or("")
                    .to_owned()
            };
            created(a).cmp(&created(b)).then_with(|| a.cmp(b))
        });
    }
    let mut order = Vec::new();
    let mut queue = VecDeque::from([root.to_owned()]);
    let mut seen = std::collections::HashSet::from([root.to_owned()]);
    while let Some(id) = queue.pop_front() {
        order.push(id.clone());
        if let Some(kids) = children.get(&id) {
            for kid in kids {
                if seen.insert(kid.clone()) {
                    queue.push_back(kid.clone());
                }
            }
        }
    }
    order
}
fn visible(v: &Value, include: bool) -> Value {
    let mut v = v.clone();
    let input = v["input"].as_str().unwrap_or("").to_string();
    if let Some(o) = v.as_object_mut() {
        o.insert("inputChars".into(), json!(input.chars().count()));
        if !include {
            o.remove("input");
        }
    }
    v
}
fn strip_output(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        if let Some(out) = o.remove("output") {
            o.insert("outputBytes".into(), json!(out.as_str().map(|x| x.len() as u64).unwrap_or(0)));
        }
    }
    v
}
fn waited(mut result: Value, ms: Option<u64>) -> Value {
    if let Some(ms) = ms {
        if !terminal(&result) {
            result["waitExpired"] = json!(true);
            result["waitedMs"] = json!(ms);
            result["hint"]=json!("The wait expired before the task finished. Call wait_task again with the same taskId, or repeat this request.");
        }
    }
    result
}
impl Engine {
    /// Durable intake counts (queued, ambiguous) for the idle view.
    pub(crate) fn durable_counts(&self) -> (usize, usize) {
        (
            self.intake.queued_count().unwrap_or(0),
            self.intake.ambiguous_count().unwrap_or(0),
        )
    }

    pub(crate) fn drain_counts(&self) -> (usize, usize) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (
            state.active,
            state
                .queue
                .iter()
                .filter(|id| {
                    state
                        .tasks
                        .get(*id)
                        .is_some_and(|task| task.data["status"] == "queued")
                })
                .count(),
        )
    }

    pub(crate) fn holds(&self, task: &str) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).tasks.contains_key(task)
    }

    pub(crate) fn runs(&self, task: &str) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).tasks.get(task).is_some_and(|task| !terminal(&task.data))
    }

    fn intake_reject_reason(&self, entry: &crate::intake_queue::Entry) -> Option<String> {
        if entry.status == "cancelled" {
            return Some("cancelled".into());
        }
        if entry.status == "failed" {
            return Some(entry.failure.clone().unwrap_or_else(|| "failed".into()));
        }
        let data = entry.request();
        let agent_id = data["agentId"].as_str().unwrap_or("");
        let agents = self.agents();
        let Some(agent) = agents.iter().find(|a| a["id"] == agent_id) else { return Some("unknown_agent".into()); };
        if data["input"].as_str().filter(|s| !s.is_empty()).is_none() { return Some("input_required".into()); }
        if data.get("timeoutMs").is_some() && data["timeoutMs"].as_u64().filter(|n| *n > 0).is_none() { return Some("invalid_timeout".into()); }
        // The registry may have changed across the restart that left this entry queued.
        if let Some((code, _)) = entry_refusal(agent, &data) { return Some(code); }
        if let Some(parent) = entry.submitter_id.strip_prefix("worker:") {
            let s = self.state.lock().unwrap();
            let Some(p) = s.tasks.get(parent) else { return Some("unauthorized_parent".into()); };
            if p.data["status"] != "running" || cancelled_ancestor(&s.tasks, p.data["parentTaskId"].as_str()).is_some() { return Some("unauthorized_parent".into()); }
            if !may_delegate(&self.agents(), &p.data["agentId"], agent_id) { return Some("delegation_not_allowed".into()); }
            if data["parentTaskId"].as_str() != Some(parent) { return Some("unauthorized_parent".into()); }
        } else if entry.submitter_id.starts_with("owner") {
            let current = crate::intake_queue::owner_submitter(&self.state_dir);
            if entry.submitter_id != "owner" && entry.submitter_id != current { return Some("foreign_installation".into()); }
        } else if entry.submitter_id.starts_with("team:") {
            // Team submissions are never queued by the barrier path; treat as unauthorized here.
            return Some("unauthorized_submitter".into());
        }
        let workspace = entry_workspace(entry, &data);
        if crate::preferences::resolved(workspace.as_deref(), data["sessionId"].as_str(), data["parentTaskId"].as_str()).is_err() { return Some("invalid_policy".into()); }
        None
    }
    /// Take over a transferred entry. `false` means nothing started: it was cancelled,
    /// or the journal refused the write and the next drain retries it.
    fn adopt_entry(self: &Arc<Self>, entry: &crate::intake_queue::Entry) -> Result<bool, String> {
        let mut data = entry.request();
        let Some(obj) = data.as_object_mut() else { return Err("invalid stored task".into()); };
        obj.insert("id".into(), json!(entry.task_id));
        obj.insert("createdAt".into(), json!(entry.receipt_at));
        for k in ["startedAt", "finishedAt", "output", "error", "usage", "durableQueued", "inputChars", "outputTruncated"] { obj.remove(k); }
        let mut request = entry.submission_request();
        if !entry.is_wrapped() {
            if let Some(ro) = request.as_object_mut() { for k in ["id", "status", "createdAt", "startedAt", "finishedAt", "rootTaskId", "depth", "notify", "urgency", "timeoutMs", "inputChars"] { ro.remove(k); } }
        }
        let delegator = data["parentTaskId"].as_str().map(str::to_owned).unwrap_or_else(|| "owner".into());
        let workspace = entry_workspace(entry, &request);
        let session_scope = request["sessionId"].as_str().map(str::to_owned);
        let policy = crate::preferences::resolved(workspace.as_deref(), session_scope.as_deref(), data["parentTaskId"].as_str()).ok().flatten();
        let mut project = Ok(None);
        if data.get("projectId").is_none() {
            let folder = data["cwd"].as_str().or(workspace.as_deref().filter(|_| !entry.submitter_id.starts_with("worker:")));
            project = folder.map_or(Ok(None), |folder| self.projects.of_folder(folder.as_ref()));
            if let Ok(Some(project)) = &project {
                data["projectId"] = json!(project);
            }
        }
        let mut s = self.state.lock().unwrap();
        if s.tasks.contains_key(&entry.task_id) { return Ok(true); }
        // Cancellation holds the state lock too, so it finds either this entry or the task.
        if !matches!(self.intake.get_entry(&entry.task_id), Ok(Some(e)) if e.status == "transferred") { return Ok(false); }
        let task = Task { data: TaskData::queued(data), request, team: None, cancel: Arc::new(AtomicBool::new(false)), token: None, active: false, pid: None, http: false, team_revoked: false, delegator, policy, workspace, session_scope, stored_children: vec![] };
        if let Err(e) = self.admit(&mut s, task) {
            log!("intake transfer {} not adopted, the next drain retries it: {e}", entry.task_id);
            return Ok(false);
        }
        crate::project_folders::log_failure(&entry.task_id, &project);
        self.drain(&mut s);
        Ok(true)
    }
    /// Drain queued intake after the final active version is healthy.
    /// Returns the number adopted this pass. Never launches a cancelled,
    /// unauthorized, incompatible, already-transferred or ambiguous entry twice.
    pub(crate) fn drain_intake(self: &Arc<Self>) -> usize {
        let Ok(_guard) = self.intake_drain_lock.try_lock() else { return 0; };
        // Callers refresh the gate at trigger points (startup, update/state
        // POST); here we only honour the live in-memory refusal so a stale
        // on-disk read cannot block a drain the triggers already cleared.
        { let g = self.update_gate.lock(); if crate::update_gate::Gate::refusal(&g).is_some() { return 0; } }
        let mut adopted = 0usize;
        if let Ok(transfers) = self.intake.list_transfers("committed") {
            for (task_id, _, _) in transfers {
                let in_engine = self.state.lock().unwrap().tasks.contains_key(&task_id);
                let in_journal = matches!(self.journal.task_status(&task_id), Ok(Some(_)));
                if in_engine || in_journal { let _ = self.intake.mark_dispatched(&task_id); continue; }
                match self.intake.get_entry(&task_id) {
                    Ok(Some(entry)) => {
                        // A transfer committed by the prior process/version is
                        // re-authorized and revalidated before adoption just
                        // like an ordinarily queued entry; a restart must not
                        // bypass revocation, cancellation or compatibility.
                        if let Some(reason) = self.intake_reject_reason(&entry) {
                            self.refuse_stored(&task_id, &reason);
                            continue;
                        }
                        match self.adopt_entry(&entry) {
                            Ok(true) => { let _ = self.intake.mark_dispatched(&task_id); adopted += 1; }
                            Ok(false) => {}
                            Err(e) => { log!("intake transfer {task_id} ambiguous: {e}"); let _ = self.intake.mark_ambiguous(&task_id, &e); }
                        }
                    }
                    _ => { let _ = self.intake.mark_ambiguous(&task_id, "transfer_without_entry"); }
                }
            }
        }
        let entries = self.intake.list_queued(1000).unwrap_or_default();
        for entry in entries {
            if let Some(reason) = self.intake_reject_reason(&entry) {
                self.refuse_stored(&entry.task_id, &reason);
                continue;
            }
            let transfer_id = uuid::Uuid::new_v4().to_string();
            if let Err(e) = self.intake.commit_transfer(&entry.task_id, &transfer_id, &crate::intake_queue::now_rfc3339(), &entry.request_json) {
                log!("intake transfer commit failed for {}: {}", entry.task_id, e);
                continue;
            }
            match self.adopt_entry(&entry) {
                Ok(true) => { let _ = self.intake.mark_dispatched(&entry.task_id); adopted += 1; }
                Ok(false) => {}
                Err(e) => { log!("intake adoption failed for {}: {}", entry.task_id, e); let _ = self.intake.mark_ambiguous(&entry.task_id, &e); }
            }
        }
        adopted
    }
    /// `None` when the session has a queued or running task. Checked and reserved under
    /// one state lock, so no task can start in between.
    pub(crate) fn reserve_idle_session(
        self: &Arc<Self>,
        session: &str,
    ) -> Option<SessionReservation> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let busy = s
            .tasks
            .values()
            .any(|t| t.data["sessionId"].as_str() == Some(session) && !terminal(&t.data));
        if busy || !s.reserved.insert(session.to_owned()) {
            return None;
        }
        Some(SessionReservation {
            engine: self.clone(),
            session: session.to_owned(),
        })
    }
    pub fn task_snapshot(&self) -> Vec<Value> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tasks
            .values()
            .map(|t| t.data.clone())
            .collect()
    }

    pub fn new(
        agents: Vec<Value>,
        journal: crate::journal::Journal,
        state_dir: &std::path::Path,
    ) -> Result<Arc<Self>, String> {
        let max_active = match limit("AGENT_RELAY_MAX_ACTIVE", "A2A_RELAY_MAX_ACTIVE", 4) {
            0 => 4,
            n => n as usize,
        };
        let output_store = Arc::new(crate::output_store::OutputStore::open(state_dir)?);
        let intake = crate::intake_queue::IntakeQueue::open(state_dir)?;
        intake.settle_after_restart(|id| journal.task_status(id))?;
        output_store.reconcile_consumer_references(|id| intake.needs_consumer_grant(id))?;
        // Reclaim bytes only after orphaned task grants have been revoked.
        if output_store.is_persistent() {
            if let Err(e) = output_store.cleanup() {
                log!("output retention cleanup on open failed: {e}");
            }
        }
        Ok(Arc::new(Self {
            intake,
            intake_drain_lock: Mutex::new(()),
            update_gate: crate::update_gate::Gate::new(),
            agents: RwLock::new(Arc::new(agents)),
            journal,
            state: Mutex::new(State {
                tasks: HashMap::new(),
                queue: VecDeque::new(),
                active: 0,
                reserved: HashSet::new(),
            }),
            changed: Condvar::new(),
            max_active,
            team_writer: team_writer(state_dir.to_owned()),
            state_dir: state_dir.to_owned(),
            readiness: crate::readiness::Readiness::from_env(),
            output_store,
            projects: crate::project_folders::ProjectFolders::new(state_dir),
        }))
    }
    pub fn output_store(&self) -> Arc<crate::output_store::OutputStore> {
        self.output_store.clone()
    }
    pub(crate) fn agents(&self) -> Arc<Vec<Value>> {
        self.agents.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub(crate) fn set_agents(&self, agents: Vec<Value>) {
        *self.agents.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(agents);
        self.readiness.clear();
    }
    fn readiness_for(&self, agent: &Value) -> Value {
        let active = self.state.lock().unwrap_or_else(|e| e.into_inner()).active;
        self.readiness.current(agent, crate::readiness::now_ms(), active, self.max_active, crate::http_adapter::in_flight())
    }
    /// Explicit check only: a Pi agent with provider and model runs the
    /// documented non-inference auth check; every other agent reports its
    /// current evidence and executes nothing.
    fn check_readiness(&self, agent: &Value) -> (Value, Value) {
        let unsupported = json!({"supported": false, "reason": "auth_check_unsupported"});
        let trimmed = |key: &str| agent.get(key).and_then(Value::as_str).map(str::trim).unwrap_or("");
        let is_pi = trimmed("harness").eq_ignore_ascii_case("pi");
        let local = crate::readiness::local_check(agent, crate::readiness::now_ms(), self.readiness.ttl_ms);
        if is_pi && !trimmed("provider").is_empty() && !trimmed("model").is_empty() && local["reason"] == "command_available" {
            let readiness = crate::readiness::run_pi_auth_check(agent, self.readiness.ttl_ms);
            self.readiness.record_evidence(agent, readiness.clone());
            return (readiness, json!({"supported": true, "reason": "auth_check_completed"}));
        }
        (self.readiness_for(agent), unsupported)
    }
    fn record_team(&self, task: &Value) {
        if task["attemptId"].is_string() {
            let mut transition = serde_json::Map::new();
            for key in [
                "teamId",
                "attemptId",
                "id",
                "status",
                "output",
                "error",
                "outputTruncated",
                "outputObjectId",
                "finishedAt",
            ] {
                if let Some(value) = task.get(key) {
                    transition.insert(key.to_owned(), value.clone());
                }
            }
            if self
                .team_writer
                .send(TeamWrite::Transition(Value::Object(transition)))
                .is_err()
            {
                log!("team persistence writer stopped");
            }
        }
    }
    pub fn flush_team(&self, attempt: &str) -> Result<(), String> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.team_writer
            .send(TeamWrite::Flush(attempt.to_owned(), tx))
            .map_err(|e| format!("team writer stopped: {e}"))?;
        rx.recv_timeout(Duration::from_secs(12))
            .map_err(|e| format!("team persistence pending: {e}"))
    }
    fn drain(self: &Arc<Self>, s: &mut State) {
        while s.active < self.max_active {
            let Some(pos) = s.queue.iter().position(|id| {
                s.tasks.get(id).is_some_and(|t| {
                    !t.data["sessionId"]
                        .as_str()
                        .is_some_and(|session| s.reserved.contains(session))
                        && s.active
                            < t.policy
                            .as_ref()
                            .and_then(|p| p["concurrency"].as_u64())
                            .unwrap_or(self.max_active as u64) as usize
                })
            }) else {
                break;
            };
            let Some(id) = s.queue.remove(pos) else { break };
            let blocked_by = s
                .tasks
                .get(&id)
                .and_then(|t| cancelled_ancestor(&s.tasks, t.data["parentTaskId"].as_str()));
            if let Some(cancelled_by) = blocked_by {
                if let Some(task) = s.tasks.get_mut(&id).filter(|t| t.data["status"] == "queued") {
                    self.cancel_task(task, &cancelled_by);
                }
                continue;
            }
            let Some(task) = s.tasks.get_mut(&id) else {
                continue;
            };
            if task.data["status"] != "queued" {
                continue;
            }
            let agents = self.agents();
            let agent = agents.iter().find(|a| a["id"] == task.data["agentId"]);
            let channel_changed = |a: &&Value| {
                task.team.as_ref().is_some_and(|team| team.channel != (a["communication"] != "none"))
            };
            let refusal = match agent {
                _ if task.request.get("doorwayPin").is_some() => Some("doorway_removed: this Relay no longer has the doorway that accepted the task, so it did not start. A normal task has none of the limits of that doorway. If you still want it, read its text first, then submit it as read-only with a new requestId".to_owned()),
                None => Some("unknown_agent".to_owned()),
                Some(a) if channel_changed(&a) => Some("team_communication_changed: the worker team channel was enabled or disabled after admission; review its configuration and submit a new request".to_owned()),
                Some(a) => entry_refusal(a, &task.data).map(|(code, message)| match message.as_str() {
                    "" => code,
                    _ => format!("{code}: {message}"),
                }),
            };
            if let Some(error) = refusal {
                self.change_state(task, "failed", json!({"error": error}));
                continue;
            }
            let agent = agent.cloned().unwrap_or(Value::Null);
            let team_role = task.team.as_ref().map(|team| team.role.clone());
            let mut details = json!({});
            // The record names what runs: a reload may have replaced the default instructions.
            if let Some(role) = agent.get("_role").filter(|_| team_role.is_none()) {
                record_role(&mut details, role);
            }
            self.change_state(task, "running", details);
            // A read-only task gets no worker capability, so it cannot delegate work that is
            // not read-only. A team's token is its scoped message channel.
            task.token = (task.data["readOnly"] != true || task.data.get("teamId").is_some())
                .then(|| uuid::Uuid::new_v4().to_string());
            let token = task.token.clone().unwrap_or_default();
            task.active = true;
            task.http = agent["type"] == "http";
            let data = task.data.clone();
            let cancel = task.cancel.clone();
            if let Some(session) = data["sessionId"].as_str() {
                if crate::sessions::touch(session).is_err() {
                    log!("failed to update session");
                }
            }
            s.active += 1;
            // The prompt of a team attempt already holds its participant's instructions, so the
            // agent's default role must not apply: only adapter delivery still travels.
            let mut data = data;
            // The check above refused options this entry lacks.
            if let Ok(args) = crate::agent_options::resolve(&agent, &data["options"]) {
                data["_extra_args"] = json!(args);
            }
            if let Some(role) = team_role {
                data["_team_role"] = role;
                data["_team_role_precomposed"] = json!(true);
            }
            let engine = self.clone();
            std::thread::spawn(move || {
                let mut run_data = data.clone();
                if let Some(bindings) = run_data.get("inputReferenceBindings").cloned() {
                    let manifest = manifest_for_bindings(&bindings);
                    if !manifest.is_empty() {
                        let orig = run_data["input"].as_str().unwrap_or("").to_owned();
                        run_data["input"] = json!(format!("{orig}{manifest}"));
                    }
                }
                let team_evidence = (agent["type"] != "http")
                    .then(|| {
                        Some((
                            run_data["teamId"].as_str()?.to_owned(),
                            run_data["assignmentId"].as_str()?.to_owned(),
                            run_data["attemptId"].as_str()?.to_owned(),
                        ))
                    })
                    .flatten();
                let record_pid = |pid: u32| {
                    if let Some(t) = engine.state.lock().unwrap().tasks.get_mut(&id) {
                        t.pid = Some(pid);
                    }
                };
                let result = match team_evidence {
                    Some((run_id, assignment_id, attempt_id)) => {
                        crate::adapter::run_observed(
                            &agent,
                            &run_data,
                            &token,
                            &cancel,
                            |pid| {
                                record_pid(pid);
                                if let Err(error) = crate::team_execution::record_spawn(
                                    &engine.state_dir,
                                    &run_id,
                                    &assignment_id,
                                    &attempt_id,
                                    pid,
                                ) {
                                    log!(
                                        "failed to record process evidence for team attempt {attempt_id}: {error}"
                                    );
                                }
                            },
                        )
                    }
                    None => crate::adapter::run_observed(&agent, &run_data, &token, &cancel, record_pid),
                };
                let mut s = engine.state.lock().unwrap();
                let mut finished: Option<String> = None;
                if let Some(t) = s.tasks.get_mut(&id) {
                    t.active = false;
                    t.pid = None;
                    if !terminal(&t.data) {
                        let status = result["status"].as_str().unwrap_or("failed").to_owned();
                        let mut details = json!({"finishedAt": now()});
                        for key in ["output", "outputTruncated", "error", "usage"] {
                            if let Some(v) = result.get(key) {
                                details[key] = v.clone();
                            }
                        }
                        // Publish before the terminal transition is journalled below,
                        // so outputObjectId never names incomplete content. A store
                        // failure leaves the task completed in memory only (#871 opt-in).
                        if status == "completed" && engine.output_store.is_persistent() {
                            if let Some(output) = details.get("output") {
                                let bytes = match output {
                                    Value::String(s) => s.clone().into_bytes(),
                                    other => other.to_string().into_bytes(),
                                };
                                let attempt = t.data["attemptId"].as_str().unwrap_or(id.as_str());
                                let truncated = details["outputTruncated"] == true;
                                match engine.output_store.publish(&id, attempt, &t.delegator, &bytes, truncated) {
                                    Ok(m) => { details["outputObjectId"] = json!(m.object_id); }
                                    Err(e) => log!("failed to store output for task {id}: {e}"),
                                }
                            }
                        }
                        engine.change_state(t, &status, details);
                        // Under the state lock, so no observer can see this
                        // terminal status before its readiness evidence lands.
                        engine.readiness.record_execution(&agent, &status, crate::readiness::now_ms());
                        finished = Some(status);
                    } else if t.data["status"] == "cancelled" {
                        t.data.run_returned_after_cancel(!t.http, result["status"] != "cancelled");
                    }
                }
                s.active -= 1;
                engine.drain(&mut s);
                drop(s);
                if matches!(
                    finished.as_deref(),
                    Some("completed" | "failed" | "timed_out" | "interrupted")
                ) {
                    let _ = engine.attempt_session_resume(&id, None, false);
                }
            });
        }
    }
    pub(crate) fn end_by_signal_with_workers(&self, signal: libc::c_int) {
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.queue.clear();
        let starting = |s: &State| s.tasks.values().any(|t| t.active && !t.http && t.pid.is_none());
        while starting(&s) && Instant::now() < deadline {
            let (next, _) = self
                .changed
                .wait_timeout(s, Duration::from_millis(5))
                .unwrap_or_else(|e| e.into_inner());
            s = next;
        }
        for pid in s.tasks.values().filter_map(|t| t.pid) {
            unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
        }
        let name = if signal == libc::SIGINT { "SIGINT" } else { "SIGTERM" };
        let unfinished: Vec<&str> =
            s.tasks.iter().filter(|(_, t)| !terminal(&t.data)).map(|(id, _)| id.as_str()).collect();
        log!("stopped by {name} with {} unfinished task(s) {unfinished:?}", unfinished.len());
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
    }
    pub(crate) fn sample_task_resources(&self, task_id: &str) -> Option<Value> {
        let pid = self.state.lock().unwrap().tasks.get(task_id).and_then(|t| t.pid)?;
        sample_pid_resources(pid)
    }
    pub fn submit_step(
        self: &Arc<Self>,
        body: Value,
        workflow_id: &str,
        step_id: &str,
    ) -> (u16, Value) {
        self.route_inner(
            "POST",
            "/v1/tasks",
            &BTreeMap::new(),
            body,
            None,
            RouteContext::Workflow(workflow_id, step_id),
            None,
        )
    }
    pub fn submit_team(self: &Arc<Self>, body: Value, team: TeamContext<'_>) -> (u16, Value) {
        self.route_inner(
            "POST",
            "/v1/tasks",
            &BTreeMap::new(),
            body,
            None,
            RouteContext::Team(team),
            None,
        )
    }
    /// `limits` on /healthz.
    pub fn limits(&self, max_body: u64, max_role_prompt: u64) -> Value {
        json!({
            "timeoutMs": default_timeout(),
            "maxTimeoutMs": Some(max_timeout()).filter(|n| *n > 0),
            "maxWaitMs": max_wait_ms(),
            "maxBodyBytes": max_body,
            "maxCommandInputBytes": max_command_input(),
            "maxRolePromptBytes": max_role_prompt,
            "maxOutputBytes": crate::adapter::LIMIT,
            "maxTasks": max_stored_tasks(),
            // Finished tasks leave only to make room; nothing expires them by age.
            "taskRetentionMs": null,
            "maxActive": self.max_active,
            "maxSteps": crate::workflow_spec::MAX_STEPS,
            "maxWorkflows": crate::workflows::MAX_ACTIVE,
            "maxForEach": crate::workflow_spec::MAX_FOREACH,
            "maxDelegationDepth": max_depth(),
            "maxDelegatedTasks": max_tasks(),
        })
    }
    // Called while holding team_auth, the same lock used by dispatch and authentication.
    pub fn revoke_team(&self, run: &str) {
        let mut state = self.state.lock().unwrap();
        for task in state.tasks.values_mut().filter(|t| t.data["teamId"] == run) {
            task.team_revoked = true;
        }
    }
    pub fn outcomes(&self, delegator: &str) -> Result<Vec<Value>, String> {
        self.journal.outcomes(delegator)
    }
    pub fn pending_outcomes(
        &self,
        delegator: &str,
        limit: usize,
        after_seq: Option<i64>,
    ) -> Result<(Vec<Value>, Option<String>), String> {
        self.journal.pending_outcomes(delegator, limit, after_seq)
    }
    pub fn stream_outcomes(
        &self,
        delegator: &str,
        limit: usize,
        after_seq: Option<i64>,
    ) -> Result<Vec<(i64, String, Value)>, String> {
        self.journal.stream_outcomes(delegator, limit, after_seq)
    }
    pub fn decode_outcome_cursor(&self, delegator: &str, cursor: &str) -> Result<i64, String> {
        self.journal.decode_outcome_cursor(delegator, cursor)
    }
    pub fn acknowledge_outcome(&self, delegator: &str, event_id: &str) -> Result<bool, String> {
        self.journal.acknowledge_outcome(delegator, event_id)
    }
    pub fn alerts(&self, delegator: &str, now: f64) -> Result<Value, String> {
        self.journal.alerts(delegator, now)
    }
    pub fn outcome_for_task(&self, task_id: &str) -> Result<Option<Value>, String> {
        self.journal.outcome_for_task(task_id)
    }
    #[rustfmt::skip]
    pub fn attempt_session_resume(self: &Arc<Self>, task_id: &str, agent: Option<&str>, manual: bool) -> (u16, Value) {
        crate::session_resume::attempt(self, &self.state_dir, &self.agents(), task_id, agent, manual, None)
    }
    pub fn task_delegator_for_token(&self, token: &str) -> Option<String> {
        let state = self.state.lock().unwrap();
        state.tasks.values().find(|t| t.token.as_deref() == Some(token) && t.data["status"] == "running")
            .map(|t| t.delegator.clone())
    }
    pub fn delegator_for_token(&self, token: &str) -> Option<String> {
        self.for_worker(token, |task| task["id"].as_str().map(str::to_owned))
    }
    pub(crate) fn for_worker<T>(&self, token: &str, read: impl FnOnce(&Value) -> Option<T>) -> Option<T> {
        let state = self.state.lock().unwrap();
        state
            .tasks
            .values()
            .find(|t| {
                t.token.as_deref() == Some(token)
                    && t.data["status"] == "running"
                    && t.data.get("teamId").is_none()
                    && cancelled_ancestor(&state.tasks, t.data["parentTaskId"].as_str()).is_none()
            })
            .and_then(|t| read(&t.data))
    }
    pub fn team_scope(&self, token: &str) -> Option<(String, String)> {
        let s = self.state.lock().unwrap();
        s.tasks
            .values()
            .find(|t| {
                t.token.as_deref() == Some(token)
                    && t.data["status"] == "running"
                    && !t.team_revoked
                    && t.data["teamId"].is_string()
                    && cancelled_ancestor(&s.tasks, t.data["parentTaskId"].as_str()).is_none()
            })
            .and_then(|t| {
                Some((
                    t.data["teamId"].as_str()?.to_owned(),
                    t.data["participantId"].as_str()?.to_owned(),
                ))
            })
    }
    pub fn route(
        self: &Arc<Self>,
        method: &str,
        path: &str,
        query: &BTreeMap<String, String>,
        body: Value,
        worker: Option<&str>,
    ) -> (u16, Value) {
        self.route_inner(method, path, query, body, worker, RouteContext::Public, None)
    }
    #[allow(clippy::too_many_arguments)]
    fn route_inner(
        self: &Arc<Self>,
        method: &str,
        path: &str,
        query: &BTreeMap<String, String>,
        body: Value,
        worker: Option<&str>,
        context: RouteContext<'_>,
        created: Option<Joined>,
    ) -> (u16, Value) {
        let worker_id = if let Some(token) = worker {
            let s = self.state.lock().unwrap();
            match s.tasks.iter().find(|(_, t)| {
                t.token.as_deref() == Some(token)
                    && t.data["status"] == "running"
                    && t.data.get("teamId").is_none()
                    && cancelled_ancestor(&s.tasks, t.data["parentTaskId"].as_str()).is_none()
            }) {
                Some((id, _)) => Some(id.clone()),
                None => return (401, json!({"error":"unauthorized"})),
            }
        } else {
            None
        };
        if worker_id.is_some()
            && !((path == "/v1/tasks" && (method == "GET" || method == "POST"))
                || path.starts_with("/v1/tasks/")
                || (method == "GET"
                    && ["/v1/agents", "/v1/delegation/usage", "/v1/delegation/policy"].contains(&path)))
        {
            return (403, json!({"error":"forbidden"}));
        }
        if method == "GET" && (path == "/v1/delegation/policy" || path == "/v1/delegation/usage") {
            if query
                .keys()
                .any(|k| !["workspace", "sessionId", "taskId"].contains(&k.as_str()))
            {
                return (400, json!({"error":"invalid_request"}));
            }
            if worker_id
                .as_ref()
                .is_some_and(|id| query.iter().any(|(k, v)| k != "taskId" || v != id))
            {
                return (403, json!({"error":"forbidden"}));
            }
            let s = self.state.lock().unwrap();
            let task_id = worker_id.as_ref().or_else(|| query.get("taskId"));
            let task = match task_id {
                Some(id) => match s.tasks.get(id) {
                    Some(t) => Some(t),
                    None => return (404, json!({"error":"unknown_task"})),
                },
                None => None,
            };
            let workspace = if let Some(t) = task {
                t.workspace.as_deref()
            } else {
                query.get("workspace").map(String::as_str)
            };
            let session = if let Some(t) = task {
                t.session_scope.as_deref()
            } else {
                query.get("sessionId").map(String::as_str)
            };
            let mut resolved =
                match crate::preferences::resolved(workspace, session, task_id.map(String::as_str))
                {
                    Ok(p) => p,
                    Err(message) => {
                        return (400, json!({"error":"invalid_request","message":message}))
                    }
                };
            let configured = resolved.is_some();
            if let Some(parent) = task.and_then(|t| t.policy.as_ref()) {
                let policy = resolved.get_or_insert_with(|| parent.clone());
                for key in ["concurrency", "maxTasks", "maxDepth", "timeoutMs"] {
                    if let (Some(a), Some(b)) = (policy[key].as_u64(), parent[key].as_u64()) {
                        policy[key] = json!(a.min(b));
                    }
                }
            }
            let mut policy = resolved.unwrap_or_else(|| json!({"profile":null,"mode":null,"notificationMode":null,"concurrency":self.max_active,"maxTasks":max_tasks(),"maxDepth":max_depth(),"timeoutMs":900000,"retries":null,"reviewers":null,"routing":null}));
            cap_policy(&mut policy);
            if path.ends_with("policy") {
                return (200, json!({"configured":configured,"policy":policy}));
            }
            let tree = if let Some(t) = task {
                let root = t.data["rootTaskId"].as_str().unwrap_or("");
                let used = s
                    .tasks
                    .values()
                    .filter(|t| {
                        t.data["rootTaskId"] == root && t.data.get("parentTaskId").is_some()
                    })
                    .count() as u64;
                let max = policy["maxTasks"].as_u64().unwrap_or(0);
                let mut tree = json!({"used":used,"remaining":max.saturating_sub(used),"max":max});
                if worker_id.is_some() {
                    let depth = t.data["depth"].as_u64().unwrap_or(0);
                    tree["depth"] = json!(depth);
                    tree["remainingDepth"] = json!(policy["maxDepth"]
                        .as_u64()
                        .unwrap_or(0)
                        .saturating_sub(depth));
                }
                tree
            } else {
                Value::Null
            };
            return (
                200,
                json!({"active":s.active,"max":policy["concurrency"],"tree":tree}),
            );
        }
        if method == "GET" && path == "/v1/agents" {
            let tags: Vec<&str> = query.get("tag").map_or(Vec::new(), |t| t.split('\n').collect());
            let registered = self.agents();
            let mut agents: Vec<&Value> = registered
                .iter()
                .filter(|a| {
                    tags.iter().all(|tag| {
                        a["tags"].as_array().is_some_and(|t| t.iter().any(|v| v == tag))
                    })
                })
                .collect();
            if let Some(id) = worker_id.as_deref() {
                let s = self.state.lock().unwrap();
                let Some(parent) = s.tasks.get(id) else {
                    return (401, json!({"error":"unauthorized"}));
                };
                let policy = match submission_policy(
                    parent.workspace.as_deref(),
                    parent.session_scope.as_deref(),
                    Some((id, parent)),
                ) {
                    Ok(policy) => policy,
                    Err(refusal) => return refusal,
                };
                if delegation_limit_refusal(&s.tasks, parent, policy.as_ref()).is_some() {
                    agents.clear();
                }
                agents.retain(|a| {
                    let agent = a["id"].as_str().unwrap_or("");
                    delegation_refusal(&s.tasks, &registered, id, agent).is_none()
                });
            }
            let agents: Vec<Value> = agents.into_iter().map(listing).collect();
            return (
                200,
                json!({"agents":agents,"revision":crate::revision::report()}),
            );
        }
        if let Some(rest) = path.strip_prefix("/v1/agents/") {
            if let Some(id) = rest.strip_suffix("/check") {
                if id.is_empty() || id.contains('/') {
                    return (404, json!({"error":"not_found"}));
                }
                if method != "POST" {
                    return (405, json!({"error":"method_not_allowed"}));
                }
                if !(body.is_null() || body.as_object().is_some_and(|o| o.is_empty())) {
                    return (400, json!({"error":"invalid_request"}));
                }
                let agent = self.agents().iter().find(|a| a["id"].as_str() == Some(id)).cloned();
                let Some(agent) = agent else {
                    return (404, json!({"error":"unknown_agent"}));
                };
                let (readiness, check) = self.check_readiness(&agent);
                return (200, json!({"agentId":id,"readiness":readiness,"check":check}));
            }
            if rest.is_empty() || rest.contains('/') {
                return (404, json!({"error":"not_found"}));
            }
            if method != "GET" {
                return (405, json!({"error":"method_not_allowed"}));
            }
            let agent = self.agents().iter().find(|a| a["id"].as_str() == Some(rest)).cloned();
            let Some(agent) = agent else {
                return (404, json!({"error":"unknown_agent"}));
            };
            let effective = crate::agent_view::effective(&agent);
            let mut entry = listing(&agent);
            entry["identity"] = effective["identity"].clone();
            entry["effective"] = effective;
            entry["readiness"] = self.readiness_for(&agent);
            return (
                200,
                json!({"agent":entry,"revision":crate::revision::report()}),
            );
        }
        if method == "GET" && path == "/v1/status" {
            return crate::status::answer(self, query);
        }
        if path == "/v1/tasks/preview" {
            if method != "POST" {
                return (405, json!({"error":"method_not_allowed"}));
            }
            return preview_task(self, &body, &worker_id);
        }
        if path == "/v1/tasks" && method == "POST" {
            let Some(obj) = body.as_object() else {
                return (400, json!({"error":"invalid_request"}));
            };
            for k in obj.keys() {
                if ![
                        "agentId",
                        "input",
                        "sessionId",
                        "requestId",
                        "timeoutMs",
                        "waitMs",
                        "parentTaskId",
                        "cwd",
                        "readOnly",
                        "options",
                        "notify",
                        "urgency",
                        "inputReferences",
                        "projectId",
                    ]
                    .contains(&k.as_str())
                {
                    return (
                        400,
                        json!({"error":"unknown_field","message":format!("Unknown request field: {k}")}),
                    );
                }
            }
            if let Some(v) = body.get("notify") {
                if !v
                    .as_str()
                    .is_some_and(crate::preferences::valid_notify_mode)
                {
                    return (
                        400,
                        json!({"error":"invalid_notify","message":"notify must be one of automatic, silent, completion, failure, attention, all"}),
                    );
                }
            }
            if let Some(v) = body.get("urgency") {
                if !v.as_str().is_some_and(crate::preferences::valid_urgency) {
                    return (
                        400,
                        json!({"error":"invalid_urgency","message":"urgency must be one of routine, urgent"}),
                    );
                }
            }
            let Some(agent) = body["agentId"].as_str() else {
                return (404, json!({"error":"unknown_agent"}));
            };
            // One snapshot: a reload must not change the entry halfway through these checks.
            let agents = self.agents();
            let Some(entry) = agents.iter().find(|a| a["id"] == agent) else {
                return (404, json!({"error":"unknown_agent"}));
            };
            if body["input"].as_str().filter(|s| !s.is_empty()).is_none() {
                return (400, json!({"error":"input_required"}));
            }
            // A team prompt composes its participant's role itself, so no default applies to it.
            let role = entry
                .get("_role")
                .filter(|_| !matches!(context, RouteContext::Team(..)));
            if body.get("timeoutMs").is_some()
                && body["timeoutMs"].as_u64().filter(|n| *n > 0).is_none()
            {
                return (400, json!({"error":"invalid_timeout"}));
            }
            if worker_id.is_none() && body.get("parentTaskId").is_some() {
                return (403, json!({"error":"forbidden"}));
            }
            if let Some(parent) = worker_id.as_ref() {
                if body.get("parentTaskId").is_some() && body["parentTaskId"] != *parent {
                    return (403, json!({"error":"forbidden"}));
                }
            }
            if let Some(project) = body.get("projectId") {
                if worker_id.is_some() {
                    return (403, json!({"error":"forbidden"}));
                }
                let (status, answer) = crate::projects::read(project.as_str().unwrap_or(""), &self.state_dir);
                if status != 200 {
                    return (status, answer);
                }
            }
            for key in ["sessionId", "requestId"] {
                if let Some(v) = body.get(key) {
                    if !v.as_str().is_some_and(|s| {
                        (key == "requestId"
                            && matches!(context, RouteContext::Team(..))
                            && s.strip_prefix("team:").is_some_and(|hex| {
                                hex.len() == 64
                                    && hex
                                        .bytes()
                                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                            }))
                            || !s.is_empty()
                                && s.len() <= 128
                                && s.bytes()
                                    .all(|c| c.is_ascii_alphanumeric() || b"_.~-".contains(&c))
                    }) {
                        return (
                            400,
                            json!({"error":format!("invalid_{}",if key=="sessionId" {"session_id"} else {"request_id"})}),
                        );
                    }
                }
            }
            let cap = max_timeout();
            if body["timeoutMs"]
                .as_u64()
                .is_some_and(|n| n > i64::MAX as u64 || (cap > 0 && n > cap))
            {
                return (400, json!({"error":"invalid_timeout"}));
            }
            let options = body.get("options").unwrap_or(&Value::Null);
            if let Err(refusal) = crate::agent_options::resolve(entry, options) {
                return refusal;
            }
            let read_only = match body.get("readOnly") {
                None => false,
                Some(Value::Bool(value)) => *value,
                Some(_) => {
                    return (
                        400,
                        json!({"error":"invalid_read_only","message":"readOnly must be true or false"}),
                    )
                }
            };
            if let Some(message) = read_only.then(|| read_only_refusal(entry)).flatten() {
                return (400, json!({"error":"read_only_unsupported","message":message}));
            }
            // A team's cwd is the worktree the relay made itself, outside the agent's roots.
            let cwd = match body.get("cwd").filter(|v| !v.is_null()) {
                Some(requested) if !matches!(context, RouteContext::Team(..)) => {
                    match resolve_cwd(entry, requested) {
                        Ok(cwd) => Some(cwd),
                        Err(refusal) => return refusal,
                    }
                }
                _ => None,
            };
            let task_cwd = match context {
                RouteContext::Team(team) => team.cwd.and_then(std::path::Path::to_str),
                _ => cwd.as_deref(),
            };
            if let Some(message) = read_only.then(|| cwd_required(entry, task_cwd)).flatten() {
                return (400, json!({"error":"cwd_required","message":message}));
            }
            let input = body["input"].as_str().unwrap_or("");
            if let Some(refusal) = read_only.then(|| option_like_input(entry, role, input)).flatten() {
                return refusal;
            }
            let refs_resolution = resolve_input_references(self, &body, entry, &caller_principals(&worker_id));
            let preview_bindings: Vec<Value> = refs_resolution.clone().unwrap_or_default();
            {
                let mut probe = body.clone();
                if !preview_bindings.is_empty() {
                    probe["inputReferenceBindings"] = json!(preview_bindings);
                }
                if let Some(refusal) = input_overflow(entry, role, &probe) {
                    return refusal;
                }
                // stdio has no relay byte limit, but HTTP reference requests
                // were already refused inside resolve; keep the probe honest.
                let _ = &probe;
            }
            let mut request = body.clone();
            // Absent, null and {} ask for the same options when a requestId is replayed.
            if options.is_null() || options.as_object().is_some_and(|o| o.is_empty()) {
                request.as_object_mut().unwrap().remove("options");
            }
            // Absent and false are the same request when a requestId is replayed.
            if !read_only {
                request.as_object_mut().unwrap().remove("readOnly");
            }
            if let RouteContext::Team(team) = context {
                request["teamId"] = json!(team.run);
                request["participantId"] = json!(team.participant);
                request["assignmentId"] = json!(team.assignment);
                request["attemptId"] = json!(team.attempt);
                if let Some(cwd) = team.cwd {
                    let Some(cwd) = cwd.to_str() else {
                        return (400, json!({"error":"invalid_cwd"}));
                    };
                    if self
                        .agents()
                        .iter()
                        .any(|a| a["id"] == agent && a["type"] == "http")
                    {
                        return (400, json!({"error":"invalid_cwd"}));
                    }
                    request["cwd"] = json!(cwd);
                }
            }
            if let RouteContext::Workflow(workflow_id, step_id) = context {
                request["workflowId"] = json!(workflow_id);
                request["stepId"] = json!(step_id);
            }
            request.as_object_mut().unwrap().remove("waitMs");
            if let Some(v) = body.get("waitMs") {
                if v.as_u64().filter(|n| (1..=max_wait_ms()).contains(n)).is_none() {
                    return invalid_wait();
                }
            }
            let takes_parent_project = worker_id.is_some() && cwd.is_none();
            let folder = cwd.as_deref().or_else(|| entry["cwd"].as_str()).map(std::path::Path::new);
            let blocked = matches!(context, RouteContext::Public).then(|| start_refusal(entry, cwd.as_deref())).flatten();
            let place = match (created, context) {
                (Some(created), _) => created.map(Place::Project),
                _ if body.get("projectId").is_some() => Ok(Place::Project(body["projectId"].as_str().map(str::to_owned))),
                _ if takes_parent_project => Ok(Place::Project(None)),
                (_, RouteContext::Team(team)) => self.projects.of_run(team.run, team.source_repo, folder).map(Place::Project),
                _ => folder.map_or(Ok(Place::Project(None)), |folder| self.projects.place(folder)),
            };
            let admission = if matches!(context, RouteContext::Public) {
                Some(self.update_gate.lock())
            } else {
                None
            };
            let mut s = self.state.lock().unwrap();
            let parent_scope = worker_id.as_ref().and_then(|id| s.tasks.get(id));
            let place = match parent_scope.filter(|_| takes_parent_project) {
                Some(parent) => Ok(Place::Project(parent.data["projectId"].as_str().map(str::to_owned))),
                None => place,
            };
            let team_workspace = match context {
                RouteContext::Team(team) => team
                    .source_repo
                    .and_then(std::path::Path::to_str)
                    .map(str::to_owned),
                _ => None,
            };
            // A child keeps its parent's policy scope whatever cwd it asks for.
            let workspace = match parent_scope {
                Some(parent) => parent.workspace.clone(),
                None => team_workspace
                    .or_else(|| cwd.clone())
                    .or_else(|| request["cwd"].as_str().map(str::to_owned))
                    .or_else(|| entry["cwd"].as_str().map(str::to_owned)),
            };
            let session_scope = parent_scope
                .and_then(|t| t.session_scope.clone())
                .or_else(|| {
                    if worker_id.is_none() {
                        body["sessionId"].as_str().map(str::to_owned)
                    } else {
                        None
                    }
                });
            if let Some(parent) = worker_id.as_ref() {
                let Some(p) = s.tasks.get(parent) else {
                    return (401, json!({"error":"unauthorized"}));
                };
                if p.token.as_deref() != worker
                    || p.data["status"] != "running"
                    || cancelled_ancestor(&s.tasks, p.data["parentTaskId"].as_str()).is_some()
                {
                    return (401, json!({"error":"unauthorized"}));
                }
                if let Some(refusal) = delegation_refusal(&s.tasks, &self.agents(), parent, agent) {
                    return refusal;
                }
                let root = p.data["rootTaskId"].as_str().unwrap_or(parent).to_owned();
                let depth = p.data["depth"].as_u64().unwrap_or(0) + 1;
                for key in ["workflowId", "stepId"] {
                    if let Some(v) = p.data.get(key) {
                        request[key] = v.clone();
                    }
                }
                request["parentTaskId"] = json!(parent);
                request["rootTaskId"] = json!(root);
                request["depth"] = json!(depth);
                if request.get("sessionId").is_none() {
                    request["sessionId"] = p.data["sessionId"].clone();
                }
            }
            if let Some(req) = body["requestId"].as_str() {
                if let Some(t) = s.tasks.values().find(|t| {
                    t.data["agentId"] == agent
                        && t.data["requestId"] == req
                        && t.request.get("teamId") == request.get("teamId")
                        && t.request.get("participantId") == request.get("participantId")
                        && t.request.get("attemptId") == request.get("attemptId")
                        && t.data.get("parentTaskId") == request.get("parentTaskId")
                }) {
                    if t.request != request {
                        return (409, json!({"error":"request_id_conflict"}));
                    }
                    return (200, visible(&t.data, false));
                }
            }
            if let Err(e) = &refs_resolution {
                return e.clone();
            }
            let mut queue_for_barrier = false;
            if let Some(ref guard) = admission {
                if guard.drain.is_held()
                    || guard.barrier.as_ref().is_some_and(|b| !b["transactionId"].is_null())
                {
                    queue_for_barrier = true;
                } else if let Some(refusal) = crate::update_gate::Gate::refusal(guard) {
                    return refusal;
                }
            }
            let parent = worker_id.as_deref().and_then(|id| Some((id, s.tasks.get(id)?)));
            let policy = match submission_policy(workspace.as_deref(), session_scope.as_deref(), parent) {
                Ok(policy) => policy,
                Err(refusal) => return refusal,
            };
            if let Some(refusal) =
                parent.and_then(|(_, task)| delegation_limit_refusal(&s.tasks, task, policy.as_ref()))
            {
                return refusal;
            }
            if let Some(timeout) = policy.as_ref().and_then(|p| p["timeoutMs"].as_u64()) {
                if body["timeoutMs"].as_u64().is_some_and(|n| n > timeout) {
                    return (
                        400,
                        json!({"error":"invalid_timeout","message":"timeoutMs exceeds delegation policy"}),
                    );
                }
            }
            let notify_mode = crate::preferences::effective_mode(
                body.get("notify").and_then(Value::as_str),
                policy.as_ref().and_then(|p| p["notificationMode"].as_str()),
            );
            let capacity = max_stored_tasks() as usize;
            if !queue_for_barrier && !make_room(&mut s, capacity) {
                return (429, json!({"error":"queue_full"}));
            }
            let project = match place {
                Ok(Place::Project(project)) => Ok(project),
                Ok(Place::NewRepository(..)) if queue_for_barrier || blocked.is_some() => Ok(None),
                Ok(Place::NewRepository(repository, deadline)) => {
                    drop(s);
                    drop(admission);
                    let created = self.projects.create(&repository, deadline);
                    return self.route_inner(method, path, query, body, worker, context, Some(created));
                }
                Err(reason) => Err(reason),
            };
            let id = uuid::Uuid::new_v4().to_string();
            let mut data = request.clone();
            if data.get("timeoutMs").is_none() {
                data["timeoutMs"] = self
                    .agents()
                    .iter()
                    .find(|a| a["id"] == agent)
                    .and_then(|a| a.get("timeoutMs"))
                    .cloned()
                    .unwrap_or(json!(default_timeout()));
            }
            if let Some(timeout) = policy.as_ref().and_then(|p| p["timeoutMs"].as_u64()) {
                data["timeoutMs"] =
                    json!(data["timeoutMs"].as_u64().unwrap_or(timeout).min(timeout));
            }
            let recorded = match context {
                RouteContext::Team(team) => team.role,
                _ => role,
            };
            if let Some(role) = recorded {
                record_role(&mut data, role);
            }
            // The request keeps the caller's spelling for replays; the task runs in the real path.
            if let Some(cwd) = cwd {
                data["cwd"] = json!(cwd);
            }
            if let Ok(Some(project)) = &project {
                data["projectId"] = json!(project);
            }
            data["id"] = json!(id);
            if data.get("rootTaskId").is_none() {
                data["rootTaskId"] = json!(id);
                data["depth"] = json!(0);
            }
            data["notify"] = json!(notify_mode);
            data["urgency"] = json!(body
                .get("urgency")
                .and_then(Value::as_str)
                .unwrap_or("routine"));
            data["createdAt"] = json!(now());
            if data.get("sessionId").is_none() {
                data["sessionId"] = json!(uuid::Uuid::new_v4().to_string());
            }
            if !preview_bindings.is_empty() {
                match mint_consumer_references(self, &preview_bindings, &id) {
                    Ok(bindings) => { data["inputReferenceBindings"] = json!(bindings); }
                    Err(e) => return e,
                }
            }
            let data = TaskData::queued(data);
            if queue_for_barrier {
                let submitter = worker_id
                    .as_ref()
                    .map(|w| format!("worker:{w}"))
                    .unwrap_or_else(|| crate::intake_queue::owner_submitter(&self.state_dir));
                let workspace_id = workspace
                    .as_deref()
                    .map(|w| std::fs::canonicalize(w).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| w.to_owned()))
                    .unwrap_or_default();
                let client_task_id = body["requestId"].as_str().map(str::to_owned).unwrap_or_else(|| id.clone());
                let fp = crate::intake_queue::fingerprint(&request);
                let receipt_at = data["createdAt"].as_str().unwrap_or("").to_owned();
                let stored = json!({"data":*data,"request":request}).to_string();
                return match self.intake.enqueue(&submitter, &workspace_id, &client_task_id, &fp, &stored, &id, &receipt_at) {
                    Ok(enq) => {
                        // A replay returns the original task; consumer refs
                        // minted above for this fresh id are throwaway.
                        if enq.replay {
                            revoke_consumer_references(self, &id);
                        } else if let Some(parent) = worker_id.as_ref().and_then(|parent| s.tasks.get_mut(parent)) {
                            parent.stored_children.push(id.clone());
                        }
                        let shape = self.intake.current_entry(&enq.task_id).ok().flatten().map(|e| e.visible()).or_else(|| self.intake.get_dedupe_by_task(&enq.task_id).ok().flatten().map(|e| e.visible())).unwrap_or_else(|| visible(&data, false));
                        (if enq.replay { 200 } else { 202 }, shape)
                    }
                    Err(crate::intake_queue::EnqueueError::Conflict) => { revoke_consumer_references(self, &id); (409, json!({"error":"request_id_conflict"})) }
                    Err(crate::intake_queue::EnqueueError::Full) => { revoke_consumer_references(self, &id); (429, json!({"error":"intake_queue_full"})) }
                    Err(crate::intake_queue::EnqueueError::StorageFull(m)) => { revoke_consumer_references(self, &id); (507, json!({"error":"intake_storage_full","message":m})) }
                    Err(crate::intake_queue::EnqueueError::Other(m)) => { revoke_consumer_references(self, &id); (500, json!({"error":"intake_unavailable","message":m})) }
                };
            }
            if !matches!(context, RouteContext::Workflow(..)) {
                if let Some(req_id) = body["requestId"].as_str().map(str::to_owned) {
                    let submitter = match context {
                        RouteContext::Team(team) => format!("team:{}:{}", team.run, team.participant),
                        _ => worker_id.as_ref().map(|w| format!("worker:{w}")).unwrap_or_else(|| crate::intake_queue::owner_submitter(&self.state_dir)),
                    };
                    let workspace_id = workspace.as_deref().map(|w| std::fs::canonicalize(w).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| w.to_owned())).unwrap_or_default();
                    let fp = crate::intake_queue::fingerprint(&request);
                    let receipt_at = data["createdAt"].as_str().unwrap_or("").to_owned();
                    match self.intake.reserve_normal(&submitter, &workspace_id, &req_id, &fp, &id, &receipt_at, &data.to_string()) {
                        Ok(enq) if enq.replay => {
                            revoke_consumer_references(self, &id);
                            if let Some(existing) = s.tasks.get(&enq.task_id) { return (200, visible(&existing.data, false)); }
                            if let Ok(Some(e)) = self.intake.current_entry(&enq.task_id) { return (200, e.visible()); }
                            if let Ok(Some(e)) = self.intake.get_dedupe_by_task(&enq.task_id) { return (200, e.visible()); }
                            return (200, visible(&data, false));
                        }
                        Ok(_) => {}
                        Err(crate::intake_queue::EnqueueError::Conflict) => { revoke_consumer_references(self, &id); return (409, json!({"error":"request_id_conflict"})); }
                        Err(crate::intake_queue::EnqueueError::StorageFull(m)) => { revoke_consumer_references(self, &id); return (507, json!({"error":"intake_storage_full","message":m})); }
                        Err(crate::intake_queue::EnqueueError::Other(m)) => { revoke_consumer_references(self, &id); return (500, json!({"error":"intake_unavailable","message":m})); }
                        Err(crate::intake_queue::EnqueueError::Full) => { revoke_consumer_references(self, &id); return (429, json!({"error":"intake_queue_full"})); }
                    }
                }
            }
            if let Some(refusal) = blocked {
                revoke_consumer_references(self, &id);
                let _ = self.intake.release_reservation(&id);
                return (503, refusal);
            }
            let delegator = worker_id.clone().unwrap_or_else(|| "owner".into());
            let accepted = visible(&data, false);
            let task = Task {
                data,
                request,
                team: match context {
                    RouteContext::Team(team) => Some(TeamAdmission {
                        role: team.role.cloned().unwrap_or(Value::Null),
                        channel: entry["communication"] != "none",
                    }),
                    _ => None,
                },
                cancel: Arc::new(AtomicBool::new(false)),
                token: None,
                active: false,
                pid: None,
                http: false,
                team_revoked: false,
                delegator,
                policy,
                workspace,
                session_scope,
                stored_children: vec![],
            };
            if self.admit(&mut s, task).is_err() {
                revoke_consumer_references(self, &id);
                let _ = self.intake.release_reservation(&id);
                return (500, json!({"error":"journal_error"}));
            }
            crate::project_folders::log_failure(&id, &project);
            drop(admission);
            self.drain(&mut s);
            if let Some(ms) = body["waitMs"].as_u64() {
                s = self.wait_for_end(s, &id, ms);
                return s
                    .tasks
                    .get(&id)
                    .map_or((404, json!({"error":"unknown_task"})), |t| {
                        (200, waited(visible(&t.data, false), Some(ms)))
                    });
            }
            return (202, accepted);
        }
        if path == "/v1/tasks" && method == "GET" {
            let s = self.state.lock().unwrap();
            let mut tasks: Vec<Value> = s
                .tasks
                .values()
                .filter(|t| {
                    worker_id
                        .as_ref()
                        .is_none_or(|id| t.data["parentTaskId"] == *id)
                        && query
                            .get("sessionId")
                            .is_none_or(|v| t.data["sessionId"] == *v)
                        && query.get("status").is_none_or(|v| t.data["status"] == *v)
                })
                .map(|t| {
                    let v = visible(&t.data, false);
                    if query.get("includeOutput").is_some_and(|x| x == "false") { strip_output(v) } else { v }
                })
                .collect();
            if query.get("status").is_none_or(|v| v == "queued") {
                let known: std::collections::HashSet<String> = tasks.iter().filter_map(|t| t["id"].as_str().map(str::to_owned)).collect();
                if let Ok(entries) = self.intake.list_queued(1000) {
                    for e in entries {
                        if known.contains(&e.task_id) { continue; }
                        if let Some(w) = worker_id.as_ref() {
                            if e.request()["parentTaskId"] != *w { continue; }
                        }
                        let shape = e.visible();
                        if query.get("sessionId").is_some_and(|v| shape["sessionId"] != *v) { continue; }
                        tasks.push(if query.get("includeOutput").is_some_and(|x| x == "false") { strip_output(shape) } else { shape });
                    }
                }
            }
            tasks.sort_by(|a, b| b["createdAt"].as_str().cmp(&a["createdAt"].as_str()));
            tasks.truncate(
                query
                    .get("limit")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(100),
            );
            return (200, json!({"tasks":tasks}));
        }
        if let Some(rest) = path.strip_prefix("/v1/tasks/") {
            let (id, cancel) = rest
                .strip_suffix("/cancel")
                .map(|v| (v, true))
                .unwrap_or((rest, false));
            let cancel_request = (cancel && method == "POST") || (!cancel && method == "DELETE");
            let _dispatch = cancel_request.then(crate::session_resume::lock_dispatch);
            let mut s = self.state.lock().unwrap();
            if let Some(task) = s.tasks.get(id) {
                if worker_id.as_ref().is_some_and(|parent| task.data["parentTaskId"] != *parent) {
                    return (403, json!({"error":"forbidden"}));
                }
            } else {
                match self.intake.current_entry(id) {
                    Ok(Some(entry)) => {
                        if worker_id.as_ref().is_some_and(|w| entry.request()["parentTaskId"] != *w) {
                            return (403, json!({"error":"forbidden"}));
                        }
                        if cancel_request {
                            return match self.cancel_stored(id) {
                                Ok(Some(cancelled)) if cancelled.status == "cancelled" => (200, cancelled.visible()),
                                Ok(_) => (200, entry.visible()),
                                Err(m) => (500, json!({"error":"intake_unavailable","message":m})),
                            };
                        }
                    }
                    Ok(None) => return (404, json!({"error":"unknown_task"})),
                    Err(m) => return (500, json!({"error":"intake_unavailable","message":m})),
                }
            }
            if cancel_request {
                let order = subtree_ids(&s, id);
                let wanted: std::collections::HashSet<&str> =
                    order.iter().map(String::as_str).collect();
                let mut stale = Vec::new();
                let mut result = Value::Null;
                for task_id in &order {
                    let Some(t) = s.tasks.get_mut(task_id) else {
                        continue;
                    };
                    if terminal(&t.data) {
                        if task_id != id && t.data["status"] != "cancelled" {
                            t.data.supersede(id);
                            stale.push(task_id.clone());
                        }
                    } else {
                        self.cancel_task(t, id);
                    }
                    self.cancel_stored_children(t);
                    if task_id == id {
                        result = visible(&t.data, false);
                    }
                }
                if !stale.is_empty() {
                    if let Err(e) = self.journal.mark_stale(&stale) {
                        log!("failed to mark stale outcomes: {e}");
                    }
                }
                s.queue.retain(|queued| !wanted.contains(queued.as_str()));
                return (200, result);
            }
            if !cancel && method == "GET" {
                if query.get("includeOutput").is_some_and(|v| !matches!(v.as_str(), "true" | "false")) {
                    return (400, json!({"error":"invalid_request"}));
                }
                if query.get("waitMs").is_some_and(|v| {
                    v.parse::<u64>()
                        .ok()
                        .filter(|n| (1..=max_wait_ms()).contains(n))
                        .is_none()
                }) {
                    return invalid_wait();
                }
                if let Some(ms) = query.get("waitMs").and_then(|v| v.parse::<u64>().ok()) {
                    s = self.wait_for_end(s, id, ms);
                }
                let include_output = !query.get("includeOutput").is_some_and(|v| v == "false");
                let include_input = query.get("includeInput").is_some_and(|v| v == "true");
                let found = match s.tasks.get(id) {
                    Some(task) => Some(visible(&task.data, include_input)),
                    None => match self.stored_task(id) {
                        Ok(stored) => stored,
                        Err(m) => return (500, json!({"error":"intake_unavailable","message":m})),
                    },
                };
                let Some(found) = found else { return (404, json!({"error":"unknown_task"})) };
                let v = waited(found, query.get("waitMs").and_then(|v| v.parse().ok()));
                return (200, if include_output { v } else { strip_output(v) });
            }
        }
        if path.starts_with("/v1/tasks/")
            || ["/v1/tasks", "/v1/agents", "/v1/status", "/v1/delegation/policy", "/v1/delegation/usage"].contains(&path)
        {
            return (405, json!({"error":"method_not_allowed"}));
        }
        (404, json!({"error":"not_found"}))
    }
}

fn sample_pid_resources(pid: u32) -> Option<Value> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let rss_kb = status
            .lines()
            .find_map(|line| line.strip_prefix("VmRSS:"))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|n| n.parse::<u64>().ok())?;
        let cpu_seconds = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                let after = stat.rsplit_once(") ")?.1;
                let fields: Vec<&str> = after.split_whitespace().collect();
                let utime: u64 = fields.get(11)?.parse().ok()?;
                let stime: u64 = fields.get(12)?.parse().ok()?;
                let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
                if hz > 0 {
                    Some(((utime + stime) as f64) / (hz as f64))
                } else {
                    None
                }
            });
        Some(json!({
            "pid": pid,
            "rssBytes": rss_kb.saturating_mul(1024),
            "cpuSeconds": cpu_seconds,
            "sampledAt": now(),
        }))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let out = std::process::Command::new("/bin/ps")
            .args(["-o", "rss=", "-p", &pid.to_string()])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let rss_kb = String::from_utf8_lossy(&out.stdout).trim().parse::<u64>().ok()?;
        Some(json!({
            "pid": pid,
            "rssBytes": rss_kb.saturating_mul(1024),
            "cpuSeconds": Value::Null,
            "sampledAt": now(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn task(id: &str, root: &str, status: &str, active: bool) -> Task {
        task_with(id, root, status, active, json!({}))
    }
    fn task_with(id: &str, root: &str, status: &str, active: bool, fields: Value) -> Task {
        let mut data = json!({"id":id,"rootTaskId":root,"status":status,"createdAt":id});
        data.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        Task {
            data: TaskData::fixture(data),
            request: json!({}),
            team: None,
            cancel: Arc::new(AtomicBool::new(false)),
            token: None,
            active,
            pid: None,
            http: false,
            team_revoked: false,
            delegator: "owner".into(),
            policy: None,
            workspace: None,
            session_scope: None,
            stored_children: vec![],
        }
    }
    #[test]
    fn a_worker_may_delegate_only_where_its_agent_and_its_chain_allow() {
        let agents = [
            json!({"id":"lead","delegateTo":["helper"]}),
            json!({"id":"unnamed"}),
            json!({"id":"closed","delegateTo":[]}),
            json!({"id":"any","delegateTo":["*"]}),
        ];
        let mut tasks = HashMap::new();
        for (id, agent, parent) in [
            ("lead-task", "lead", None),
            ("unnamed-task", "unnamed", None),
            ("closed-task", "closed", None),
            ("any-task", "any", Some("lead-task")),
            ("removed-task", "removed", None),
        ] {
            let fields = json!({"agentId": agent, "parentTaskId": parent});
            tasks.insert(id.to_owned(), task_with(id, "root", "running", true, fields));
        }
        let (not_allowed, cycle) = ((403, "delegation_not_allowed"), (409, "delegation_cycle"));
        for (parent, agent, expected) in [
            ("lead-task", "helper", None),
            ("lead-task", "any", Some(not_allowed)),
            ("unnamed-task", "helper", Some(not_allowed)),
            ("closed-task", "helper", Some(not_allowed)),
            ("any-task", "helper", None),
            ("any-task", "any", Some(cycle)),
            ("any-task", "lead", Some(cycle)),
            ("removed-task", "helper", Some(not_allowed)),
            ("gone-task", "helper", Some(not_allowed)),
        ] {
            let refusal = delegation_refusal(&tasks, &agents, parent, agent);
            let expected = expected.map(|(status, code)| (status, json!({"error": code})));
            assert_eq!(refusal, expected, "{parent} to {agent}");
        }
    }
    #[test]
    fn a_task_tree_stops_at_its_depth_and_at_its_number_of_tasks() {
        let mut tasks = HashMap::new();
        for (id, root, fields) in [
            ("a", "a", json!({"depth": 0})),
            ("b", "a", json!({"depth": 1, "parentTaskId": "a"})),
            ("c", "a", json!({"depth": 2, "parentTaskId": "b"})),
            ("other", "other", json!({"depth": 0})),
        ] {
            tasks.insert(id.to_owned(), task_with(id, root, "running", true, fields));
        }
        let (deep, spent) = ((409, "delegation_depth_exceeded"), (429, "delegation_budget_exhausted"));
        for (parent, policy, expected) in [
            ("b", None, None),
            ("c", None, Some(deep)),
            ("c", Some(json!({"maxDepth":3})), None),
            ("a", Some(json!({"maxDepth":0})), Some(deep)),
            ("a", Some(json!({"maxTasks":2})), Some(spent)),
            ("a", Some(json!({"maxTasks":3})), None),
            ("other", Some(json!({"maxTasks":1})), None),
        ] {
            let refusal = delegation_limit_refusal(&tasks, &tasks[parent], policy.as_ref());
            let expected = expected.map(|(status, code)| (status, json!({"error": code})));
            assert_eq!(refusal, expected, "{parent} with {policy:?}");
        }
    }
    #[test]
    fn a_host_without_sandbox_exec_refuses_a_sandboxed_read_only_task() {
        crate::sandbox::EXEC.set("/nonexistent/sandbox-exec");
        let dir = crate::testing::temp_dir().join(format!("relay-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let agent = json!({"id":"boxed","type":"command","command":"/bin/echo","cwd":"/","readOnly":{"sandbox":true}});
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let engine = Engine::new(vec![agent.clone()], journal, &dir).unwrap();
        let body = json!({"agentId":"boxed","input":"x","readOnly":true});
        let (status, reply) = engine.route("POST", "/v1/tasks", &BTreeMap::new(), body, None);
        assert_eq!((status, &reply["message"]), (400, &json!("agent boxed runs read-only tasks under sandbox-exec, which is available on macOS only")));
        assert_eq!(listing(&agent)["readOnly"], "unsupported");
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn a_queued_sandboxed_task_is_not_run_once_nothing_names_a_cwd() {
        let agent = json!({"id":"boxed","type":"command","command":"/bin/echo","readOnly":{"sandbox":true}});
        let data = json!({"input":"--looks-like-an-option","readOnly":true});
        if !crate::sandbox::available() {
            assert_eq!(entry_refusal(&agent, &data).unwrap().0, "read_only_unsupported");
            return;
        }
        assert_eq!(entry_refusal(&agent, &data).unwrap().0, "cwd_required");
        let mut with_cwd = agent.clone();
        with_cwd["cwd"] = json!("/");
        // A profile with no args has nothing for the input to override.
        assert_eq!(entry_refusal(&with_cwd, &data), None);
    }
    // Public submissions refuse readOnly here, so only a team task can wait with it.
    #[test]
    fn a_queued_read_only_task_is_not_run_once_a_reload_drops_the_profile() {
        let dir = crate::testing::temp_dir().join(format!("relay-reload-{}", uuid::Uuid::new_v4()));
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let guarded = json!({"id":"echo","type":"command","command":"/bin/echo","readOnly":{"args":["-n"]}});
        let engine = Engine::new(vec![guarded], journal, &dir).unwrap();
        // Over HTTP nothing could keep the promise.
        engine.set_agents(vec![json!({"id":"echo","type":"http","url":"http://127.0.0.1:9/"})]);
        let mut s = engine.state.lock().unwrap();
        let queued = task_with("t", "t", "queued", false, json!({"agentId":"echo","readOnly":true}));
        s.tasks.insert("t".into(), queued);
        s.queue.push_back("t".into());
        engine.drain(&mut s);
        assert_eq!(s.tasks["t"].data["status"], "failed");
        assert!(s.tasks["t"].data["error"].as_str().unwrap().starts_with("read_only_unsupported: "));
        drop(s);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn team_writer_isolates_attempt_failures_and_flushes_in_order() {
        use rusqlite::Connection;
        let dir =
            crate::testing::temp_dir().join(format!("relay-team-isolation-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("team_schema.sql")).unwrap();
        db.execute_batch("INSERT INTO runs VALUES('run','objective','lead','build',NULL,1,0,'{}',0,0,NULL); INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated) VALUES('bad','run','assignment',1,'bad','prompt','research','preparing',0,0),('good','run','assignment',1,'good','prompt','research','preparing',0,0); CREATE TRIGGER fail_bad BEFORE UPDATE ON attempts WHEN NEW.id='bad' BEGIN SELECT RAISE(FAIL,'forced failure'); END;").unwrap();
        let writer = team_writer(dir.clone());
        for (id, status) in [
            ("bad", "queued"),
            ("bad", "completed"),
            ("good", "queued"),
            ("good", "completed"),
        ] {
            writer
                .send(TeamWrite::Transition(
                    json!({"teamId":"run", "attemptId":id, "id":id, "status":status}),
                ))
                .unwrap();
        }
        let (bad_tx, bad_rx) = std::sync::mpsc::channel();
        writer.send(TeamWrite::Flush("bad".into(), bad_tx)).unwrap();
        let (good_tx, good_rx) = std::sync::mpsc::channel();
        writer
            .send(TeamWrite::Flush("good".into(), good_tx))
            .unwrap();
        good_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(bad_rx.recv_timeout(Duration::from_millis(100)).is_err());
        let good: String = db
            .query_row("SELECT status FROM attempts WHERE id='good'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(good, "completed");
        db.execute_batch("DROP TRIGGER fail_bad").unwrap();
        bad_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let bad: String = db
            .query_row("SELECT status FROM attempts WHERE id='bad'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(bad, "completed");
        let count: i64 = db
            .query_row(
                "SELECT count(*) FROM events WHERE json_extract(body,'$.attemptId')='bad'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 2);
        drop(writer);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn team_writer_retries_contention_and_preserves_terminal_transition() {
        use rusqlite::{params, Connection};
        let dir = crate::testing::temp_dir().join(format!("relay-team-writer-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("team_schema.sql")).unwrap();
        db.execute_batch("INSERT INTO runs VALUES('run','objective','lead','build',NULL,1,0,'{}',0,0,NULL); INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated) VALUES('attempt','run','assignment',1,'request','prompt','research','preparing',0,0);").unwrap();
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        let writer = team_writer(dir.clone());
        let task = |status| json!({"teamId":"run", "attemptId":"attempt", "id":"task", "status":status, "output":"done"});
        for status in ["queued", "running", "completed", "running", "completed"] {
            writer.send(TeamWrite::Transition(task(status))).unwrap();
        }
        let (done, finished) = std::sync::mpsc::channel();
        writer
            .send(TeamWrite::Flush("attempt".into(), done))
            .unwrap();
        assert!(finished.recv_timeout(Duration::from_millis(100)).is_err());
        std::thread::sleep(Duration::from_secs(2));
        db.execute_batch("COMMIT").unwrap();
        finished.recv_timeout(Duration::from_secs(5)).unwrap();
        let (status, result): (String, String) = db
            .query_row(
                "SELECT status,result FROM attempts WHERE id=?",
                params!["attempt"],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(status, "completed");
        assert_eq!(
            serde_json::from_str::<Value>(&result).unwrap()["output"],
            "done"
        );
        let count: i64 = db
            .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 3);
        drop(writer);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn closing_team_revokes_running_and_queued_task_credentials_permanently() {
        let dir = crate::testing::temp_dir().join(format!("relay-revoke-{}", uuid::Uuid::new_v4()));
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let engine = Engine::new(vec![], journal, &dir).unwrap();
        {
            let mut state = engine.state.lock().unwrap();
            for (id, run, status) in [
                ("running", "closed", "running"),
                ("queued", "closed", "queued"),
                ("other", "other", "running"),
            ] {
                let scope = json!({"teamId":run,"participantId":"worker"});
                let mut t = task_with(id, id, status, status == "running", scope);
                t.token = Some(id.to_owned());
                state.tasks.insert(id.to_owned(), t);
            }
        }
        assert!(engine.team_scope("running").is_some());
        engine.revoke_team("closed");
        assert!(engine.team_scope("running").is_none());
        {
            // A queued task may start after closure and receive a fresh token.
            let mut state = engine.state.lock().unwrap();
            let queued = state.tasks.get_mut("queued").unwrap();
            engine.change_state(queued, "running", json!({}));
            queued.token = Some("fresh".to_owned());
        }
        assert!(engine.team_scope("fresh").is_none());
        assert_eq!(
            engine.team_scope("other"),
            Some(("other".into(), "worker".into()))
        );
        // A task dispatched after reopening has a new, valid credential.
        {
            let mut state = engine.state.lock().unwrap();
            let scope = json!({"teamId":"closed","participantId":"worker"});
            let mut t = task_with("new", "new", "running", true, scope);
            t.token = Some("new".into());
            state.tasks.insert("new".into(), t);
        }
        assert!(engine.team_scope("new").is_some());
        drop(engine);
        std::fs::remove_dir_all(dir).unwrap();
    }
    fn reserved_key(engine: &Engine, id: &str) {
        engine.intake.reserve_normal("owner", "", id, "", id, &now(), "{}").unwrap();
    }
    fn granted_result(engine: &Engine, reader: &str) -> String {
        let store = engine.output_store();
        let output = store.publish("source", "source", "owner", b"report", false).unwrap();
        store.create_consumer_reference(&output.object_id, reader).unwrap().ref_id
    }
    fn readable(engine: &Engine, reference: &str) -> bool {
        engine.output_store().resolve(reference, &crate::output_store::Principal::owner()).is_ok()
    }
    #[test]
    fn a_queued_child_of_a_cancelled_parent_ends_like_any_other_task() {
        let dir = crate::testing::temp_dir().join(format!("relay-drain-{}", uuid::Uuid::new_v4()));
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let engine = Engine::new(vec![], journal, &dir).unwrap();
        let fields = json!({"parentTaskId":"parent","agentId":"missing"});
        {
            let mut state = engine.state.lock().unwrap();
            state.tasks.insert("parent".into(), task("parent", "parent", "cancelled", false));
            state.tasks.insert("child".into(), task_with("child", "parent", "queued", false, fields));
            state.queue.push_back("child".into());
        }
        reserved_key(&engine, "child");
        let granted = granted_result(&engine, "child");
        let waiter = std::thread::spawn({
            let engine = engine.clone();
            move || {
                let wait = BTreeMap::from([("waitMs".to_owned(), "5000".to_owned())]);
                let (_, heard) = engine.route("GET", "/v1/tasks/child", &wait, json!({}), None);
                (heard, Instant::now())
            }
        });
        std::thread::sleep(Duration::from_millis(200));
        assert!(!waiter.is_finished());
        let cancelled = {
            let mut state = engine.state.lock().unwrap();
            engine.drain(&mut state);
            assert_eq!(state.active, 0);
            assert!(state.queue.is_empty());
            Instant::now()
        };
        let (heard, at) = waiter.join().unwrap();
        assert!(at - cancelled < Duration::from_millis(100), "{:?}", at - cancelled);
        assert_eq!(
            [&heard["status"], &heard["cancelledBy"], &heard["cancellationConfirmed"]],
            [&json!("cancelled"), &json!("parent"), &json!(true)]
        );
        assert_eq!(engine.journal.task_status("child").unwrap().as_deref(), Some("cancelled"));
        assert_eq!(engine.intake.get_dedupe_by_task("child").unwrap().unwrap().status, "cancelled");
        assert!(!readable(&engine, &granted));
        drop(engine);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn a_cancelled_parent_takes_its_stored_children_with_it() {
        let dir = crate::testing::temp_dir().join(format!("relay-stored-child-{}", uuid::Uuid::new_v4()));
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let agents = json!([{"id":"lead","type":"command","command":"/bin/true","delegateTo":["echo"]}, {"id":"echo","type":"command","command":"/bin/true"}]);
        let engine = Engine::new(agents.as_array().unwrap().clone(), journal, &dir).unwrap();
        for parent in ["parent", "other"] {
            let mut running = task_with(parent, parent, "running", true, json!({"agentId":"lead"}));
            running.token = Some(parent.to_owned());
            engine.state.lock().unwrap().tasks.insert(parent.into(), running);
        }
        let outputs = engine.output_store();
        let report = outputs.publish("source", "source", "owner", b"report", false).unwrap();
        engine.update_gate.lock().barrier = Some(json!({"transactionId":"tx1"}));
        let [held, in_transfer, of_another] = [("parent", "1"), ("parent", "2"), ("other", "1")].map(|(parent, request_id)| {
            let shared = outputs.create_reference(&report.object_id, "task", parent, "owner").unwrap();
            let request = json!({"agentId":"echo","input":"hi","requestId":request_id,"inputReferences":[shared.ref_id]});
            let submit = || engine.route("POST", "/v1/tasks", &BTreeMap::new(), request.clone(), Some(parent));
            let (status, child) = submit();
            assert_eq!((status, &child["durableQueued"]), (202, &json!(true)), "{child}");
            assert_eq!(submit(), (200, child.clone()));
            let text = |value: &Value| value.as_str().unwrap().to_owned();
            (text(&child["id"]), text(&child["inputReferenceBindings"][0]["refId"]))
        });
        engine.intake.commit_transfer(&in_transfer.0, "xfer", &now(), "{}").unwrap();
        let in_hand = engine.intake.get_entry(&in_transfer.0).unwrap().unwrap();
        let children = [&held, &in_transfer, &of_another];
        let granted = || children.map(|(_, reference)| readable(&engine, reference));
        assert_eq!(granted(), [true; 3]);
        let stored = ["parent", "other"].map(|parent| engine.state.lock().unwrap().tasks[parent].stored_children.len());
        assert_eq!(stored, [2, 1], "a repeated request adds no child");
        engine.route("DELETE", "/v1/tasks/parent", &BTreeMap::new(), json!({}), None);
        let states = || children.map(|(id, _)| engine.route("GET", &format!("/v1/tasks/{id}"), &BTreeMap::new(), json!({}), None).1["status"].clone());
        assert_eq!(states(), ["cancelled", "cancelled", "queued"]);
        assert_eq!(granted(), [false, false, true]);
        assert!(!engine.adopt_entry(&in_hand).unwrap(), "the drain already held this entry when its parent was cancelled");
        engine.update_gate.lock().barrier = None;
        assert_eq!(engine.drain_intake(), 1);
        assert_eq!(states()[..2], ["cancelled", "cancelled"]);
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn a_task_that_ended_has_no_credential_and_cannot_change_again() {
        let dir = crate::testing::temp_dir().join(format!("relay-ended-{}", uuid::Uuid::new_v4()));
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let engine = Engine::new(vec![], journal, &dir).unwrap();
        for ended in ["completed", "failed", "timed_out", "cancelled"] {
            let mut ending = task_with(ended, ended, "running", true, json!({"teamId":"run"}));
            ending.token = Some("token".into());
            engine.change_state(&mut ending, ended, json!({}));
            assert!(ending.token.is_none());
            let stopped = (ending.cancel.load(std::sync::atomic::Ordering::SeqCst), ending.team_revoked);
            assert_eq!(stopped, (ended == "cancelled", ended == "cancelled"));
            let recorded = ending.data.clone();
            for next in ["queued", "running", "completed", "failed", "timed_out", "cancelled"] {
                engine.change_state(&mut ending, next, json!({"error":"late"}));
                assert_eq!(*ending.data, recorded, "{ended} to {next}");
            }
            assert_eq!(engine.journal.task_status(ended).unwrap().as_deref(), Some(ended));
        }
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn barrier_submission_is_durable_queued_and_cancellable() {
        let dir = crate::testing::temp_dir().join(format!("relay-barrier-queue-{}", uuid::Uuid::new_v4()));
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let engine = Engine::new(vec![json!({"id":"echo","type":"command","command":"/bin/true"})], journal, &dir).unwrap();
        engine.update_gate.lock().barrier = Some(json!({"transactionId":"tx1"}));
        let (status, body) = engine.route("POST", "/v1/tasks", &BTreeMap::new(), json!({"agentId":"echo","input":"hi","requestId":"r1"}), None);
        assert_eq!(status, 202, "{body}");
        assert_eq!(body["durableQueued"], json!(true));
        assert_eq!(body["status"], json!("queued"));
        let id = body["id"].as_str().unwrap().to_owned();
        let (s2, st) = engine.route("GET", "/v1/status", &BTreeMap::new(), json!({}), None);
        assert_eq!(s2, 200);
        assert_eq!(st["durableQueued"], json!(1));
        assert_eq!((&st["running"]["items"][0]["id"], &st["running"]["items"][0]["status"]), (&json!(id), &json!("queued")));
        let (s3, got) = engine.route("GET", &format!("/v1/tasks/{id}"), &BTreeMap::new(), json!({}), None);
        assert_eq!(s3, 200);
        assert_eq!(got["durableQueued"], json!(true));
        let mut q = BTreeMap::new(); q.insert("status".into(), "queued".into());
        let (_, list) = engine.route("GET", "/v1/tasks", &q, json!({}), None);
        assert_eq!(list["tasks"].as_array().unwrap().len(), 1);
        let (s4, cancelled) = engine.route("DELETE", &format!("/v1/tasks/{id}"), &BTreeMap::new(), json!({}), None);
        assert_eq!(s4, 200);
        assert_eq!(cancelled["status"], json!("cancelled"));
        let (_, list2) = engine.route("GET", "/v1/tasks", &q, json!({}), None);
        assert_eq!(list2["tasks"].as_array().unwrap().len(), 0);
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn a_waiter_hears_how_a_held_task_ended() {
        let dir = crate::testing::temp_dir().join(format!("relay-held-wait-{}", uuid::Uuid::new_v4()));
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let agents = ["echo", "gone"].map(|id| json!({"id":id,"type":"command","command":"/bin/cat"}));
        let engine = Engine::new(agents.to_vec(), journal, &dir).unwrap();
        for worker in ["parent", "stranger"] {
            let mut running = task_with(worker, worker, "running", true, json!({"agentId":"echo"}));
            running.token = Some(worker.to_owned());
            engine.state.lock().unwrap().tasks.insert(worker.into(), running);
        }
        let hold = |agent: &str| {
            engine.update_gate.lock().barrier = Some(json!({"transactionId":"tx1"}));
            let (status, held) = engine.route("POST", "/v1/tasks", &BTreeMap::new(), json!({"agentId":agent,"input":"hi"}), None);
            assert_eq!((status, &held["durableQueued"]), (202, &json!(true)), "{held}");
            format!("/v1/tasks/{}", held["id"].as_str().unwrap())
        };
        let wait = |ms: u64| BTreeMap::from([("waitMs".to_owned(), ms.to_string())]);
        let heard_after = |path: &str, end: &dyn Fn()| {
            let waiter = std::thread::spawn({
                let (engine, path, wait) = (engine.clone(), path.to_owned(), wait(20_000));
                move || engine.route("GET", &path, &wait, json!({}), None).1
            });
            std::thread::sleep(Duration::from_millis(200));
            assert!(!waiter.is_finished());
            let since = Instant::now();
            end();
            let task = waiter.join().unwrap();
            assert!(since.elapsed() < Duration::from_secs(5), "{:?}", since.elapsed());
            task
        };
        let release = || {
            engine.update_gate.lock().barrier = None;
            engine.drain_intake();
        };

        let held = hold("echo");
        let (status, still_held) = engine.route("GET", &held, &wait(50), json!({}), None);
        assert_eq!(
            (status, &still_held["status"], &still_held["waitExpired"], &still_held["inputChars"]),
            (200, &json!("queued"), &json!(true), &json!(2))
        );
        let began = Instant::now();
        assert_eq!(engine.route("GET", &held, &wait(5000), json!({}), Some("stranger")).0, 403);
        assert_eq!(engine.route("GET", &held, &wait(0), json!({}), None).0, 400);
        assert!(began.elapsed() < Duration::from_secs(1));
        let cancelled = heard_after(&held, &|| {
            engine.route("DELETE", &held, &BTreeMap::new(), json!({}), None);
        });
        assert_eq!(cancelled["status"], "cancelled");

        let ended = heard_after(&hold("echo"), &release);
        assert!(terminal(&ended) && ended["startedAt"].is_string(), "{ended}");

        let held = hold("gone");
        let granted = granted_result(&engine, held.rsplit('/').next().unwrap());
        assert!(readable(&engine, &granted));
        engine.set_agents(agents[..1].to_vec());
        let refused = heard_after(&held, &release);
        assert_eq!([&refused["status"], &refused["failure"]], [&json!("failed"), &json!("unknown_agent")]);
        assert!(!readable(&engine, &granted));
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn normal_retry_crosses_restart_through_durable_dedupe() {
        let dir = crate::testing::temp_dir().join(format!("relay-dedupe-restart-{}", uuid::Uuid::new_v4()));
        let agents = || vec![json!({"id":"echo","type":"command","command":"/usr/bin/true"})];
        let id;
        {
            let journal = crate::journal::Journal::open(&dir).unwrap();
            let engine = Engine::new(agents(), journal, &dir).unwrap();
            let (status, body) = engine.route("POST", "/v1/tasks", &BTreeMap::new(), json!({"agentId":"echo","input":"hi","requestId":"cross-1","waitMs":5000}), None);
            assert_eq!(status, 200, "{body}");
            id = body["id"].as_str().unwrap().to_owned();
            assert!(matches!(body["status"].as_str(), Some("completed" | "failed")), "{body}");
            // The reply comes before the launch thread lets go of the engine, and with it the
            // journal lock the reopen below needs.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::sync::Arc::strong_count(&engine) > 1 {
                assert!(std::time::Instant::now() < deadline, "the launch thread kept the engine");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        // The finished task's thread can hold the old engine, and so its journal, a moment longer.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let journal = loop {
            match crate::journal::Journal::open(&dir) {
                Err(_) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(10)),
                opened => break opened.unwrap(),
            }
        };
        let engine = Engine::new(agents(), journal, &dir).unwrap();
        let (status, replay) = engine.route("POST", "/v1/tasks", &BTreeMap::new(), json!({"agentId":"echo","input":"hi","requestId":"cross-1"}), None);
        assert_eq!(status, 200, "{replay}");
        assert_eq!(replay["id"], json!(id));
        let (status, conflict) = engine.route("POST", "/v1/tasks", &BTreeMap::new(), json!({"agentId":"echo","input":"changed","requestId":"cross-1"}), None);
        assert_eq!(status, 409);
        assert_eq!(conflict["error"], json!("request_id_conflict"));
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn a_crash_settles_reserved_keys_from_the_journal() {
        let dir = crate::testing::temp_dir().join(format!("relay-dedupe-crash-{}", uuid::Uuid::new_v4()));
        let agents = || vec![json!({"id":"echo","type":"command","command":"/usr/bin/true"})];
        let at = &now();
        let request = |key: &str| json!({"agentId":"echo","input":"hi","requestId":key});
        {
            // The state a killed relay leaves: rows still open, tasks still running in the journal.
            let journal = crate::journal::Journal::open(&dir).unwrap();
            let intake = crate::intake_queue::IntakeQueue::open(&dir).unwrap();
            let owner = crate::intake_queue::owner_submitter(&dir);
            for key in ["ran", "never-started", "from-queue"] {
                let task = json!({"id":format!("task-{key}"),"agentId":"echo","status":"running","createdAt":at,"startedAt":at});
                let fp = crate::intake_queue::fingerprint(&request(key));
                if key == "from-queue" {
                    let stored = json!({"data":request(key),"request":request(key)}).to_string();
                    intake.enqueue(&owner, "", key, &fp, &stored, "task-from-queue", at).unwrap();
                    intake.commit_transfer("task-from-queue", "xfer", at, &stored).unwrap();
                    intake.mark_dispatched("task-from-queue").unwrap();
                } else {
                    intake.reserve_normal(&owner, "", key, &fp, &format!("task-{key}"), at, &request(key).to_string()).unwrap();
                }
                if key != "never-started" { journal.record(&task, "owner").unwrap(); }
            }
        }
        let engine = Engine::new(agents(), crate::journal::Journal::open(&dir).unwrap(), &dir).unwrap();
        for key in ["ran", "from-queue"] {
            let (status, replay) = engine.route("POST", "/v1/tasks", &BTreeMap::new(), request(key), None);
            assert_eq!((status, &replay["id"], &replay["status"]), (200, &json!(format!("task-{key}")), &json!("interrupted")), "{replay}");
            assert!(replay.get("durableQueued").is_none(), "{replay}");
        }
        assert_eq!(engine.route("GET", "/v1/tasks/task-from-queue", &BTreeMap::new(), json!({}), None).1["status"], json!("interrupted"));
        let (status, fresh) = engine.route("POST", "/v1/tasks", &BTreeMap::new(), request("never-started"), None);
        assert_eq!(status, 202, "{fresh}");
        assert_ne!(fresh["id"], json!("task-never-started"), "nothing ran, so the retry must start the work");
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn committed_transfer_recovery_reapplies_authorization_checks() {
        let dir = crate::testing::temp_dir().join(format!("relay-transfer-auth-{}", uuid::Uuid::new_v4()));
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let engine = Engine::new(vec![json!({"id":"echo","type":"command","command":"/bin/true"})], journal, &dir).unwrap();
        let req = json!({"agentId":"echo","input":"child","parentTaskId":"missing-parent"});
        let fp = crate::intake_queue::fingerprint(&req);
        let stored = json!({"data": req, "request": req}).to_string();
        engine.intake.enqueue("worker:missing-parent", "", "w-committed", &fp, &stored, "t-committed", "2026-01-01T00:00:00+00:00").unwrap();
        engine.intake.commit_transfer("t-committed", "xfer-committed", "2026-01-01T00:01:00+00:00", &stored).unwrap();
        // Recovery after a crash/restart must not adopt a committed transfer
        // whose submitter is no longer authorized.
        assert_eq!(engine.drain_intake(), 0);
        let entry = engine.intake.get_entry("t-committed").unwrap().unwrap();
        assert_eq!(entry.status, "failed");
        assert_eq!(entry.failure.as_deref(), Some("unauthorized_parent"));
        assert!(engine.task_snapshot().is_empty(), "unauthorized committed transfer was not launched");
        assert!(engine.intake.list_transfers("committed").unwrap().is_empty());
        assert_eq!(engine.drain_intake(), 0, "rejected transfer is not retried");
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn drain_adopts_queued_entry_once_with_same_id() {
        let dir = crate::testing::temp_dir().join(format!("relay-drain-intake-{}", uuid::Uuid::new_v4()));
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let engine = Engine::new(vec![json!({"id":"echo","type":"command","command":"/bin/true"})], journal, &dir).unwrap();
        engine.update_gate.lock().barrier = Some(json!({"transactionId":"tx1"}));
        let (status, body) = engine.route("POST", "/v1/tasks", &BTreeMap::new(), json!({"agentId":"echo","input":"hi","requestId":"q1"}), None);
        assert_eq!(status, 202, "{body}");
        let id = body["id"].as_str().unwrap().to_owned();
        engine.update_gate.lock().barrier = None;
        assert_eq!(engine.drain_intake(), 1);
        assert!(engine.task_snapshot().iter().any(|t| t["id"] == id));
        assert_eq!(engine.intake.get_entry(&id).unwrap().unwrap().status, "transferred");
        assert_eq!(engine.drain_intake(), 0);
        let (s2, replay) = engine.route("POST", "/v1/tasks", &BTreeMap::new(), json!({"agentId":"echo","input":"hi","requestId":"q1"}), None);
        assert_eq!(s2, 200, "{replay}");
        assert_eq!(replay["id"], json!(id));
        assert_eq!(engine.task_snapshot().iter().filter(|t| t["requestId"] == "q1").count(), 1);
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn drain_never_launches_cancelled_or_unauthorized_entries() {
        let dir = crate::testing::temp_dir().join(format!("relay-drain-reject-{}", uuid::Uuid::new_v4()));
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let engine = Engine::new(vec![json!({"id":"echo","type":"command","command":"/bin/true"})], journal, &dir).unwrap();
        engine.update_gate.lock().barrier = Some(json!({"transactionId":"tx1"}));
        let (_, body) = engine.route("POST", "/v1/tasks", &BTreeMap::new(), json!({"agentId":"echo","input":"hi","requestId":"qc"}), None);
        let cancelled_id = body["id"].as_str().unwrap().to_owned();
        let (cs, _) = engine.route("DELETE", &format!("/v1/tasks/{cancelled_id}"), &BTreeMap::new(), json!({}), None);
        assert_eq!(cs, 200);
        let data = json!({"agentId":"echo","input":"hi","parentTaskId":"missing-parent","sessionId":"s","id":"craft-task","status":"queued","createdAt":"2026-01-01T00:00:00+00:00"});
        let req = json!({"agentId":"echo","input":"hi","parentTaskId":"missing-parent","sessionId":"s"});
        let stored = json!({"data":data,"request":req}).to_string();
        let fp = crate::intake_queue::fingerprint(&json!({"agentId":"echo","input":"hi","parentTaskId":"missing-parent","sessionId":"s"}));
        engine.intake.enqueue("worker:missing-parent", "", "craft-1", &fp, &stored, "craft-task", "2026-01-01T00:00:00+00:00").unwrap();
        engine.update_gate.lock().barrier = None;
        assert_eq!(engine.drain_intake(), 0);
        assert!(!engine.task_snapshot().iter().any(|t| t["id"] == cancelled_id || t["id"] == "craft-task"));
        let failed = engine.intake.get_entry("craft-task").unwrap().unwrap();
        assert_eq!(failed.status, "failed");
        assert_eq!(failed.failure.as_deref(), Some("unauthorized_parent"));
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn an_upgrade_refuses_the_tasks_a_removed_doorway_left_open() {
        let dir = crate::testing::temp_dir().join(format!("relay-doorway-upgrade-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("device-id"), "d00d".repeat(8)).unwrap();
        for (name, rows) in [
            ("executions.sqlite3", include_str!("../tests/fixtures/doorway_executions.sql")),
            ("intake-queue.sqlite3", include_str!("../tests/fixtures/doorway_intake_queue.sql")),
        ] {
            rusqlite::Connection::open(dir.join(name)).unwrap().execute_batch(rows).unwrap();
        }
        let agent = |id: &str| json!({"id":id,"type":"command","command":"/bin/echo","allowedRoots":["/usr"],"readOnly":{"args":["--read-only"]}});
        let engine = Engine::new(vec![agent("reader"), agent("auto")], crate::journal::Journal::open(&dir).unwrap(), &dir).unwrap();
        engine.drain_intake();
        let refused = engine.task_snapshot();
        assert_eq!(refused.len(), 2);
        for task in &refused {
            assert!(task["error"].as_str().is_some_and(|why| why.starts_with("doorway_removed: ")), "{task}");
            assert!(task.get("startedAt").is_none(), "{task}");
        }
        for (id, status) in [
            ("7af250f0-7bb1-47c6-8f0b-874d7c75ddd3", "completed"),
            ("ee145729-92c4-49c7-85e2-bfea9674ca31", "interrupted"),
            ("ba896313-74b9-4376-9e76-db59ade5e690", "interrupted"),
            ("9443fd9b-58cb-4eb5-b79c-4ce3413ea376", "failed"),
            ("4282a568-cbe2-4b55-adec-b2fb2fd5fd1e", "failed"),
        ] {
            assert_eq!(engine.journal.task_status(id).unwrap().as_deref(), Some(status), "{id}");
        }
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn a_queued_child_does_not_take_a_policy_scope_from_its_cwd() {
        let dir = crate::testing::temp_dir().join(format!("relay-drain-scope-{}", uuid::Uuid::new_v4()));
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let cwd = std::fs::canonicalize(&dir).unwrap().to_str().unwrap().to_owned();
        let engine = Engine::new(vec![json!({"id":"echo","type":"command","command":"/bin/true","allowedRoots":[cwd],"delegateTo":["echo"]})], journal, &dir).unwrap();
        let parent = task_with("parent", "parent", "running", true, json!({"agentId":"echo"}));
        engine.state.lock().unwrap().tasks.insert("parent".into(), parent);
        for (submitter, id, scope) in [("worker:parent", "child", None), ("owner", "own", Some(&cwd))] {
            let mut request = json!({"agentId":"echo","input":"hi","cwd":cwd});
            if submitter != "owner" { request["parentTaskId"] = json!("parent"); }
            let fp = crate::intake_queue::fingerprint(&request);
            let stored = json!({"data":request,"request":request}).to_string();
            engine.intake.enqueue(submitter, "", id, &fp, &stored, id, "2026-01-01T00:00:00+00:00").unwrap();
            assert_eq!(engine.drain_intake(), 1, "{:?}", engine.intake.get_entry(id).unwrap().unwrap().failure);
            assert_eq!(engine.state.lock().unwrap().tasks[id].workspace.as_ref(), scope, "{id}");
        }
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn a_task_held_back_by_an_update_joins_its_project_when_it_starts() {
        let root = crate::project_folders::tests::scratch("git init -q shop && mkdir plain");
        let dir = root.join("state");
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let agent = |id: &str, folder: &str| json!({"id":id,"type":"command","command":"/bin/true","cwd":root.join(folder)});
        let engine = Engine::new(vec![agent("inside", "shop"), agent("outside", "plain")], journal, &dir).unwrap();
        engine.update_gate.lock().barrier = Some(json!({"transactionId":"tx1"}));
        let held: Vec<Value> = ["inside", "outside"]
            .iter()
            .map(|agent| engine.route("POST", "/v1/tasks", &BTreeMap::new(), json!({"agentId":agent,"input":"hi"}), None).1)
            .collect();
        assert!(held.iter().all(|task| task["durableQueued"] == true && task.get("projectId").is_none()), "{held:?}");
        assert!(!dir.join("teams.sqlite3").exists(), "an update copies this store, so nothing may be added to it");
        engine.update_gate.lock().barrier = None;
        assert_eq!(engine.drain_intake(), 2);
        let started = engine.task_snapshot();
        let project = |task: &Value| started.iter().find(|t| t["id"] == task["id"]).unwrap()["projectId"].clone();
        assert!(project(&held[0]).is_string());
        assert!(project(&held[1]).is_null());
        drop(engine);
        std::fs::remove_dir_all(root).ok();
    }
    #[test]
    fn crash_after_transfer_commit_recovers_exactly_once() {
        let dir = crate::testing::temp_dir().join(format!("relay-drain-crash-{}", uuid::Uuid::new_v4()));
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let engine = Engine::new(vec![json!({"id":"echo","type":"command","command":"/bin/true"})], journal, &dir).unwrap();
        engine.update_gate.lock().barrier = Some(json!({"transactionId":"tx1"}));
        let (_, body) = engine.route("POST", "/v1/tasks", &BTreeMap::new(), json!({"agentId":"echo","input":"hi","requestId":"qx"}), None);
        let id = body["id"].as_str().unwrap().to_owned();
        let entry = engine.intake.get_entry(&id).unwrap().unwrap();
        engine.intake.commit_transfer(&id, "transfer-1", "2026-01-01T00:01:00+00:00", &entry.request_json).unwrap();
        engine.update_gate.lock().barrier = None;
        assert_eq!(engine.drain_intake(), 1);
        assert_eq!(engine.drain_intake(), 0);
        assert_eq!(engine.task_snapshot().iter().filter(|t| t["id"] == id).count(), 1);
        assert_eq!(engine.intake.list_transfers("dispatched").unwrap().len(), 1);
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn cancelling_a_transfer_the_engine_has_not_adopted_stops_it() {
        let dir = crate::testing::temp_dir().join(format!("relay-cancel-transfer-{}", uuid::Uuid::new_v4()));
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let engine = Engine::new(vec![json!({"id":"echo","type":"command","command":"/bin/true"})], journal, &dir).unwrap();
        let request = json!({"agentId":"echo","input":"hi"});
        let stored = json!({"data":request,"request":request}).to_string();
        for id in ["before-drain", "during-drain"] {
            engine.intake.enqueue("owner", "", id, &crate::intake_queue::fingerprint(&request), &stored, id, &now()).unwrap();
            engine.intake.commit_transfer(id, "xfer", &now(), &stored).unwrap();
        }
        let in_hand = engine.intake.get_entry("during-drain").unwrap().unwrap();
        for id in ["before-drain", "during-drain"] {
            let (status, body) = engine.route("DELETE", &format!("/v1/tasks/{id}"), &BTreeMap::new(), json!({}), None);
            assert_eq!((status, &body["status"]), (200, &json!("cancelled")), "{body}");
        }
        assert!(!engine.adopt_entry(&in_hand).unwrap(), "the drain already held this entry when it was cancelled");
        assert_eq!(engine.drain_intake(), 0);
        assert!(engine.task_snapshot().is_empty());
        for id in ["before-drain", "during-drain"] {
            assert_eq!(engine.route("GET", &format!("/v1/tasks/{id}"), &BTreeMap::new(), json!({}), None).1["status"], json!("cancelled"));
        }
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn a_failed_journal_write_leaves_the_transfer_for_the_next_drain() {
        let dir = crate::testing::temp_dir().join(format!("relay-adopt-journal-{}", uuid::Uuid::new_v4()));
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let engine = Engine::new(vec![json!({"id":"echo","type":"command","command":"/bin/true"})], journal, &dir).unwrap();
        let request = json!({"agentId":"echo","input":"hi"});
        let stored = json!({"data":request,"request":request}).to_string();
        engine.intake.enqueue("owner", "", "k", &crate::intake_queue::fingerprint(&request), &stored, "t1", &now()).unwrap();
        let db = rusqlite::Connection::open(dir.join("executions.sqlite3")).unwrap();
        db.execute_batch("CREATE TRIGGER refuse BEFORE INSERT ON tasks BEGIN SELECT RAISE(ABORT,'disk'); END;").unwrap();
        assert_eq!(engine.drain_intake(), 0);
        assert!(engine.task_snapshot().is_empty());
        db.execute_batch("DROP TRIGGER refuse;").unwrap();
        assert_eq!(engine.drain_intake(), 1);
        assert!(engine.task_snapshot().iter().any(|t| t["id"] == "t1"));
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn drain_rejects_revoked_and_unknown_submitters_and_marks_ambiguous_transfers() {
        let dir = crate::testing::temp_dir().join(format!("relay-intake-reject-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let engine = Engine::new(vec![json!({"id":"echo","type":"bogus-test-agent"})], journal, &dir).unwrap();
        let fp = crate::intake_queue::fingerprint;
        let at = "2026-01-01T00:00:00+00:00";
        // Worker whose parent task no longer runs: revoked at drain.
        let worker_req = json!({"agentId":"echo","input":"child","parentTaskId":"parent-1"});
        engine.intake.enqueue("worker:parent-1", "", "w1", &fp(&worker_req), &worker_req.to_string(), "t-worker", at).unwrap();
        // Team submitters are never authorized on the queued path.
        let team_req = json!({"agentId":"echo","input":"team"});
        engine.intake.enqueue("team:t1:p1", "", "t1", &fp(&team_req), &team_req.to_string(), "t-team", at).unwrap();
        // Unknown agent is incompatible with the restored version.
        let unknown_req = json!({"agentId":"missing","input":"x"});
        engine.intake.enqueue("owner", "", "u1", &fp(&unknown_req), &unknown_req.to_string(), "t-unknown", at).unwrap();
        // A committed transfer with a malformed application payload is
        // revalidated on recovery and fails closed instead of being adopted.
        engine.intake.enqueue("owner", "", "a1", &fp(&team_req), "123", "t-bad-committed", at).unwrap();
        engine.intake.commit_transfer("t-bad-committed", "xfer-bad", at, "123").unwrap();
        // An unadoptable committed transfer surfaced for reconciliation is
        // never relaunched by a later drain.
        engine.intake.enqueue("owner", "", "a2", &fp(&team_req), &team_req.to_string(), "t-ambiguous", at).unwrap();
        engine.intake.mark_ambiguous("t-ambiguous", "adoption_failed").unwrap();
        assert_eq!(engine.drain_intake(), 0, "nothing adopted");
        assert_eq!(engine.intake.get_entry("t-worker").unwrap().unwrap().status, "failed");
        assert_eq!(engine.intake.get_entry("t-worker").unwrap().unwrap().failure.as_deref(), Some("unauthorized_parent"));
        assert_eq!(engine.intake.get_entry("t-team").unwrap().unwrap().failure.as_deref(), Some("unauthorized_submitter"));
        assert_eq!(engine.intake.get_entry("t-unknown").unwrap().unwrap().failure.as_deref(), Some("unknown_agent"));
        assert_eq!(engine.intake.get_entry("t-bad-committed").unwrap().unwrap().status, "failed");
        assert_eq!(engine.intake.get_entry("t-bad-committed").unwrap().unwrap().failure.as_deref(), Some("unknown_agent"));
        assert!(engine.intake.list_transfers("committed").unwrap().is_empty(), "rejected committed transfer is retired from recovery");
        assert_eq!(engine.intake.ambiguous_count().unwrap(), 1, "intakeAmbiguous surfaces the unresolved transfer");
        assert_eq!(engine.intake.list_queued(10).unwrap().len(), 0);
        let (_, status) = engine.route("GET", "/v1/status", &BTreeMap::from([("since".into(), "36500d".into())]), Value::Null, None);
        let stuck = status["stuck"]["items"].as_array().unwrap();
        for (id, why) in [("t-team", "unauthorized_submitter"), ("t-unknown", "unknown_agent"), ("t-ambiguous", "adoption_failed")] {
            assert_eq!(stuck.iter().find(|item| item["id"] == id).unwrap()["why"], why);
        }
        assert!(engine.task_snapshot().is_empty(), "no rejected work was launched");
        assert_eq!(engine.drain_intake(), 0, "second drain relaunches nothing");
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
    fn stored(tasks: Vec<Task>) -> State {
        State {
            tasks: tasks.into_iter().map(|t| (t.data["id"].as_str().unwrap().to_owned(), t)).collect(),
            queue: VecDeque::new(),
            active: 0,
            reserved: HashSet::new(),
        }
    }
    fn ids(s: &State) -> Vec<&str> {
        let mut ids: Vec<_> = s.tasks.keys().map(String::as_str).collect();
        ids.sort_unstable();
        ids
    }
    #[test]
    fn retention_evicts_only_inactive_terminal_trees() {
        let mut s = stored(vec![task("a", "a", "completed", false), task("b", "a", "running", true)]);
        assert!(!make_room(&mut s, 2));
        assert_eq!(ids(&s), ["a", "b"]);
        s.tasks.insert("b".into(), task("b", "a", "cancelled", true));
        assert!(!make_room(&mut s, 2), "its process has not ended");
        s.tasks.insert("b".into(), task("b", "a", "completed", false));
        assert!(make_room(&mut s, 2));
        assert!(s.tasks.is_empty());
    }
    #[test]
    fn retention_drops_the_oldest_trees_and_no_more_than_needed() {
        let mut s = stored(vec![
            task("1", "1", "running", true),
            task("2", "2", "completed", false),
            task("2-child", "2", "failed", false),
            task("3", "3", "cancelled", false),
            task("4", "4", "completed", false),
            task("5", "5", "queued", false),
        ]);
        s.queue.push_back("5".into());
        assert!(make_room(&mut s, 7));
        assert_eq!(s.tasks.len(), 6);
        assert!(make_room(&mut s, 6));
        assert_eq!(ids(&s), ["1", "3", "4", "5"]);
        assert!(make_room(&mut s, 4));
        assert_eq!(ids(&s), ["1", "4", "5"]);
        assert!(make_room(&mut s, 3));
        assert_eq!(ids(&s), ["1", "5"]);
        assert!(!make_room(&mut s, 2));
        assert_eq!((ids(&s), s.queue.len()), (vec!["1", "5"], 1));
    }
    #[test]
    fn a_waiter_is_not_told_that_a_held_task_is_unknown_when_its_entry_cannot_be_read() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::testing::temp_dir().join(format!("relay-unreadable-{}", uuid::Uuid::new_v4()));
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let engine = Engine::new(vec![json!({"id":"echo","type":"command","command":"/bin/cat"})], journal, &dir).unwrap();
        engine.update_gate.lock().barrier = Some(json!({"transactionId":"tx1"}));
        let held = engine.route("POST", "/v1/tasks", &BTreeMap::new(), json!({"agentId":"echo","input":"hi"}), None).1;
        let path = format!("/v1/tasks/{}", held["id"].as_str().unwrap());
        let waiter = std::thread::spawn({
            let (engine, path) = (engine.clone(), path.clone());
            let wait = BTreeMap::from([("waitMs".to_owned(), "20000".to_owned())]);
            move || engine.route("GET", &path, &wait, json!({}), None)
        });
        std::thread::sleep(Duration::from_millis(200));
        let file = dir.join("intake-queue.sqlite3");
        let set_mode = |mode| std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
        set_mode(0o000);
        engine.changed.notify_all();
        std::thread::sleep(Duration::from_millis(200));
        assert!(!waiter.is_finished());
        assert_eq!(engine.route("GET", &path, &BTreeMap::new(), json!({}), None).0, 500);
        set_mode(0o600);
        engine.route("DELETE", &path, &BTreeMap::new(), json!({}), None);
        let (status, heard) = waiter.join().unwrap();
        assert_eq!((status, &heard["status"]), (200, &json!("cancelled")), "{heard}");
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn the_result_that_ended_last_is_dropped_last() {
        let ended = |id: &str, at: &str| task_with(id, id, "completed", false, json!({"finishedAt":at}));
        let child = task_with("2-child", "2", "completed", false, json!({"finishedAt":"2027-01-01T04"}));
        let mut s = stored(vec![
            ended("1", "2027-01-01T05"),
            ended("2", "2027-01-01T02"),
            child,
            ended("3", "2027-01-01T03"),
        ]);
        assert!(make_room(&mut s, 4));
        assert_eq!(ids(&s), ["1", "2", "2-child"]);
        assert!(make_room(&mut s, 2));
        assert_eq!(ids(&s), ["1"]);
    }
    #[test]
    fn team_local_task_records_real_spawned_process_group() {
        use rusqlite::Connection;
        let dir = crate::testing::temp_dir()
            .join(format!("relay-team-exec-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        {
            let db = Connection::open(dir.join("teams.sqlite3")).unwrap();
            db.execute_batch(include_str!("team_schema.sql")).unwrap();
            db.execute_batch("INSERT INTO runs VALUES('run','objective','lead','build',NULL,1,0,'{}',0,0,NULL); INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated) VALUES('attempt','run','assignment',1,'request','prompt','research','preparing',0,0);").unwrap();
        }
        let pidfile = dir.join("child.pid");
        let script = format!("echo $$ > '{}'; sleep 0.5", pidfile.display());
        let agent = json!({"id":"sh","type":"command","command":"/bin/sh","args":["-c",script]});
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let engine = Arc::new(Engine::new(vec![agent], journal, &dir).unwrap());
        {
            let mut s = engine.state.lock().unwrap();
            let fields = json!({"agentId":"sh","teamId":"run","attemptId":"attempt","assignmentId":"assignment","input":"","timeoutMs":10000});
            let t = task_with("task-id", "task-id", "queued", false, fields);
            s.tasks.insert("task-id".into(), t);
            s.queue.push_back("task-id".into());
            engine.drain(&mut s);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if crate::team_execution::process_record(&dir, "attempt").is_some() && pidfile.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let record = crate::team_execution::process_record(&dir, "attempt").expect("team spawn evidence recorded");
        let child_pid: i64 = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
        assert_eq!(record["attemptId"], json!("attempt"));
        assert_eq!(record["runId"], json!("run"));
        assert_eq!(record["assignmentId"], json!("assignment"));
        assert_eq!(record["pid"], json!(child_pid));
        assert_eq!(record["pgid"], json!(child_pid));
        assert!(record["startedAt"].as_f64().unwrap() > 0.0);
        assert!(crate::team_execution::process_group_alive(child_pid as i32));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let status = engine.state.lock().unwrap().tasks.get("task-id").unwrap().data["status"].clone();
            if matches!(status.as_str(), Some("completed" | "failed" | "timed_out")) {
                assert_eq!(status, json!("completed"));
                break;
            }
            assert!(std::time::Instant::now() < deadline, "team task did not settle: {status}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let stopped = crate::team_execution::stop_evidence(&dir, "attempt", 42.0);
        assert_eq!(stopped["status"], json!("unknown"));
        assert_eq!(stopped["evidence"], json!("process_group_absent"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while Arc::strong_count(&engine) > 1 {
            assert!(std::time::Instant::now() < deadline, "launch thread kept the engine");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn non_team_task_records_no_process_evidence() {
        use rusqlite::Connection;
        let dir = crate::testing::temp_dir()
            .join(format!("relay-non-team-exec-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        {
            let db = Connection::open(dir.join("teams.sqlite3")).unwrap();
            db.execute_batch(include_str!("team_schema.sql")).unwrap();
        }
        let agent = json!({"id":"true","type":"command","command":"/bin/echo"});
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let engine = Arc::new(Engine::new(vec![agent], journal, &dir).unwrap());
        {
            let mut s = engine.state.lock().unwrap();
            let fields = json!({"agentId":"true","input":"","timeoutMs":5000});
            let t = task_with("free-task", "free-task", "queued", false, fields);
            s.tasks.insert("free-task".into(), t);
            s.queue.push_back("free-task".into());
            engine.drain(&mut s);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let status = engine.state.lock().unwrap().tasks.get("free-task").unwrap().data["status"].clone();
            if matches!(status.as_str(), Some("completed" | "failed" | "timed_out")) {
                let data = engine.state.lock().unwrap().tasks.get("free-task").unwrap().data.clone();
                assert_eq!(status, json!("completed"), "{data}");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "free task did not settle: {status}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while Arc::strong_count(&engine) > 1 {
            assert!(std::time::Instant::now() < deadline, "launch thread kept the engine");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(crate::team_execution::process_record(&dir, "free-task").is_none());
        let db = Connection::open(dir.join("teams.sqlite3")).unwrap();
        let table: i64 = db
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='team_execution_processes'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(table, 0);
        drop(db);
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn a_link_without_a_target_resolves_to_the_name_it_gives() {
        let dir = crate::testing::temp_dir().join(format!("relay-links-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let dir = std::fs::canonicalize(dir).unwrap();
        let [dangling, looping] = [("dangling", "nowhere"), ("a", "a/../a")].map(|(name, target)| {
            std::os::unix::fs::symlink(target, dir.join(name)).unwrap();
            dir.join(name)
        });
        assert_eq!(realpath(&dangling), dir.join("nowhere"));
        let (sender, resolved) = std::sync::mpsc::channel();
        std::thread::spawn(move || sender.send(realpath(&looping)));
        assert!(resolved.recv_timeout(Duration::from_secs(5)).is_ok(), "a loop must end");
        std::fs::remove_dir_all(dir).ok();
    }
}
