//! C7 integration proof (#857): one real-process scenario composing C1 agent
//! view, C2 harness setup, C3 readiness, C4 connectivity limits, C5 session
//! continuations and C6 diagnostics against a single daemon, generated
//! registry, fake harnesses, fake stdio workers and a delayed HTTP fixture.
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{atomic::{AtomicUsize, Ordering}, Arc, Condvar, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TOKEN: &str = "connectivity-e2e-owner-token-857";
const PLANTED: &str = "e2e-planted-secret-857";
const URL_SECRET: &str = "e2e-url-secret";
const BIN: &str = env!("CARGO_BIN_EXE_agent-relay");
static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn dechunk(body: &str) -> String {
    let (mut out, mut rest) = (String::new(), body);
    while let Some(end) = rest.find("\r\n") {
        let Ok(size) = usize::from_str_radix(rest[..end].trim().split(';').next().unwrap_or(""), 16) else { break };
        if size == 0 { break }
        let Some(chunk) = rest.get(end + 2..end + 2 + size) else { break };
        out.push_str(chunk);
        rest = rest.get(end + 2 + size + 2..).unwrap_or("");
    }
    out
}
fn try_http(port: u16, method: &str, path: &str, token: Option<&str>, body: &str) -> Option<(u16, String)> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let auth = token.map_or_else(String::new, |t| format!("Authorization: Bearer {t}\r\n"));
    let request = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    stream.write_all(request.as_bytes()).ok()?;
    let (mut bytes, mut buf) = (Vec::new(), [0u8; 8192]);
    loop {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => bytes.extend_from_slice(&buf[..n]),
        }
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let (head, rest) = text.split_once("\r\n\r\n")?;
    let status: u16 = head.split_whitespace().nth(1)?.parse().ok()?;
    let body = if head.to_ascii_lowercase().contains("transfer-encoding: chunked") { dechunk(rest) } else { rest.to_owned() };
    Some((status, body))
}
fn http_json(port: u16, method: &str, path: &str, token: Option<&str>, body: &str) -> (u16, String, Value) {
    let (status, text) = try_http(port, method, path, token, body).unwrap_or_else(|| panic!("no response for {method} {path}"));
    let value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("invalid JSON for {method} {path}: {e}: {text}"));
    (status, text, value)
}
fn wait_until(mut done: impl FnMut() -> bool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}
fn assert_absent(text: &str, needles: &[&str]) {
    for n in needles { assert!(!text.contains(n), "leaked {n:?} in {text}"); }
}
fn write_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
fn python3() -> String {
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(':') {
            let candidate = Path::new(dir).join("python3");
            if candidate.is_file() { return candidate.to_string_lossy().into_owned(); }
        }
    }
    "python3".to_owned()
}
fn find_agent<'a>(agents: &'a [Value], id: &str) -> &'a Value {
    agents.iter().find(|a| a["id"] == id).unwrap_or_else(|| panic!("agent {id} missing"))
}
fn agent_by_harness<'a>(agents: &'a [Value], harness: &str) -> &'a Value {
    agents.iter().find(|a| a["harness"] == harness).unwrap_or_else(|| panic!("harness {harness} missing in {agents:?}"))
}

/// Delayed loopback HTTP fixture: records raw requests, answers only after release.
struct Fixture { port: u16, captured: Arc<Mutex<Vec<String>>>, released: Arc<(Mutex<bool>, Condvar)>, completed: Arc<Mutex<bool>> }
impl Fixture {
    fn start() -> Fixture {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let released = Arc::new((Mutex::new(false), Condvar::new()));
        let completed = Arc::new(Mutex::new(false));
        let (seen, gate, finished) = (captured.clone(), released.clone(), completed.clone());
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut stream) = conn else { break };
                seen.lock().unwrap().push(read_request(&mut stream));
                let (lock, cvar) = &*gate;
                let mut open = lock.lock().unwrap();
                while !*open { open = cvar.wait(open).unwrap(); }
                drop(open);
                let body = r#"{"protocolVersion":"relay.adapter/v1","status":"completed","output":"late-result-e2e"}"#;
                let response = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}", body.len(), body);
                stream.write_all(response.as_bytes()).unwrap();
                stream.flush().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                let mut byte = [0; 1];
                assert_eq!(stream.read(&mut byte).unwrap(), 0, "HTTP adapter did not close after receiving response");
                *finished.lock().unwrap() = true;
            }
        });
        Fixture { port, captured, released, completed }
    }
    fn release(&self) {
        let (lock, cvar) = &*self.released;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }
}
fn read_request(stream: &mut TcpStream) -> String {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let (mut buf, mut chunk) = (Vec::new(), [0u8; 4096]);
    let header_end = loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break buf.len(),
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") { break pos + 4; }
            }
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_ascii_lowercase();
    let len: usize = head.lines().filter_map(|l| l.strip_prefix("content-length:")).next().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    while buf.len() < header_end + len {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    String::from_utf8_lossy(&buf[..(header_end + len).min(buf.len())]).into_owned()
}

