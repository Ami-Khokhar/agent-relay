use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const LIMITS: [(&str, i64, i64); 7] = [
    ("concurrency", 1, 100),
    ("maxTasks", 1, 1000),
    ("maxDepth", 0, 20),
    ("timeoutMs", 1, 86400000),
    ("retries", 0, 100),
    ("reviewers", 0, 100),
    ("checkpointIntervalSeconds", 10, 86400),
];
/// Default periodic structured-checkpoint interval (#880): 15 minutes.
pub const CHECKPOINT_INTERVAL_DEFAULT_SECONDS: i64 = 900;
pub fn checkpoint_interval_seconds(value: &Value) -> i64 {
    value
        .get("checkpointIntervalSeconds")
        .and_then(Value::as_i64)
        .unwrap_or(CHECKPOINT_INTERVAL_DEFAULT_SECONDS)
        .clamp(10, 86400)
}
pub fn checkpoint_interval_minutes(seconds: i64) -> Value {
    if seconds % 60 == 0 {
        json!(seconds / 60)
    } else {
        json!(seconds as f64 / 60.0)
    }
}
fn enrich_checkpoint(value: &mut Value) {
    let seconds = checkpoint_interval_seconds(value);
    value["checkpointIntervalSeconds"] = json!(seconds);
    value["checkpointIntervalMinutes"] = checkpoint_interval_minutes(seconds);
}
pub const NOTIFY_MODES: [&str; 6] = [
    "automatic",
    "silent",
    "completion",
    "failure",
    "attention",
    "all",
];

/// Native-only preference keys: persisted in the sibling native file, never
/// the shared file prior Python runtimes read (they reject unknown keys).
pub const NATIVE_FIELDS: [&str; 3] = ["notificationMode", "worktreeSnapshots", "recovery"];
fn has_native_field(changes: &Value) -> bool {
    changes
        .as_object()
        .is_some_and(|m| NATIVE_FIELDS.iter().any(|f| m.contains_key(*f)))
}

pub fn valid_notify_mode(mode: &str) -> bool {
    NOTIFY_MODES.contains(&mode)
}

/// Native-only preference keys kept out of the shared delegation file so
/// older Python runtimes that reject unknown keys stay readable.
pub const RECOVERY_MODES: [&str; 3] = ["ask", "same_agent_retry", "fallback"];
pub const RECOVERY_MAX_RETRIES_CAP: i64 = 3;

