use chrono::{SecondsFormat, Utc};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

static LOCK: Mutex<()> = Mutex::new(());
fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}
fn load(state: &Path) -> BTreeMap<String, Value> {
    std::fs::read(state.join("session_resume.json"))
        .ok()
        .and_then(|s| serde_json::from_slice(&s).ok())
        .unwrap_or_default()
}
#[rustfmt::skip]
fn save(state: &Path, map: &BTreeMap<String, Value>) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::create_dir_all(state).map_err(|e| e.to_string())?;
    let tmp = state.join(format!(".session-resume-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).map_err(|e| e.to_string())?;
        serde_json::to_writer(&mut f, map).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, state.join("session_resume.json")).map_err(|e| e.to_string())
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}
fn err(status: u16, error: &str) -> (u16, Value) {
    (status, json!({"error": error}))
}
fn enabled_consent(state: &Path, sid: &str) -> Option<String> {
    load(state).iter().find_map(|(k, v)| {
        let rest = k.strip_prefix("consent\u{1f}")?;
        let (owner_sid, aid) = rest.split_once('\u{1f}')?;
        (owner_sid == sid && v["enabled"] == true).then(|| aid.to_owned())
    })
}
fn entry(trigger: &str, sid: &str, aid: &str, task_id: &str, state: &str, reason: &str) -> Value {
    json!({"triggerId": trigger, "eventId": trigger, "sessionId": sid, "agentId": aid,
           "taskId": task_id, "state": state, "reason": reason, "updatedAt": now()})
}
fn put(state: &Path, e: &Value) -> Result<(), String> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = load(state);
    if let Some(trigger) = e["triggerId"].as_str() {
        map.insert(format!("event\u{1f}{trigger}"), e.clone());
    }
    save(state, &map)
}
fn transition(state: &Path, mut e: Value, new_state: &str, reason: &str) -> Value {
    e["state"] = json!(new_state);
    e["reason"] = json!(reason);
    e["updatedAt"] = json!(now());
    let _ = put(state, &e);
    e
}
#[rustfmt::skip]
pub fn recover(state: &Path) {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = load(state);
    let mut changed = false;
    for v in map.values_mut() {
        if matches!(v["state"].as_str(), Some("claimed" | "dispatching")) {
            v["state"] = json!("unknown"); v["reason"] = json!("restart_unknown"); v["updatedAt"] = json!(now()); changed = true;
        }
    }
    if changed {
        let _ = save(state, &map);
    }
}
enum Claim {
    Claimed,
    Existing(Value),
    LeaseHeld(Value),
    Failed,
}
#[rustfmt::skip]
fn claim(state: &Path, e: &Value) -> Claim {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = load(state);
    let trigger = e["triggerId"].as_str().unwrap_or("");
    if let Some(cur) = map.get(&format!("event\u{1f}{trigger}")).cloned().filter(|c| c["state"] != "pending") {
        return Claim::Existing(cur);
    }
    if let Some(held) = map.values().find(|v| {
        v["sessionId"] == e["sessionId"] && v["agentId"] == e["agentId"]
            && v["triggerId"] != e["triggerId"] && matches!(v["state"].as_str(), Some("claimed" | "dispatching"))
    }) {
        return Claim::LeaseHeld(held.clone());
    }
    map.insert(format!("event\u{1f}{trigger}"), e.clone());
    match save(state, &map) {
        Ok(()) => Claim::Claimed,
        Err(_) => Claim::Failed,
    }
}
fn relay_busy(engine: &crate::engine::Engine, sid: &str) -> bool {
    let active = |t: &Value| matches!(t["status"].as_str(), Some("queued" | "running"));
    engine
        .task_snapshot()
        .iter()
        .any(|t| t["sessionId"].as_str() == Some(sid) && active(t))
}
fn pending(state: &Path, e: Value, reason: &str) -> (u16, Value) {
    (200, transition(state, e, "pending", reason))
}
fn synthetic(trigger: &str, task_id: &str, sid: &str, reason: &str) -> (u16, Value) {
    (200, entry(trigger, sid, "", task_id, "pending", reason))
}
#[rustfmt::skip]
fn consent_blocker(state: &Path, sid: &str, aid: &str) -> Result<Value, &'static str> {
    let binding = crate::session_capability::binding(state, sid, aid).ok_or("unbound")?;
    if binding["revoked"] == true {
        return Err("revoked");
    }
    let consents = load(state);
    let consent = consents.get(&format!("consent\u{1f}{sid}\u{1f}{aid}")).filter(|c| c["enabled"] == true).ok_or("no_consent")?;
    let stale = consent["harnessRef"] != binding["harnessRef"] || consent["workspace"] != binding["workspace"] || consent["bindingRevision"] != binding["revision"];
    if stale { return Err("consent_stale"); }
    Ok(binding)
}
#[rustfmt::skip]
fn cancelled_lineage(engine: &crate::engine::Engine, task_id: &str) -> bool {
    let tasks = engine.task_snapshot();
    let mut seen = std::collections::HashSet::new();
    let mut cursor = tasks.iter().find(|t| t["id"] == task_id).and_then(|t| t["parentTaskId"].as_str().map(str::to_owned));
    while let Some(id) = cursor {
        if !seen.insert(id.clone()) {
            return false;
        }
        let Some(parent) = tasks.iter().find(|t| t["id"] == id) else { return false };
        if parent["status"] == "cancelled" {
            return true;
        }
        cursor = parent["parentTaskId"].as_str().map(str::to_owned);
    }
    false
}