struct Server { child: Child, dir: PathBuf, port: u16 }
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}
fn start_server(root: &Path, registry: &Path) -> Server {
    let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    fs::create_dir_all(root.join("state")).unwrap();
    let log = root.join("server.log");
    let log_file = fs::OpenOptions::new().create(true).write(true).truncate(true).open(&log).unwrap();
    let mut child = Command::new(BIN).arg("serve")
        .env("AGENT_RELAY_AGENTS_FILE", registry).env("AGENT_RELAY_STATE_DIR", root.join("state"))
        .env("AGENT_RELAY_TOKEN", TOKEN).env("AGENT_RELAY_TOKEN_FILE", root.join("token"))
        .env("AGENT_RELAY_PORT", port.to_string()).env("AGENT_RELAY_HOST", "127.0.0.1")
        .env("AGENT_RELAY_PREFERENCES_FILE", root.join("preferences.json"))
        .env("AGENT_RELAY_READINESS_TTL_MS", "300000").env("HOME", root.join("home")).env("XDG_STATE_HOME", root.join("xdg"))
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN").env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .env_remove("A2A_RELAY_WORKER_TOKEN").env_remove("A2A_RELAY_TEAM_TOKEN").env_remove("A2A_RELAY_PARENT_TASK_ID")
        .env_remove("AGENT_RELAY_URL").env_remove("A2A_RELAY_URL")
        .current_dir(root).stdout(Stdio::from(log_file.try_clone().unwrap())).stderr(Stdio::from(log_file)).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("server exited {status}: {}", fs::read_to_string(&log).unwrap_or_default());
        }
        if matches!(try_http(port, "GET", "/healthz", None, ""), Some((200, _))) { break }
        assert!(Instant::now() < deadline, "server did not start: {}", fs::read_to_string(&log).unwrap_or_default());
        std::thread::sleep(Duration::from_millis(50));
    }
    Server { child, dir: root.to_owned(), port }
}

fn get_task(port: u16, id: &str) -> (String, Value) {
    let (status, text, value) = http_json(port, "GET", &format!("/v1/tasks/{id}"), Some(TOKEN), "");
    assert_eq!(status, 200, "{value}");
    (text, value)
}
fn submit(port: u16, agent: &str, input: &str) -> String {
    let (status, _, task) = http_json(port, "POST", "/v1/tasks", Some(TOKEN), &json!({"agentId": agent, "input": input}).to_string());
    assert!(matches!(status, 200 | 202), "{status} {task}");
    task["id"].as_str().unwrap().to_owned()
}
fn wait_completed(port: u16, id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let (_, task) = get_task(port, id);
        if task["status"] == "completed" { return task }
        assert!(!matches!(task["status"].as_str(), Some("failed" | "cancelled" | "timed_out")) && Instant::now() < deadline, "task {id}: {task}");
        std::thread::sleep(Duration::from_millis(50));
    }
}
fn task_count(port: u16) -> usize {
    let (status, _, value) = http_json(port, "GET", "/v1/tasks?limit=200", Some(TOKEN), "");
    assert_eq!(status, 200, "{value}");
    value["tasks"].as_array().unwrap().len()
}
fn detail(port: u16, id: &str) -> (String, Value) {
    let (status, text, value) = http_json(port, "GET", &format!("/v1/agents/{id}"), Some(TOKEN), "");
    assert_eq!(status, 200, "{id}: {text}");
    (text, value["agent"].clone())
}
fn assert_readiness(value: &Value, status: &str, reason: &str, source: &str, auth: &str) {
    assert_eq!(value["status"].as_str().unwrap(), status, "{value}");
    assert_eq!(value["reason"].as_str().unwrap(), reason, "{value}");
    assert_eq!(value["source"].as_str().unwrap(), source, "{value}");
    assert_eq!(value["authentication"].as_str().unwrap(), auth, "{value}");
}
fn run_setup(root: &Path, bin_dir: &Path, registry: &Path, input: &str) -> Output {
    let mut child = Command::new(BIN).args(["setup", "--configure"])
        .current_dir(root.join("workspace"))
        .env("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()))
        .env("HOME", root.join("home")).env("AGENT_RELAY_AGENTS_FILE", registry)
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN").env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .env_remove("A2A_RELAY_WORKER_TOKEN").env_remove("A2A_RELAY_TEAM_TOKEN").env_remove("A2A_RELAY_PARENT_TASK_ID")
        .env_remove("AGENT_RELAY_TOKEN").env_remove("A2A_RELAY_TOKEN").env_remove("AGENT_RELAY_URL")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}
fn out_text(out: &Output) -> String { format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)) }

fn diagnose(bin: &str, root: &Path, url: &str, token: Option<&str>, args: &[&str]) -> (bool, String, String) {
    let mut cmd = Command::new(bin);
    cmd.arg("diagnose").args(args).env("AGENT_RELAY_URL", url).env("HOME", root.join("home"))
        .env("AGENT_RELAY_TOKEN_FILE", root.join("absent-token"))
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN").env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .env_remove("AGENT_RELAY_TOKEN").env_remove("A2A_RELAY_TOKEN").env_remove("A2A_RELAY_URL");
    if let Some(t) = token { cmd.env("AGENT_RELAY_TOKEN", t); }
    let out = cmd.output().unwrap();
    (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}
fn diagnose_json(bin: &str, root: &Path, url: &str, token: Option<&str>, args: &[&str]) -> (Value, String) {
    let (ok, stdout, stderr) = diagnose(bin, root, url, token, args);
    assert!(ok, "diagnose exited nonzero: {stdout} {stderr}");
    let value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("diagnose JSON: {e}: {stdout}"));
    (value, format!("{stdout}{stderr}"))
}
fn assert_diag(v: &Value, reason: &str, owner: bool, retry: bool) {
    let d = &v["diagnosis"];
    assert_eq!(d["reason"].as_str().unwrap(), reason, "{v}");
    assert_eq!(d["ownerInputRequired"].as_bool().unwrap(), owner, "{v}");
    assert_eq!(d["retrySafe"].as_bool().unwrap(), retry, "{v}");
    assert_eq!(v["ok"].as_bool().unwrap(), reason == "ok", "{v}");
}
fn mcp(bin: &str, root: &Path, url: &str, token: &str, calls: &[Value]) -> (Vec<String>, Vec<Value>) {
    let mut child = Command::new(bin).arg("mcp")
        .env("AGENT_RELAY_URL", url).env("AGENT_RELAY_TOKEN", token).env("HOME", root.join("home"))
        .env("AGENT_RELAY_TOKEN_FILE", root.join("absent-token"))
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN").env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut lines = vec![
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}).to_string(),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}).to_string(),
    ];
    for (i, call) in calls.iter().enumerate() {
        lines.push(json!({"jsonrpc":"2.0","id":10 + i, "method":"tools/call","params":call}).to_string());
    }
    child.stdin.take().unwrap().write_all((lines.join("\n") + "\n").as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    let raw: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(str::to_owned).collect();
    let replies = raw.iter().filter_map(|l| serde_json::from_str(l).ok()).collect();
    (raw, replies)
}
fn scrub_readiness(v: &mut Value) {
    if let Some(map) = v["layers"]["worker"]["readiness"].as_object_mut() {
        map.remove("observedAt");
        map.remove("expiresAt");
    }
}

