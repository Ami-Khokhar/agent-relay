use chrono::{SecondsFormat, Utc};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

static LOCK: Mutex<()> = Mutex::new(());
static DISPATCH_GATE: Mutex<()> = Mutex::new(());
pub(crate) fn lock_dispatch() -> MutexGuard<'static, ()> {
    DISPATCH_GATE.lock().unwrap_or_else(|e| e.into_inner())
}
fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}
pub(crate) fn ledger(state: &Path) -> Result<BTreeMap<String, Value>, String> {
    load(state)
}
fn load(state: &Path) -> Result<BTreeMap<String, Value>, String> {
    match std::fs::read(state.join(crate::stores::RESUMED_SESSIONS)) {
        Ok(s) => {
            serde_json::from_slice(&s).map_err(|e| format!("session resume ledger unreadable: {e}"))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(format!("session resume ledger unreadable: {e}")),
    }
}
fn ledger_unavailable() -> (u16, Value) {
    err(500, "session_ledger_unavailable")
}
fn trusted(outcome: &Value, sid: &str) -> bool {
    let delegator = outcome["delegator"].as_str().unwrap_or("");
    if delegator == "owner" {
        return true;
    }
    !delegator.is_empty()
        && outcome["parentTaskId"].as_str() == Some(delegator)
        && outcome["ancestorSessionId"]
            .as_str()
            .is_some_and(|ps| !ps.is_empty() && ps == sid)
}
#[rustfmt::skip]
fn save(state: &Path, map: &BTreeMap<String, Value>) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::create_dir_all(state).map_err(|e| e.to_string())?;
    let tmp = state.join(format!(".session-resume-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).map_err(|e| e.to_string())?;
        serde_json::to_writer(&mut f, map).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, state.join(crate::stores::RESUMED_SESSIONS)).map_err(|e| e.to_string())
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}
fn err(status: u16, error: &str) -> (u16, Value) {
    (status, json!({"error": error}))
}
fn enabled_consent(
    state: &Path,
    sid: &str,
    preferred: Option<&str>,
) -> Result<Option<String>, String> {
    let map = load(state)?;
    let enabled = |aid: &str| {
        map.get(&format!("consent\u{1f}{sid}\u{1f}{aid}"))
            .is_some_and(|c| c["enabled"] == true)
    };
    if let Some(aid) = preferred.filter(|aid| enabled(aid)) {
        return Ok(Some(aid.to_owned()));
    }
    Ok(map.keys().find_map(|k| {
        let rest = k.strip_prefix("consent\u{1f}")?;
        let (owner_sid, aid) = rest.split_once('\u{1f}')?;
        (owner_sid == sid && enabled(aid)).then(|| aid.to_owned())
    }))
}
fn entry(trigger: &str, sid: &str, aid: &str, task_id: &str, state: &str, reason: &str) -> Value {
    json!({"triggerId": trigger, "eventId": trigger, "sessionId": sid, "agentId": aid,
           "taskId": task_id, "state": state, "reason": reason, "updatedAt": now()})
}
#[rustfmt::skip]
fn current(state: &Path, trigger: &str) -> Result<Option<Value>, String> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    Ok(load(state)?.get(&format!("event\u{1f}{trigger}")).cloned())
}
#[rustfmt::skip]
fn set_state(state: &Path, e: &Value, expected: Option<&str>, new_state: &str, reason: &str) -> Result<Option<Value>, String> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = load(state)?;
    let key = format!("event\u{1f}{}", e["triggerId"].as_str().unwrap_or(""));
    let cur = map.get(&key).and_then(|v| v["state"].as_str()).unwrap_or("");
    let allowed = expected.map_or(matches!(cur, "" | "pending"), |s| cur == s);
    if !allowed { return Ok(None); }
    let mut v = e.clone();
    v["state"] = json!(new_state); v["reason"] = json!(reason); v["updatedAt"] = json!(now());
    map.insert(key, v.clone());
    save(state, &map)?;
    Ok(Some(v))
}
#[rustfmt::skip]
fn apply(state: &Path, e: &Value, expected: Option<&str>, new_state: &str, reason: &str) -> Result<Value, String> {
    match set_state(state, e, expected, new_state, reason)? {
        Some(v) => Ok(v),
        None => {
            let trigger = e["triggerId"].as_str().unwrap_or("").to_owned();
            Ok(current(state, &trigger)?.unwrap_or_else(|| e.clone()))
        }
    }
}
#[rustfmt::skip]
pub fn recover(state: &Path) -> Result<(), String> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = load(state)?;
    let mut changed = false;
    for v in map.values_mut() {
        if matches!(v["state"].as_str(), Some("claimed" | "dispatching")) {
            v["state"] = json!("unknown"); v["reason"] = json!("restart_unknown"); v["updatedAt"] = json!(now()); changed = true;
        }
    }
    if changed {
        save(state, &map)?;
    }
    Ok(())
}
enum Claim {
    Claimed,
    Existing(Value),
    LeaseHeld(Value),
    Unavailable,
}
#[rustfmt::skip]
fn claim(state: &Path, e: &Value) -> Claim {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = match load(state) { Ok(m) => m, Err(_) => return Claim::Unavailable };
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
        Err(_) => Claim::Unavailable,
    }
}
fn relay_busy(engine: &crate::tasks::engine::Engine, sid: &str) -> bool {
    let active = |t: &Value| matches!(t["status"].as_str(), Some("queued" | "running"));
    engine
        .task_snapshot()
        .iter()
        .any(|t| t["sessionId"].as_str() == Some(sid) && active(t))
}
fn pending(state: &Path, e: Value, expected: Option<&str>, reason: &str) -> (u16, Value) {
    match apply(state, &e, expected, "pending", reason) {
        Ok(view) => (200, view),
        Err(_) => ledger_unavailable(),
    }
}
// A claim left behind would hold the session lease until a restart.
fn release_claim(state: &Path, claimed: Value) -> (u16, Value) {
    let _ = apply(state, &claimed, Some("claimed"), "pending", "state_unavailable");
    ledger_unavailable()
}
fn synthetic(trigger: &str, task_id: &str, sid: &str, reason: &str) -> (u16, Value) {
    (200, entry(trigger, sid, "", task_id, "pending", reason))
}
enum Block {
    Reason(&'static str),
    Unavailable,
}
#[rustfmt::skip]
fn consent_blocker(state: &Path, sid: &str, aid: &str, prefix: &str) -> Result<Value, Block> {
    let binding = crate::sessions::capability::binding(state, sid, aid).map_err(|_| Block::Unavailable)?.ok_or(Block::Reason("unbound"))?;
    if binding["revoked"] == true {
        return Err(Block::Reason("revoked"));
    }
    let consents = load(state).map_err(|_| Block::Unavailable)?;
    let consent = consents.get(&format!("{prefix}\u{1f}{sid}\u{1f}{aid}")).filter(|c| c["enabled"] == true).ok_or(Block::Reason("no_consent"))?;
    let stale = consent["harnessRef"] != binding["harnessRef"] || consent["workspace"] != binding["workspace"] || consent["bindingRevision"] != binding["revision"];
    if stale { return Err(Block::Reason("consent_stale")); }
    Ok(binding)
}
#[rustfmt::skip]
fn cancelled_lineage(engine: &crate::tasks::engine::Engine, task_id: &str) -> bool {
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
pub fn attempt(engine: &Arc<crate::tasks::engine::Engine>, state: &Path, agents: &[Value], task_id: &str, hint: Option<&str>, manual: bool, expected_sid: Option<&str>) -> (u16, Value) {
    let outcome = match engine.outcome_for_task(task_id) {
        Ok(Some(o)) => o,
        Ok(None) => return if manual { crate::tasks::engine::unknown_task(task_id, true) } else { synthetic("", task_id, "", "unknown_task") },
        Err(_) => return (500, json!({"error": "internal_error"})),
    };
    let trigger = outcome["eventId"].as_str().unwrap_or("").to_owned();
    if trigger.is_empty() || outcome["status"].as_str().is_none() {
        return if manual { err(409, "task_not_terminal") } else { synthetic("", task_id, "", "task_not_terminal") };
    }
    let sid = outcome["sessionId"].as_str().unwrap_or("").to_owned();
    if sid.is_empty() || !crate::sessions::exists(&sid) {
        return if manual { err(409, "no_session") } else { synthetic(&trigger, task_id, &sid, "no_session") };
    }
    if expected_sid.is_some_and(|s| s != sid) { return err(409, "session_mismatch"); }
    if !trusted(&outcome, &sid) {
        return if manual { err(403, "untrusted_session") } else { synthetic(&trigger, task_id, &sid, "untrusted_session") };
    }
    let existing = match load(state) {
        Ok(m) => m.get(&format!("event\u{1f}{trigger}")).cloned().filter(|e| e["state"] != "pending"),
        Err(_) => return ledger_unavailable(),
    };
    if let Some(ev) = existing { return (200, ev); }
    let aid = match hint {
        Some(a) => a.to_owned(),
        None => match enabled_consent(state, &sid, outcome["agentId"].as_str()) {
            Ok(Some(a)) => a,
            Ok(None) => return synthetic(&trigger, task_id, &sid, "no_consent"),
            Err(_) => return ledger_unavailable(),
        },
    };
    let base = entry(&trigger, &sid, &aid, task_id, "pending", "pending");
    let suppress = if outcome["stale"].as_bool().unwrap_or(false) { Some("stale") }
        else if outcome["status"] == "cancelled" { Some("cancelled") }
        else if cancelled_lineage(engine, task_id) { Some("cancelled_lineage") } else { None };
    if let Some(reason) = suppress {
        return match apply(state, &base, None, "suppressed", reason) {
            Ok(view) => (200, view),
            Err(_) => ledger_unavailable(),
        };
    }
    if !crate::preferences::alerts(outcome["notify"].as_str(), outcome["status"].as_str().unwrap_or("")) {
        return match apply(state, &base, None, "suppressed", "notify_filtered") {
            Ok(view) => (200, view),
            Err(_) => ledger_unavailable(),
        };
    }
    let Some(agent) = agents.iter().find(|a| a["id"].as_str() == Some(aid.as_str())).cloned() else {
        return if manual { crate::sessions::unknown_agent(&aid, agents) } else { pending(state, base, None, "unsupported") };
    };
    if !crate::sessions::capability::stdio_supported(&agent) {
        return pending(state, base, None, "unsupported");
    }
    let binding = match consent_blocker(state, &sid, &aid, "consent") {
        Ok(b) => b,
        Err(Block::Unavailable) => return ledger_unavailable(),
        Err(Block::Reason("no_consent")) if manual => return (409, json!({"error": "resume_not_consented", "triggerId": trigger})),
        Err(Block::Reason("no_consent")) => return synthetic(&trigger, task_id, &sid, "no_consent"),
        Err(Block::Reason(reason)) => return pending(state, base, None, reason),
    };
    if relay_busy(engine, &sid) {
        return pending(state, base, None, "relay_busy");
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
        Claim::Unavailable => return ledger_unavailable(),
    }
    let probe = crate::sessions::capability::probe_outcome(&agent, &sid, &binding);
    if probe != "ok" {
        return pending(state, claimed, Some("claimed"), probe);
    }
    let _dispatch = lock_dispatch();
    let binding = match consent_blocker(state, &sid, &aid, "consent") {
        Ok(b) => b,
        Err(Block::Unavailable) => return release_claim(state, claimed),
        Err(Block::Reason(reason)) => return pending(state, claimed, Some("claimed"), reason),
    };
    match engine.outcome_for_task(task_id) {
        Ok(Some(fresh)) => {
            if !trusted(&fresh, &sid) || fresh["sessionId"].as_str() != Some(sid.as_str()) {
                return pending(state, claimed, Some("claimed"), "untrusted_session");
            }
            let reason = if fresh["stale"].as_bool().unwrap_or(false) { Some("stale") } else if fresh["status"] == "cancelled" { Some("cancelled") } else if cancelled_lineage(engine, task_id) { Some("cancelled_lineage") } else { None };
            if let Some(reason) = reason {
                return match apply(state, &claimed, Some("claimed"), "suppressed", reason) {
                    Ok(view) => (200, view),
                    Err(_) => ledger_unavailable(),
                };
            }
        }
        _ => return pending(state, claimed, Some("claimed"), "outcome_unavailable"),
    }
    let Some(_idle) = engine.reserve_idle_session(&sid) else { return pending(state, claimed, Some("claimed"), "relay_busy"); };
    let dispatching = match set_state(state, &claimed, Some("claimed"), "dispatching", "dispatching") {
        Ok(Some(v)) => v,
        Ok(None) => return match current(state, &trigger) {
            Ok(Some(v)) => (200, v),
            Ok(None) => (200, claimed),
            Err(_) => ledger_unavailable(),
        },
        Err(_) => return ledger_unavailable(),
    };
    let status = outcome["status"].as_str().unwrap_or("");
    let message = format!("Delegated task {task_id} finished ({status}). Continue this session using the task outcome available through the relay.");
    let (href, ws) = (binding["harnessRef"].as_str().unwrap_or(""), binding["workspace"].as_str().unwrap_or(""));
    if crate::agents::adapter::resume_session(&agent, &sid, &aid, href, ws, &trigger, task_id, &message).is_some() {
        match set_state(state, &dispatching, Some("dispatching"), "accepted", "ok") {
            Ok(Some(mut accepted)) => {
                let delegator = outcome["delegator"].as_str().unwrap_or("");
                accepted["acknowledged"] = json!(engine.acknowledge_outcome(delegator, &trigger).unwrap_or(false));
                (200, accepted)
            }
            Ok(None) => match current(state, &trigger) {
                Ok(Some(v)) => (200, v),
                Ok(None) => (200, dispatching),
                Err(_) => ledger_unavailable(),
            },
            Err(_) => ledger_unavailable(),
        }
    } else {
        match apply(state, &dispatching, Some("dispatching"), "unknown", "submission_unknown") {
            Ok(view) => (200, view),
            Err(_) => ledger_unavailable(),
        }
    }
}
fn steer_base(
    event: &str,
    sid: &str,
    aid: &str,
    task_id: &str,
    urgency: &str,
    state: &str,
    reason: &str,
) -> Value {
    let mut v = entry(&format!("steer:{event}"), sid, aid, task_id, state, reason);
    v["eventId"] = json!(event);
    v["kind"] = json!("steer");
    v["urgency"] = json!(urgency);
    v
}
fn steer_finish(state: &Path, e: Value, new_state: &str, reason: &str) -> (u16, Value) {
    let trigger = e["triggerId"].as_str().unwrap_or("").to_owned();
    let expected = if e["state"] == "pending" {
        None
    } else {
        e["state"].as_str()
    };
    let mut v = match set_state(state, &e, expected, new_state, reason) {
        Ok(Some(v)) => v,
        Ok(None) => {
            return match current(state, &trigger) {
                Ok(Some(c)) => steer_dup(c),
                Ok(None) => (200, e),
                Err(_) => ledger_unavailable(),
            }
        }
        Err(_) => return ledger_unavailable(),
    };
    v["duplicate"] = json!(false);
    v["fallback"] = if new_state == "accepted" {
        Value::Null
    } else {
        json!("inbox")
    };
    (200, v)
}
fn steer_dup(mut v: Value) -> (u16, Value) {
    v["duplicate"] = json!(true);
    if v.get("fallback").is_none() {
        v["fallback"] = if v["state"] == "accepted" {
            Value::Null
        } else {
            json!("inbox")
        };
    }
    (200, v)
}
fn steer_suppress(engine: &crate::tasks::engine::Engine, event: &str) -> (Option<&'static str>, String) {
    let Some(task_id) = event.strip_prefix("task-outcome:") else {
        return (None, String::new());
    };
    let task_id = task_id.to_owned();
    if let Ok(Some(o)) = engine.outcome_for_task(&task_id) {
        if o["stale"].as_bool().unwrap_or(false) {
            return (Some("stale"), task_id);
        }
        if o["status"] == "cancelled" {
            return (Some("cancelled"), task_id);
        }
    }
    if cancelled_lineage(engine, &task_id) {
        return (Some("cancelled_lineage"), task_id);
    }
    (None, task_id)
}
#[allow(clippy::too_many_arguments)]
#[rustfmt::skip]
pub fn steer_attempt(engine: &crate::tasks::engine::Engine, state: &Path, agents: &[Value], sid: &str, aid: &str, event: &str, message: &str, urgency: &str) -> (u16, Value) {
    let Some(agent) = agents.iter().find(|a| a["id"].as_str() == Some(aid)).cloned() else {
        return crate::sessions::unknown_agent(aid, agents);
    };
    let existing = match load(state) {
        Ok(m) => m
            .get(&format!("event\u{1f}steer:{event}"))
            .cloned()
            .filter(|e| e["state"] != "pending"),
        Err(_) => return ledger_unavailable(),
    };
    if let Some(ev) = existing {
        return steer_dup(ev);
    }
    let (suppress, task_id) = steer_suppress(engine, event);
    let base = steer_base(event, sid, aid, &task_id, urgency, "pending", "pending");
    if let Some(reason) = suppress {
        return steer_finish(state, base, "suppressed", reason);
    }
    if !crate::sessions::capability::stdio_supported(&agent) {
        return steer_finish(state, base, "pending", "unsupported");
    }
    if !crate::sessions::capability::steer_supported(&agent) {
        return steer_finish(state, base, "pending", "policy_disabled");
    }
    let binding = match consent_blocker(state, sid, aid, "steer-consent") {
        Ok(b) => b,
        Err(Block::Unavailable) => return ledger_unavailable(),
        Err(Block::Reason(reason)) => return steer_finish(state, base, "pending", reason),
    };
    let claimed = steer_base(event, sid, aid, &task_id, urgency, "claimed", "claimed");
    match claim(state, &claimed) {
        Claim::Claimed => {}
        Claim::Existing(ev) => return steer_dup(ev),
        Claim::LeaseHeld(held) => {
            let mut view = steer_base(event, sid, aid, &task_id, urgency, "pending", "session_lease_held");
            view["heldBy"] = held["triggerId"].clone();
            view["duplicate"] = json!(false);
            view["fallback"] = json!("inbox");
            return (200, view);
        }
        Claim::Unavailable => return ledger_unavailable(),
    }
    let (href, ws) = (binding["harnessRef"].as_str().unwrap_or(""), binding["workspace"].as_str().unwrap_or(""));
    let probe = crate::sessions::capability::probe_fn(&agent, sid, href, ws);
    let probe_reason = match &probe {
        None => Some("probe_unknown"),
        Some(p) if p["harnessRef"].as_str() != Some(href) || p["workspace"].as_str() != Some(ws) => Some("probe_mismatch"),
        Some(p) if p["status"] != "busy" => Some("probe_idle"),
        Some(p) if p["canSteer"] != true => Some("harness_no_steer"),
        Some(_) => None,
    };
    if let Some(reason) = probe_reason {
        return steer_finish(state, claimed, "pending", reason);
    }
    let _dispatch = lock_dispatch();
    let binding = match consent_blocker(state, sid, aid, "steer-consent") {
        Ok(b) => b,
        Err(Block::Unavailable) => return release_claim(state, claimed),
        Err(Block::Reason(reason)) => return steer_finish(state, claimed, "pending", reason),
    };
    if let Some(reason) = steer_suppress(engine, event).0 {
        return steer_finish(state, claimed, "suppressed", reason);
    }
    let dispatching = match set_state(state, &claimed, Some("claimed"), "dispatching", "dispatching") {
        Ok(Some(v)) => v,
        Ok(None) => return match current(state, &format!("steer:{event}")) {
            Ok(Some(c)) => steer_dup(c),
            Ok(None) => (200, claimed),
            Err(_) => ledger_unavailable(),
        },
        Err(_) => return ledger_unavailable(),
    };
    let (href, ws) = (binding["harnessRef"].as_str().unwrap_or(""), binding["workspace"].as_str().unwrap_or(""));
    match crate::agents::adapter::steer_session(&agent, sid, aid, href, ws, event, message, urgency) {
        Some(v) if v["status"] == "accepted" => steer_finish(state, dispatching, "accepted", "ok"),
        Some(_) => steer_finish(state, dispatching, "refused", "adapter_refused"),
        None => steer_finish(state, dispatching, "unknown", "submission_unknown"),
    }
}
#[rustfmt::skip]
pub fn route(engine: &Arc<crate::tasks::engine::Engine>, method: &str, path: &str, query: &BTreeMap<String, String>, body: &Value, agents: &[Value], state: &Path) -> (u16, Value) {
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() < 5 || parts[1] != "v1" || parts[2] != "sessions" {
        return err(404, "not_found");
    }
    let sid = parts[3];
    if !crate::sessions::valid_id(sid) {
        return err(400, "invalid_session_id");
    }
    if !crate::sessions::exists(sid) {
        return crate::sessions::unknown(sid);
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
            return crate::sessions::unknown_agent(aid, agents);
        };
        if enabled && !crate::sessions::capability::stdio_supported(a) {
            return err(409, "unsupported_agent");
        }
        let _dispatch = lock_dispatch();
        let binding = match crate::sessions::capability::binding(state, sid, aid) {
            Ok(b) => b,
            Err(e) => return e,
        };
        if enabled && binding.as_ref().is_none_or(|b| b["revoked"] == true) {
            return (409, json!({"error": if binding.is_none() { "unbound_binding" } else { "binding_revoked" }}));
        }
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut map = match load(state) { Ok(m) => m, Err(_) => return ledger_unavailable() };
        let key = format!("consent\u{1f}{sid}\u{1f}{aid}");
        let previous = map.get(&key).and_then(|c| c["consentRevision"].as_i64()).unwrap_or(0);
        let snapshot = |f: &str, b: &Option<Value>| b.as_ref().map(|b| b[f].clone());
        let consent = json!({"owner": "owner", "enabled": enabled, "consentRevision": previous + 1,
            "harnessRef": snapshot("harnessRef", &binding), "workspace": snapshot("workspace", &binding),
            "bindingRevision": binding.as_ref().map(|b| b["revision"].clone())});
        map.insert(key, consent.clone());
        if save(state, &map).is_err() {
            return ledger_unavailable();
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
            && body["taskId"].as_str().is_some_and(crate::tasks::cli::valid_task_id);
        if !valid {
            return err(400, "invalid_request");
        }
        return attempt(engine, state, agents, body["taskId"].as_str().unwrap(), Some(body["agentId"].as_str().unwrap()), true, Some(sid));
    }
    if rest.len() == 1 && rest[0] == "steering-opt-in" {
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
            return crate::sessions::unknown_agent(aid, agents);
        };
        if enabled && !crate::sessions::capability::stdio_supported(a) {
            return err(409, "unsupported_agent");
        }
        if enabled && !crate::sessions::capability::steer_supported(a) {
            return err(409, "policy_disabled");
        }
        let _dispatch = lock_dispatch();
        let binding = match crate::sessions::capability::binding(state, sid, aid) {
            Ok(b) => b,
            Err(e) => return e,
        };
        if enabled && binding.as_ref().is_none_or(|b| b["revoked"] == true) {
            return (409, json!({"error": if binding.is_none() { "unbound_binding" } else { "binding_revoked" }}));
        }
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut map = match load(state) { Ok(m) => m, Err(_) => return ledger_unavailable() };
        let key = format!("steer-consent\u{1f}{sid}\u{1f}{aid}");
        let previous = map.get(&key).and_then(|c| c["consentRevision"].as_i64()).unwrap_or(0);
        let snapshot = |f: &str, b: &Option<Value>| b.as_ref().map(|b| b[f].clone());
        let consent = json!({"owner": "owner", "enabled": enabled, "consentRevision": previous + 1,
            "harnessRef": snapshot("harnessRef", &binding), "workspace": snapshot("workspace", &binding),
            "bindingRevision": binding.as_ref().map(|b| b["revision"].clone())});
        map.insert(key, consent.clone());
        if save(state, &map).is_err() {
            return ledger_unavailable();
        }
        let mut out = consent;
        out["sessionId"] = json!(sid);
        out["agentId"] = json!(aid);
        return (200, out);
    }
    if rest.len() == 1 && rest[0] == "steer" {
        if method != "POST" {
            return err(405, "method_not_allowed");
        }
        if !query.is_empty() {
            return err(400, "invalid_request");
        }
        let valid_event = |s: &str| !s.is_empty() && s.len() <= 512 && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':'));
        let valid = body.as_object().is_some_and(|o| (o.len() == 3 || o.len() == 4) && o.keys().all(|k| ["agentId", "eventId", "message", "urgency"].contains(&k.as_str())))
            && body["agentId"].as_str().is_some_and(crate::sessions::valid_id)
            && body["eventId"].as_str().is_some_and(valid_event)
            && body["message"].as_str().is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 4096)
            && body.get("urgency").is_none_or(|v| v.as_str().is_some_and(crate::preferences::valid_urgency));
        if !valid {
            return err(400, "invalid_request");
        }
        let urgency = body["urgency"].as_str().unwrap_or("routine");
        return steer_attempt(engine, state, agents, sid, body["agentId"].as_str().unwrap(), body["eventId"].as_str().unwrap(), body["message"].as_str().unwrap(), urgency);
    }
    err(404, "not_found")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_dir() -> std::path::PathBuf {
        let dir =
            crate::testing::temp_dir().join(format!("relay-session-ledger-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn load_missing_is_empty_but_malformed_is_error() {
        let dir = state_dir();
        assert!(load(&dir).unwrap().is_empty());
        let file = dir.join("session_resume.json");
        std::fs::write(&file, "{oops").unwrap();
        assert!(load(&dir).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"{oops");
    }

    #[test]
    fn trusted_requires_owner_or_matching_parent() {
        let sid = "sess-a";
        assert!(trusted(&json!({"delegator": "owner"}), sid));
        assert!(trusted(
            &json!({"delegator": "parent-1", "parentTaskId": "parent-1", "ancestorSessionId": "sess-a"}),
            sid
        ));
        for outcome in [
            json!({"delegator": "parent-1", "parentTaskId": "parent-1", "ancestorSessionId": "sess-b"}),
            json!({"delegator": "parent-1", "parentTaskId": "parent-2", "ancestorSessionId": "sess-a"}),
            json!({"delegator": "", "parentTaskId": "", "ancestorSessionId": "sess-a"}),
            json!({"delegator": "parent-1", "parentTaskId": "parent-1", "ancestorSessionId": null}),
            json!({}),
        ] {
            assert!(!trusted(&outcome, sid), "{outcome}");
        }
    }
}