// Manual calls return 4xx for validation/no-consent; every persisted attempt returns 200 with its ledger state.
// The outcome is acked only when the adapter accepts the resumeSession operation.
#[rustfmt::skip]
pub fn attempt(engine: &crate::engine::Engine, state: &Path, agents: &[Value], task_id: &str, hint: Option<&str>, manual: bool) -> (u16, Value) {
    let outcome = match engine.outcome_for_task(task_id) {
        Ok(Some(o)) => o,
        Ok(None) => return if manual { err(404, "unknown_task") } else { synthetic("", task_id, "", "unknown_task") },
        Err(e) => return (500, json!({"error": "internal_error", "message": e})),
    };
    let trigger = outcome["eventId"].as_str().unwrap_or("").to_owned();
    if trigger.is_empty() || outcome["status"].as_str().is_none() {
        return if manual { err(409, "task_not_terminal") } else { synthetic("", task_id, "", "task_not_terminal") };
    }
    let sid = outcome["sessionId"].as_str().unwrap_or("").to_owned();
    if sid.is_empty() || !crate::sessions::exists(&sid) {
        return if manual { err(409, "no_session") } else { synthetic(&trigger, task_id, &sid, "no_session") };
    }
    if let Some(ev) = load(state).get(&format!("event\u{1f}{trigger}")).cloned().filter(|e| e["state"] != "pending") {
        return (200, ev);
    }
    let aid = match hint {
        Some(a) => a.to_owned(),
        None => match enabled_consent(state, &sid) {
            Some(a) => a,
            None => return synthetic(&trigger, task_id, &sid, "no_consent"),
        },
    };
    let base = entry(&trigger, &sid, &aid, task_id, "pending", "pending");
    let suppress = if outcome["stale"].as_bool().unwrap_or(false) {
        Some("stale")
    } else if outcome["status"] == "cancelled" {
        Some("cancelled")
    } else if cancelled_lineage(engine, task_id) {
        Some("cancelled_lineage")
    } else {
        None
    };
    if let Some(reason) = suppress {
        return (200, transition(state, base, "suppressed", reason));
    }
    if !crate::preferences::alerts(outcome["notify"].as_str(), outcome["status"].as_str().unwrap_or("")) {
        return (200, transition(state, base, "suppressed", "notify_filtered"));
    }
    let Some(agent) = agents.iter().find(|a| a["id"].as_str() == Some(aid.as_str())).cloned() else {
        return if manual { err(404, "unknown_agent") } else { pending(state, base, "unsupported") };
    };
    if !crate::session_capability::stdio_supported(&agent) {
        return pending(state, base, "unsupported");
    }
    let binding = match consent_blocker(state, &sid, &aid) {
        Ok(b) => b,
        Err("no_consent") if manual => return (409, json!({"error": "resume_not_consented", "triggerId": trigger})),
        Err("no_consent") => return synthetic(&trigger, task_id, &sid, "no_consent"),
        Err(reason) => return pending(state, base, reason),
    };
    if relay_busy(engine, &sid) {
        return pending(state, base, "relay_busy");
    }
    let claimed = entry(&trigger, &sid, &aid, task_id, "claimed", "claimed");
    match claim(state, &claimed) {
        Claim::Claimed => {}
        Claim::Existing(ev) => return (200, ev),
        Claim::LeaseHeld(held) => {
            let mut view = entry(&trigger, &sid, &aid, task_id, "pending", "session_lease_held");
            view["heldBy"] = held["triggerId"].clone();
            return (200, view);
        }
        Claim::Failed => return err(500, "internal_error"),
    }
    let probe = crate::session_capability::probe_outcome(&agent, &sid, &binding);
    if probe != "ok" {
        return pending(state, claimed, probe);
    }
    let binding = match consent_blocker(state, &sid, &aid) {
        Ok(b) => b,
        Err(reason) => return pending(state, claimed, reason),
    };
    if let Ok(Some(fresh)) = engine.outcome_for_task(task_id) {
        if fresh["stale"].as_bool().unwrap_or(false) {
            return (200, transition(state, claimed, "suppressed", "stale"));
        }
        if fresh["status"] == "cancelled" {
            return (200, transition(state, claimed, "suppressed", "cancelled"));
        }
    }
    if relay_busy(engine, &sid) {
        return pending(state, claimed, "relay_busy");
    }
    let dispatching = transition(state, claimed, "dispatching", "dispatching");
    let status = outcome["status"].as_str().unwrap_or("");
    let message = format!("Delegated task {task_id} finished ({status}). Continue this session using the task outcome available through the relay.");
    let (href, ws) = (binding["harnessRef"].as_str().unwrap_or(""), binding["workspace"].as_str().unwrap_or(""));
    match crate::adapter::resume_session(&agent, &sid, &aid, href, ws, &trigger, task_id, &message) {
        Some(_) => {
            let mut accepted = transition(state, dispatching, "accepted", "ok");
            let delegator = outcome["delegator"].as_str().unwrap_or("");
            accepted["acknowledged"] = json!(engine.acknowledge_outcome(delegator, &trigger).unwrap_or(false));
            (200, accepted)
        }
        None => (200, transition(state, dispatching, "unknown", "submission_unknown")),
    }
}
#[rustfmt::skip]
pub fn route(engine: &crate::engine::Engine, method: &str, path: &str, query: &BTreeMap<String, String>, body: &Value, agents: &[Value], state: &Path) -> (u16, Value) {
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() < 5 || parts[1] != "v1" || parts[2] != "sessions" {
        return err(404, "not_found");
    }
    let sid = parts[3];
    if !crate::sessions::valid_id(sid) {
        return err(400, "invalid_session_id");
    }
    if !crate::sessions::exists(sid) {
        return err(404, "unknown_session");
    }
    let rest = &parts[4..];
    if rest.len() == 1 && rest[0] == "resume-consent" {
        if method != "POST" {
            return err(405, "method_not_allowed");
        }
        let valid = body.as_object().is_some_and(|o| o.len() == 2)
            && body["agentId"].as_str().is_some_and(crate::sessions::valid_id) && body["enabled"].is_boolean();
        if !valid || !query.is_empty() {
            return err(400, "invalid_request");
        }
        let (aid, enabled) = (body["agentId"].as_str().unwrap(), body["enabled"].as_bool().unwrap());
        let Some(a) = agents.iter().find(|a| a["id"].as_str() == Some(aid)) else {
            return err(404, "unknown_agent");
        };
        if enabled && !crate::session_capability::stdio_supported(a) {
            return err(409, "unsupported_agent");
        }
        let binding = crate::session_capability::binding(state, sid, aid);
        if enabled && binding.as_ref().is_none_or(|b| b["revoked"] == true) {
            return (409, json!({"error": if binding.is_none() { "unbound_binding" } else { "binding_revoked" }}));
        }
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut map = load(state);
        let key = format!("consent\u{1f}{sid}\u{1f}{aid}");
        let previous = map.get(&key).and_then(|c| c["consentRevision"].as_i64()).unwrap_or(0);
        let snapshot = |f: &str, b: &Option<Value>| b.as_ref().map(|b| b[f].clone());
        let consent = json!({"owner": "owner", "enabled": enabled, "consentRevision": previous + 1,
            "harnessRef": snapshot("harnessRef", &binding), "workspace": snapshot("workspace", &binding),
            "bindingRevision": binding.as_ref().map(|b| b["revision"].clone())});
        map.insert(key, consent.clone());
        if save(state, &map).is_err() {
            return err(500, "internal_error");
        }
        let mut out = consent;
        out["sessionId"] = json!(sid);
        out["agentId"] = json!(aid);
        return (200, out);
    }
    if rest.len() == 1 && rest[0] == "resume-once" {
        if method != "POST" || !query.is_empty() {
            return err(405, "method_not_allowed");
        }
        let valid = body.as_object().is_some_and(|o| o.len() == 2)
            && body["agentId"].as_str().is_some_and(crate::sessions::valid_id)
            && body["taskId"].as_str().is_some_and(crate::tasks::valid_task_id);
        if !valid {
            return err(400, "invalid_request");
        }
        return attempt(engine, state, agents, body["taskId"].as_str().unwrap(), Some(body["agentId"].as_str().unwrap()), true);
    }
    err(404, "not_found")
}
