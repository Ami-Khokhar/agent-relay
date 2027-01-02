use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TOKEN: &str = "connectivity-limits-token-c4";
const OUTPUT: &str = "fixture-ok";

struct Server { child: Child, dir: PathBuf, port: u16 }
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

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

fn try_http(port: u16, method: &str, path: &str, body: &str) -> Option<(u16, String)> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let request = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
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

fn http_json(port: u16, method: &str, path: &str, body: &str) -> (u16, String, Value) {
    let (status, text) = try_http(port, method, path, body).unwrap_or_else(|| panic!("no response for {method} {path}"));
    let value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("invalid JSON for {method} {path}: {e}: {text}"));
    (status, text, value)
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

/// Delayed loopback HTTP fixture: records each raw request, holds every
/// response until released, then answers completed/fixture-ok.
struct Fixture { port: u16, captured: Arc<Mutex<Vec<String>>>, released: Arc<(Mutex<bool>, Condvar)> }
impl Fixture {
    fn start() -> Fixture {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let released = Arc::new((Mutex::new(false), Condvar::new()));
        let (seen, gate) = (captured.clone(), released.clone());
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut stream) = conn else { break };
                seen.lock().unwrap().push(read_request(&mut stream));
                let (lock, cvar) = &*gate;
                let mut open = lock.lock().unwrap();
                while !*open { open = cvar.wait(open).unwrap(); }
                drop(open);
                let body = format!(r#"{{"protocolVersion":"relay.adapter/v1","status":"completed","output":"{OUTPUT}"}}"#);
                let response = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}", body.len(), body);
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        Fixture { port, captured, released }
    }
    fn release(&self) {
        let (lock, cvar) = &*self.released;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }
}

