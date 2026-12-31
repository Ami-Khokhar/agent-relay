use chrono::{SecondsFormat, Utc};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

pub const TIMEOUT_MS: u64 = 2000;
const OWNER: &str = "owner";
static LOCK: Mutex<()> = Mutex::new(());

pub(crate) const RECOVERY_REFERENCE: &str = "#895";
pub(crate) fn recovery() -> Value {
    json!({"available": false, "reference": RECOVERY_REFERENCE})
}
/// Owner-only live list from the session service. Discovery only: sends
/// exactly one `list`, never starts the service or a session, and any
/// failure (missing socket, bad token, bad reply) reads as empty.
pub(crate) fn live_sessions() -> Vec<Value> {
    let Ok(token) = crate::client::token() else { return Vec::new() };
    live_sessions_at(&crate::session_service::default_socket(), &token)
}
fn live_sessions_at(sock: &Path, token: &str) -> Vec<Value> {
    let Ok(mut s) = UnixStream::connect(sock) else { return Vec::new() };
    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
    let req = json!({"token": token, "op": "list"});
    if s.write_all(format!("{req}\n").as_bytes()).is_err() { return Vec::new(); }
    let Ok(clone) = s.try_clone() else { return Vec::new() };
    let mut line = String::new();
    if BufReader::new(clone).take(1024 * 1024).read_line(&mut line).is_err() { return Vec::new(); }
    let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { return Vec::new() };
    if v["ok"] != true { return Vec::new(); }
    v["sessions"].as_array().cloned().unwrap_or_default()
}
fn canon(p: &str) -> String {
    std::fs::canonicalize(p).map(|c| c.to_string_lossy().into_owned()).unwrap_or_else(|_| p.to_owned())
}
/// The one live session attachable for this agent+workspace, or None.
/// Liveness comes only from the service's `alive:true`; zero or
/// multiple matches are both not attachable.
pub(crate) fn match_live(sessions: &[Value], aid: &str, workspace: &str) -> Option<Value> {
    let ws = canon(workspace);
    let mut hits: Vec<&Value> = sessions.iter().filter(|s| {
        s["alive"] == true && s["agentId"].as_str() == Some(aid)
            && s["cwd"].as_str().is_some_and(|c| canon(c) == ws)
    }).collect();
    (hits.len() == 1).then(|| hits.pop().unwrap().clone())
}
/// Listing items for live service sessions only. `resume` stays false:
/// arbitrary service sessions carry no validated harness binding.
pub(crate) fn interactive_items(sessions: &[Value]) -> Vec<Value> {
    let mut items: Vec<Value> = sessions.iter().filter(|s| s["alive"] == true).map(|s| json!({
        "sessionId": s["sessionId"], "agentId": s["agentId"], "pid": s["pid"], "cwd": s["cwd"],
        "alive": true, "createdAt": s["createdAt"],
        "actions": {"attach": true, "resume": false, "recover": false}, "recovery": recovery(),
    })).collect();
    items.sort_by_key(|i| i["sessionId"].as_str().unwrap_or("").to_owned());
    items
}
pub(crate) fn flags(agent: &Value) -> (bool, bool) {
    let r = &agent["sessionResume"];
    let ok = r["enabled"].as_bool().unwrap_or(false)
        && matches!(agent["type"].as_str(), Some("stdio" | "http"));
    (ok, ok && r["canSteer"].as_bool().unwrap_or(false))
}
pub fn valid_probe(v: &Value) -> Option<Value> {
    let ok = v["protocolVersion"] == "relay.adapter/v1"
        && v["operation"] == "probeSession"
        && matches!(v["status"].as_str(), Some("idle" | "busy"))
        && v["harnessRef"].as_str().is_some_and(|s| !s.is_empty())
        && v["workspace"].as_str().is_some_and(|s| !s.is_empty())
        && v.get("canSteer").is_none_or(Value::is_boolean);
    ok.then(|| v.clone())
}
pub fn probe_fn(agent: &Value, sid: &str, href: &str, ws: &str) -> Option<Value> {
    if agent["type"] == "http" {
        crate::http_adapter::probe_session(agent, sid, href, ws)
    } else {
        crate::adapter::probe_session(agent, sid, href, ws)
    }
}
pub fn binding(state: &Path, sid: &str, aid: &str) -> Result<Option<Value>, (u16, Value)> {
    Ok(existing(&load_all(state)?, sid, aid).filter(|b| b["owner"] == OWNER))
}
pub fn stdio_supported(agent: &Value) -> bool {
    agent["type"] == "stdio" && flags(agent).0
}
pub fn steer_supported(agent: &Value) -> bool {
    agent["type"] == "stdio" && flags(agent).1
}
#[rustfmt::skip]
pub fn probe_outcome(agent: &Value, sid: &str, b: &Value) -> &'static str {
    let (href, ws) = (b["harnessRef"].as_str().unwrap_or(""), b["workspace"].as_str().unwrap_or(""));
    match probe_fn(agent, sid, href, ws) {
        None => "probe_unknown",
        Some(p) if p["harnessRef"].as_str() != Some(href) || p["workspace"].as_str() != Some(ws) => "probe_mismatch",
        Some(p) if p["status"] == "busy" => "probe_busy",
        Some(_) => "ok",
    }
}
fn probe_can_steer(b: &Value, p: &Value, reg_steer_stdio: bool) -> bool {
    reg_steer_stdio
        && b["revoked"] != true
        && p["harnessRef"] == b["harnessRef"]
        && p["workspace"] == b["workspace"]
        && p["status"] == "busy"
        && p["canSteer"] == true
}
/// Only a missing file is an empty store. Anything unreadable fails closed: treating it as
/// empty restarts revisions, which revives old consent, and the next save drops every binding.
pub(crate) fn load_all(state: &Path) -> Result<BTreeMap<String, Value>, (u16, Value)> {
    let read = match std::fs::read(state.join("harness_sessions.json")) {
        Ok(s) => serde_json::from_slice::<BTreeMap<String, Value>>(&s).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e.to_string()),
    };
    read.and_then(|map| match map.iter().find(|(_, v)| !valid_binding(v)) {
        Some((key, _)) => Err(format!("invalid binding {key:?}")),
        None => Ok(map),
    })
    .map_err(|e| {
        eprintln!("relay: harness_sessions.json unusable, repair or remove it: {e}");
        (500, json!({"error": "internal_error"}))
    })
}
fn save(state: &Path, map: &BTreeMap<String, Value>) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::create_dir_all(state).map_err(|e| e.to_string())?;
    let tmp = state.join(format!(".harness-sessions-{}", uuid::Uuid::new_v4()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| e.to_string())
        .and_then(|mut f| serde_json::to_writer(&mut f, map).map_err(|e| e.to_string()));
    let result = written.and_then(|()| {
        std::fs::rename(&tmp, state.join("harness_sessions.json")).map_err(|e| e.to_string())
    });
    let _ = std::fs::remove_file(&tmp);
    result
}
fn valid_binding(v: &Value) -> bool {
    v["harnessRef"].as_str().is_some_and(|s| !s.is_empty())
        && v["workspace"].as_str().is_some_and(|s| !s.is_empty())
        && v["owner"].as_str().is_some_and(|s| !s.is_empty())
        && v["revision"].as_i64().is_some()
        && v["revoked"].is_boolean()
}
fn existing(map: &BTreeMap<String, Value>, sid: &str, aid: &str) -> Option<Value> {
    map.get(&format!("{sid}\u{1f}{aid}")).cloned()
}
pub(crate) fn workspace_ok(agent: &Value, ws: &Path) -> bool {
    if let Some(roots) = agent.get("allowedRoots").and_then(Value::as_array) {
        return roots
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|s| std::fs::canonicalize(s).ok())
            .any(|root| ws.starts_with(root));
    }
    agent["cwd"]
        .as_str()
        .is_none_or(|cwd| std::fs::canonicalize(cwd).is_ok_and(|root| ws.starts_with(root)))
}
pub fn bind(
    state: &Path,
    sid: &str,
    aid: &str,
    href: &str,
    ws: &str,
) -> Result<(u16, Value), (u16, Value)> {
    let _dispatch = crate::session_resume::lock_dispatch();
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = load_all(state)?;
    let current = existing(&map, sid, aid);
    if let Some(b) = &current {
        if b["revoked"] != true {
            return if b["owner"] == OWNER && b["harnessRef"] == href && b["workspace"] == ws {
                Ok((200, b.clone()))
            } else {
                Err((409, json!({"error": "harness_session_conflict"})))
            };
        }
        if b["owner"] != OWNER {
            return Err((409, json!({"error": "harness_session_conflict"})));
        }
    }
    if map
        .values()
        .any(|v| v["revoked"].as_bool() != Some(true) && v["harnessRef"].as_str() == Some(href))
    {
        return Err((409, json!({"error": "harness_session_conflict"})));
    }
    let revision = current
        .as_ref()
        .map_or(1, |b| b["revision"].as_i64().unwrap_or(0) + 1);
    let binding = json!({"harnessRef": href, "workspace": ws, "owner": OWNER, "revision": revision, "revoked": false});
    map.insert(format!("{sid}\u{1f}{aid}"), binding.clone());
    save(state, &map).map_err(|_| (500, json!({"error": "internal_error"})))?;
    Ok((201, binding))
}
pub fn revoke(state: &Path, sid: &str, aid: &str) -> Result<Value, (u16, Value)> {
    let _dispatch = crate::session_resume::lock_dispatch();
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = load_all(state)?;
    let Some(mut b) = existing(&map, sid, aid) else {
        return Err((404, json!({"error": "unknown_binding"})));
    };
    if b["revoked"] == true {
        return Ok(b);
    }
    b["revoked"] = json!(true);
    b["revision"] = json!(b["revision"].as_i64().unwrap_or(0) + 1);
    map.insert(format!("{sid}\u{1f}{aid}"), b.clone());
    save(state, &map).map_err(|_| (500, json!({"error": "internal_error"})))?;
    Ok(b)
}
fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}
pub fn route(
    method: &str,
    path: &str,
    query: &BTreeMap<String, String>,
    body: &Value,
    tasks: &[Value],
    agents: &[Value],
    state: &Path,
) -> (u16, Value) {
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() < 5 || parts[1] != "v1" || parts[2] != "sessions" {
        return (404, json!({"error": "not_found"}));
    }
    let sid = parts[3];
    if !crate::sessions::valid_id(sid) {
        return (400, json!({"error": "invalid_session_id"}));
    }
    let rest = &parts[4..];
    if !crate::sessions::exists(sid) {
        return (404, json!({"error": "unknown_session"}));
    }
    let agent = |aid: &str| agents.iter().find(|a| a["id"].as_str() == Some(aid));
    if rest.len() == 1 && rest[0] == "capability" {
        if method != "GET" {
            return (405, json!({"error": "method_not_allowed"}));
        }
        if query.len() != 1
            || !query
                .get("agentId")
                .is_some_and(|a| crate::sessions::valid_id(a))
        {
            return (400, json!({"error": "invalid_request"}));
        }
        let aid = &query["agentId"];
        let found = agent(aid);
        let is_supported = found.is_some_and(|a| flags(a).0);
        let reg_steer_stdio = found.is_some_and(steer_supported);
        let active = tasks
            .iter()
            .filter(|t| {
                t["sessionId"].as_str() == Some(sid)
                    && matches!(t["status"].as_str(), Some("queued" | "running"))
            })
            .count();
        let bound = match binding(state, sid, aid) {
            Ok(b) => b,
            Err(e) => return e,
        };
        let mut probed = false;
        let mut probe = None;
        let href = bound
            .as_ref()
            .and_then(|b| b["harnessRef"].as_str())
            .unwrap_or("");
        let ws = bound
            .as_ref()
            .and_then(|b| b["workspace"].as_str())
            .unwrap_or("");
        if let (Some(b), Some(a)) = (bound.as_ref(), found) {
            if b["revoked"] != true && is_supported && (active == 0 || reg_steer_stdio) {
                probed = true;
                probe = probe_fn(a, sid, href, ws);
            }
        }
        let steer_match = match (bound.as_ref(), &probe) {
            (Some(b), Some(p)) => probe_can_steer(b, p, reg_steer_stdio),
            _ => false,
        };
        let (phase, reason, resume, steer) = match (bound.as_ref(), &probe) {
            (None, _) => ("unbound", "unbound", false, false),
            (Some(b), _) if b["revoked"] == true => ("revoked", "revoked", false, false),
            (Some(_), _) if !is_supported => ("unsupported", "unsupported", false, false),
            (Some(_), _) if active > 0 => ("busy", "relay_busy", false, steer_match),
            (_, None) => ("unknown", "probe_unknown", false, false),
            (Some(b), Some(p))
                if p["harnessRef"].as_str() != b["harnessRef"].as_str()
                    || p["workspace"].as_str() != b["workspace"].as_str() =>
            {
                ("unknown", "probe_mismatch", false, false)
            }
            (_, Some(p)) if p["status"] == "busy" => ("busy", "probe_busy", false, steer_match),
            (_, Some(_)) => ("idle", "ok", true, false),
        };
        let checked = if probed { json!(now()) } else { Value::Null };
        // Attach is a live-process question, independent of resume support:
        // a valid non-revoked owner binding plus exactly one live service
        // session for this agent in the bound (canonical) workspace.
        let live_match = match bound.as_ref().filter(|b| b["revoked"] != true) {
            Some(b) => match_live(&live_sessions(), aid, b["workspace"].as_str().unwrap_or("")),
            None => None,
        };
        let can_attach = live_match.is_some();
        return (
            200,
            json!({
                "sessionId": sid, "agentId": aid, "bound": bound.is_some(),
                "revoked": bound.as_ref().is_some_and(|b| b["revoked"] == true), "supported": is_supported,
                "canResume": resume, "canSteer": steer, "state": phase, "reason": reason,
                "canAttach": can_attach,
                "interactiveSessionId": live_match.as_ref().and_then(|s| s["sessionId"].as_str()),
                "interactivePid": live_match.as_ref().and_then(|s| s["pid"].as_i64()),
                "actions": {"attach": can_attach, "resume": resume, "recover": false},
                "recovery": recovery(),
                "harnessRef": bound.as_ref().filter(|b| b["revoked"] != true).map(|b| b["harnessRef"].as_str()),
                "workspace": bound.as_ref().filter(|b| b["revoked"] != true).map(|b| b["workspace"].as_str()),
                "revision": bound.as_ref().map(|b| b["revision"].as_i64()), "relayActiveTasks": active,
                "checkedAt": checked, "probeTimeoutMs": TIMEOUT_MS,
            }),
        );
    }
    if rest.len() == 1 && rest[0] == "harness-bindings" {
        if method != "POST" {
            return (405, json!({"error": "method_not_allowed"}));
        }
        let Some(obj) = body.as_object() else {
            return (400, json!({"error": "invalid_request"}));
        };
        if obj.len() != 3 {
            return (400, json!({"error": "invalid_request"}));
        }
        let (Some(aid), Some(href)) = (
            body["agentId"]
                .as_str()
                .filter(|s| crate::sessions::valid_id(s)),
            body["harnessRef"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(|c| c.is_control())),
        ) else {
            return (400, json!({"error": "invalid_request"}));
        };
        let workspace = match body["workspace"]
            .as_str()
            .filter(|s| Path::new(s).is_absolute())
            .and_then(|s| std::fs::canonicalize(s).ok())
            .filter(|p| p.is_dir())
            .and_then(|p| p.to_str().map(str::to_owned))
        {
            Some(s) => s,
            None => return (400, json!({"error": "invalid_workspace"})),
        };
        let Some(a) = agent(aid) else {
            return (404, json!({"error": "unknown_agent"}));
        };
        let (is_supported, reg_steer) = flags(a);
        if !is_supported {
            return (409, json!({"error": "unsupported_agent"}));
        }
        if !workspace_ok(a, Path::new(&workspace)) {
            return (400, json!({"error": "invalid_workspace"}));
        }
        return match bind(state, sid, aid, href, &workspace) {
            Ok((status, b)) => (
                status,
                json!({"sessionId": sid, "agentId": aid, "harnessRef": b["harnessRef"].clone(), "workspace": b["workspace"].clone(), "owner": b["owner"].clone(), "revision": b["revision"].clone(), "revoked": b["revoked"].clone(), "supported": is_supported, "canSteer": reg_steer}),
            ),
            Err(e) => e,
        };
    }
    if rest.len() == 3 && rest[0] == "harness-bindings" && rest[2] == "revoke" {
        if method != "POST" {
            return (405, json!({"error": "method_not_allowed"}));
        }
        if !crate::sessions::valid_id(rest[1]) || !body.as_object().is_some_and(|o| o.is_empty()) {
            return (400, json!({"error": "invalid_request"}));
        }
        return match revoke(state, sid, rest[1]) {
            Ok(b) => (
                200,
                json!({"sessionId": sid, "agentId": rest[1], "revoked": true, "revision": b["revision"].clone()}),
            ),
            Err(e) => e,
        };
    }
    (404, json!({"error": "not_found"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svc(id: &str, alive: bool, cwd: &str) -> Value {
        json!({"sessionId": id, "agentId": "a1", "pid": 42, "cwd": cwd, "alive": alive, "createdAt": "t"})
    }
    #[test]
    fn match_live_requires_unique_alive_match_in_workspace() {
        let dir = std::env::temp_dir();
        let ws = dir.to_string_lossy().into_owned();
        let live = vec![svc("s1", true, &ws)];
        assert_eq!(match_live(&live, "a1", &ws).unwrap()["sessionId"], "s1");
        assert!(match_live(&live, "a1", "/no/such/ws").is_none(), "changed workspace");
        assert!(match_live(&[svc("s1", false, &ws)], "a1", &ws).is_none(), "exited");
        assert!(match_live(&live, "other", &ws).is_none(), "wrong agent");
        assert!(match_live(&[], "a1", &ws).is_none(), "stale/unknown id");
        let dup = vec![svc("s1", true, &ws), svc("s2", true, &ws)];
        assert!(match_live(&dup, "a1", &ws).is_none(), "multiple matches");
    }
    #[test]
    fn interactive_items_omit_exited_and_never_offer_resume_or_recovery() {
        let ws = std::env::temp_dir().to_string_lossy().into_owned();
        let items = interactive_items(&[svc("s1", true, &ws), svc("s2", false, &ws)]);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["actions"], json!({"attach": true, "resume": false, "recover": false}));
        assert_eq!(items[0]["recovery"], json!({"available": false, "reference": "#895"}));
    }
    #[test]
    fn live_sessions_at_sends_only_list_and_fails_closed() {
        use std::os::unix::net::UnixListener;
        let dir = std::env::temp_dir().join(format!("cap948-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("s.sock");
        let _ = std::fs::remove_file(&sock);
        assert!(live_sessions_at(&sock, "tok").is_empty(), "missing socket reads empty");
        let listener = UnixListener::bind(&sock).unwrap();
        let seen = std::sync::Arc::new(Mutex::new(String::new()));
        let seen2 = seen.clone();
        let th = std::thread::spawn(move || {
            let mut line = String::new();
            if let Ok((mut s, _)) = listener.accept() {
                let _ = BufReader::new(s.try_clone().unwrap()).read_line(&mut line);
                *seen2.lock().unwrap() = line.clone();
                let _ = s.write_all(b"{\"ok\":true,\"sessions\":[{\"sessionId\":\"s1\",\"agentId\":\"a1\",\"pid\":7,\"cwd\":\"/w\",\"alive\":true,\"createdAt\":\"t\"}]}\n");
            }
        });
        let got = live_sessions_at(&sock, "tok");
        th.join().unwrap();
        assert_eq!(got.len(), 1);
        let req: Value = serde_json::from_str(seen.lock().unwrap().trim()).unwrap();
        assert_eq!(req["op"], "list", "discovery must send only list: {req}");
        assert_eq!(req["token"], "tok");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn probe_can_steer_requires_matching_busy_probe() {
        let b = json!({"harnessRef": "h1", "workspace": "/w", "revoked": false});
        let busy =
            json!({"harnessRef": "h1", "workspace": "/w", "status": "busy", "canSteer": true});
        assert!(probe_can_steer(&b, &busy, true));
        assert!(!probe_can_steer(&b, &busy, false));
        let idle =
            json!({"harnessRef": "h1", "workspace": "/w", "status": "idle", "canSteer": true});
        assert!(!probe_can_steer(&b, &idle, true));
        let mismatch =
            json!({"harnessRef": "h2", "workspace": "/w", "status": "busy", "canSteer": true});
        assert!(!probe_can_steer(&b, &mismatch, true));
        let no_steer =
            json!({"harnessRef": "h1", "workspace": "/w", "status": "busy", "canSteer": false});
        assert!(!probe_can_steer(&b, &no_steer, true));
        let revoked = json!({"harnessRef": "h1", "workspace": "/w", "revoked": true});
        assert!(!probe_can_steer(&revoked, &busy, true));
    }
}
