use serde_json::{json, Value};
use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TOKEN: &str = "continuation-test-token-863";

struct Server { child: Child, dir: PathBuf, port: u16, proj_a: String, proj_b: String, oplog: PathBuf }
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}
fn python3() -> String {
    if let Ok(p) = std::env::var("PYTHON") { return p; }
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(':') {
            let candidate = Path::new(dir).join("python3");
            if candidate.is_file() { return candidate.to_string_lossy().into_owned(); }
        }
    }
    "python3".to_owned()
}
fn raw_req(port: u16, method: &str, path: &str, token: Option<&str>, body: &Value) -> Option<(u16, String)> {
    let agent = ureq::AgentBuilder::new().redirects(0).try_proxy_from_env(false).timeout(Duration::from_secs(5)).build();
    let url = format!("http://127.0.0.1:{port}{path}");
    let mut request = match method {
        "POST" => agent.post(&url),
        "DELETE" => agent.delete(&url),
        _ => agent.get(&url),
    };
    if let Some(t) = token { request = request.set("Authorization", &format!("Bearer {t}")); }
    let reply = if body.is_null() { request.call() } else { request.set("Content-Type", "application/json").send_string(&body.to_string()) };
    match reply {
        Ok(r) => Some((r.status(), r.into_string().ok()?)),
        Err(ureq::Error::Status(code, r)) => Some((code, r.into_string().ok()?)),
        Err(_) => None,
    }
}
fn req(port: u16, method: &str, path: &str, token: Option<&str>, body: &Value) -> (u16, String, Value) {
    let (status, text) = raw_req(port, method, path, token, body).unwrap_or_else(|| panic!("no response for {method} {path}"));
    let value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("invalid JSON for {method} {path}: {e}: {text}"));
    (status, text, value)
}
fn start() -> Server {
    let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().subsec_nanos();
    let raw = std::env::temp_dir().join(format!("relay-continuations-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&raw).unwrap();
    let dir = fs::canonicalize(&raw).unwrap();
    for d in ["state", "projA", "projB"] { fs::create_dir_all(dir.join(d)).unwrap(); }
    let fake = dir.join("fake-adapter.py");
    fs::write(&fake, r#"import json, os, sys
req = json.load(sys.stdin)
op = req.get("operation") or "run"
log = os.environ.get("CONT_LOG", "")
if log:
    with open(log, "a") as f:
        f.write(json.dumps({k: req.get(k) for k in ("operation", "harnessRef", "sessionId", "agentId", "taskId")}) + "\n")
if op == "probeSession":
    ref = req["harnessRef"]
    print(json.dumps({"protocolVersion": "relay.adapter/v1", "operation": "probeSession", "status": "busy" if ref.startswith("steer-") else "idle", "harnessRef": ref, "workspace": req["workspace"], "canSteer": ref.startswith("steer-")}))
elif op == "resumeSession":
    print(json.dumps({"protocolVersion": "relay.adapter/v1", "operation": "resumeSession", "status": "accepted", "harnessRef": req["harnessRef"], "workspace": req["workspace"]}))
elif op == "steerSession":
    print(json.dumps({"protocolVersion": "relay.adapter/v1", "operation": "steerSession", "status": "accepted", "harnessRef": req["harnessRef"], "workspace": req["workspace"], "eventId": req["eventId"]}))
else:
    print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": req.get("task", {}).get("input", "")}))
"#).unwrap();
    let oplog = dir.join("oplog.jsonl");
    let python = python3();
    let fake_agent = |id: &str, can_steer: bool| json!({"id": id, "type": "stdio", "command": python, "args": [fake.to_string_lossy()], "sessionResume": {"enabled": true, "canSteer": can_steer}, "env": {"CONT_LOG": oplog.to_string_lossy()}});
    let agents = json!({"agents": [fake_agent("worker-a", false), fake_agent("worker-b", true),
        {"id": "echo", "type": "command", "command": "/bin/echo"},
        {"id": "slow", "type": "command", "command": "/bin/sh", "args": ["-c", "sleep 30; echo done"]},
        {"id": "web-a", "type": "http", "url": "http://127.0.0.1:9/agent", "sessionResume": {"enabled": true}}]});
    let agents_file = dir.join("agents.json");
    fs::write(&agents_file, agents.to_string()).unwrap();
    let log = dir.join("server.log");
    let log_file = fs::OpenOptions::new().create(true).write(true).truncate(true).open(&log).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_agent-relay")).arg("serve")
        .env("AGENT_RELAY_AGENTS_FILE", &agents_file).env("AGENT_RELAY_STATE_DIR", dir.join("state"))
        .env("XDG_STATE_HOME", &dir).env("HOME", &dir).env("AGENT_RELAY_TOKEN", TOKEN)
        .env("AGENT_RELAY_TOKEN_FILE", dir.join("token")).env("AGENT_RELAY_PORT", port.to_string())
        .env("AGENT_RELAY_HOST", "127.0.0.1").env("AGENT_RELAY_PREFERENCES_FILE", dir.join("preferences.json"))
        .env("AGENT_RELAY_MAX_ACTIVE", "4").env("AGENT_RELAY_MAX_COMMAND_INPUT_BYTES", "65536")
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN").env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .env_remove("A2A_RELAY_WORKER_TOKEN").env_remove("A2A_RELAY_TEAM_TOKEN").env_remove("A2A_RELAY_PARENT_TASK_ID")
        .stdout(Stdio::from(log_file.try_clone().unwrap())).stderr(Stdio::from(log_file)).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            let text = fs::read_to_string(&log).unwrap_or_default();
            let _ = fs::remove_dir_all(&dir);
            panic!("server exited {status}: {text}");
        }
        if matches!(raw_req(port, "GET", "/healthz", None, &Value::Null), Some((200, _))) { break; }
        assert!(Instant::now() < deadline, "server did not answer /healthz");
        std::thread::sleep(Duration::from_millis(50));
    }
    Server { proj_a: dir.join("projA").to_string_lossy().into_owned(), proj_b: dir.join("projB").to_string_lossy().into_owned(), dir, port, child, oplog }
}
fn named(port: u16, name: &str) -> String {
    let (status, _, body) = req(port, "POST", "/v1/sessions", Some(TOKEN), &json!({"name": name}));
    assert_eq!(status, 201, "{body}");
    body["sessionId"].as_str().unwrap().to_owned()
}
fn bind(port: u16, sid: &str, aid: &str, href: &str, ws: &str) -> Value {
    let (status, _, body) = req(port, "POST", &format!("/v1/sessions/{sid}/harness-bindings"), Some(TOKEN), &json!({"agentId": aid, "harnessRef": href, "workspace": ws}));
    assert_eq!(status, 201, "{body}");
    body
}
fn list(port: u16, aid: &str, ws: &str) -> (u16, String, Value) {
    req(port, "GET", &format!("/v1/sessions/continuations?agentId={aid}&workspace={ws}"), Some(TOKEN), &Value::Null)
}
fn choice<'a>(body: &'a Value, sid: &str) -> &'a Value {
    body["choices"].as_array().unwrap().iter().find(|c| c["sessionId"].as_str() == Some(sid)).unwrap_or_else(|| panic!("no choice for {sid} in {body}"))
}
fn resolve(port: u16, sid: &str, aid: &str, ws: &str, target: &str) -> (u16, String, Value) {
    req(port, "POST", &format!("/v1/sessions/{sid}/continuations/resolve"), Some(TOKEN), &json!({"agentId": aid, "workspace": ws, "target": target}))
}
fn target(sid: &str, aid: &str, revision: i64) -> String { format!("resume:{sid}:{aid}:{revision}") }
fn post_ok(port: u16, path: &str, body: Value) -> Value {
    let (status, _, value) = req(port, "POST", path, Some(TOKEN), &body);
    assert_eq!(status, 200, "{path}: {value}");
    value
}
fn wait_status(port: u16, task_id: &str, want: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let (status, _, value) = req(port, "GET", &format!("/v1/tasks/{task_id}"), Some(TOKEN), &Value::Null);
        assert_eq!(status, 200, "{value}");
        if value["status"] == want { return value; }
        assert!(Instant::now() < deadline, "task {task_id} never became {want}: {value}");
        std::thread::sleep(Duration::from_millis(50));
    }
}
fn submit(port: u16, agent: &str, input: &str, sid: &str) -> String {
    let (status, _, value) = req(port, "POST", "/v1/tasks", Some(TOKEN), &json!({"agentId": agent, "input": input, "sessionId": sid}));
    assert!(matches!(status, 200 | 202), "{value}");
    value["id"].as_str().unwrap().to_owned()
}
fn task_list(port: u16) -> Vec<Value> {
    let (status, _, value) = req(port, "GET", "/v1/tasks?limit=200", Some(TOKEN), &Value::Null);
    assert_eq!(status, 200, "{value}");
    value["tasks"].as_array().unwrap().clone()
}
fn logs(server: &Server) -> Vec<Value> {
    match fs::read_to_string(&server.oplog) { Ok(t) => t.lines().filter_map(|l| serde_json::from_str(l).ok()).collect(), Err(_) => Vec::new() }
}
fn assert_absent(text: &str, needles: &[&str]) {
    for needle in needles { assert!(!text.contains(needle), "leaked {needle:?} in {text}"); }
}
fn state_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    fs::metadata(path).ok().and_then(|m| Some((m.modified().ok()?, m.len())))
}