pub fn valid_recovery_mode(mode: &str) -> bool {
    RECOVERY_MODES.contains(&mode)
}
/// Stricterness rank: a higher rank asks the owner more and substitutes less.
pub fn recovery_rank(mode: &str) -> i64 {
    match mode {
        "ask" => 2,
        "same_agent_retry" => 1,
        _ => 0,
    }
}
pub fn default_recovery() -> Value {
    json!({"mode":"ask","maxRetries":1,"fallbackAgents":[]})
}
fn validate_recovery(v: &Value) -> Result<(), String> {
    let m = v.as_object().ok_or("invalid recovery")?;
    if m.keys().any(|k| !["mode", "maxRetries", "fallbackAgents"].contains(&k.as_str())) {
        return Err("invalid recovery".into());
    }
    if let Some(mode) = m.get("mode") {
        if !mode.as_str().is_some_and(valid_recovery_mode) {
            return Err("invalid recovery.mode".into());
        }
    }
    if let Some(n) = m.get("maxRetries") {
        if !n.as_i64().is_some_and(|n| (0..=RECOVERY_MAX_RETRIES_CAP).contains(&n)) {
            return Err(format!("invalid recovery.maxRetries"));
        }
    }
    if let Some(list) = m.get("fallbackAgents") {
        let arr = list.as_array().ok_or("invalid recovery.fallbackAgents")?;
        if arr.len() > 10 {
            return Err("invalid recovery.fallbackAgents".into());
        }
        let mut seen = std::collections::HashSet::new();
        for item in arr {
            let s = item.as_str().filter(|s| !s.trim().is_empty() && s.chars().count() <= 256).ok_or("invalid recovery.fallbackAgents")?;
            if !seen.insert(s.to_owned()) {
                return Err("invalid recovery.fallbackAgents".into());
            }
        }
    }
    Ok(())
}
/// True when `proposed` (a recovery object) widens behavior beyond `current`:
/// a less strict mode, a higher retry bound, or a fallback list that adds or
/// reorders agents. Removing fallbacks or lowering either knob is stricter.
pub fn recovery_loosens(current: &Value, proposed: &Value) -> bool {
    let cur_mode = current["mode"].as_str().unwrap_or("ask");
    if let Some(mode) = proposed["mode"].as_str() {
        if recovery_rank(mode) < recovery_rank(cur_mode) {
            return true;
        }
    }
    if let Some(n) = proposed["maxRetries"].as_i64() {
        if n > current["maxRetries"].as_i64().unwrap_or(1) {
            return true;
        }
    }
    if let Some(list) = proposed["fallbackAgents"].as_array() {
        let cur: Vec<&str> = current["fallbackAgents"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let mut at = 0usize;
        for item in list {
            let Some(s) = item.as_str() else { return true };
            match cur[at..].iter().position(|c| *c == s) {
                Some(off) => at += off + 1,
                None => return true,
            }
        }
    }
    false
}
/// Agents may propose only stricter/equal recovery behavior. Owner `set`
/// paths do not call this; proposals that loosen are denied outright.
pub fn enforce_stricter_recovery(current_effective: &Value, changes: &Value) -> Result<Value, String> {
    if let Some(rec) = changes.get("recovery") {
        let current = if current_effective["recovery"].is_object() { current_effective["recovery"].clone() } else { default_recovery() };
        if recovery_loosens(&current, rec) {
            return Err("proposal would loosen recovery policy; agents may only request stricter recovery behavior".into());
        }
    }
    Ok(changes.clone())
}
pub fn recovery_policy(workspace: Option<&str>, session: Option<&str>, task: Option<&str>) -> Result<Value, String> {
    Ok(effective(workspace, session, task)?["recovery"].clone())
}

pub const URGENCIES: [&str; 2] = ["routine", "urgent"];

pub fn valid_urgency(urgency: &str) -> bool {
    URGENCIES.contains(&urgency)
}

fn notify_set(mode: &str) -> (bool, bool, bool) {
    match mode {
        "silent" => (false, false, false),
        "completion" => (true, false, false),
        "failure" => (false, true, false),
        "attention" => (false, true, true),
        _ => (true, true, true),
    }
}

pub fn effective_mode(requested: Option<&str>, policy: Option<&str>) -> String {
    let (rs, rf, ra) = notify_set(requested.unwrap_or("automatic"));
    let (ps, pf, pa) = notify_set(policy.unwrap_or("automatic"));
    match (rs && ps, rf && pf, ra && pa) {
        (false, false, false) => "silent",
        (true, false, false) => "completion",
        (false, true, false) => "failure",
        (false, true, true) => "attention",
        _ => "all",
    }
    .into()
}

pub fn alerts(mode: Option<&str>, status: &str) -> bool {
    let (success, failure, attention) = notify_set(mode.unwrap_or("automatic"));
    match status {
        "completed" => success,
        "failed" | "timed_out" | "interrupted" => failure,
        "cancelled" => attention,
        _ => false,
    }
}

fn preset(name: &str) -> Value {
    match name {
        "conservative" => {
            json!({"mode":"explicit","concurrency":1,"maxTasks":2,"maxDepth":0,"timeoutMs":300000,"retries":0,"reviewers":0})
        }
        "aggressive" => {
            json!({"mode":"proactive","concurrency":6,"maxTasks":15,"maxDepth":2,"timeoutMs":1800000,"retries":2,"reviewers":2})
        }
        _ => {
            json!({"mode":"balanced","concurrency":3,"maxTasks":6,"maxDepth":1,"timeoutMs":900000,"retries":1,"reviewers":1})
        }
    }
}
fn validate(v: &Value) -> Result<(), String> {
    let m = v
        .as_object()
        .filter(|m| !m.is_empty())
        .ok_or("changes must be a nonempty object")?;
    let mut unknown: Vec<_> = m
        .keys()
        .filter(|k| {
            !["profile", "mode", "routing", "guidance", "notificationMode", "worktreeSnapshots", "recovery"].contains(&k.as_str())
                && !LIMITS.iter().any(|(n, _, _)| n == &k.as_str())
        })
        .cloned()
        .collect();
    unknown.sort();
    if !unknown.is_empty() {
        return Err(format!("unknown preference: {}", unknown.join(", ")));
    }
    if m.contains_key("profile")
        && !matches!(
            m["profile"].as_str(),
            Some("conservative" | "medium" | "aggressive")
        )
    {
        return Err("invalid profile".into());
    }
    if m.contains_key("mode")
        && !matches!(
            m["mode"].as_str(),
            Some("explicit" | "balanced" | "proactive")
        )
    {
        return Err("invalid mode".into());
    }
    if m.contains_key("notificationMode")
        && !m["notificationMode"]
            .as_str()
            .is_some_and(valid_notify_mode)
    {
        return Err("invalid notificationMode".into());
    }
    if m.contains_key("worktreeSnapshots") && !m["worktreeSnapshots"].is_boolean() {
        return Err("invalid worktreeSnapshots".into());
    }
    for (key, lo, hi) in LIMITS {
        if let Some(v) = m.get(key) {
            if !v.as_i64().is_some_and(|n| n >= lo && n <= hi) {
                return Err(format!("invalid {key}"));
            }
        }
    }
    if let Some(v) = m.get("recovery") {
        validate_recovery(v)?;
    }
    if let Some(v) = m.get("guidance") {
        if !v.as_str().is_some_and(|s| s.chars().count() <= 10000) {
            return Err("invalid guidance".into());
        }
    }
    if let Some(v) = m.get("routing") {
        let routes = v.as_object().ok_or("invalid routing")?;
        if routes
            .keys()
            .any(|k| !["light", "scoped", "review"].contains(&k.as_str()))
        {
            return Err("invalid routing".into());
        }
        if routes.values().any(|v| {
            !v.is_null()
                && !v
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 256)
        }) {
            return Err("invalid routing agent".into());
        }
    }
    Ok(())
}
fn scope(kind: &str, value: &str) -> Result<String, String> {
    if value.trim().is_empty() || value.chars().count() > 4096 {
        return Err("scope must be a nonempty string".into());
    }
    if kind != "workspace" {
        if value.chars().count() > 128 {
            return Err("scope must be a nonempty string of at most 128 characters".into());
        }
        return Ok(format!("{kind}:{value}"));
    }
    let expanded = if value == "~" || value.starts_with("~/") {
        format!(
            "{}{}",
            std::env::var("HOME").map_err(|_| "invalid workspace path")?,
            &value[1..]
        )
    } else {
        value.to_owned()
    };
    let p = Path::new(&expanded);
    if !p.is_absolute() {
        return Err("workspace must be an absolute path".into());
    }
    // Resolve existing ancestors, while allowing paths that do not yet exist.
    let mut ancestor = p;
    let mut tail = Vec::new();
    while !ancestor.exists() {
        if let Some(name) = ancestor.file_name() {
            tail.push(name.to_owned());
        }
        ancestor = ancestor.parent().ok_or("invalid workspace path")?;
    }
    let mut resolved = ancestor
        .canonicalize()
        .map_err(|_| "invalid workspace path")?;
    for part in tail.iter().rev() {
        resolved.push(part);
    }
    let mut normalized = PathBuf::new();
    for c in resolved.components() {
        match c {
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            std::path::Component::CurDir => {}
            x => normalized.push(x.as_os_str()),
        }
    }
    Ok(format!("workspace:{}", normalized.display()))
}
fn preferences_path() -> PathBuf {
    let path = std::env::var_os("AGENT_RELAY_PREFERENCES_FILE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".config/agent-relay/delegation.json")
        });
    if path.starts_with("~") {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
            .join(path.strip_prefix("~").unwrap())
    } else {
        path
    }
}
/// Sibling store for native-only fields (currently `notificationMode`).
/// The shared file must stay readable by prior Python runtimes that reject
/// unknown preferences, so Rust never persists native fields there.
fn native_path_for(shared: &Path) -> PathBuf {
    let name = shared
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "delegation.json".into());
    let stem = name.strip_suffix(".json").unwrap_or(&name);
    shared.with_file_name(format!("{stem}.native.json"))
}
fn empty_native() -> Value {
    json!({"version":1,"policies":{},"proposals":[]})
}
fn read_native(path: &Path) -> Result<Value, String> {
    let invalid = || "invalid delegation preferences file".to_string();
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(empty_native()),
        Err(e) => return Err(e.to_string()),
    };
    let data: Value =
        serde_json::from_slice(&bytes).map_err(|_| "invalid delegation preferences file")?;
    let obj = data.as_object().ok_or_else(invalid)?;
    if data["version"] != 1
        || !data["policies"].is_object()
        || !data["proposals"].is_array()
        || obj.keys().any(|k| !["version", "policies", "proposals"].contains(&k.as_str()))
    {
        return Err(invalid());
    }
    for (scope_name, entry) in data["policies"].as_object().unwrap() {
        if scope_name != "global" {
            let (k, v) = scope_name.split_once(':').ok_or_else(invalid)?;
            if !["workspace", "session", "task"].contains(&k) {
                return Err(invalid());
            }
            scope(k, v)?;
        }
        let changes = entry["changes"].as_object().ok_or_else(invalid)?;
        if changes.is_empty() || changes.keys().any(|k| !NATIVE_FIELDS.contains(&k.as_str())) {
            return Err(invalid());
        }
        validate(&entry["changes"])?;
        if !entry["expiresAt"].is_null() && !entry["expiresAt"].is_number() {
            return Err(invalid());
        }
    }
    for item in data["proposals"].as_array().unwrap() {
        if !item.is_object()
            || !item["id"].is_string()
            || !matches!(
                item["status"].as_str(),
                Some("pending" | "approved" | "dismissed")
            )
            || !item["scope"].is_string()
            || !item["revision"].is_i64()
            || !item["reason"].is_string()
            || !has_native_field(&item["changes"])
        {
            return Err(invalid());
        }
        let s = item["scope"].as_str().unwrap();
        if s != "global" {
            let (k, v) = s.split_once(':').ok_or_else(invalid)?;
            if !["workspace", "session", "task"].contains(&k) {
                return Err(invalid());
            }
            scope(k, v)?;
        }
        validate(&item["changes"])?;
    }
    Ok(data)
}