#[test]
fn connectivity_e2e_composes_c1_to_c6() {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let raw_root = std::env::temp_dir().join(format!("relay-connectivity-e2e-{}-{nanos}-{n}", std::process::id()));
    fs::create_dir_all(&raw_root).unwrap();
    let root = fs::canonicalize(&raw_root).unwrap();
    for d in ["workspace", "home", "bin", "proj-a", "proj-b", "state"] { fs::create_dir_all(root.join(d)).unwrap(); }
    let bin_dir = root.join("bin");
    let pi_log = root.join("pi.log");
    let oc_log = root.join("opencode.log");
    let marker = root.join("pi-auth-ready");
    let oplog = root.join("session-oplog.jsonl");

    // Fake harnesses: catalogs only on discovery verbs, auth check gated by a
    // marker file, runs print fixed ok lines. Every call appends one log line.
    let pi_script = format!(r#"#!/bin/sh
printf 'pi' >> '{log}'
for a in "$@"; do printf ' <%s>' "$a" >> '{log}'; done
printf '\n' >> '{log}'
if [ "${{1:-}}" = "--list-models" ]; then printf 'provider model context max-out thinking images\nanthropic shared-model 200000 8192 yes no\n'; exit 0; fi
if [ "${{1:-}}" = "auth" ]; then if [ -f '{marker}' ]; then printf '%s' '{{"status":"ready","provider":"anthropic","authType":"api-key"}}'; exit 0; else printf '%s' '{{"status":"not_ready","provider":"anthropic","reason":"credentials_not_configured"}}'; exit 1; fi; fi
printf 'pi-ok\n'
"#, log = pi_log.display(), marker = marker.display());
    let oc_script = format!(r#"#!/bin/sh
printf 'opencode' >> '{log}'
for a in "$@"; do printf ' <%s>' "$a" >> '{log}'; done
printf '\n' >> '{log}'
if [ "${{1:-}}" = "models" ]; then printf 'anthropic/shared-model\n'; exit 0; fi
printf 'opencode-ok\n'
"#, log = oc_log.display());
    write_script(&bin_dir.join("pi"), &pi_script);
    write_script(&bin_dir.join("opencode"), &oc_script);

    // Delayed HTTP fixture first so the registry can name its port.
    let fixture = Fixture::start();

    // Fake stdio session adapter (C5 probeSession/resumeSession shape).
    let fake_py = root.join("fake-adapter.py");
    fs::write(&fake_py, r#"import json, os, sys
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
    let python = python3();
    let s = |p: &Path| p.to_str().unwrap().to_owned();
    let workspace = s(&root.join("workspace"));
    let session_agent = |id: &str| json!({"id": id, "type": "stdio", "command": python, "args": [s(&fake_py)], "sessionResume": {"enabled": true, "canSteer": false}, "env": {"CONT_LOG": s(&oplog)}});
    let initial = json!({
        "roles": {"worker": {"description": "Worker", "prompt": "Work."}},
        "agents": [
            {"id": "legacy-echo", "type": "command", "command": "/bin/echo", "args": ["legacy"], "cwd": s(&root), "env": {"E2E_SECRET": PLANTED}},
            {"id": "missing", "type": "command", "command": s(&root.join("no-such-binary")), "cwd": s(&root)},
            {"id": "badcwd", "type": "command", "command": "/bin/echo", "cwd": s(&root.join("nonexistent"))},
            {"id": "silent", "type": "command", "command": "/bin/echo", "args": ["silent"], "cwd": s(&root), "communication": "none"},
            session_agent("session-worker"),
            session_agent("session-worker-b"),
            {"id": "web", "type": "http", "url": format!("http://127.0.0.1:{}/agent?key={}", fixture.port, URL_SECRET), "harness": "web", "provider": "remote", "model": "web-1"}
        ]
    });
    assert!(initial.get("customKey").is_none());
    let registry_path = root.join("agents.json");
    fs::write(&registry_path, initial.to_string()).unwrap();

    // C2 decline on a copied registry changes no bytes and runs no catalog.
    let decline_path = root.join("decline-agents.json");
    fs::write(&decline_path, initial.to_string()).unwrap();
    let decline_before = fs::read(&decline_path).unwrap();
    let declined = run_setup(&root, &bin_dir, &decline_path, "n\nn\n");
    assert!(declined.status.success(), "{}", out_text(&declined));
    assert_eq!(fs::read(&decline_path).unwrap(), decline_before);
    assert!(!pi_log.exists() && !oc_log.exists(), "decline must not run a catalog");

    // C2 configure: both harnesses, same provider/model, save.
    let configured = run_setup(&root, &bin_dir, &registry_path, "y\n1\n\ny\n1\n\ny\n");
    assert!(configured.status.success(), "{}", out_text(&configured));
    assert_eq!(fs::metadata(&registry_path).unwrap().permissions().mode() & 0o777, 0o600);
    let saved: Value = serde_json::from_str(&fs::read_to_string(&registry_path).unwrap()).unwrap();
    assert!(saved.get("customKey").is_none(), "{saved}");
    let saved_agents = saved["agents"].as_array().unwrap();
    assert_eq!(saved_agents.len(), initial["agents"].as_array().unwrap().len() + 2, "{saved}");
    for seed in initial["agents"].as_array().unwrap() {
        let id = seed["id"].as_str().unwrap();
        assert_eq!(find_agent(saved_agents, id), seed, "initial entry {id} changed by setup");
    }
    let pi_profile = agent_by_harness(saved_agents, "pi").clone();
    let oc_profile = agent_by_harness(saved_agents, "opencode").clone();
    let pi_id = pi_profile["id"].as_str().unwrap().to_owned();
    let oc_id = oc_profile["id"].as_str().unwrap().to_owned();
    assert_ne!(pi_id, oc_id);
    for (profile, args) in [
        (&pi_profile, json!(["--print", "--provider", "anthropic", "--model", "shared-model"])),
        (&oc_profile, json!(["run", "--model", "anthropic/shared-model"])),
    ] {
        assert_eq!(profile["provider"], "anthropic", "{profile}");
        assert_eq!(profile["model"], "shared-model", "{profile}");
        assert_eq!(profile["args"], args, "{profile}");
        assert!(profile.get("roles").is_none() && profile.get("env").is_none(), "{profile}");
        assert_eq!(profile["cwd"].as_str().unwrap(), workspace);
    }
    // Configure ran catalogs only: no auth check, no run, no inference.
    let pi_configure_log = fs::read_to_string(&pi_log).unwrap();
    let oc_configure_log = fs::read_to_string(&oc_log).unwrap();
    assert_eq!(pi_configure_log.lines().collect::<Vec<_>>(), ["pi <--list-models>"], "{pi_configure_log}");
    assert_eq!(oc_configure_log.lines().collect::<Vec<_>>(), ["opencode <models>"], "{oc_configure_log}");

    let server = start_server(&root, &registry_path);
    let port = server.port;
    let url = format!("http://127.0.0.1:{port}");
    assert_eq!(task_count(port), 0);

    // C1: listing identity, detail auth, redaction, effective view.
    let (status, list_text, listed) = http_json(port, "GET", "/v1/agents", Some(TOKEN), "");
    assert_eq!(status, 200, "{listed}");
    let agents = listed["agents"].as_array().unwrap();
    let listed_pi = find_agent(agents, &pi_id);
    let listed_oc = find_agent(agents, &oc_id);
    assert_eq!(listed_pi["harness"], "pi");
    assert_eq!(listed_oc["harness"], "opencode");
    assert_eq!((listed_pi["provider"].clone(), listed_pi["model"].clone()), (json!("anthropic"), json!("shared-model")));
    assert_eq!((listed_oc["provider"].clone(), listed_oc["model"].clone()), (json!("anthropic"), json!("shared-model")));
    let listed_legacy = find_agent(agents, "legacy-echo");
    assert!(listed_legacy.get("harness").is_none_or(|v| v.is_null()), "{listed_legacy}");
    assert!(listed_legacy.get("provider").is_none_or(|v| v.is_null()), "{listed_legacy}");
    assert_absent(&list_text, &[PLANTED, URL_SECRET, TOKEN, "\"command\":", "\"args\":", "\"env\":", "\"url\":"]);
    assert_eq!(task_count(port), 0, "listing created work");

    for id in [pi_id.clone(), oc_id.clone(), "legacy-echo".to_owned(), "session-worker".to_owned(), "web".to_owned()] {
        let id = &id;
        let (text, agent) = detail(port, id);
        assert_eq!(agent["id"].as_str().unwrap(), id);
        assert_absent(&text, &[PLANTED, URL_SECRET, TOKEN, "\"command\":", "\"args\":", "\"env\":", "\"url\":", "/bin/echo", &s(&bin_dir.join("pi"))]);
        for key in ["cancellation", "communication", "limits", "policy", "sessions"] {
            assert!(agent["effective"].get(key).is_some(), "{id} effective.{key}: {agent}");
        }
    }
    let (_, legacy_detail) = detail(port, "legacy-echo");
    assert_eq!(legacy_detail["effective"]["identity"], json!({"harness": null, "provider": null, "model": null}));
    assert_eq!(legacy_detail["effective"]["cancellation"]["mode"], "process_signal");
    for bad_token in [None, Some("wrong-token-e2e-857")] {
        let (status, text, value) = http_json(port, "GET", &format!("/v1/agents/{pi_id}"), bad_token, "");
        assert_eq!(status, 401, "{value}");
        assert_absent(&text, &[PLANTED, TOKEN]);
    }

    // C3 pre-check detail: local evidence only, auth unknown; HTTP unprobed.
    for id in [&pi_id, &oc_id] {
        let (_, agent) = detail(port, id);
        assert_readiness(&agent["readiness"], "ready", "command_available", "local_check", "unknown");
    }
    let (_, missing_agent) = detail(port, "missing");
    assert_readiness(&missing_agent["readiness"], "unavailable", "worker_command_unavailable", "local_check", "unknown");
    let (_, badcwd_agent) = detail(port, "badcwd");
    assert_readiness(&badcwd_agent["readiness"], "unavailable", "worker_cwd_unavailable", "local_check", "unknown");
    let (_, web_agent) = detail(port, "web");
    assert_readiness(&web_agent["readiness"], "unknown", "http_not_probed", "configuration", "unknown");
    assert_absent(&missing_agent.to_string(), &[PLANTED]);

    // Runtime C1+C2: exact bound invocation per harness, other log untouched.
    let oc_before = fs::read_to_string(&oc_log).unwrap();
    let pi_task_id = submit(port, &pi_id, "hello-pi");
    let pi_task = wait_completed(port, &pi_task_id);
    assert!(pi_task["output"].as_str().unwrap_or("").contains("pi-ok"), "{pi_task}");
    let pi_log_now = fs::read_to_string(&pi_log).unwrap();
    assert!(pi_log_now.lines().any(|l| l == format!("pi <--print> <--provider> <anthropic> <--model> <shared-model> <hello-pi>")), "{pi_log_now}");
    assert_eq!(fs::read_to_string(&oc_log).unwrap(), oc_before, "pi run touched the opencode log");
    let pi_before_oc = fs::read_to_string(&pi_log).unwrap();
    let oc_task_id = submit(port, &oc_id, "hello-oc");
    let oc_task = wait_completed(port, &oc_task_id);
    assert!(oc_task["output"].as_str().unwrap_or("").contains("opencode-ok"), "{oc_task}");
    let oc_log_now = fs::read_to_string(&oc_log).unwrap();
    assert!(oc_log_now.lines().any(|l| l == "opencode <run> <--model> <anthropic/shared-model> <hello-oc>"), "{oc_log_now}");
    assert_eq!(fs::read_to_string(&pi_log).unwrap(), pi_before_oc, "opencode run touched the pi log");

    // After execution, readiness is execution evidence with auth still unknown.
    for id in [&pi_id, &oc_id] {
        let (_, agent) = detail(port, id);
        assert_readiness(&agent["readiness"], "ready", "last_execution_completed", "execution", "unknown");
    }

    // C6 pre-marker diagnostics (before any explicit check creates auth evidence).
    let diag_tasks_before = task_count(port);
    let mut diag_texts: Vec<String> = Vec::new();
    let (legacy_diag, text) = diagnose_json(BIN, &root, &url, Some(TOKEN), &["--agent", "legacy-echo", "--json"]);
    diag_texts.push(text);
    assert_diag(&legacy_diag, "ok", false, true);
    assert_eq!(legacy_diag["layers"]["caller"]["reachable"], true);
    assert_eq!(legacy_diag["layers"]["daemon"]["healthy"], true);
    assert_eq!(legacy_diag["layers"]["worker"]["readiness"]["status"], "ready");
    let (ok, human, human_err) = diagnose(BIN, &root, &url, Some(TOKEN), &["--agent", "legacy-echo"]);
    assert!(ok && human.contains("diagnosis: reason=ok") && human.contains("worker: agentId=legacy-echo"), "{human} {human_err}");
    diag_texts.push(format!("{human}{human_err}"));

    let (pi_unknown, text) = diagnose_json(BIN, &root, &url, Some(TOKEN), &["--agent", &pi_id, "--json"]);
    diag_texts.push(text);
    assert_diag(&pi_unknown, "worker_auth_unknown", false, true);
    let next = pi_unknown["diagnosis"]["nextAction"].as_str().unwrap();
    assert!(next.contains("--check") && next.contains("small task"), "{next}");

    let (pi_signin, text) = diagnose_json(BIN, &root, &url, Some(TOKEN), &["--agent", &pi_id, "--check", "--json"]);
    diag_texts.push(text);
    assert_diag(&pi_signin, "worker_sign_in_required", true, true);
    let next = pi_signin["diagnosis"]["nextAction"].as_str().unwrap();
    assert!(next.contains("Sign in inside the harness") && next.contains("never stores"), "{next}");

    let (oc_unknown, text) = diagnose_json(BIN, &root, &url, Some(TOKEN), &["--agent", &oc_id, "--json"]);
    diag_texts.push(text);
    assert_diag(&oc_unknown, "worker_auth_unknown", false, true);

    let (missing_diag, text) = diagnose_json(BIN, &root, &url, Some(TOKEN), &["--agent", "missing", "--json"]);
    diag_texts.push(text);
    assert_diag(&missing_diag, "worker_missing_executable", true, true);
    let (badcwd_diag, text) = diagnose_json(BIN, &root, &url, Some(TOKEN), &["--agent", "badcwd", "--json"]);
    diag_texts.push(text);
    assert_diag(&badcwd_diag, "worker_invalid_cwd", true, true);
    let (web_diag, text) = diagnose_json(BIN, &root, &url, Some(TOKEN), &["--agent", "web", "--require", "resume", "--json"]);
    diag_texts.push(text);
    assert_diag(&web_diag, "worker_capability_unsupported", false, false);
    let (nope_diag, text) = diagnose_json(BIN, &root, &url, Some(TOKEN), &["--agent", "nope", "--json"]);
    diag_texts.push(text);
    assert_diag(&nope_diag, "worker_unknown_agent", true, false);
    for text in &diag_texts {
        assert_absent(text, &[PLANTED, URL_SECRET, TOKEN, &s(&bin_dir.join("pi")), "\"command\":"]);
    }
    assert_eq!(task_count(port), diag_tasks_before, "diagnostics created work");

    // C3 explicit check: marker absent -> sign-in required; marker -> ready.
    let (status, check_text, checked) = http_json(port, "POST", &format!("/v1/agents/{pi_id}/check"), Some(TOKEN), "{}");
    assert_eq!(status, 200, "{check_text}");
    assert_eq!(checked["check"]["supported"], true, "{checked}");
    assert_readiness(&checked["readiness"], "unavailable", "credentials_not_configured", "auth_check", "sign_in_required");
    assert_absent(&check_text, &[PLANTED, URL_SECRET, TOKEN]);
    let pi_log_now = fs::read_to_string(&pi_log).unwrap();
    assert!(pi_log_now.lines().any(|l| l == "pi <auth> <check> <--provider> <anthropic> <--model> <shared-model> <--json> <--no-refresh>"), "{pi_log_now}");
    assert!(!pi_log_now.contains("--credentials"), "{pi_log_now}");
    assert!(!pi_log_now.lines().filter(|l| l.contains("<auth>")).any(|l| l.contains("--print") || l.contains("hello-pi")), "{pi_log_now}");

    fs::write(&marker, "").unwrap();
    let (status, _, checked) = http_json(port, "POST", &format!("/v1/agents/{pi_id}/check"), Some(TOKEN), "{}");
    assert_eq!(status, 200, "{checked}");
    assert_eq!(checked["check"]["supported"], true);
    assert_readiness(&checked["readiness"], "ready", "auth_ready", "auth_check", "ready");

    let (pi_ready, text) = diagnose_json(BIN, &root, &url, Some(TOKEN), &["--agent", &pi_id, "--check", "--json"]);
    assert_diag(&pi_ready, "ok", false, true);
    assert_eq!(pi_ready["layers"]["worker"]["readiness"]["authentication"], "ready");
    assert_absent(&text, &[PLANTED, URL_SECRET, TOKEN]);

    // C4: HTTP cancellation is request-only; the late reply is suppressed.
    let web_task_id = submit(port, "web", "e2e-web-input");
    wait_until(|| fixture.captured.lock().unwrap().len() >= 1, "fixture to receive the web request");
    let raw = fixture.captured.lock().unwrap()[0].clone();
    assert!(raw.contains("e2e-web-input"), "{raw}");
    assert_absent(&raw, &[TOKEN, PLANTED, "AGENT_RELAY_WORKER_TOKEN", "AGENT_RELAY_TOKEN"]);
    let (status, _, cancelled) = http_json(port, "DELETE", &format!("/v1/tasks/{web_task_id}"), Some(TOKEN), "");
    assert_eq!(status, 200, "{cancelled}");
    assert_eq!(cancelled["status"], "cancelled", "{cancelled}");
    assert_eq!(cancelled["cancellation"], "request_only", "{cancelled}");
    assert_eq!(cancelled["cancellationConfirmed"], false, "{cancelled}");
    assert_eq!(cancelled["remoteRequestMayStillRun"], true, "{cancelled}");
    fixture.release();
    wait_until(|| *fixture.completed.lock().unwrap(), "fixture to send its late HTTP result");
    let (late_text, late) = get_task(port, &web_task_id);
    assert_eq!(late["status"], "cancelled", "{late}");
    assert!(!late["output"].as_str().unwrap_or("").contains("late-result-e2e"), "{late}");
    assert_absent(&late_text, &["late-result-e2e"]);
    let (_, web_after) = detail(port, "web");
    assert_readiness(&web_after["readiness"], "unknown", "http_not_probed", "configuration", "unknown");

    // C4 team view: silent participant is degraded before any dispatch.
    let tasks_before_team = task_count(port);
    let (status, team_text, team_created) = http_json(port, "POST", "/v1/teams", Some(TOKEN), &json!({"objective": "e2e limits", "participants": [
        {"id": "loud-part", "agentId": "legacy-echo", "role": "worker"},
        {"id": "quiet-part", "agentId": "silent", "role": "worker"}
    ]}).to_string());
    assert_eq!(status, 201, "{team_created}");
    assert_absent(&team_text, &[PLANTED, URL_SECRET, TOKEN]);
    let team = &team_created["team"];
    let part = |id: &str| team["participants"].as_array().unwrap().iter().find(|p| p["id"] == id).unwrap_or_else(|| panic!("{id} missing in {team}")).clone();
    let quiet = part("quiet-part");
    assert_eq!(quiet["communication"], "none", "{quiet}");
    assert_eq!(quiet["communicationDegraded"], true, "{quiet}");
    assert_eq!(quiet["communicationCapabilities"], json!({"mode": "none", "teamMessaging": false, "livePush": "unknown", "credentials": "scoped_task"}), "{quiet}");
    let loud = part("loud-part");
    assert_eq!(loud["communicationDegraded"], false, "{loud}");
    assert_eq!(loud["communicationCapabilities"]["livePush"], "unknown", "{loud}");
    assert!(team["warnings"].as_array().unwrap().iter().any(|w| w["participantId"] == "quiet-part"), "{team}");
    assert_eq!(task_count(port), tasks_before_team, "team create dispatched work");

    // C5: continuations across agents/workspaces; listing only probes.
    let tasks_before_c5 = task_count(port);
    let named = |name: &str| {
        let (status, _, body) = http_json(port, "POST", "/v1/sessions", Some(TOKEN), &json!({"name": name}).to_string());
        assert_eq!(status, 201, "{body}");
        body["sessionId"].as_str().unwrap().to_owned()
    };
    let bind = |sid: &str, agent: &str, href: &str, ws: &Path| {
        let (status, _, body) = http_json(port, "POST", &format!("/v1/sessions/{sid}/harness-bindings"), Some(TOKEN),
            &json!({"agentId": agent, "harnessRef": href, "workspace": ws.display().to_string()}).to_string());
        assert_eq!(status, 201, "{body}");
        body
    };
    let proj_a = root.join("proj-a");
    let proj_b = root.join("proj-b");
    let sid_a = named("E2EAlpha");
    let sid_b = named("E2EBeta");
    let sid_c = named("E2EGamma");
    let bind_a = bind(&sid_a, "session-worker", "ref-a", &proj_a);
    let _ = bind(&sid_b, "session-worker", "ref-b", &proj_b);
    let _ = bind(&sid_c, "session-worker-b", "ref-c", &proj_a);

    let list_path = format!("/v1/sessions/continuations?agentId=session-worker&workspace={}", proj_a.display());
    let (status, list_text, listing) = http_json(port, "GET", &list_path, Some(TOKEN), "");
    assert_eq!(status, 200, "{listing}");
    assert_eq!(listing["default"], "new", "{listing}");
    assert_eq!(listing["choices"][0], json!({"kind": "new", "default": true, "available": true, "reason": "new_session_default"}), "{listing}");
    let _choice_a = listing["choices"].as_array().unwrap().iter().find(|c| c["sessionId"] == sid_a).unwrap_or_else(|| panic!("sidA missing in {listing}")).clone();
    assert_absent(&list_text, &["harnessRef", "ref-a", "ref-b", "ref-c", &sid_b, &sid_c, "E2EBeta", "E2EGamma"]);
    let oplog_text = fs::read_to_string(&oplog).unwrap_or_default();
    let ops: Vec<Value> = oplog_text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    assert!(ops.iter().all(|e| e["operation"] == "probeSession"), "listing ops: {ops:?}");
    assert!(ops.iter().all(|e| !matches!(e["operation"].as_str(), Some("run" | "resumeSession" | "steerSession"))), "{ops:?}");

    let resolve = |sid: &str, agent: &str, ws: &Path, target: &str| {
        http_json(port, "POST", &format!("/v1/sessions/{sid}/continuations/resolve"), Some(TOKEN),
            &json!({"agentId": agent, "workspace": ws.display().to_string(), "target": target}).to_string())
    };
    let (status, _, resolved_new) = resolve(&sid_a, "session-worker", &proj_a, "new");
    assert_eq!((status, resolved_new.clone()), (200, json!({"choice": "new", "default": true, "sessionId": null, "launches": false})), "{resolved_new}");
    let revision = bind_a["revision"].as_i64().unwrap_or(1);
    let target_a = format!("resume:{sid_a}:session-worker:{revision}");
    let (_, _, listing) = http_json(port, "GET", &list_path, Some(TOKEN), "");
    let listed_target = listing["choices"].as_array().unwrap().iter().find(|c| c["sessionId"] == sid_a).and_then(|c| c["target"].as_str().map(str::to_owned));
    assert_eq!(listed_target.as_deref(), Some(target_a.as_str()), "{listing}");
    // Cross binding/workspace targets refuse before consent is granted below.
    let (status, _, refused) = resolve(&sid_b, "session-worker", &proj_a, &target_a);
    assert_eq!(status, 409, "{refused}");
    let (status, _, refused) = resolve(&sid_a, "session-worker", &proj_a, &format!("resume:{sid_b}:session-worker:{revision}"));
    assert_eq!(status, 409, "{refused}");
    // Consent, then the matching target resolves to resume without launching.
    let (status, _, consent) = http_json(port, "POST", &format!("/v1/sessions/{sid_a}/resume-consent"), Some(TOKEN), &json!({"agentId": "session-worker", "enabled": true}).to_string());
    assert_eq!(status, 200, "{consent}");
    let (status, _, resumed) = resolve(&sid_a, "session-worker", &proj_a, &target_a);
    assert_eq!(status, 200, "{resumed}");
    assert_eq!(resumed["choice"], "resume", "{resumed}");
    assert_eq!(resumed["launches"], false, "{resumed}");
    assert_eq!(task_count(port), tasks_before_c5, "continuation listing/resolve created work");
    let (status, text, _) = http_json(port, "GET", &list_path, Some("wrong-token-e2e-857"), "");
    // This route answers a refused token with 403 (401 elsewhere); C5 accepts either.
    assert!(matches!(status, 401 | 403), "{status}");
    assert_absent(&text, &["E2EAlpha", "E2EBeta", "E2EGamma", "ref-a"]);

    // C6 remaining: unreachable caller, wrong token, stale MCP, MCP parity.
    let tasks_before_c6 = task_count(port);
    let closed = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let closed_port = closed.local_addr().unwrap().port();
    drop(closed);
    let closed_url = format!("http://127.0.0.1:{closed_port}");
    let (unreachable, text) = diagnose_json(BIN, &root, &closed_url, Some(TOKEN), &["--agent", "legacy-echo", "--json"]);
    assert_diag(&unreachable, "caller_cannot_reach_relay", false, true);
    assert_eq!(unreachable["layers"]["caller"]["reachable"], false, "{unreachable}");
    assert!(unreachable["layers"]["daemon"]["healthy"].is_null(), "{unreachable}");
    assert_eq!(unreachable["layers"]["daemon"]["reason"], "unknown", "{unreachable}");
    assert_absent(&text, &[TOKEN, PLANTED]);
    assert_eq!(try_http(port, "GET", "/healthz", None, "").map(|r| r.0), Some(200));
    assert!(TcpStream::connect(("127.0.0.1", closed_port)).is_err(), "diagnose started a relay on the closed port");

    let (wrong, text) = diagnose_json(BIN, &root, &url, Some("wrong-token-e2e-857-secret"), &["--agent", "legacy-echo", "--json"]);
    assert_diag(&wrong, "caller_auth_invalid", true, true);
    assert_eq!(wrong["layers"]["daemon"]["healthy"], true, "{wrong}");
    assert_absent(&text, &["wrong-token-e2e-857-secret", TOKEN]);

    // Stale MCP: copied binary inside a fake newer checkout.
    let checkout = root.join("fake-checkout");
    fs::create_dir_all(checkout.join("bin")).unwrap();
    fs::create_dir_all(checkout.join("rust/relay")).unwrap();
    fs::write(checkout.join("rust/relay/Cargo.toml"), "").unwrap();
    fs::write(checkout.join("pyproject.toml"), "[project]\nname = \"agent-relay\"\nversion = \"99.0.0\"\n").unwrap();
    let copied = checkout.join("bin/agent-relay");
    fs::copy(BIN, &copied).unwrap();
    let copied_bin = copied.to_str().unwrap().to_owned();
    let (stale, text) = diagnose_json(&copied_bin, &root, &url, Some(TOKEN), &["--agent", "legacy-echo", "--json"]);
    assert_diag(&stale, "mcp_stale", false, true);
    assert_eq!(stale["layers"]["daemon"]["mcpRestartRequired"], true, "{stale}");
    assert_eq!(stale["layers"]["daemon"]["installedVersion"], "99.0.0", "{stale}");
    let next = stale["diagnosis"]["nextAction"].as_str().unwrap();
    assert!(next.contains("Reconnect") && next.contains("new agent session"), "{next}");
    assert_absent(&text, &[PLANTED, URL_SECRET, TOKEN]);
    let (_, stale_replies) = mcp(&copied_bin, &root, &url, TOKEN, &[json!({"name": "get_relay_status", "arguments": {"agentId": "legacy-echo"}})]);
    let stale_mcp = stale_replies.iter().find(|r| r["id"] == 10).unwrap_or_else(|| panic!("no stale MCP reply: {stale_replies:?}"));
    assert_eq!(stale_mcp["result"]["structuredContent"]["diagnosis"]["reason"], "mcp_stale", "{stale_mcp}");
    assert_eq!(stale_mcp["result"]["structuredContent"]["layers"]["daemon"]["mcpRestartRequired"], true, "{stale_mcp}");

    // MCP parity with HTTP status and the CLI diagnostic; tools unchanged.
    let (mcp_raw, replies) = mcp(BIN, &root, &url, TOKEN, &[
        json!({"name": "get_relay_status", "arguments": {}}),
        json!({"name": "get_relay_status", "arguments": {"agentId": pi_id, "require": "readOnly"}}),
    ]);
    let by_id: std::collections::HashMap<i64, Value> = replies.iter().filter_map(|r| r["id"].as_i64().map(|id| (id, r.clone()))).collect();
    assert!(by_id.contains_key(&2), "MCP replies: {replies:?}");
    let tools = by_id[&2]["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    let unique: std::collections::HashSet<_> = names.iter().copied().collect();
    assert_eq!(unique.len(), names.len(), "duplicate MCP tools: {names:?}");
    assert_eq!(names.iter().filter(|n| **n == "get_relay_status").count(), 1);
    assert!(!names.contains(&"diagnose"), "{names:?}");
    let (status, _, http_status) = http_json(port, "GET", "/v1/status", Some(TOKEN), "");
    assert_eq!(status, 200);
    assert_eq!(by_id[&10]["result"]["structuredContent"], http_status, "MCP status != HTTP /v1/status");
    let status_line = mcp_raw.iter().find(|l| l.contains("\"id\":10")).expect("MCP status reply line");
    eprintln!("connectivity-e2e MCP get_relay_status {{}} response bytes={}", status_line.len());
    assert!(status_line.len() > 0);
    let (cli_diag, cli_text) = diagnose_json(BIN, &root, &url, Some(TOKEN), &["--agent", &pi_id, "--require", "readOnly", "--json"]);
    let mut mcp_diag = by_id[&11]["result"]["structuredContent"].clone();
    let mut cli_diag_scrubbed = cli_diag.clone();
    scrub_readiness(&mut mcp_diag);
    scrub_readiness(&mut cli_diag_scrubbed);
    assert_eq!(mcp_diag, cli_diag_scrubbed);
    let mcp_text = mcp_raw.join("\n");
    assert_absent(&mcp_text, &[PLANTED, URL_SECRET, TOKEN, "wrong-token-e2e-857-secret"]);
    assert_absent(&cli_text, &[PLANTED, URL_SECRET, TOKEN]);
    assert_eq!(task_count(port), tasks_before_c6, "diagnostics/MCP created work");

    drop(server);
}