#[test]
fn continuation_discovery_and_resolve_end_to_end() {
    let server = start();
    let port = server.port;
    let (pa, pb) = (server.proj_a.clone(), server.proj_b.clone());
    let sid_a1 = named(port, "AlphaOne");
    let sid_a2 = named(port, "AlphaTwo");
    let sid_b = named(port, "BetaOne");
    let sid_active = named(port, "ActiveOne");
    let sid_http = named(port, "HttpOne");
    bind(port, &sid_a1, "worker-a", "ref-alpha-1", &pa);
    bind(port, &sid_a2, "worker-a", "ref-alpha-2", &pa);
    bind(port, &sid_b, "worker-b", "steer-busy-b1", &pb);
    bind(port, &sid_active, "worker-a", "ref-active-1", &pa);
    let http_binding = bind(port, &sid_http, "web-a", "ref-http-1", &pa);
    // Completed echo outcomes in sidA1 exist before any consent, so auto-resume cannot consume them.
    let echo1 = submit(port, "echo", "first", &sid_a1);
    assert_eq!(wait_status(port, &echo1, "completed")["status"], "completed");
    let echo2 = submit(port, "echo", "second", &sid_a1);
    assert_eq!(wait_status(port, &echo2, "completed")["status"], "completed");

    // Listing: fresh first, only same agent+workspace+owner bindings, names only when authorized.
    let (status, text, body) = list(port, "worker-a", &pa);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["default"], "new");
    assert_eq!(body["choices"][0], json!({"kind":"new","default":true,"available":true,"reason":"new_session_default"}));
    let mut sids: Vec<&str> = body["choices"].as_array().unwrap()[1..].iter().filter_map(|c| c["sessionId"].as_str()).collect();
    sids.sort();
    let mut want = vec![sid_a1.as_str(), sid_a2.as_str(), sid_active.as_str()];
    want.sort();
    assert_eq!(sids, want);
    assert_eq!(choice(&body, &sid_a1)["name"], "AlphaOne");
    assert_eq!(choice(&body, &sid_a1)["state"], "needs_consent");
    assert_eq!(choice(&body, &sid_a1)["reason"], "no_consent");
    assert_eq!(choice(&body, &sid_a1)["target"], target(&sid_a1, "worker-a", 1));
    assert_absent(&text, &["harnessRef", "ref-alpha-1", "ref-alpha-2", "ref-active-1", "ref-http-1", "steer-busy-b1", &sid_b, "BetaOne", &pb]);
    // A second listing mutates nothing on disk.
    let files = ["harness_sessions.json", "session_resume.json", "named-sessions.json"];
    let stamps: Vec<_> = files.iter().map(|f| state_stamp(&server.dir.join("state").join(f))).collect();
    assert_eq!(list(port, "worker-a", &pa).0, 200);
    assert_eq!(stamps, files.iter().map(|f| state_stamp(&server.dir.join("state").join(f))).collect::<Vec<_>>());
    // Cross-workspace and cross-agent listings leak nothing.
    let (status, text, body) = list(port, "worker-a", &pb);
    assert_eq!((status, body["choices"].as_array().unwrap().len()), (200, 1), "{body}");
    assert_absent(&text, &["harnessRef", "ref-alpha-1", &sid_b, "BetaOne"]);
    let (status, text, body) = list(port, "worker-b", &pb);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["choices"].as_array().unwrap().len(), 2, "{body}");
    assert_eq!(choice(&body, &sid_b)["name"], "BetaOne");
    assert_absent(&text, &["harnessRef", "ref-alpha-1", &sid_a1, "AlphaOne", &pa]);
    for (path, want_status, want_error) in [
        ("/v1/sessions/continuations?agentId=worker-a", 400, "invalid_request"),
        ("/v1/sessions/continuations?agentId=worker-a&workspace=x&extra=1", 400, "invalid_request"),
        ("/v1/sessions/continuations?agentId=nope&workspace=x", 404, "unknown_agent"),
        ("/v1/sessions/continuations?agentId=worker-a&workspace=relative", 400, "invalid_workspace"),
        ("/v1/sessions/continuations?agentId=worker-a&workspace=/no-such-dir-863", 400, "invalid_workspace"),
    ] {
        let (status, _, value) = req(port, "GET", path, Some(TOKEN), &Value::Null);
        assert_eq!((status, value["error"].clone()), (want_status, json!(want_error)), "{path}");
    }
    assert_eq!(req(port, "POST", "/v1/sessions/continuations", Some(TOKEN), &json!({})).0, 405);
    let (status, text, _) = req(port, "GET", &format!("/v1/sessions/continuations?agentId=worker-a&workspace={pa}"), Some("wrong-token"), &Value::Null);
    assert!(matches!(status, 401 | 403), "{status}");
    assert_absent(&text, &["AlphaOne", "ref-alpha-1"]);
    assert!(logs(&server).iter().all(|e| e["operation"] == "probeSession"), "{:?}", logs(&server));

    // Resolve: fresh default, consent gate, target shape.
    let (status, _, value) = resolve(port, &sid_a1, "worker-a", &pa, "new");
    assert_eq!((status, value.clone()), (200, json!({"choice":"new","default":true,"sessionId":null,"launches":false})), "{value}");
    let (status, _, value) = resolve(port, &sid_a1, "worker-a", &pa, &target(&sid_a1, "worker-a", 1));
    assert_eq!((status, value["error"].clone(), value["reason"].clone()), (409, json!("continuation_not_consented"), json!("no_consent")), "{value}");
    for bad in ["", "garbage", "resume:other:worker-a:1", "resume:{}:worker-b:1", "resume:{}:worker-a:9"] {
        let bad = bad.replace("{}", &sid_a1);
        let (status, _, value) = resolve(port, &sid_a1, "worker-a", &pa, &bad);
        if bad.is_empty() {
            assert_eq!((status, value["error"].clone()), (400, json!("invalid_request")), "{value}");
        } else {
            assert_eq!((status, value["error"].clone()), (409, json!("continuation_not_allowed")), "{bad}: {value}");
        }
    }
    let (status, text, value) = resolve(port, &sid_b, "worker-a", &pa, &target(&sid_b, "worker-a", 1));
    assert_eq!((status, value["error"].clone()), (409, json!("continuation_not_allowed")), "{value}");
    assert_absent(&text, &["steer-busy-b1", "BetaOne"]);

    // Unsupported HTTP binding: listed, never probed, resolve refuses.
    let (status, text, body) = list(port, "web-a", &pa);
    assert_eq!(status, 200, "{body}");
    assert_eq!(choice(&body, &sid_http)["state"], "unsupported", "{body}");
    assert_eq!(choice(&body, &sid_http)["reason"], "unsupported");
    assert_eq!(choice(&body, &sid_http)["target"], Value::Null);
    assert_absent(&text, &["harnessRef", "ref-http-1"]);
    let (status, _, value) = resolve(port, &sid_http, "web-a", &pa, &target(&sid_http, "web-a", http_binding["revision"].as_i64().unwrap()));
    assert_eq!((status, value["error"].clone()), (409, json!("continuation_unsupported")), "{value}");
    assert!(logs(&server).iter().all(|e| e["harnessRef"] != "ref-http-1"));

    // Valid opt-in resume: consent, probe idle, resolve, then the existing resume-once path.
    post_ok(port, &format!("/v1/sessions/{sid_a1}/resume-consent"), json!({"agentId":"worker-a","enabled":true}));
    let (status, text, body) = list(port, "worker-a", &pa);
    assert_eq!(status, 200, "{body}");
    let c = choice(&body, &sid_a1).clone();
    assert_eq!((c["state"].clone(), c["reason"].clone(), c["canResume"].clone(), c["canSteer"].clone()), (json!("idle"), json!("ok"), json!(true), json!(false)), "{c}");
    assert_eq!(c["target"], target(&sid_a1, "worker-a", 1));
    assert_absent(&text, &["harnessRef", "ref-alpha-1"]);
    let (status, text, value) = resolve(port, &sid_a1, "worker-a", &pa, &target(&sid_a1, "worker-a", 1));
    assert_eq!(status, 200, "{value}");
    assert_eq!((value["choice"].clone(), value["launches"].clone(), value["canSteer"].clone()), (json!("resume"), json!(false), json!(false)), "{value}");
    assert_absent(&text, &["harnessRef", "ref-alpha-1"]);
    let tasks_before = task_list(port).len();
    assert!(task_list(port).iter().all(|t| t["agentId"] != "worker-a"));
    let accepted = post_ok(port, &format!("/v1/sessions/{sid_a1}/resume-once"), json!({"agentId":"worker-a","taskId":echo1}));
    assert_eq!(accepted["state"], "accepted", "{accepted}");
    let entries = logs(&server);
    assert!(entries.iter().any(|e| e["operation"] == "resumeSession" && e["taskId"] == echo1), "{entries:?}");
    assert!(entries.iter().all(|e| e["operation"] != "run"), "{entries:?}");
    assert_eq!(task_list(port).len(), tasks_before);
    assert!(task_list(port).iter().all(|t| t["agentId"] != "worker-a"));

    // Probe-busy is busy for resume but can be steerable: canSteer stays separate from canResume.
    post_ok(port, &format!("/v1/sessions/{sid_b}/resume-consent"), json!({"agentId":"worker-b","enabled":true}));
    post_ok(port, &format!("/v1/sessions/{sid_b}/steering-opt-in"), json!({"agentId":"worker-b","enabled":true}));
    let (status, _, body) = list(port, "worker-b", &pb);
    assert_eq!(status, 200, "{body}");
    let c = choice(&body, &sid_b).clone();
    assert_eq!((c["state"].clone(), c["reason"].clone(), c["canResume"].clone(), c["canSteer"].clone()), (json!("busy"), json!("probe_busy"), json!(false), json!(true)), "{c}");
    let (status, _, value) = resolve(port, &sid_b, "worker-b", &pb, &target(&sid_b, "worker-b", 1));
    assert_eq!((status, value["error"].clone(), value["reason"].clone()), (409, json!("continuation_unknown"), json!("probe_busy")), "{value}");

    // A relay task running in the session makes it relay-busy before consent or probe.
    let slow_id = submit(port, "slow", "hold", &sid_active);
    wait_status(port, &slow_id, "running");
    let (_, _, body) = list(port, "worker-a", &pa);
    assert_eq!(choice(&body, &sid_active)["state"], "busy", "{body}");
    assert_eq!(choice(&body, &sid_active)["reason"], "relay_busy");
    let (status, _, value) = resolve(port, &sid_active, "worker-a", &pa, &target(&sid_active, "worker-a", 1));
    assert_eq!((status, value["error"].clone()), (409, json!("continuation_active")), "{value}");
    let _ = req(port, "DELETE", &format!("/v1/tasks/{slow_id}"), Some(TOKEN), &Value::Null);
    wait_status(port, &slow_id, "cancelled");

    // Ambiguous: a second active binding handcrafted onto the same harnessRef.
    let store_path = server.dir.join("state/harness_sessions.json");
    let original = fs::read_to_string(&store_path).unwrap();
    let mut store: Value = serde_json::from_str(&original).unwrap();
    store[format!("{sid_http}\u{1f}worker-a")] = json!({"harnessRef":"ref-alpha-1","workspace":pa,"owner":"owner","revision":1,"revoked":false});
    fs::write(&store_path, store.to_string()).unwrap();
    let (_, text, body) = list(port, "worker-a", &pa);
    assert_eq!(choice(&body, &sid_a1)["state"], "ambiguous", "{body}");
    assert_eq!(choice(&body, &sid_a1)["reason"], "ambiguous_binding");
    assert_eq!(choice(&body, &sid_a1)["target"], Value::Null);
    assert_absent(&text, &["harnessRef", "ref-alpha-1"]);
    let (status, _, value) = resolve(port, &sid_a1, "worker-a", &pa, &target(&sid_a1, "worker-a", 1));
    assert_eq!((status, value["error"].clone()), (409, json!("continuation_ambiguous")), "{value}");
    fs::write(&store_path, &original).unwrap();
    assert_eq!(choice(&list(port, "worker-a", &pa).2, &sid_a1)["state"], "idle");

    // Revoked: listed without a target, resolve refuses, and resume-once launches nothing.
    post_ok(port, &format!("/v1/sessions/{sid_a2}/resume-consent"), json!({"agentId":"worker-a","enabled":true}));
    let revoked = post_ok(port, &format!("/v1/sessions/{sid_a2}/harness-bindings/worker-a/revoke"), json!({}));
    let (_, text, body) = list(port, "worker-a", &pa);
    let c = choice(&body, &sid_a2).clone();
    assert_eq!((c["state"].clone(), c["reason"].clone(), c["canResume"].clone(), c["target"].clone()), (json!("revoked"), json!("revoked"), json!(false), Value::Null), "{c}");
    assert_absent(&text, &["harnessRef", "ref-alpha-2"]);
    let (status, _, value) = resolve(port, &sid_a2, "worker-a", &pa, &target(&sid_a2, "worker-a", revoked["revision"].as_i64().unwrap()));
    assert_eq!((status, value["error"].clone()), (409, json!("continuation_revoked")), "{value}");
    let tasks_before = task_list(port).len();
    post_ok(port, &format!("/v1/sessions/{sid_a1}/harness-bindings/worker-a/revoke"), json!({}));
    let refused = post_ok(port, &format!("/v1/sessions/{sid_a1}/resume-once"), json!({"agentId":"worker-a","taskId":echo2}));
    assert_eq!((refused["state"].clone(), refused["reason"].clone()), (json!("pending"), json!("revoked")), "{refused}");
    let entries = logs(&server);
    assert!(entries.iter().all(|e| e["taskId"] != echo2), "{entries:?}");
    assert!(entries.iter().all(|e| e["operation"] != "run"), "{entries:?}");
    assert_eq!(task_list(port).len(), tasks_before);
}