fn is_dirty(shared: &Value) -> bool {
    shared["policies"]
        .as_object()
        .is_some_and(|p| p.values().any(|e| has_native_field(&e["changes"])))
        || shared["proposals"]
            .as_array()
            .is_some_and(|ps| ps.iter().any(|p| has_native_field(&p["changes"])))
}
fn merged_expiry(a: &Value, b: &Value) -> Value {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => json!(x.min(y)),
        (Some(x), None) => json!(x),
        (None, Some(y)) => json!(y),
        (None, None) => Value::Null,
    }
}
/// Overlay native-only fields onto the shared document. Native wins when a
/// crash between the two renames left a field in both files.
fn merge(shared: &Value, native: &Value) -> Value {
    let mut data = shared.clone();
    if let Some(policies) = data["policies"].as_object_mut() {
        for (scope_name, entry) in native["policies"].as_object().unwrap() {
            let native_changes = entry["changes"].as_object().unwrap().clone();
            match policies.get_mut(scope_name) {
                Some(existing) => {
                    for (k, v) in &native_changes {
                        existing["changes"][k] = v.clone();
                    }
                    let expiry = merged_expiry(&existing["expiresAt"], &entry["expiresAt"]);
                    existing["expiresAt"] = expiry;
                }
                None => {
                    policies.insert(
                        scope_name.clone(),
                        json!({"changes":Value::Object(native_changes),"expiresAt":entry["expiresAt"]}),
                    );
                }
            }
        }
    }
    let proposals = data["proposals"].as_array_mut().unwrap();
    for proposal in native["proposals"].as_array().unwrap() {
        match proposals.iter_mut().find(|p| p["id"] == proposal["id"]) {
            Some(existing) => *existing = proposal.clone(),
            None => proposals.push(proposal.clone()),
        }
    }
    proposals.sort_by(|a, b| {
        a["at"]
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&b["at"].as_f64().unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    data
}
/// Inverse of `merge`: shared document plus native sibling document.
fn split(data: &Value) -> (Value, Value) {
    let mut shared = data.clone();
    let mut native = empty_native();
    if let Some(policies) = shared["policies"].as_object_mut() {
        let names: Vec<String> = policies.keys().cloned().collect();
        for name in names {
            let entry = &mut policies[&name];
            if let Some(changes) = entry["changes"].as_object_mut() {
                let mut moved = serde_json::Map::new();
                for field in NATIVE_FIELDS {
                    if let Some(v) = changes.remove(field) {
                        moved.insert(field.into(), v);
                    }
                }
                if !moved.is_empty() {
                    native["policies"][&name] =
                        json!({"changes":Value::Object(moved),"expiresAt":entry["expiresAt"]});
                }
            }
            if entry["changes"].as_object().is_some_and(|c| c.is_empty()) {
                policies.remove(&name);
            }
        }
    }
    if let Some(proposals) = shared["proposals"].as_array_mut() {
        let mut kept = Vec::new();
        for proposal in proposals.drain(..) {
            if has_native_field(&proposal["changes"]) {
                native["proposals"].as_array_mut().unwrap().push(proposal);
            } else {
                kept.push(proposal);
            }
        }
        *proposals = kept;
    }
    (shared, native)
}
fn read_shared(path: &Path) -> Result<Value, String> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(json!({"version":1,"revision":0,"policies":{},"history":[],"proposals":[]}))
        }
        Err(e) => return Err(e.to_string()),
    };
    let data: Value =
        serde_json::from_slice(&bytes).map_err(|_| "invalid delegation preferences file")?;
    let invalid = || "invalid delegation preferences file".to_string();
    if data["version"] != 1
        || !data["revision"].is_i64()
        || !data["policies"].is_object()
        || !data["history"].is_array()
        || !data["proposals"].is_array()
    {
        return Err(invalid());
    }
    for entry in data["policies"].as_object().unwrap().values() {
        if !entry.is_object() || (!entry["expiresAt"].is_null() && !entry["expiresAt"].is_number())
        {
            return Err(invalid());
        }
        validate(&entry["changes"])?;
    }
    for item in data["proposals"].as_array().unwrap() {
        if !item.is_object()
            || !item["id"].is_string()
            || !matches!(
                item["status"].as_str(),
                Some("pending" | "approved" | "dismissed")
            )
            || !item["scope"].is_string()
            || !item["revision"].is_i64()
            || !item["reason"].is_string()
        {
            return Err(invalid());
        }
        let s = item["scope"].as_str().unwrap();
        if s != "global" {
            let (k, v) = s.split_once(':').ok_or_else(invalid)?;
            if !["workspace", "session", "task"].contains(&k) {
                return Err(invalid());
            }
            scope(k, v)?;
        }
        validate(&item["changes"])?;
    }
    Ok(data)
}
fn read_merged(path: &Path) -> Result<Value, String> {
    Ok(merge(
        &read_shared(path)?,
        &read_native(&native_path_for(path))?,
    ))
}
fn read() -> Result<Value, String> {
    let path = preferences_path();
    let shared = read_shared(&path)?;
    let merged = merge(&shared, &read_native(&native_path_for(&path))?);
    if is_dirty(&shared) {
        // Best-effort legacy migration: a failed attempt must not fail the
        // read, and the next writer migrates under lock regardless.
        let _ = migrate(&path);
    }
    Ok(merged)
}
#[cfg(unix)]
fn migrate(path: &Path) -> Result<(), String> {
    use std::os::unix::{fs::OpenOptionsExt, io::AsRawFd};
    let parent = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let lockpath = std::ffi::OsString::from(format!("{}.lock", path.display()));
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(lockpath)
        .map_err(|e| e.to_string())?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let result = (|| {
        let shared = read_shared(path)?;
        if is_dirty(&shared) {
            let merged = merge(&shared, &read_native(&native_path_for(path))?);
            persist_locked(path, &merged)
        } else {
            Ok(())
        }
    })();
    unsafe {
        libc::flock(lock.as_raw_fd(), libc::LOCK_UN);
    }
    result
}
#[cfg(not(unix))]
fn migrate(_path: &Path) -> Result<(), String> {
    Err("migration unsupported on this platform".into())
}
fn scopes(
    workspace: Option<&str>,
    session: Option<&str>,
    task: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut out = vec!["global".into()];
    if let Some(w) = workspace {
        let s = scope("workspace", w)?;
        let p = Path::new(&s[10..]);
        let mut parents: Vec<_> = p
            .ancestors()
            .map(|p| format!("workspace:{}", p.display()))
            .collect();
        parents.reverse();
        out.extend(parents);
    }
    if let Some(s) = session {
        out.push(scope("session", s)?);
    }
    if let Some(t) = task {
        out.push(scope("task", t)?);
    }
    Ok(out)
}
fn resolve(data: &Value, scopes: &[String]) -> Option<Value> {
    let mut result = preset("medium");
    result["profile"] = json!("medium");
    result["routing"] = json!({"light":null,"scoped":null,"review":null});
    result["notificationMode"] = json!("automatic");
    result["checkpointIntervalSeconds"] = json!(CHECKPOINT_INTERVAL_DEFAULT_SECONDS);
    result["worktreeSnapshots"] = json!(false);
    result["recovery"] = default_recovery();
    let mut ceilings = HashMap::new();
    let mut found = false;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    for s in scopes {
        let Some(entry) = data["policies"].get(s) else {
            continue;
        };
        if entry["expiresAt"].as_f64().is_some_and(|t| t <= now) {
            continue;
        }
        found = true;
        let changes = entry["changes"].as_object().unwrap();
        if let Some(profile) = changes.get("profile").and_then(Value::as_str) {
            for (k, v) in preset(profile).as_object().unwrap() {
                result[k] = v.clone();
            }
        }
        for (k, v) in changes {
            if k == "routing" {
                for (route, value) in v.as_object().unwrap() {
                    result["routing"][route] = value.clone();
                }
            } else if k == "recovery" {
                if !result["recovery"].is_object() { result["recovery"] = default_recovery(); }
                for (field, value) in v.as_object().unwrap() {
                    result["recovery"][field] = value.clone();
                }
            } else {
                result[k] = v.clone();
            }
        }
        for (k, ceiling) in &ceilings {
            let n = result[*k].as_i64().unwrap().min(*ceiling);
            result[*k] = json!(n);
        }
        for (k, _, _) in LIMITS {
            if changes.contains_key(k) {
                ceilings.insert(k, result[k].as_i64().unwrap());
            }
        }
    }
    if found {
        enrich_checkpoint(&mut result);
    }
    found.then_some(result)
}
pub fn resolved(
    workspace: Option<&str>,
    session: Option<&str>,
    task: Option<&str>,
) -> Result<Option<Value>, String> {
    let data = read()?;
    Ok(resolve(&data, &scopes(workspace, session, task)?))
}
pub fn effective(
    workspace: Option<&str>,
    session: Option<&str>,
    task: Option<&str>,
) -> Result<Value, String> {
    Ok(resolved(workspace, session, task)?.unwrap_or_else(|| {
        let mut v = preset("medium");
        v["profile"] = json!("medium");
        v["routing"] = json!({"light":null,"scoped":null,"review":null});
        v["notificationMode"] = json!("automatic");
        enrich_checkpoint(&mut v);
        v["worktreeSnapshots"] = json!(false);
        v["recovery"] = default_recovery();
        v
    }))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overlays_and_ceilings() {
        let data = json!({"policies":{"global":{"changes":{"concurrency":2,"routing":{"light":"a"}}},"session:s":{"changes":{"profile":"aggressive","routing":{"review":"b"}}}}});
        let v = resolve(&data, &["global".into(), "session:s".into()]).unwrap();
        assert_eq!(v["concurrency"], 2);
        assert_eq!(v["maxTasks"], 15);
        assert_eq!(
            v["routing"],
            json!({"light":"a","scoped":null,"review":"b"})
        );
    }
    #[test]
    fn checkpoint_interval_defaults_to_900s_and_overrides_narrow() {
        // Default is 15 minutes (900s), never 5 minutes.
        let data = json!({"policies":{"global":{"changes":{"concurrency":2}}}});
        let v = resolve(&data, &["global".into()]).unwrap();
        assert_eq!(v["checkpointIntervalSeconds"], 900);
        assert_eq!(v["checkpointIntervalMinutes"], 15);
        // Owner override at a narrower scope wins and clamps wider scopes.
        let data = json!({"policies":{
            "global":{"changes":{"checkpointIntervalSeconds":3600}},
            "session:s":{"changes":{"checkpointIntervalSeconds":60}}}});
        let v = resolve(&data, &["global".into(), "session:s".into()]).unwrap();
        assert_eq!(v["checkpointIntervalSeconds"], 60);
        assert_eq!(v["checkpointIntervalMinutes"], 1);
        assert!(validate(&json!({"checkpointIntervalSeconds":60})).is_ok());
        assert!(validate(&json!({"checkpointIntervalSeconds":9})).is_err());
        assert!(validate(&json!({"checkpointIntervalSeconds":86401})).is_err());
        assert!(validate(&json!({"checkpointIntervalSeconds":"900"})).is_err());
        assert!(validate(&json!({"checkpointIntervalSeconds":true})).is_err());
        assert_eq!(checkpoint_interval_seconds(&json!({})), 900);
    }
    #[test]
    fn validation() {
        assert!(validate(&json!({"concurrency":true})).is_err());
        assert!(validate(&json!({"routing":{"light":null}})).is_ok());
        assert!(validate(&json!({"notificationMode":"failure"})).is_ok());
        assert!(validate(&json!({"notificationMode":"sometimes"})).is_err());
        assert!(validate(&json!({"worktreeSnapshots":true})).is_ok());
        assert!(validate(&json!({"worktreeSnapshots":"yes"})).is_err());
        let resolved_snap = resolve(&json!({"policies":{"global":{"changes":{"concurrency":2}}}}), &["global".into()]).unwrap();
        assert_eq!(resolved_snap["worktreeSnapshots"], false);
        assert!(validate(&json!({"notificationMode":1})).is_err());
    }
    #[test]
    fn recovery_defaults_to_ask_and_validates_bounds() {
        assert_eq!(default_recovery(), json!({"mode":"ask","maxRetries":1,"fallbackAgents":[]}));
        let data = json!({"policies":{}});
        assert!(resolve(&data, &["global".into()]).is_none());
        let data = json!({"policies":{"global":{"changes":{"recovery":{"mode":"fallback","fallbackAgents":["a","b"]}},"expiresAt":null}}});
        let v = resolve(&data, &["global".into()]).unwrap();
        assert_eq!(v["recovery"], json!({"mode":"fallback","maxRetries":1,"fallbackAgents":["a","b"]}));
        assert!(validate(&json!({"recovery":{"mode":"sometimes"}})).is_err());
        assert!(validate(&json!({"recovery":{"maxRetries":4}})).is_err());
        assert!(validate(&json!({"recovery":{"maxRetries":true}})).is_err());
        assert!(validate(&json!({"recovery":{"fallbackAgents":["a","a"]}})).is_err());
        assert!(validate(&json!({"recovery":{"fallbackAgents":[""]}})).is_err());
        assert!(validate(&json!({"recovery":{"unknown":1}})).is_err());
        assert!(validate(&json!({"recovery":{"mode":"same_agent_retry","maxRetries":0}})).is_ok());
    }
    #[test]
    fn agent_proposals_cannot_loosen_recovery() {
        let mut d = json!({"revision":0,"policies":{},"history":[],"proposals":[]});
        // Default is ask/1/[]: loosening to auto-retry or raising the bound fails.
        assert!(mutate(&mut d, "propose", &json!({"changes":{"recovery":{"mode":"same_agent_retry"}},"reason":"r"})).is_err());
        assert!(mutate(&mut d, "propose", &json!({"changes":{"recovery":{"maxRetries":2}},"reason":"r"})).is_err());
        assert!(mutate(&mut d, "propose", &json!({"changes":{"recovery":{"fallbackAgents":["x"]}},"reason":"r"})).is_err());
        // Stricter/equal proposals pass: keep ask, lower bound to 0.
        let p = mutate(&mut d, "propose", &json!({"changes":{"recovery":{"mode":"ask","maxRetries":0}},"reason":"r"})).unwrap();
        assert_eq!(p["changes"]["recovery"]["maxRetries"], 0);
        // Owner set may widen (owner is the only authority to loosen).
        mutate(&mut d, "set", &json!({"changes":{"recovery":{"mode":"fallback","maxRetries":2,"fallbackAgents":["a","b"]}}})).unwrap();
        let eff = effective_data(&d, None, None, None).unwrap();
        assert_eq!(eff["recovery"]["mode"], "fallback");
        // Reordering/expanding the fallback list is loosening; narrowing is not.
        assert!(mutate(&mut d, "propose", &json!({"changes":{"recovery":{"fallbackAgents":["b","a"]}},"reason":"r"})).is_err());
        assert!(mutate(&mut d, "propose", &json!({"changes":{"recovery":{"fallbackAgents":["a","c"]}},"reason":"r"})).is_err());
        assert!(mutate(&mut d, "propose", &json!({"changes":{"recovery":{"fallbackAgents":["a"]}},"reason":"r"})).is_ok());
        // same_agent_retry is stricter than fallback, so it may be proposed;
        // raising the retry bound above the owner's 2 may not.
        assert!(mutate(&mut d, "propose", &json!({"changes":{"recovery":{"mode":"same_agent_retry"}},"reason":"r"})).is_ok());
        assert!(mutate(&mut d, "propose", &json!({"changes":{"recovery":{"maxRetries":3}},"reason":"r"})).is_err());
    }
    #[test]
    fn recovery_is_native_only_like_notification_mode() {
        let data = json!({"version":1,"revision":2,"history":[],"policies":{"global":{"changes":{"concurrency":2,"recovery":{"mode":"fallback"}},"expiresAt":null}},"proposals":[]});
        let (shared, native) = split(&data);
        assert!(!is_dirty(&shared));
        assert_eq!(shared["policies"]["global"]["changes"], json!({"concurrency":2}));
        assert_eq!(native["policies"]["global"]["changes"]["recovery"]["mode"], "fallback");
        assert_eq!(merge(&shared, &native), data);
    }
    #[test]
    fn notification_modes_intersect_and_alert() {
        for mode in NOTIFY_MODES {
            assert!(valid_notify_mode(mode));
        }
        assert!(!valid_notify_mode("sometimes"));
        assert_eq!(effective_mode(None, None), "all");
        assert_eq!(effective_mode(Some("all"), Some("failure")), "failure");
        assert_eq!(effective_mode(Some("automatic"), Some("silent")), "silent");
        assert_eq!(
            effective_mode(Some("completion"), Some("failure")),
            "silent"
        );
        assert_eq!(
            effective_mode(Some("attention"), Some("failure")),
            "failure"
        );
        assert_eq!(effective_mode(Some("all"), None), "all");
        for status in [
            "completed",
            "failed",
            "timed_out",
            "interrupted",
            "cancelled",
        ] {
            assert!(alerts(None, status), "{status}");
            assert!(!alerts(Some("silent"), status), "{status}");
        }
        assert!(alerts(Some("completion"), "completed"));
        assert!(!alerts(Some("completion"), "failed"));
        assert!(alerts(Some("failure"), "timed_out"));
        assert!(!alerts(Some("failure"), "completed"));
        assert!(!alerts(Some("failure"), "cancelled"));
        assert!(alerts(Some("attention"), "cancelled"));
        assert!(!alerts(Some("attention"), "completed"));
        assert!(!alerts(Some("all"), "running"));
        assert!(valid_urgency("routine"));
        assert!(valid_urgency("urgent"));
        assert!(!valid_urgency("whenever"));
    }
    #[test]
    fn split_keeps_notification_mode_out_of_shared_file() {
        let data = json!({"version":1,"revision":2,"history":[],
            "policies":{"global":{"changes":{"concurrency":2,"notificationMode":"failure"},"expiresAt":null},"session:s":{"changes":{"notificationMode":"silent"},"expiresAt":999.0}},
            "proposals":[{"id":"a","status":"pending","scope":"global","revision":2,"reason":"r","at":1.0,"changes":{"notificationMode":"all","retries":1}},{"id":"b","status":"pending","scope":"global","revision":2,"reason":"r","at":2.0,"changes":{"retries":2}}]});
        let (shared, native) = split(&data);
        assert!(!is_dirty(&shared));
        assert_eq!(shared["policies"]["global"]["changes"], json!({"concurrency":2}));
        assert!(shared["policies"].get("session:s").is_none());
        assert_eq!(native["policies"]["global"]["changes"]["notificationMode"], "failure");
        assert_eq!(native["policies"]["session:s"]["expiresAt"], 999.0);
        assert_eq!(shared["proposals"].as_array().unwrap().len(), 1);
        assert_eq!(native["proposals"][0]["id"], "a");
        // Merged view round-trips unchanged.
        assert_eq!(merge(&shared, &native), data);
    }
    #[test]
    fn merge_native_wins_and_expiry_is_the_earlier_one() {
        let shared = json!({"version":1,"revision":1,"history":[],"policies":{"global":{"changes":{"concurrency":2,"notificationMode":"silent"},"expiresAt":200.0}},"proposals":[{"id":"a","status":"pending","scope":"global","revision":1,"reason":"r","at":1.0,"changes":{"notificationMode":"silent"}}]});
        let native = json!({"version":1,"policies":{"global":{"changes":{"notificationMode":"failure"},"expiresAt":100.0}},"proposals":[{"id":"a","status":"dismissed","scope":"global","revision":1,"reason":"r","at":1.0,"changes":{"notificationMode":"failure"}}]});
        let merged = merge(&shared, &native);
        assert_eq!(merged["policies"]["global"]["changes"]["notificationMode"], "failure");
        assert_eq!(merged["policies"]["global"]["expiresAt"], 100.0);
        assert_eq!(merged["proposals"][0]["status"], "dismissed");
        assert!(is_dirty(&shared));
    }
}

