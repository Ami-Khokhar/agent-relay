use serde_json::{json, Value};
use std::{fs, io::{Read, Write}, net::TcpListener, os::unix::fs::PermissionsExt, path::{Path, PathBuf}, process::{Child, Command, Stdio}, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};
const TOKEN: &str = "readiness-test-token-860";
struct Server { child: Child, dir: PathBuf, port: u16 }
impl Drop for Server {
    fn drop(&mut self) { let _ = self.child.kill(); let _ = self.child.wait(); let _ = fs::remove_dir_all(&self.dir); }
}
fn try_http(port: u16, method: &str, path: &str, token: Option<&str>, body: &str) -> Option<(u16, String)> {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let auth = token.map_or_else(String::new, |t| format!("Authorization: Bearer {t}\r\n"));
    let request = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    stream.write_all(request.as_bytes()).ok()?;
    let (mut bytes, mut buf) = (Vec::new(), [0u8; 8192]);
    loop { match stream.read(&mut buf) { Ok(0) | Err(_) => break, Ok(n) => bytes.extend_from_slice(&buf[..n]) } }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let (head, rest) = text.split_once("\r\n\r\n")?;
    let body = rest.to_owned();
    Some((head.split_whitespace().nth(1)?.parse().ok()?, body))
}
fn http_json(port: u16, method: &str, path: &str, token: Option<&str>, body: &str) -> (u16, String, Value) {
    let (status, text) = try_http(port, method, path, token, body).unwrap_or_else(|| panic!("no response for {method} {path}"));
    let value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("invalid JSON for {method} {path}: {e}: {text}"));
    (status, text, value)
}
fn write_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
fn registry(dir: &Path, script: &Path, pi: &Path) -> Value {
    let s = |p: &Path| p.to_str().unwrap().to_owned();
    json!({"agents":[
        {"id":"missing","type":"command","command":dir.join("no-such-binary"),"cwd":dir},
        {"id":"badcwd","type":"command","command":"/bin/echo","cwd":dir.join("no-such-dir")},
        {"id":"web","type":"http","url":"http://127.0.0.1:9/agent?key=planted-readiness-secret","harness":"web","provider":"remote","model":"web-1"},
        {"id":"script","type":"command","command":s(script),"cwd":dir},
        {"id":"pi","type":"command","command":s(pi),"cwd":dir,"harness":"pi","provider":"fake-provider","model":"fake-model"}]})
}
fn make_dir() -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().subsec_nanos();
    let dir = std::env::temp_dir().join(format!("relay-readiness-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::canonicalize(&dir).unwrap()
}
fn start(dir: PathBuf, agents_body: &Value) -> Server {
    let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    fs::create_dir_all(dir.join("state")).unwrap();
    let agents = dir.join("agents.json");
    fs::write(&agents, agents_body.to_string()).unwrap();
    let log = dir.join("server.log");
    let log_file = fs::OpenOptions::new().create(true).write(true).truncate(true).open(&log).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_agent-relay")).arg("serve")
        .env("AGENT_RELAY_AGENTS_FILE", &agents).env("AGENT_RELAY_STATE_DIR", dir.join("state"))
        .env("AGENT_RELAY_TOKEN", TOKEN).env("AGENT_RELAY_TOKEN_FILE", dir.join("token"))
        .env("AGENT_RELAY_PORT", port.to_string()).env("AGENT_RELAY_HOST", "127.0.0.1")
        .env("AGENT_RELAY_PREFERENCES_FILE", dir.join("preferences.json"))
        .env("AGENT_RELAY_MAX_ACTIVE", "1").env("AGENT_RELAY_READINESS_TTL_MS", "30000").env("XDG_STATE_HOME", dir.join("xdg")).env("HOME", &dir)
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN").env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .stdout(Stdio::from(log_file.try_clone().unwrap())).stderr(Stdio::from(log_file)).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            let text = fs::read_to_string(&log).unwrap_or_default();
            let _ = fs::remove_dir_all(&dir);
            panic!("server exited {status}: {text}");
        }
        if matches!(try_http(port, "GET", "/healthz", None, ""), Some((200, _))) { break }
        assert!(Instant::now() < deadline, "server did not answer /healthz");
        std::thread::sleep(Duration::from_millis(50));
    }
    Server { child, dir, port }
}
fn detail(port: u16, id: &str) -> Value {
    let (status, text, value) = http_json(port, "GET", &format!("/v1/agents/{id}"), Some(TOKEN), "");
    assert_eq!(status, 200, "{id}: {text}");
    value["agent"]["readiness"].clone()
}
fn assert_readiness(value: &Value, status: &str, reason: &str, source: &str, auth: &str) {
    assert_eq!((value["status"].as_str().unwrap(), value["reason"].as_str().unwrap(), value["source"].as_str().unwrap(), value["authentication"].as_str().unwrap()), (status, reason, source, auth), "{value}");
}
fn run_task(port: u16, agent: &str, input: &str, request_id: &str) -> Value {
    let body = json!({"agentId":agent,"input":input,"requestId":request_id,"waitMs":8000}).to_string();
    let (status, text, task) = http_json(port, "POST", "/v1/tasks", Some(TOKEN), &body);
    assert_eq!(status, 200, "{text}");
    task
}
fn wait_terminal(port: u16, id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (_, _, task) = http_json(port, "GET", &format!("/v1/tasks/{id}"), Some(TOKEN), "");
        if !matches!(task["status"].as_str(), Some("queued" | "running")) { return task }
        assert!(Instant::now() < deadline, "task {id} did not finish");
        std::thread::sleep(Duration::from_millis(50));
    }
}
#[test]
fn readiness_reports_recent_evidence_and_explicit_pi_check() {
    let dir = make_dir();
    let script_log = dir.join("script.log");
    let pi_log = dir.join("pi.log");
    let script = dir.join("script.sh");
    let pi = dir.join("pi.sh");
    write_script(&script, &format!("#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{}'\ncase \"$1\" in\n*fail*) echo bad >&2; exit 1;;\n*sleep*) sleep 2; echo slept;;\n*) echo ok;;\nesac\n", script_log.display()));
    let pi_body = |snippet: &str| format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n{snippet}\n", pi_log.display());
    write_script(&pi, &pi_body("printf '%s' '{\"status\":\"not_ready\",\"provider\":\"fake\",\"reason\":\"credentials_not_configured\"}'; exit 1"));
    let server = start(dir.clone(), &registry(&dir, &script, &pi));
    let port = server.port;
    let agents_file = dir.join("agents.json");

    let (status, body, listed) = http_json(port, "GET", "/v1/agents", Some(TOKEN), "");
    assert_eq!(status, 200);
    assert!(listed["agents"].as_array().unwrap().iter().all(|a| a.get("readiness").is_none()), "listing gained readiness: {body}");

    let missing = detail(port, "missing");
    assert_readiness(&missing, "unavailable", "worker_command_unavailable", "local_check", "unknown");
    assert!(missing["observedAt"].as_str().is_some_and(|s| s.ends_with('Z') && s.contains('.')));
    assert!(!missing.to_string().contains("no-such-binary"));
    assert_readiness(&detail(port, "badcwd"), "unavailable", "worker_cwd_unavailable", "local_check", "unknown");
    let web = detail(port, "web");
    assert_readiness(&web, "unknown", "http_not_probed", "configuration", "unknown");
    assert!(web["observedAt"].is_null() && web["expiresAt"].is_null());
    assert_readiness(&detail(port, "script"), "ready", "command_available", "local_check", "unknown");

    let failed = run_task(port, "script", "fail", "readiness-fail-1");
    assert_eq!(failed["status"], "failed", "{failed}");
    assert_readiness(&detail(port, "script"), "unknown", "last_execution_failed", "execution", "unknown");
    let ok = run_task(port, "script", "ok", "readiness-ok-1");
    assert_eq!(ok["status"], "completed", "{ok}");
    assert_readiness(&detail(port, "script"), "ready", "last_execution_completed", "execution", "unknown");

    let before = fs::read_to_string(&script_log).unwrap_or_default();
    let (status, text, checked) = http_json(port, "POST", "/v1/agents/script/check", Some(TOKEN), "{}");
    assert_eq!(status, 200, "{text}");
    assert_eq!(checked["check"], json!({"supported":false,"reason":"auth_check_unsupported"}));
    assert_readiness(&checked["readiness"], "ready", "last_execution_completed", "execution", "unknown");
    assert_eq!(fs::read_to_string(&script_log).unwrap_or_default(), before, "non-Pi check executed the script");
    for (method, path, want) in [("GET", "/v1/agents/script/check", 405), ("POST", "/v1/agents/script", 405), ("POST", "/v1/agents/nope/check", 404)] {
        let (status, _, _) = http_json(port, method, path, Some(TOKEN), "{}");
        assert_eq!(status, want, "{method} {path}");
    }
    let (status, _, _) = http_json(port, "POST", "/v1/agents/script/check", None, "{}");
    assert_eq!(status, 401);
    let (status, _, value) = http_json(port, "POST", "/v1/agents/script/check", Some(TOKEN), "{\"extra\":1}");
    assert_eq!((status, value["error"].clone()), (400, json!("invalid_request")));

    let (status, text, slow) = http_json(port, "POST", "/v1/tasks", Some(TOKEN), &json!({"agentId":"script","input":"sleep","requestId":"readiness-slow-1"}).to_string());
    assert_eq!(status, 202, "{text}");
    assert_readiness(&detail(port, "script"), "busy", "relay_at_capacity", "engine", "unknown");
    assert_eq!(wait_terminal(port, slow["id"].as_str().unwrap())["status"], "completed");
    assert_readiness(&detail(port, "script"), "ready", "last_execution_completed", "execution", "unknown");

    let mut changed = registry(&dir, &script, &pi);
    changed["agents"][3]["command"] = json!(dir.join("no-such-binary"));
    fs::write(&agents_file, changed.to_string()).unwrap();
    let (status, text, _) = http_json(port, "POST", "/v1/admin/reload", Some(TOKEN), "{}");
    assert_eq!(status, 200, "{text}");
    assert_readiness(&detail(port, "script"), "unavailable", "worker_command_unavailable", "local_check", "unknown");
    fs::write(&agents_file, registry(&dir, &script, &pi).to_string()).unwrap();
    let (status, text, _) = http_json(port, "POST", "/v1/admin/reload", Some(TOKEN), "{}");
    assert_eq!(status, 200, "{text}");
    assert_readiness(&detail(port, "script"), "ready", "command_available", "local_check", "unknown");

    assert_readiness(&detail(port, "pi"), "ready", "command_available", "local_check", "unknown");
    assert!(!pi_log.exists(), "detail must not run the Pi check");
    let (status, text, checked) = http_json(port, "POST", "/v1/agents/pi/check", Some(TOKEN), "{}");
    assert_eq!(status, 200, "{text}");
    assert_eq!(checked["check"]["supported"], true);
    assert_readiness(&checked["readiness"], "unavailable", "credentials_not_configured", "auth_check", "sign_in_required");
    assert!(!text.contains("fake-provider") && !text.contains("fake-model"), "check leaked provider config: {text}");
    let pi_args = fs::read_to_string(&pi_log).unwrap();
    assert!(pi_args.contains("auth check --provider fake-provider --model fake-model --json --no-refresh"), "{pi_args}");
    for forbidden in ["--credentials", "--api-key", "--print"] {
        assert!(!pi_args.contains(forbidden), "{forbidden} in {pi_args}");
    }
    assert_readiness(&detail(port, "pi"), "unavailable", "credentials_not_configured", "auth_check", "sign_in_required");

    write_script(&pi, &pi_body("printf '%s' '{\"status\":\"ready\",\"provider\":\"fake\",\"authType\":\"api-key\"}'; exit 0"));
    let (_, _text, checked) = http_json(port, "POST", "/v1/agents/pi/check", Some(TOKEN), "{}");
    assert_readiness(&checked["readiness"], "ready", "auth_ready", "auth_check", "ready");
    assert_eq!(checked["readiness"]["authenticationType"], "api-key");

    write_script(&pi, &pi_body("printf 'garbage'; exit 0"));
    let (_, _, checked) = http_json(port, "POST", "/v1/agents/pi/check", Some(TOKEN), "{}");
    assert_eq!(checked["check"]["supported"], true);
    assert_readiness(&checked["readiness"], "unknown", "auth_check_invalid", "auth_check", "unknown");
    assert_readiness(&detail(port, "pi"), "unknown", "auth_check_invalid", "auth_check", "unknown");
}
