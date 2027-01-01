use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    net::{Shutdown, TcpListener},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
const TOKEN: &str = "cap948-owner-token";
fn bin() -> &'static str { env!("CARGO_BIN_EXE_agent-relay") }
struct Guard(Option<Child>);
impl Drop for Guard { fn drop(&mut self) { if let Some(mut c) = self.0.take() { let _ = c.kill(); let _ = c.wait(); } } }
fn tmp(tag: &str) -> PathBuf {
    let _ = tag;
    // Short name: the default socket path must fit SUN_LEN.
    let d = std::env::temp_dir().join(format!("c948-{}-{}", std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().subsec_nanos() % 1_000_000));
    fs::create_dir_all(&d).unwrap(); fs::canonicalize(&d).unwrap()
}
fn http(port: u16, method: &str, path: &str, token: Option<&str>, body: &Value) -> (u16, Value) {
    let agent = ureq::AgentBuilder::new().redirects(0).try_proxy_from_env(false).timeout(Duration::from_secs(10)).build();
    let url = format!("http://127.0.0.1:{port}{path}");
    let mut r = match method { "POST" => agent.post(&url), "DELETE" => agent.delete(&url), _ => agent.get(&url) };
    if let Some(t) = token { r = r.set("Authorization", &format!("Bearer {t}")); }
    let reply = if body.is_null() { r.call() } else { r.set("Content-Type", "application/json").send_string(&body.to_string()) };
    match reply {
        Ok(x) => { let s = x.status(); (s, serde_json::from_str(&x.into_string().unwrap_or_default()).unwrap_or(Value::Null)) }
        Err(ureq::Error::Status(c, x)) => (c, serde_json::from_str(&x.into_string().unwrap_or_default()).unwrap_or(Value::Null)),
        Err(e) => panic!("http failed: {e}"),
    }
}
fn svc_req(sock: &Path, v: &Value) -> Value {
    let mut s = UnixStream::connect(sock).unwrap();
    s.write_all(format!("{v}\n").as_bytes()).unwrap();
    let _ = s.shutdown(Shutdown::Write);
    let mut out = String::new(); s.read_to_string(&mut out).unwrap();
    serde_json::from_str(out.trim()).unwrap()
}
fn start_relay(dir: &Path, reg: &Path, state: &Path) -> (Guard, u16) {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let c = Command::new(bin()).arg("serve")
        .env("AGENT_RELAY_PORT", port.to_string()).env("AGENT_RELAY_TOKEN", TOKEN)
        .env("AGENT_RELAY_TOKEN_FILE", dir.join("token"))
        .env("AGENT_RELAY_STATE_DIR", state).env("AGENT_RELAY_AGENTS_FILE", reg)
        .env("AGENT_RELAY_PREFERENCES_FILE", dir.join("prefs.json")).env("AGENT_RELAY_MAX_ACTIVE", "4")
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN").env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .env_remove("A2A_RELAY_WORKER_TOKEN").env_remove("A2A_RELAY_TEAM_TOKEN").env_remove("A2A_RELAY_PARENT_TASK_ID")
        .env("HOME", dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let g = Guard(Some(c));
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if matches!(http_quiet(port), 200) { break }
        assert!(Instant::now() < deadline, "relay did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    (g, port)
}
fn http_quiet(port: u16) -> u16 {
    let agent = ureq::AgentBuilder::new().redirects(0).try_proxy_from_env(false).timeout(Duration::from_secs(2)).build();
    match agent.get(&format!("http://127.0.0.1:{port}/healthz")).call() {
        Ok(r) => r.status(), Err(ureq::Error::Status(c, _)) => c, Err(_) => 0,
    }
}
fn start_service(dir: &Path, reg: &Path, state: &Path) -> Guard {
    let mut c = Command::new(bin()).args(["sessions", "service"])
        .env("AGENT_RELAY_TOKEN", TOKEN).env("AGENT_RELAY_TOKEN_FILE", dir.join("token"))
        .env("AGENT_RELAY_STATE_DIR", state).env("AGENT_RELAY_AGENTS_FILE", reg)
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN").env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .env_remove("A2A_RELAY_WORKER_TOKEN").env_remove("A2A_RELAY_TEAM_TOKEN").env_remove("A2A_RELAY_PARENT_TASK_ID")
        .env("HOME", dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let sock = state.join("sessions.sock");
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if sock.exists() {
            if let Ok(v) = std::panic::catch_unwind(|| svc_req(&sock, &json!({"token": TOKEN, "op": "list"}))) {
                if v["ok"] == true { break }
            }
        }
        if let Some(s) = c.try_wait().unwrap() { let mut e = String::new(); if let Some(mut se) = c.stderr.take() { let _ = se.read_to_string(&mut e); } panic!("service exited early: {s}: {e}") }
        assert!(Instant::now() < deadline, "service did not become ready");
        std::thread::sleep(Duration::from_millis(50));
    }
    Guard(Some(c))
}
#[test]
fn capability_reports_live_attach_and_listing_without_side_effects() {
    let dir = tmp("main");
    let ws = dir.join("ws"); fs::create_dir_all(&ws).unwrap();
    let ws2 = dir.join("ws2"); fs::create_dir_all(&ws2).unwrap();
    let state = dir.join("state"); fs::create_dir_all(&state).unwrap();
    let fake = dir.join("fake.py");
    fs::write(&fake, "import sys,json\nfor line in sys.stdin:\n    line=line.strip()\n    try: req=json.loads(line)\n    except Exception: print('echo:'+line,flush=True); continue\n    if req.get('operation')=='probeSession':\n        print(json.dumps({'protocolVersion':'relay.adapter/v1','operation':'probeSession','status':'idle','harnessRef':req['harnessRef'],'workspace':req['workspace'],'canSteer':False}),flush=True)\n    else:\n        print(json.dumps({'protocolVersion':'relay.adapter/v1','status':'completed','output':'ok'}),flush=True)\n").unwrap();
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".into());
    let reg = dir.join("agents.json");
    fs::write(&reg, json!({"agents":[
        {"id":"probe-stdio","type":"stdio","command":python,"args":[fake.to_str().unwrap()],"cwd":dir.to_str().unwrap(),"allowedRoots":[dir.to_str().unwrap()],"sessionResume":{"enabled":true,"canSteer":false}},
        {"id":"echo","type":"command","command":"/bin/echo"}]}).to_string()).unwrap();
    let (mut relay, port) = start_relay(&dir, &reg, &state);
    let mut svc = start_service(&dir, &reg, &state);
    let sock = state.join("sessions.sock");
    // Bound relay session in ws.
    let (st, named) = http(port, "POST", "/v1/sessions", Some(TOKEN), &json!({"name": "cap948"}));
    assert_eq!(st, 201, "{named}");
    let sid = named["sessionId"].as_str().unwrap().to_owned();
    let ws_s = ws.to_str().unwrap();
    let (st, b) = http(port, "POST", &format!("/v1/sessions/{sid}/harness-bindings"), Some(TOKEN),
        &json!({"agentId": "probe-stdio", "harnessRef": "ref1", "workspace": ws_s}));
    assert_eq!(st, 201, "{b}");
    // No live session yet: attach false, discovery starts nothing.
    let (_, cap) = http(port, "GET", &format!("/v1/sessions/{sid}/capability?agentId=probe-stdio"), Some(TOKEN), &Value::Null);
    assert_eq!((cap["canAttach"].clone(), cap["interactiveSessionId"].clone()), (json!(false), Value::Null), "{cap}");
    assert_eq!(cap["actions"], json!({"attach": false, "resume": cap["canResume"], "recover": false}));
    assert_eq!(svc_req(&sock, &json!({"token": TOKEN, "op": "list"}))["sessions"].as_array().unwrap().len(), 0);
    // Start a real interactive session in the bound workspace.
    let started = svc_req(&sock, &json!({"token": TOKEN, "op": "start", "agentId": "probe-stdio", "cwd": ws_s}));
    assert_eq!(started["ok"], true, "{started}");
    let isid = started["sessionId"].as_str().unwrap().to_owned();
    let (_, cap) = http(port, "GET", &format!("/v1/sessions/{sid}/capability?agentId=probe-stdio"), Some(TOKEN), &Value::Null);
    assert_eq!(cap["canAttach"], true, "{cap}");
    assert_eq!(cap["interactiveSessionId"], isid);
    assert_eq!(cap["interactivePid"], started["pid"]);
    assert_eq!(cap["actions"]["attach"], true);
    assert_eq!(cap["recovery"], json!({"available": false, "reference": "#895"}));
    // Listing shows the live interactive session; resume stays false here.
    let (_, listing) = http(port, "GET", "/v1/sessions", Some(TOKEN), &Value::Null);
    assert_eq!(listing["sessions"].as_array().unwrap().len(), 1, "{listing}");
    let inter = listing["interactive"].as_array().unwrap();
    assert_eq!(inter.len(), 1, "{listing}");
    assert_eq!(inter[0]["sessionId"], isid);
    assert_eq!(inter[0]["actions"], json!({"attach": true, "resume": false, "recover": false}));
    assert_eq!(inter[0]["recovery"]["reference"], "#895");
    // Discovery created no extra session.
    assert_eq!(svc_req(&sock, &json!({"token": TOKEN, "op": "list"}))["sessions"].as_array().unwrap().len(), 1);
    // Unauthorized reads are refused and leak nothing.
    let (st, denied) = http(port, "GET", &format!("/v1/sessions/{sid}/capability?agentId=probe-stdio"), Some("wrong"), &Value::Null);
    assert!(matches!(st, 401 | 403), "{st} {denied}");
    assert_eq!(http(port, "GET", "/v1/sessions", Some("wrong"), &Value::Null).0, 403);
    assert_eq!(http(port, "GET", "/v1/sessions", None, &Value::Null).0, 401);
    // Changed workspace: bound to ws2, live session is in ws -> no attach.
    let (_, named2) = http(port, "POST", "/v1/sessions", Some(TOKEN), &json!({"name": "other"}));
    let sid2 = named2["sessionId"].as_str().unwrap().to_owned();
    let (st, b2) = http(port, "POST", &format!("/v1/sessions/{sid2}/harness-bindings"), Some(TOKEN),
        &json!({"agentId": "probe-stdio", "harnessRef": "ref2", "workspace": ws2.to_str().unwrap()}));
    assert_eq!(st, 201, "{b2}");
    let (_, cap2) = http(port, "GET", &format!("/v1/sessions/{sid2}/capability?agentId=probe-stdio"), Some(TOKEN), &Value::Null);
    assert_eq!(cap2["canAttach"], false, "{cap2}");
    // Stale/unbound session id -> false, not an error.
    let (_, named3) = http(port, "POST", "/v1/sessions", Some(TOKEN), &json!({"name": "stale"}));
    let sid3 = named3["sessionId"].as_str().unwrap().to_owned();
    let (st, cap3) = http(port, "GET", &format!("/v1/sessions/{sid3}/capability?agentId=probe-stdio"), Some(TOKEN), &Value::Null);
    assert_eq!((st, cap3["canAttach"].clone()), (200, json!(false)), "{cap3}");
    // Unsupported harness -> never resume, never attach without a binding.
    let (_, capu) = http(port, "GET", &format!("/v1/sessions/{sid}/capability?agentId=echo"), Some(TOKEN), &Value::Null);
    assert_eq!((capu["supported"].clone(), capu["canResume"].clone(), capu["canAttach"].clone()), (json!(false), json!(false), json!(false)), "{capu}");
    assert_eq!(capu["actions"]["resume"], false);
    // Relay restart does not disturb the live session or attach.
    relay.0.as_mut().unwrap().kill().unwrap(); relay.0.as_mut().unwrap().wait().unwrap();
    let (relay2, port2) = start_relay(&dir, &reg, &state);
    let _ = relay2;
    let (_, capr) = http(port2, "GET", &format!("/v1/sessions/{sid}/capability?agentId=probe-stdio"), Some(TOKEN), &Value::Null);
    assert_eq!(capr["canAttach"], true, "after relay restart: {capr}");
    // Exited session: attach false, listing omits it, resumable probe still offered.
    assert_eq!(svc_req(&sock, &json!({"token": TOKEN, "op": "stop", "sessionId": isid}))["ok"], true);
    let sided = svc_req(&sock, &json!({"token": TOKEN, "op": "list"}));
    assert_eq!(sided["sessions"][0]["alive"], false, "{sided}");
    let (_, cape) = http(port2, "GET", &format!("/v1/sessions/{sid}/capability?agentId=probe-stdio"), Some(TOKEN), &Value::Null);
    assert_eq!(cape["canAttach"], false, "{cape}");
    assert_eq!(cape["interactiveSessionId"], Value::Null);
    assert_eq!(cape["canResume"], true, "exited resumable harness keeps validated resume: {cape}");
    let (_, listing2) = http(port2, "GET", "/v1/sessions", Some(TOKEN), &Value::Null);
    assert_eq!(listing2.get("interactive").and_then(Value::as_array).map_or(0, Vec::len), 0, "{listing2}");
    // Service down/restart: discovery is empty, capability still 200, and
    // discovery does not recreate the socket or start a process.
    svc.0.as_mut().unwrap().kill().unwrap(); svc.0.as_mut().unwrap().wait().unwrap();
    let _ = fs::remove_file(&sock);
    let (st, capd) = http(port2, "GET", &format!("/v1/sessions/{sid}/capability?agentId=probe-stdio"), Some(TOKEN), &Value::Null);
    assert_eq!((st, capd["canAttach"].clone()), (200, json!(false)), "{capd}");
    assert!(!sock.exists(), "discovery must not start the session service");
    assert_eq!(http(port2, "GET", "/v1/sessions", Some(TOKEN), &Value::Null).1.get("interactive").and_then(Value::as_array).map_or(0, Vec::len), 0);
    assert!(!sock.exists());
    let _ = fs::remove_dir_all(&dir);
}