#[cfg(unix)]
fn write_atomic(path: &Path, data: &Value) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let parent = path.parent().unwrap_or(Path::new("."));
    let temp = parent.join(format!(".delegation-{}", uuid::Uuid::new_v4().simple()));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
            .map_err(|e| e.to_string())?;
        serde_json::to_writer(&mut f, &data).map_err(|e| e.to_string())?;
        f.write_all(b"\n").map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
        std::fs::rename(&temp, path).map_err(|e| e.to_string())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}
/// Caller must hold the shared `.lock`. Native first, then shared: a crash
/// in between leaves the native copy plus a legacy-dirty shared file that
/// `merge` deduplicates, never a lost notificationMode.
#[cfg(unix)]
fn persist_locked(path: &Path, data: &Value) -> Result<(), String> {
    let (shared, native) = split(data);
    write_atomic(&native_path_for(path), &native)?;
    write_atomic(path, &shared)
}
fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn active(entry: &Value) -> bool {
    entry["expiresAt"].as_f64().is_none_or(|t| t > now())
}
fn apply(target: &mut Value, changes: &Value) {
    let m = changes.as_object().unwrap();
    if let Some(p) = m.get("profile").and_then(Value::as_str) {
        for (k, v) in preset(p).as_object().unwrap() {
            target[k] = v.clone();
        }
    }
    for (k, v) in m {
        if k == "routing" {
            if !target["routing"].is_object() {
                target["routing"] = json!({});
            }
            for (r, x) in v.as_object().unwrap() {
                target["routing"][r] = x.clone();
            }
        } else {
            target[k] = v.clone();
        }
    }
}
fn audit(data: &mut Value, action: &str, scope: &str, details: Value) {
    let h = data["history"].as_array_mut().unwrap();
    h.push(json!({"action":action,"scope":scope,"at":now(),"details":details}));
    if h.len() > 200 {
        h.drain(..h.len() - 200);
    }
}
fn set(data: &mut Value, scope: &str, changes: &Value) {
    let old = &data["policies"][scope];
    let mut combined = if old.is_object() && active(old) {
        old["changes"].clone()
    } else {
        json!({})
    };
    apply(&mut combined, changes);
    data["policies"][scope] = json!({"changes":combined,"expiresAt": if scope.starts_with("session:") || scope.starts_with("task:") { Some(now()+86400.0) } else { None }});
    data["revision"] = json!(data["revision"].as_i64().unwrap().saturating_add(1));
    audit(data, "set", scope, changes.clone());
}
type Context<'a> = (Option<&'a str>, Option<&'a str>, Option<&'a str>);
fn context(args: &Value) -> Result<Context<'_>, String> {
    fn arg<'a>(v: &'a Value, k: &str) -> Result<Option<&'a str>, String> {
        match v.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            _ => Err("scope must be a nonempty string".into()),
        }
    }
    Ok((
        arg(args, "workspace")?,
        arg(args, "sessionId")?,
        arg(args, "taskId")?,
    ))
}
fn one_scope(args: &Value) -> Result<String, String> {
    let (w, s, t) = context(args)?;
    if [w, s, t].iter().filter(|v| v.is_some()).count() > 1 {
        return Err("choose only one scope".into());
    }
    if let Some(v) = w {
        scope("workspace", v)
    } else if let Some(v) = s {
        scope("session", v)
    } else if let Some(v) = t {
        scope("task", v)
    } else {
        Ok("global".into())
    }
}
fn effective_data(
    data: &Value,
    w: Option<&str>,
    s: Option<&str>,
    t: Option<&str>,
) -> Result<Value, String> {
    Ok(resolve(data, &scopes(w, s, t)?).unwrap_or_else(|| {
        let mut v = preset("medium");
        v["profile"] = json!("medium");
        v["routing"] = json!({"light":null,"scoped":null,"review":null});
        v["notificationMode"] = json!("automatic");
        enrich_checkpoint(&mut v);
        v["worktreeSnapshots"] = json!(false);
        v["recovery"] = default_recovery();
        v
    }))
}
fn proposal_context(s: &str) -> (Option<&str>, Option<&str>, Option<&str>) {
    if let Some(v) = s.strip_prefix("workspace:") {
        (Some(v), None, None)
    } else if let Some(v) = s.strip_prefix("session:") {
        (None, Some(v), None)
    } else if let Some(v) = s.strip_prefix("task:") {
        (None, None, Some(v))
    } else {
        (None, None, None)
    }
}
fn decide_index(data: &Value, id: &str) -> Result<usize, String> {
    data["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .position(|p| p["id"] == id && p["status"] == "pending")
        .ok_or_else(|| "proposal not found or already decided".into())
}
fn mutate(data: &mut Value, action: &str, args: &Value) -> Result<Value, String> {
    match action {
        "set" => {
            let sc = one_scope(args)?;
            let changes = &args["changes"];
            validate(changes)?;
            set(data, &sc, changes);
            let (w, s, t) = context(args)?;
            effective_data(data, w, s, t)
        }
        "reset" => {
            let sc = one_scope(args)?;
            data["policies"].as_object_mut().unwrap().remove(&sc);
            data["revision"] = json!(data["revision"].as_i64().unwrap().saturating_add(1));
            audit(data, "reset", &sc, Value::Null);
            let (w, s, t) = context(args)?;
            effective_data(data, w, s, t)
        }
        "propose" => {
            let sc = one_scope(args)?;
            let changes = &args["changes"];
            validate(changes)?;
            let (w, s, t) = context(args)?;
            let current = effective_data(data, w, s, t)?;
            enforce_stricter_recovery(&current, changes)?;
            let reason = args["reason"]
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.chars().count() <= 10000)
                .ok_or("reason must be a nonempty string")?;
            let id = uuid::Uuid::new_v4().simple().to_string();
            let p = json!({"id":id,"status":"pending","scope":sc,"changes":changes,"reason":reason,"revision":data["revision"],"at":now()});
            let ps = data["proposals"].as_array_mut().unwrap();
            ps.push(p.clone());
            if ps.len() > 200 {
                ps.drain(..ps.len() - 200);
            }
            audit(data, "propose", &sc, json!({"id":id}));
            Ok(p)
        }
        "approve" | "dismiss" => {
            let id = args["proposalId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("invalid proposal id")?;
            let i = decide_index(data, id)?;
            let p = data["proposals"][i].clone();
            if action == "approve" {
                if p["revision"] != data["revision"] {
                    return Err("proposal is stale; create a new proposal".into());
                }
                validate(&p["changes"])?;
                set(data, p["scope"].as_str().unwrap(), &p["changes"]);
            }
            let status = if action == "approve" {
                "approved"
            } else {
                "dismissed"
            };
            data["proposals"][i]["status"] = json!(status);
            audit(data, status, p["scope"].as_str().unwrap(), json!({"id":id}));
            Ok(data["proposals"][i].clone())
        }
        _ => Err("unknown preference action".into()),
    }
}
#[cfg(unix)]
fn with_write(action: &str, args: &Value) -> Result<Value, String> {
    use std::os::unix::{fs::OpenOptionsExt, io::AsRawFd};
    let path = preferences_path();
    let parent = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let lockpath = std::ffi::OsString::from(format!("{}.lock", path.display()));
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(lockpath)
        .map_err(|e| e.to_string())?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let result = (|| {
        let mut data = read_merged(&path)?;
        data["policies"]
            .as_object_mut()
            .unwrap()
            .retain(|_, v| active(v));
        let value = mutate(&mut data, action, args)?;
        persist_locked(&path, &data)?;
        Ok(value)
    })();
    unsafe {
        libc::flock(lock.as_raw_fd(), libc::LOCK_UN);
    }
    result
}
#[cfg(not(unix))]
fn with_write(_action: &str, _args: &Value) -> Result<Value, String> {
    Err("preference writes unsupported on this platform".into())
}
pub fn execute(action: &str, args: &Value) -> Result<Value, String> {
    match action {
        "history" => Ok(read()?["history"].clone()),
        "proposals" => Ok(read()?["proposals"].clone()),
        "preview" => {
            let mut data = read()?;
            let id = args["proposalId"].as_str().unwrap_or("");
            let i = decide_index(&data, id)?;
            let p = data["proposals"][i].clone();
            if p["revision"] != data["revision"] {
                return Err("proposal is stale; create a new proposal".into());
            }
            let sc = p["scope"].as_str().unwrap();
            let (w, s, t) = proposal_context(sc);
            let before = effective_data(&data, w, s, t)?;
            set(&mut data, sc, &p["changes"]);
            let after = effective_data(&data, w, s, t)?;
            Ok(json!({"proposal":p,"before":before,"after":after}))
        }
        "set" | "reset" | "propose" | "approve" | "dismiss" => with_write(action, args),
        _ => Err("unknown preference action".into()),
    }
}
#[cfg(test)]
mod write_tests {
    use super::*;
    #[test]
    fn proposal_lifecycle_and_staleness() {
        let mut d = json!({"revision":0,"policies":{},"history":[],"proposals":[]});
        let p = mutate(
            &mut d,
            "propose",
            &json!({"changes":{"concurrency":2},"reason":"test"}),
        )
        .unwrap();
        mutate(&mut d, "approve", &json!({"proposalId":p["id"]})).unwrap();
        assert_eq!(d["policies"]["global"]["changes"]["concurrency"], 2);
        let p = mutate(
            &mut d,
            "propose",
            &json!({"changes":{"retries":2},"reason":"test"}),
        )
        .unwrap();
        mutate(&mut d, "reset", &json!({})).unwrap();
        assert!(mutate(&mut d, "approve", &json!({"proposalId":p["id"]})).is_err());
    }
}
