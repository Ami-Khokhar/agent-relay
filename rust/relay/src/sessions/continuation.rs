use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

fn err(status: u16, error: &str) -> (u16, Value) {
    (status, json!({"error": error}))
}
fn err_reason(status: u16, error: &str, reason: &str) -> (u16, Value) {
    (status, json!({"error": error, "reason": reason}))
}
pub fn target_for(sid: &str, aid: &str, revision: i64) -> String {
    format!("resume:{sid}:{aid}:{revision}")
}
pub fn parse_target(target: &str, sid: &str, aid: &str) -> Option<i64> {
    let parts: Vec<&str> = target.split(':').collect();
    if parts.len() != 4 || parts[0] != "resume" || parts[1] != sid || parts[2] != aid {
        return None;
    }
    let revision: i64 = parts[3].parse().ok()?;
    (revision >= 0 && revision.to_string() == parts[3]).then_some(revision)
}
fn is_ambiguous(store: &BTreeMap<String, Value>, href: &str) -> bool {
    store.values().filter(|b| b["revoked"] != true && b["harnessRef"].as_str() == Some(href)).count() > 1
}
#[rustfmt::skip]
fn consent_reason(ledger: &BTreeMap<String, Value>, prefix: &str, sid: &str, aid: &str, binding: &Value) -> &'static str {
    let Some(c) = ledger.get(&format!("{prefix}\u{1f}{sid}\u{1f}{aid}")).filter(|c| c["enabled"] == true) else { return "no_consent" };
    if c["harnessRef"] != binding["harnessRef"] || c["workspace"] != binding["workspace"] || c["bindingRevision"] != binding["revision"] { "consent_stale" } else { "ok" }
}
fn canonical_ws_of(binding: &Value) -> String {
    let ws = binding["workspace"].as_str().unwrap_or("");
    std::fs::canonicalize(ws).ok().and_then(|p| p.to_str().map(str::to_owned)).unwrap_or_else(|| ws.to_owned())
}
#[rustfmt::skip]
fn scoped_bindings<'a>(store: &'a BTreeMap<String, Value>, aid: &str, workspace: &str) -> Vec<(&'a str, &'a Value)> {
    store.iter().filter_map(|(key, b)| {
        let (sid, key_aid) = key.split_once('\u{1f}')?;
        (key_aid == aid && b["owner"] == "owner" && canonical_ws_of(b) == workspace && crate::sessions::exists(sid)).then_some((sid, b))
    }).collect()
}
fn validate_workspace(agent: &Value, ws: &str) -> Result<String, (u16, Value)> {
    let path = Path::new(ws);
    let canonical = path.is_absolute().then(|| std::fs::canonicalize(path).ok()).flatten().filter(|p| p.is_dir());
    match canonical.filter(|p| crate::sessions::capability::workspace_ok(agent, p)).and_then(|p| p.to_str().map(str::to_owned)) {
        Some(s) => Ok(s),
        None => Err(err(400, "invalid_workspace")),
    }
}
fn agent_for(agents: &[Value], aid: &str) -> Result<Value, (u16, Value)> {
    agents.iter().find(|a| a["id"].as_str() == Some(aid)).cloned().ok_or_else(|| crate::sessions::unknown_agent(aid, agents))
}
#[derive(Clone, Copy, PartialEq, Debug)]
struct Outcome { state: &'static str, reason: &'static str, can_resume: bool, can_steer: bool }
const fn outcome(state: &'static str, reason: &'static str) -> Outcome {
    Outcome { state, reason, can_resume: false, can_steer: false }
}
#[rustfmt::skip]
fn pre_probe(agent: &Value, sid: &str, aid: &str, binding: &Value, store: &BTreeMap<String, Value>, ledger: &BTreeMap<String, Value>, relay_active: bool) -> Option<Outcome> {
    if binding["revoked"] == true { return Some(outcome("revoked", "revoked")); }
    if !crate::sessions::capability::stdio_supported(agent) { return Some(outcome("unsupported", "unsupported")); }
    if is_ambiguous(store, binding["harnessRef"].as_str().unwrap_or("")) { return Some(outcome("ambiguous", "ambiguous_binding")); }
    if relay_active { return Some(outcome("busy", "relay_busy")); }
    match consent_reason(ledger, "consent", sid, aid, binding) {
        "ok" => None,
        reason => Some(Outcome { state: "needs_consent", reason, ..outcome("", "") }),
    }
}
#[rustfmt::skip]
fn evaluate(agent: &Value, sid: &str, aid: &str, binding: &Value, store: &BTreeMap<String, Value>, ledger: &BTreeMap<String, Value>, relay_active: bool) -> Outcome {
    if let Some(o) = pre_probe(agent, sid, aid, binding, store, ledger, relay_active) { return o; }
    let (href, ws) = (binding["harnessRef"].as_str().unwrap_or(""), binding["workspace"].as_str().unwrap_or(""));
    match crate::sessions::capability::probe_fn(agent, sid, href, ws) {
        None => outcome("unknown", "probe_unknown"),
        Some(p) if p["harnessRef"].as_str() != Some(href) || p["workspace"].as_str() != Some(ws) => outcome("unknown", "probe_mismatch"),
        Some(p) if p["status"] == "busy" => {
            let can_steer = crate::sessions::capability::steer_supported(agent) && consent_reason(ledger, "steer-consent", sid, aid, binding) == "ok" && p["canSteer"] == true;
            Outcome { can_steer, ..outcome("busy", "probe_busy") }
        }
        Some(_) => Outcome { can_resume: true, ..outcome("idle", "ok") },
    }
}
#[rustfmt::skip]
fn choice(agent: &Value, sid: &str, aid: &str, binding: &Value, store: &BTreeMap<String, Value>, ledger: &BTreeMap<String, Value>, relay_active: bool) -> Value {
    let o = evaluate(agent, sid, aid, binding, store, ledger, relay_active);
    let revision = binding["revision"].as_i64().unwrap_or(0);
    let target = if matches!(o.state, "revoked" | "unsupported" | "ambiguous") { Value::Null } else { json!(target_for(sid, aid, revision)) };
    json!({"kind": "resume", "sessionId": sid, "name": crate::sessions::name(sid), "state": o.state, "reason": o.reason, "canResume": o.can_resume, "canSteer": o.can_steer, "bindingRevision": revision, "target": target})
}
fn load_store(state: &Path) -> Result<(BTreeMap<String, Value>, BTreeMap<String, Value>), (u16, Value)> {
    Ok((crate::sessions::capability::load_all(state)?, crate::sessions::resume::ledger(state).map_err(|_| err(500, "internal_error"))?))
}
fn relay_active(tasks: &[Value], sid: &str) -> bool {
    tasks.iter().any(|t| t["sessionId"].as_str() == Some(sid) && matches!(t["status"].as_str(), Some("queued" | "running")))
}
#[rustfmt::skip]
fn list(method: &str, query: &BTreeMap<String, String>, tasks: &[Value], agents: &[Value], state: &Path) -> (u16, Value) {
    if method != "GET" { return err(405, "method_not_allowed"); }
    if query.len() != 2 || !query.get("agentId").is_some_and(|a| crate::sessions::valid_id(a)) || !query.contains_key("workspace") { return err(400, "invalid_request"); }
    let aid = query["agentId"].clone();
    let agent = match agent_for(agents, &aid) { Ok(a) => a, Err(e) => return e };
    let workspace = match validate_workspace(&agent, &query["workspace"]) { Ok(w) => w, Err(e) => return e };
    let (store, ledger) = match load_store(state) { Ok(v) => v, Err(e) => return e };
    let mut choices = vec![json!({"kind":"new","default":true,"available":true,"reason":"new_session_default"})];
    for (sid, binding) in scoped_bindings(&store, &aid, &workspace) {
        choices.push(choice(&agent, sid, &aid, binding, &store, &ledger, relay_active(tasks, sid)));
    }
    (200, json!({"agentId": aid, "workspace": workspace, "default": "new", "choices": choices}))
}
#[rustfmt::skip]
fn resolve(method: &str, sid: &str, body: &Value, tasks: &[Value], agents: &[Value], state: &Path) -> (u16, Value) {
    if method != "POST" { return err(405, "method_not_allowed"); }
    if !crate::sessions::valid_id(sid) { return err(400, "invalid_session_id"); }
    if !crate::sessions::exists(sid) { return crate::sessions::unknown(sid); }
    let valid = body.as_object().is_some_and(|o| o.len() == 3 && o.keys().all(|k| ["agentId", "workspace", "target"].contains(&k.as_str())))
        && body["agentId"].as_str().is_some_and(crate::sessions::valid_id) && body["workspace"].as_str().is_some()
        && body["target"].as_str().is_some_and(|t| !t.is_empty() && t.len() <= 256);
    if !valid { return err(400, "invalid_request"); }
    let aid = body["agentId"].as_str().unwrap().to_owned();
    let target = body["target"].as_str().unwrap().to_owned();
    let agent = match agent_for(agents, &aid) { Ok(a) => a, Err(e) => return e };
    let workspace = match validate_workspace(&agent, body["workspace"].as_str().unwrap()) { Ok(w) => w, Err(e) => return e };
    if target == "new" { return (200, json!({"choice":"new","default":true,"sessionId":null,"launches":false})); }
    let (store, ledger) = match load_store(state) { Ok(v) => v, Err(e) => return e };
    let Some(binding) = store.get(&format!("{sid}\u{1f}{aid}")).filter(|b| b["owner"] == "owner" && canonical_ws_of(b) == workspace) else {
        return err_reason(409, "continuation_not_allowed", "target_mismatch");
    };
    let revision = binding["revision"].as_i64().unwrap_or(0);
    if parse_target(&target, sid, &aid) != Some(revision) { return err_reason(409, "continuation_not_allowed", "target_mismatch"); }
    let o = evaluate(&agent, sid, &aid, binding, &store, &ledger, relay_active(tasks, sid));
    match (o.state, o.reason) {
        ("idle", "ok") if o.can_resume => (200, json!({"choice": "resume", "sessionId": sid, "agentId": aid, "workspace": workspace, "bindingRevision": revision, "target": target, "state": "idle", "reason": "ok", "canResume": true, "canSteer": o.can_steer, "launches": false})),
        ("revoked", _) => err_reason(409, "continuation_revoked", "revoked"),
        ("unsupported", _) => err_reason(409, "continuation_unsupported", "unsupported"),
        ("ambiguous", _) => err_reason(409, "continuation_ambiguous", "ambiguous_binding"),
        ("busy", "relay_busy") => err_reason(409, "continuation_active", "relay_busy"),
        ("needs_consent", reason) => err_reason(409, "continuation_not_consented", reason),
        (_, reason) => err_reason(409, "continuation_unknown", reason),
    }
}
pub fn route(method: &str, path: &str, query: &BTreeMap<String, String>, body: &Value, tasks: &[Value], agents: &[Value], state: &Path) -> (u16, Value) {
    if path == "/v1/sessions/continuations" {
        return list(method, query, tasks, agents, state);
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() == 6 && parts[1] == "v1" && parts[2] == "sessions" && parts[4] == "continuations" && parts[5] == "resolve" {
        return resolve(method, parts[3], body, tasks, agents, state);
    }
    err(404, "not_found")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_build_parse_and_rejects() {
        assert_eq!(target_for("s1", "a1", 3), "resume:s1:a1:3");
        assert_eq!(parse_target("resume:s1:a1:3", "s1", "a1"), Some(3));
        for bad in ["", "new", "resume:s1:a1", "resume:s1:a1:3:x", "resume:s2:a1:3", "resume:s1:a2:3",
                    "resume:s1:a1:x", "resume:s1:a1:03", "resume:s1:a1:-1", "run:s1:a1:3", "resume:s1:a1:3 "] {
            assert_eq!(parse_target(bad, "s1", "a1"), None, "{bad}");
        }
    }
    #[test]
    fn ambiguous_only_for_shared_active_ref() {
        let b = |href: &str, revoked: bool| json!({"harnessRef": href, "revoked": revoked});
        let store: BTreeMap<String, Value> = [("s1\u{1f}a".into(), b("h1", false)), ("s2\u{1f}a".into(), b("h1", false)), ("s3\u{1f}a".into(), b("h1", true)), ("s4\u{1f}a".into(), b("h2", false))].into_iter().collect();
        assert!(is_ambiguous(&store, "h1") && !is_ambiguous(&store, "h2") && !is_ambiguous(&store, "h3"));
    }
    #[test]
    fn consent_reason_missing_stale_and_ok() {
        let binding = json!({"harnessRef":"h1","workspace":"/w","revision":2});
        let mk = |c: Value| BTreeMap::from([("consent\u{1f}s\u{1f}a".to_owned(), c)]);
        assert_eq!(consent_reason(&BTreeMap::new(), "consent", "s", "a", &binding), "no_consent");
        assert_eq!(consent_reason(&mk(json!({"enabled":false,"harnessRef":"h1","workspace":"/w","bindingRevision":2})), "consent", "s", "a", &binding), "no_consent");
        assert_eq!(consent_reason(&mk(json!({"enabled":true,"harnessRef":"h1","workspace":"/w","bindingRevision":1})), "consent", "s", "a", &binding), "consent_stale");
        assert_eq!(consent_reason(&mk(json!({"enabled":true,"harnessRef":"h1","workspace":"/w","bindingRevision":2})), "consent", "s", "a", &binding), "ok");
    }
    #[test]
    fn pre_probe_states_in_order() {
        let agent = json!({"type":"stdio","sessionResume":{"enabled":true}});
        let http = json!({"type":"http","sessionResume":{"enabled":true}});
        let binding = json!({"harnessRef":"h1","workspace":"/w","revision":1,"revoked":false,"owner":"owner"});
        let empty: BTreeMap<String, Value> = BTreeMap::new();
        let get = |a: &Value, b: &Value, active: bool, store: &BTreeMap<String, Value>| pre_probe(a, "s", "a", b, store, &empty, active).unwrap();
        assert_eq!(get(&agent, &binding, false, &empty).state, "needs_consent");
        assert_eq!(get(&http, &binding, false, &empty).state, "unsupported");
        assert_eq!(get(&agent, &binding, true, &empty).reason, "relay_busy");
        assert_eq!(get(&agent, &json!({"harnessRef":"h1","workspace":"/w","revision":2,"revoked":true,"owner":"owner"}), false, &empty).state, "revoked");
        let dup: BTreeMap<String, Value> = [("s\u{1f}a".into(), binding.clone()), ("s2\u{1f}a".into(), binding)].into_iter().collect();
        let dup_binding = dup.values().next().unwrap().clone();
        assert_eq!(get(&agent, &dup_binding, false, &dup).state, "ambiguous");
    }
}