fn start_server(agents: Value) -> Server {
    let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().subsec_nanos();
    let dir = std::env::temp_dir().join(format!("relay-connectivity-limits-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let dir = fs::canonicalize(&dir).unwrap();
    fs::create_dir_all(dir.join("state")).unwrap();
    let agents_path = dir.join("agents.json");
    fs::write(&agents_path, agents.to_string()).unwrap();
    let log = dir.join("server.log");
    let log_file = fs::OpenOptions::new().create(true).write(true).truncate(true).open(&log).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_agent-relay")).arg("serve")
        .env("AGENT_RELAY_AGENTS_FILE", &agents_path).env("AGENT_RELAY_STATE_DIR", dir.join("state"))
        .env("AGENT_RELAY_TOKEN", TOKEN).env("AGENT_RELAY_TOKEN_FILE", dir.join("token"))
        .env("AGENT_RELAY_PORT", port.to_string()).env("AGENT_RELAY_HOST", "127.0.0.1")
        .env("AGENT_RELAY_PREFERENCES_FILE", dir.join("preferences.json")).env("XDG_STATE_HOME", &dir).env("HOME", &dir)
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
        if matches!(try_http(port, "GET", "/healthz", ""), Some((200, _))) { break; }
        assert!(Instant::now() < deadline, "server did not answer /healthz");
        std::thread::sleep(Duration::from_millis(50));
    }
    Server { child, dir, port }
}

fn wait_until(mut done: impl FnMut() -> bool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn get_task(port: u16, id: &str) -> Value {
    let (status, _, value) = http_json(port, "GET", &format!("/v1/tasks/{id}"), "");
    assert_eq!(status, 200, "{value}");
    value
}

fn wait_task(port: u16, id: &str, want: &str) -> Value {
    wait_until(|| get_task(port, id)["status"] == want, &format!("task {id} to reach {want}"));
    get_task(port, id)
}

fn submit(port: u16, agent: &str, input: &str) -> Value {
    let body = json!({"agentId": agent, "input": input, "timeoutMs": 30000}).to_string();
    let (status, _, task) = http_json(port, "POST", "/v1/tasks", &body);
    assert!(matches!(status, 200 | 202), "{status} {task}");
    assert!(task["id"].is_string(), "{task}");
    task
}

fn alive(pid: u32) -> bool {
    Command::new("/bin/kill").arg("-0").arg(pid.to_string()).stdout(Stdio::null()).stderr(Stdio::null())
        .status().map(|s| s.success()).unwrap_or(false)
}

#[test]
fn cancellation_and_communication_limits_are_explicit() {
    let fixture = Fixture::start();
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().subsec_nanos();
    let pid_path = std::env::temp_dir().join(format!("relay-sleeper-pid-{}-{nanos}", std::process::id()));
    let sleeper_script = format!("echo $$ > '{}'; exec sleep 30", pid_path.display());
    let probe = r#"if [ -n "$AGENT_RELAY_WORKER_TOKEN" ]; then echo worker-token-set; else echo worker-token-absent; fi; if [ -n "$AGENT_RELAY_TOKEN" ]; then echo owner-token-set; else echo owner-token-absent; fi; if [ -n "$AGENT_RELAY_TEAM_TOKEN" ]; then echo team-token-set; else echo team-token-absent; fi"#;
    let agents = json!({
        "roles": {"worker": {"description": "Worker", "prompt": "Work."}},
        "agents": [
            {"id": "http-delayed", "type": "http", "url": format!("http://127.0.0.1:{}/agent?key=fixture-url-secret-c4", fixture.port), "env": {"FIXTURE_SECRET": "fixture-env-secret-c4"}, "harness": "web", "provider": "remote", "model": "web-1"},
            {"id": "sleeper", "type": "command", "command": "/bin/sh", "args": ["-c", sleeper_script], "cwd": "/", "communication": "poll"},
            {"id": "token-probe", "type": "command", "command": "/bin/sh", "args": ["-c", probe], "cwd": "/"},
            {"id": "silent-echo", "type": "command", "command": "/bin/echo", "communication": "none", "cwd": "/"},
            {"id": "poll-echo", "type": "command", "command": "/bin/echo", "cwd": "/"}
        ]
    });
    let server = start_server(agents);
    let port = server.port;

    // Effective detail view: local vs HTTP cancellation/communication.
    let (status, http_body, http_detail) = http_json(port, "GET", "/v1/agents/http-delayed", "");
    assert_eq!(status, 200);
    let eff = &http_detail["agent"]["effective"];
    assert_eq!(eff["cancellation"], json!({"mode": "request_only", "canSignalProcess": false, "termination": "request_may_still_run", "confirmationSource": "none", "note": "The remote request may still run; there is no remote cancellation endpoint and termination is never confirmed."}));
    assert_eq!(eff["communication"], json!({"mode": "none", "teamMessaging": false, "livePush": "unknown", "credentials": "none"}));
    assert_eq!(http_detail["agent"]["capabilities"]["cancellation"], "request_only");
    let (status, local_body, local_detail) = http_json(port, "GET", "/v1/agents/sleeper", "");
    assert_eq!(status, 200);
    let eff = &local_detail["agent"]["effective"];
    assert_eq!(eff["cancellation"], json!({"mode": "process_signal", "canSignalProcess": true, "termination": "reaped", "confirmationSource": "process_reap", "note": "Cancellation is confirmed only after the process group is reaped."}));
    assert_eq!(eff["communication"], json!({"mode": "poll", "teamMessaging": true, "livePush": "unknown", "credentials": "scoped_task"}));
    assert_eq!(local_detail["agent"]["capabilities"]["cancellation"], "process_signal");
    for body in [&http_body, &local_body] {
        for secret in [TOKEN, "fixture-env-secret-c4", "fixture-url-secret-c4", "\"command\":", "\"args\":", "\"env\":", "\"url\":"] {
            assert!(!body.contains(secret), "detail leaked {secret}");
        }
    }
    // Legacy listing stays listing-shaped (no effective view grafted on).
    let (_, _, listed) = http_json(port, "GET", "/v1/agents", "");
    for entry in listed["agents"].as_array().unwrap() {
        assert!(entry.get("effective").is_none(), "{entry}");
    }

    // Local worker sees its scoped task credential, never the owner token.
    let probe_task = submit(port, "token-probe", "probe");
    let done = wait_task(port, probe_task["id"].as_str().unwrap(), "completed");
    let output = done["output"].as_str().unwrap_or("");
    assert!(["worker-token-set", "owner-token-absent", "team-token-absent"].iter().all(|m| output.contains(m)), "{done}");
    assert!(!output.contains(TOKEN), "{done}");

    // HTTP: cancel is request_only and unconfirmed; the late reply is dropped.
    let delayed = submit(port, "http-delayed", "delayed-connectivity-input");
    let delayed_id = delayed["id"].as_str().unwrap().to_owned();
    wait_until(|| fixture.captured.lock().unwrap().len() >= 1, "fixture to receive the request");
    assert_eq!(wait_task(port, &delayed_id, "running")["status"], "running");
    let (status, _, cancelled) = http_json(port, "DELETE", &format!("/v1/tasks/{delayed_id}"), "");
    assert_eq!(status, 200, "{cancelled}");
    assert_eq!(json!([cancelled["status"], cancelled["cancellation"], cancelled["cancellationConfirmed"], cancelled["remoteRequestMayStillRun"], cancelled["cancelledBy"]]), json!(["cancelled", "request_only", false, true, delayed_id.as_str()]));
    let raw = fixture.captured.lock().unwrap()[0].clone();
    assert!(raw.contains("delayed-connectivity-input"), "{raw}");
    for marker in [TOKEN, "fixture-env-secret-c4", "AGENT_RELAY_WORKER_TOKEN", "AGENT_RELAY_TOKEN"] {
        assert!(!raw.contains(marker), "{marker} leaked into HTTP request: {raw}");
    }
    fixture.release();
    // A fresh HTTP request succeeds, proving the fixture answered the late one.
    let second = submit(port, "http-delayed", "second-input");
    let second_done = wait_task(port, second["id"].as_str().unwrap(), "completed");
    assert_eq!(second_done["output"], OUTPUT);
    let late = get_task(port, &delayed_id);
    assert_eq!(json!([late["status"], late["cancellationConfirmed"], late["remoteRequestMayStillRun"]]), json!(["cancelled", false, true]), "{late}");
    assert!(!late["output"].as_str().unwrap_or("").contains(OUTPUT), "{late}");

    // Local process-signal: confirmed only after the process group is reaped.
    let sleeper = submit(port, "sleeper", "sleepy");
    let sleeper_id = sleeper["id"].as_str().unwrap().to_owned();
    assert_eq!(wait_task(port, &sleeper_id, "running")["status"], "running");
    wait_until(|| fs::read_to_string(&pid_path).map(|t| t.trim().parse::<u32>().is_ok()).unwrap_or(false), "sleeper pid file");
    let pid: u32 = fs::read_to_string(&pid_path).unwrap().trim().parse().unwrap();
    assert!(alive(pid), "sleeper pid {pid} not alive before cancel");
    let (status, _, cancelled) = http_json(port, "DELETE", &format!("/v1/tasks/{sleeper_id}"), "");
    assert_eq!(status, 200, "{cancelled}");
    assert_eq!(json!([cancelled["cancellation"], cancelled["cancellationConfirmed"]]), json!(["process_signal", false]));
    assert_ne!(cancelled["remoteRequestMayStillRun"], Value::Bool(true));
    wait_until(|| get_task(port, &sleeper_id)["cancellationConfirmed"] == true, "local cancellation to be confirmed");
    let settled = get_task(port, &sleeper_id);
    assert_eq!(settled["status"], "cancelled");
    assert!(!alive(pid), "sleeper pid {pid} still alive after reap");

    // Team view surfaces degraded communication before dispatch, on create
    // and on GET alike.
    let body = json!({"objective": "limits", "participants": [
        {"id": "quiet", "agentId": "silent-echo", "role": "worker"},
        {"id": "chatty", "agentId": "poll-echo", "role": "worker"},
        {"id": "remote", "agentId": "http-delayed", "role": "worker"}
    ]}).to_string();
    let (status, _, created) = http_json(port, "POST", "/v1/teams", &body);
    assert_eq!(status, 201, "{created}");
    let team_id = created["team"]["id"].as_str().unwrap().to_owned();
    let (_, _, fetched) = http_json(port, "GET", &format!("/v1/teams/{team_id}"), "");
    for team in [&created["team"], &fetched["team"]] {
        let part = |id: &str| team["participants"].as_array().unwrap().iter().find(|p| p["id"] == id).unwrap_or_else(|| panic!("{id} missing in {team}")).clone();
        let quiet = part("quiet");
        assert_eq!(json!([quiet["communication"], quiet["communicationDegraded"]]), json!(["none", true]));
        assert_eq!(quiet["communicationCapabilities"], json!({"mode": "none", "teamMessaging": false, "livePush": "unknown", "credentials": "scoped_task"}));
        let chatty = part("chatty");
        assert_eq!(json!([chatty["communication"], chatty["communicationDegraded"], chatty["communicationCapabilities"]["teamMessaging"], chatty["communicationCapabilities"]["credentials"]]), json!(["poll", false, true, "scoped_task"]));
        let remote = part("remote");
        assert_eq!(json!([remote["communication"], remote["communicationDegraded"]]), json!(["none", true]));
        assert_eq!(remote["communicationCapabilities"], json!({"mode": "none", "teamMessaging": false, "livePush": "unknown", "credentials": "none"}));
        let mut warned: Vec<&str> = team["warnings"].as_array().unwrap().iter().map(|w| w["participantId"].as_str().unwrap()).collect();
        warned.sort_unstable();
        assert_eq!(warned, ["quiet", "remote"]);
    }
    let _ = fs::remove_file(&pid_path);
}
