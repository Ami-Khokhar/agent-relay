//! Owner-only console chat bridge to the session service's ACP interface.
//! Chat text and tool status come only from structured ACP events; terminal
//! output is never parsed. View choice reuses #985 resolution and preferences.
use crate::session_view_preferences::{decide, load_preferences, remember_view, ChatCapability, LiveSession, View, ViewCapabilities};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
type ChatResult = Result<Value, (u16, String)>;

fn prefs_dir() -> PathBuf {
    crate::session_service::default_socket().parent().map(Path::to_path_buf).unwrap_or_default()
}
fn status_for(code: &str) -> u16 {
    match code {
        "unauthorized" => 403,
        "unknown_session" | "unknown_agent" | "unknown_decision" => 404,
        "invalid_request" | "unknown_option" | "unsupported_agent" | "unsupported_op" => 400,
        "cwd_not_allowed" | "workspace_mismatch" => 403,
        "chat_not_verified" | "duplicate_submit" | "session_already_used" | "already_answered"
        | "cancelled" | "stale" | "no_active_turn" | "session_closed" => 409,
        _ => 503,
    }
}
fn service_call(token: Option<&str>, req: Value) -> ChatResult {
    match crate::console_terminal::call(token, req) {
        Ok(reply) if reply["ok"] == true => Ok(reply),
        Ok(reply) => {
            let code = reply["error"].as_str().unwrap_or("chat_unavailable").to_owned();
            Err((status_for(&code), code))
        }
        Err(_) => Err((503, "chat_unavailable".into())),
    }
}
fn caps_from(agent: &Value) -> ViewCapabilities {
    let chat = match agent["chatCapability"].as_str() {
        Some("verified") => ChatCapability::Verified,
        Some("unsupported") => ChatCapability::Unsupported,
        _ => ChatCapability::Unknown,
    };
    ViewCapabilities { chat, terminal: agent["terminal"].as_bool().unwrap_or(true) }
}
fn project_session(session: &Value, agent_id: Option<&str>) -> Value {
    let mut out = json!({
        "sessionId": session["sessionId"], "agentId": session["agentId"], "pid": session["pid"],
        "cwd": session["cwd"], "transport": "acp-stdio", "state": session["state"],
        "alive": session["alive"], "createdAt": session["createdAt"], "availableViews": ["chat"],
    });
    if let Some(version) = session.get("protocolVersion") { out["protocolVersion"] = version.clone(); }
    if out["agentId"].is_null() { if let Some(id) = agent_id { out["agentId"] = json!(id); } }
    out
}
pub(crate) fn agents(token: Option<&str>) -> ChatResult {
    let reply = service_call(token, json!({"op": "chat-agents"}))?;
    let sessions = service_call(token, json!({"op": "list"}))?;
    let live_sessions = sessions["sessions"].as_array().cloned().unwrap_or_default();
    let prefs = load_preferences(&prefs_dir()).map_err(|_| (503, "preference_unavailable".to_owned()))?;
    let mut list = Vec::new();
    for agent in reply["agents"].as_array().cloned().unwrap_or_default() {
        let Some(agent_id) = agent["agentId"].as_str() else { continue };
        let caps = caps_from(&agent);
        let live = live_sessions.iter()
            .find(|s| s["sessionId"].is_string() && s["agentId"] == agent_id && s["transport"] == "acp-stdio" && s["alive"] == true)
            .map(|s| (LiveSession { view: View::Chat }, s["sessionId"].as_str().unwrap_or("").to_owned()));
        let decision = decide(agent_id, caps, live.as_ref().map(|(l, _)| *l), &prefs);
        let mut available = Vec::new();
        if caps.chat == ChatCapability::Verified || live.is_some() { available.push("chat"); }
        if caps.terminal && live.is_none() { available.push("terminal"); }
        if available.is_empty() { available.push("terminal"); }
        let mut entry = json!({
            "agentId": agent_id, "chatConfigured": agent["chatConfigured"] == true,
            "chatCapability": agent["chatCapability"], "terminal": caps.terminal,
            "storedView": prefs.get(agent_id).map(View::as_str), "availableViews": available,
            "decision": decision.to_json(),
        });
        if let Some((_, sid)) = live { entry["liveSessionId"] = json!(sid); }
        list.push(entry);
    }
    Ok(json!({"ok": true, "agents": list}))
}
pub(crate) fn preference(token: Option<&str>, data: &Value) -> ChatResult {
    let Some(obj) = data.as_object() else { return Err((400, "invalid_request".into())); };
    if !obj.keys().all(|k| k == "agentId" || k == "view") { return Err((400, "invalid_request".into())); }
    let agent_id = obj.get("agentId").and_then(Value::as_str).filter(|v| !v.is_empty()).ok_or_else(|| (400, "invalid_request".to_owned()))?;
    let view = View::parse(obj.get("view").and_then(Value::as_str).unwrap_or("")).ok_or_else(|| (400, "invalid_request".to_owned()))?;
    let listed = service_call(token, json!({"op": "chat-agents"}))?;
    if !listed["agents"].as_array().is_some_and(|a| a.iter().any(|x| x["agentId"] == agent_id)) { return Err((404, "unknown_agent".into())); }
    remember_view(&prefs_dir(), agent_id, view).map_err(|e| {
        if e.contains("invalid configured agent ID") { (400, "invalid_request".to_owned()) } else { (503, "preference_unavailable".to_owned()) }
    })?;
    Ok(json!({"ok": true, "agentId": agent_id, "view": view.as_str()}))
}
pub(crate) fn start_session(token: Option<&str>, data: &Value) -> (u16, Value) {
    let strict = data.as_object().is_some_and(|o| o.keys().all(|k| k == "agentId" || k == "cwd"));
    if !strict { return (400, json!({"error": "invalid_request"})); }
    let Some(agent_id) = data["agentId"].as_str().filter(|v| !v.is_empty()) else { return (400, json!({"error": "invalid_request"})); };
    let Some(cwd) = data["cwd"].as_str().filter(|v| !v.is_empty() && Path::new(v).is_absolute()) else { return (400, json!({"error": "cwd_not_allowed"})); };
    let listed = match service_call(token, json!({"op": "chat-agents"})) {
        Ok(v) => v, Err((code, error)) => return (code, json!({"error": error})),
    };
    let Some(agent) = listed["agents"].as_array().and_then(|a| a.iter().find(|x| x["agentId"] == agent_id)) else {
        return (404, json!({"error": "unknown_agent"}));
    };
    let caps = caps_from(agent);
    let prefs = match load_preferences(&prefs_dir()) { Ok(p) => p, Err(_) => return (503, json!({"error": "preference_unavailable"})) };
    if prefs.get(agent_id) == Some(View::Terminal) && caps.terminal {
        let decision = decide(agent_id, caps, None, &prefs);
        return (409, json!({"ok": false, "error": "terminal_view_preferred",
            "view": decision.view.map(View::as_str), "reason": decision.reason.code(), "why": decision.why,
            "decision": decision.to_json(), "fallback": true, "availableViews": ["terminal"]}));
    }
    let started = match service_call(token, json!({"op": "chat-start", "agentId": agent_id, "cwd": cwd})) {
        Ok(reply) => reply,
        Err((_, code)) if code == "chat_not_verified" || code == "acp_initialize_failed" => {
            let chat = if code == "acp_initialize_failed" || caps.chat == ChatCapability::Unsupported { ChatCapability::Unsupported } else { ChatCapability::Unknown };
            let decision = decide(agent_id, ViewCapabilities { chat, terminal: caps.terminal }, None, &prefs);
            return (409, json!({"ok": false, "error": "chat_not_verified",
                "view": decision.view.map(View::as_str), "reason": decision.reason.code(), "why": decision.why,
                "decision": decision.to_json(), "fallback": true, "availableViews": ["terminal"]}));
        }
        Err((status, error)) => return (status, json!({"error": error})),
    };
    let decision = decide(agent_id, ViewCapabilities { chat: ChatCapability::Verified, terminal: caps.terminal }, None, &prefs);
    if decision.view != Some(View::Chat) {
        let _ = service_call(token, json!({"op": "close", "sessionId": started["sessionId"]}));
        return (409, json!({"ok": false, "error": "view_unavailable",
            "view": decision.view.map(View::as_str), "reason": decision.reason.code(), "why": decision.why,
            "decision": decision.to_json(), "fallback": true, "availableViews": ["terminal"]}));
    }
    (200, json!({"ok": true, "view": decision.view.map(View::as_str),
        "reason": decision.reason.code(), "why": decision.why, "decision": decision.to_json(),
        "session": project_session(&started, Some(agent_id)), "availableViews": ["chat"], "fallback": false}))
}
pub(crate) fn list_sessions(token: Option<&str>) -> ChatResult {
    let reply = service_call(token, json!({"op": "list"}))?;
    let sessions: Vec<Value> = reply["sessions"].as_array().cloned().unwrap_or_default().iter()
        .filter(|s| s["transport"] == "acp-stdio").map(|s| project_session(s, None)).collect();
    Ok(json!({"ok": true, "sessions": sessions}))
}
pub(crate) fn events(token: Option<&str>, sid: &str, cursor: u64) -> ChatResult {
    let reply = service_call(token, json!({"op": "chat-events", "sessionId": sid, "cursor": cursor}))?;
    Ok(json!({"ok": true, "session": project_session(&reply["session"], None), "turn": reply["turn"],
        "events": reply["events"], "cursor": reply["cursor"], "status": reply["status"],
        "outcome": reply["outcome"], "stats": reply["stats"]}))
}
pub(crate) fn submit_turn(token: Option<&str>, sid: &str, data: &Value) -> ChatResult {
    let Some(obj) = data.as_object() else { return Err((400, "invalid_request".into())); };
    if !obj.keys().all(|k| k == "text" || k == "idempotencyKey") { return Err((400, "invalid_request".into())); }
    let text = obj.get("text").and_then(Value::as_str).filter(|v| !v.trim().is_empty()).ok_or_else(|| (400, "invalid_request".to_owned()))?;
    if text.len() > 8192 { return Err((400, "invalid_request".into())); }
    let mut request = json!({"op": "chat-turn", "sessionId": sid, "text": text});
    if let Some(key) = obj.get("idempotencyKey") {
        let key = key.as_str().filter(|v| !v.is_empty() && v.len() <= 256).ok_or_else(|| (400, "invalid_request".to_owned()))?;
        request["idempotencyKey"] = json!(key);
    }
    Ok(json!({"ok": true, "sessionId": sid, "turn": service_call(token, request)?["turn"]}))
}
fn empty_payload(data: &Value) -> Result<(), (u16, String)> {
    match data.as_object() { Some(obj) if obj.is_empty() => Ok(()), _ => Err((400, "invalid_request".into())) }
}
pub(crate) fn cancel(token: Option<&str>, sid: &str, data: &Value) -> ChatResult {
    empty_payload(data)?;
    let reply = service_call(token, json!({"op": "chat-cancel", "sessionId": sid}))?;
    Ok(json!({"ok": true, "cancelRequested": reply["cancelRequested"], "status": reply["status"]}))
}
pub(crate) fn close(token: Option<&str>, sid: &str, data: &Value) -> ChatResult {
    empty_payload(data)?;
    let reply = service_call(token, json!({"op": "close", "sessionId": sid}))?;
    Ok(json!({"ok": true, "closed": true, "reaped": reply["reaped"] == true, "state": reply["state"]}))
}
pub(crate) fn permissions(token: Option<&str>, sid: &str) -> ChatResult {
    let reply = service_call(token, json!({"op": "chat-permissions", "sessionId": sid}))?;
    Ok(json!({"ok": true, "sessionId": sid, "decisions": reply["decisions"]}))
}
pub(crate) fn answer(token: Option<&str>, sid: &str, data: &Value) -> ChatResult {
    let Some(obj) = data.as_object() else { return Err((400, "invalid_request".into())); };
    if !obj.keys().all(|k| k == "decisionId" || k == "optionId") { return Err((400, "invalid_request".into())); }
    let decision_id = obj.get("decisionId").and_then(Value::as_str).filter(|v| !v.is_empty()).ok_or_else(|| (400, "invalid_request".to_owned()))?;
    let option_id = obj.get("optionId").and_then(Value::as_str).filter(|v| !v.is_empty()).ok_or_else(|| (400, "invalid_request".to_owned()))?;
    let reply = service_call(token, json!({"op": "chat-answer", "sessionId": sid, "decisionId": decision_id, "optionId": option_id}))?;
    Ok(json!({"ok": true, "sessionId": sid, "decision": reply["decision"]}))
}
