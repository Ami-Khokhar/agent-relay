mod ending;

use serde_json::{json, Value};
use std::{fs, io::{Read, Write}, net::TcpListener, os::unix::fs::PermissionsExt, path::{Path, PathBuf}, process::{Child, Command, Stdio}, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};
const TOKEN: &str = "diagnose-test-token-862";
const BIN: &str = env!("CARGO_BIN_EXE_agent-relay");
struct Server { child: Child, dir: PathBuf, port: u16 }
impl Drop for Server {
    fn drop(&mut self) { ending::end(&mut self.child, &self.dir); }
}
fn try_http(port: u16, method: &str, path: &str, token: Option<&str>, body: &str) -> Option<(u16, String)> {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let auth = token.map_or_else(String::new, |t| format!("Authorization: Bearer {t}\r\n"));
    stream.write_all(format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).ok()?;
    let (mut bytes, mut buf) = (Vec::new(), [0u8; 8192]);
    loop { match stream.read(&mut buf) { Ok(0) | Err(_) => break, Ok(n) => bytes.extend_from_slice(&buf[..n]) } }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let (head, rest) = text.split_once("\r\n\r\n")?;
    Some((head.split_whitespace().nth(1)?.parse().ok()?, rest.to_owned()))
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
fn make_dir() -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().subsec_nanos();
    let dir = std::env::temp_dir().join(format!("relay-diagnose-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::canonicalize(&dir).unwrap()
}
fn start(dir: &Path, registry_text: &str) -> Server {
    let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    fs::create_dir_all(dir.join("state")).unwrap();
    let agents = dir.join("agents.json");
    fs::write(&agents, registry_text).unwrap();
    let log = dir.join("server.log");
    let log_file = fs::OpenOptions::new().create(true).write(true).truncate(true).open(&log).unwrap();
    let mut child = Command::new(BIN).arg("serve")
        .env("AGENT_RELAY_AGENTS_FILE", &agents).env("AGENT_RELAY_STATE_DIR", dir.join("state"))
        .env("AGENT_RELAY_TOKEN", TOKEN).env("AGENT_RELAY_TOKEN_FILE", dir.join("token"))
        .env("AGENT_RELAY_PORT", port.to_string()).env("AGENT_RELAY_HOST", "127.0.0.1")
        .env("AGENT_RELAY_PREFERENCES_FILE", dir.join("preferences.json"))
        .env("AGENT_RELAY_READINESS_TTL_MS", "300000").env("XDG_STATE_HOME", dir.join("xdg")).env("HOME", &dir)
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN").env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .stdout(Stdio::from(log_file.try_clone().unwrap())).stderr(Stdio::from(log_file)).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("server exited {status}: {}", fs::read_to_string(&log).unwrap_or_default());
        }
        if matches!(try_http(port, "GET", "/healthz", None, ""), Some((200, _))) { break }
        assert!(Instant::now() < deadline, "server did not answer /healthz");
        std::thread::sleep(Duration::from_millis(50));
    }
    Server { child, dir: dir.to_owned(), port }
}
fn cli(dir: &Path, bin: &str, url: &str, token: Option<&str>, args: &[&str]) -> (bool, String) {
    let mut cmd = Command::new(bin);
    cmd.arg("diagnose").args(args).env("AGENT_RELAY_URL", url).env("HOME", dir)
        .env("AGENT_RELAY_TOKEN_FILE", dir.join("absent-token"))
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN").env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .env_remove("AGENT_RELAY_TOKEN").env_remove("A2A_RELAY_TOKEN").env_remove("A2A_RELAY_URL");
    if let Some(t) = token { cmd.env("AGENT_RELAY_TOKEN", t); }
    let out = cmd.output().unwrap();
    (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned())
}
fn cli_json(dir: &Path, bin: &str, url: &str, token: Option<&str>, args: &[&str]) -> Value {
    let (ok, text) = cli(dir, bin, url, token, args);
    assert!(ok, "diagnose exited nonzero: {text}");
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("diagnose JSON: {e}: {text}"))
}
fn mcp(dir: &Path, url: &str, calls: &[Value]) -> Vec<Value> {
    let mut child = Command::new(BIN).arg("mcp")
        .env("AGENT_RELAY_URL", url).env("AGENT_RELAY_TOKEN", TOKEN).env("HOME", dir)
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN").env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut lines = vec![
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}).to_string(),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}).to_string(),
    ];
    for (i, call) in calls.iter().enumerate() {
        lines.push(json!({"jsonrpc":"2.0","id":10 + i,"method":"tools/call","params":call}).to_string());
    }
    child.stdin.take().unwrap().write_all((lines.join("\n") + "\n").as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}
fn scrub_readiness(v: &mut Value) {
    if let Some(map) = v["layers"]["worker"]["readiness"].as_object_mut() {
        map.remove("observedAt");
        map.remove("expiresAt");
    }
}
fn assert_diag(v: &Value, reason: &str, owner: bool, retry: bool) {
    let d = &v["diagnosis"];
    assert_eq!(
        (d["reason"].as_str().unwrap(), d["ownerInputRequired"].as_bool().unwrap(), d["retrySafe"].as_bool().unwrap(), v["ok"].as_bool().unwrap()),
        (reason, owner, retry, reason == "ok"),
        "{v}"
    );
}
fn counts(port: u16) -> (u64, u64) {
    let (_, _, status) = http_json(port, "GET", "/v1/status", Some(TOKEN), "");
    (status["active"].as_u64().unwrap(), status["queued"].as_u64().unwrap())
}

#[test]
fn diagnostics_report_separates_caller_daemon_and_worker() {
    let dir = make_dir();
    let pi_log = dir.join("pi.log");
    let pi = dir.join("pi.sh");
    let pi_body = |snippet: &str| format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n{snippet}\n", pi_log.display());
    write_script(&pi, &pi_body("printf '%s' '{\"status\":\"not_ready\",\"provider\":\"fake\",\"reason\":\"credentials_not_configured\"}'; exit 1"));
    let fixture = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/diagnose_registry.json")).unwrap();
    let registry = fixture.replace("FAKE_PI_SCRIPT", pi.to_str().unwrap());
    let server = start(&dir, &registry);
    let port = server.port;
    let url = format!("http://127.0.0.1:{port}");
    assert_eq!(counts(port), (0, 0));

    let plain = cli_json(&dir, BIN, &url, Some(TOKEN), &["--json"]);
    assert_diag(&plain, "ok", false, true);
    assert!(plain["layers"]["worker"].is_null(), "{plain}");
    assert_eq!(plain["layers"]["caller"]["reason"], "ok");
    assert_eq!(plain["layers"]["daemon"]["healthy"], true);

    let locked = rusqlite::Connection::open(dir.join("state/intake-queue.sqlite3")).unwrap();
    locked.execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE").unwrap();
    assert_diag(&cli_json(&dir, BIN, &url, Some(TOKEN), &["--json"]), "ok", false, true);
    drop(locked);

    let echo_args = ["--agent", "echo", "--json"];
    let echo = cli_json(&dir, BIN, &url, Some(TOKEN), &echo_args);
    assert_diag(&echo, "ok", false, true);
    assert_eq!(echo["layers"]["worker"]["capabilities"], json!({"readOnly":false,"resume":false,"steer":false,"teamMessaging":true}));
    assert!(echo["layers"]["worker"]["required"].is_null());
    let (ok, human) = cli(&dir, BIN, &url, Some(TOKEN), &["--agent", "echo"]);
    assert!(ok && human.contains("diagnosis: reason=ok") && human.contains("worker: agentId=echo"), "{human}");

    let replies = mcp(&dir, &url, &[
        json!({"name":"get_relay_status","arguments":{}}),
        json!({"name":"get_relay_status","arguments":{"agentId":"echo"}}),
    ]);
    assert!(!replies.is_empty(), "no MCP replies");
    let by_id: std::collections::HashMap<i64, Value> = replies.iter().filter_map(|r| r["id"].as_i64().map(|id| (id, r.clone()))).collect();
    assert!(by_id.contains_key(&2), "MCP replies: {replies:?}");
    let tools = by_id[&2]["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    let unique: std::collections::HashSet<_> = names.iter().copied().collect();
    assert_eq!(unique.len(), names.len(), "duplicate tool names: {names:?}");
    for name in ["get_relay_status", "get_task", "delegate", "preview_task", "inspect_output", "read_output_page"] {
        assert!(unique.contains(name), "missing {name}: {names:?}");
    }
    assert!(!names.contains(&"diagnose"), "{names:?}");
    let schema = tools.iter().find(|t| t["name"] == "get_relay_status").unwrap()["inputSchema"]["properties"].clone();
    assert!(schema["agentId"].is_object() && schema["require"].is_object() && schema["check"].is_object(), "{schema}");
    let default = &by_id[&10]["result"];
    let none = json!({"count":0,"items":[]});
    let expected = json!({"active":0,"durableQueued":0,"intakeAmbiguous":0,"queued":0,"needsYou":none,"stuck":none,"running":none,"done":none,"decided":none});
    assert_eq!(default["structuredContent"], expected);
    assert_eq!(default["content"][0]["text"], expected.to_string());
    let mut mcp_echo = by_id[&11]["result"]["structuredContent"].clone();
    let mut cli_echo = echo.clone();
    scrub_readiness(&mut mcp_echo);
    scrub_readiness(&mut cli_echo);
    assert_eq!(mcp_echo, cli_echo);

    assert_diag(&cli_json(&dir, BIN, &url, Some(TOKEN), &["--agent", "missing", "--json"]), "worker_missing_executable", true, true);
    assert_diag(&cli_json(&dir, BIN, &url, Some(TOKEN), &["--agent", "badcwd", "--json"]), "worker_invalid_cwd", true, true);
    assert_diag(&cli_json(&dir, BIN, &url, Some(TOKEN), &["--agent", "echo", "--require", "readOnly", "--json"]), "worker_capability_unsupported", false, false);
    let web = cli_json(&dir, BIN, &url, Some(TOKEN), &["--agent", "web", "--require", "resume", "--json"]);
    assert_diag(&web, "worker_capability_unsupported", false, false);
    assert!(!web.to_string().contains("planted-diagnose-secret"), "{web}");
    assert_diag(&cli_json(&dir, BIN, &url, Some(TOKEN), &["--agent", "web", "--json"]), "worker_unknown", false, true);
    let unknown = cli_json(&dir, BIN, &url, Some(TOKEN), &["--agent", "nope", "--json"]);
    assert_diag(&unknown, "worker_unknown_agent", true, false);
    let next = unknown["diagnosis"]["nextAction"].as_str().unwrap();
    assert!(next.contains("\"nope\"") && next.contains("echo"), "{next}");

    let unknown_auth = cli_json(&dir, BIN, &url, Some(TOKEN), &["--agent", "pi", "--json"]);
    assert_diag(&unknown_auth, "worker_auth_unknown", false, true);
    assert!(!pi_log.exists(), "detail must not run the auth check");
    let (ok, checked_text) = cli(&dir, BIN, &url, Some(TOKEN), &["--agent", "pi", "--check", "--json"]);
    assert!(ok);
    let checked: Value = serde_json::from_str(&checked_text).unwrap();
    assert_diag(&checked, "worker_sign_in_required", true, true);
    assert!(checked["diagnosis"]["nextAction"].as_str().unwrap().contains("pi auth login"), "{checked}");
    for secret in ["planted-arg-secret-862", "planted-env-secret-862", TOKEN] {
        assert!(!checked_text.contains(secret), "{secret}");
    }
    let log = fs::read_to_string(&pi_log).unwrap();
    assert!(log.contains("auth check") && log.contains("--no-refresh"), "{log}");
    assert!(!log.contains("--credentials") && !log.contains("planted-arg-secret-862"), "{log}");
    assert!(log.lines().all(|l| l.starts_with("auth check")), "{log}");

    write_script(&pi, &pi_body("printf '%s' '{\"status\":\"ready\",\"provider\":\"fake\",\"authType\":\"api-key\"}'; exit 0"));
    let ready = cli_json(&dir, BIN, &url, Some(TOKEN), &["--agent", "pi", "--check", "--json"]);
    assert_diag(&ready, "ok", false, true);
    assert_eq!(ready["layers"]["worker"]["readiness"]["authentication"], "ready");

    let closed = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let closed_port = closed.local_addr().unwrap().port();
    drop(closed);
    let unreachable = cli_json(&dir, BIN, &format!("http://127.0.0.1:{closed_port}"), Some(TOKEN), &["--agent", "echo", "--json"]);
    assert_diag(&unreachable, "caller_cannot_reach_relay", false, true);
    assert_eq!(unreachable["layers"]["caller"]["reachable"], false);
    assert_eq!(unreachable["layers"]["caller"]["reason"], "connection_refused");
    assert!(unreachable["layers"]["daemon"]["healthy"].is_null(), "{unreachable}");
    assert_eq!(unreachable["layers"]["daemon"]["reason"], "unknown");
    assert_eq!(try_http(port, "GET", "/healthz", None, "").map(|r| r.0), Some(200));

    let (ok, wrong_text) = cli(&dir, BIN, &url, Some("wrong-token-secret-862"), &["--agent", "echo", "--json"]);
    assert!(ok);
    let wrong: Value = serde_json::from_str(&wrong_text).unwrap();
    assert_diag(&wrong, "caller_auth_invalid", true, true);
    assert_eq!(wrong["layers"]["caller"]["reachable"], true);
    assert_eq!(wrong["layers"]["daemon"]["healthy"], true);
    assert!(!wrong_text.contains("wrong-token-secret-862") && !wrong_text.contains(TOKEN), "{wrong_text}");

    assert_diag(&cli_json(&dir, BIN, &url, None, &["--json"]), "caller_token_unavailable", true, true);
    let bad_url = cli_json(&dir, BIN, "http://example.com:43124", Some(TOKEN), &["--json"]);
    assert_diag(&bad_url, "caller_invalid_url", true, false);
    assert!(bad_url["layers"]["caller"]["endpoint"].is_null(), "{bad_url}");

    let root = dir.join("checkout");
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::create_dir_all(root.join("rust/relay")).unwrap();
    fs::write(root.join("rust/relay/Cargo.toml"), "[package]\nversion = \"9.9.9\"\n").unwrap();
    let copied = root.join("bin/agent-relay");
    fs::copy(BIN, &copied).unwrap();
    let stale = cli_json(&dir, copied.to_str().unwrap(), &url, Some(TOKEN), &["--agent", "echo", "--json"]);
    assert_diag(&stale, "mcp_stale", false, true);
    assert_eq!(stale["layers"]["daemon"]["mcpRestartRequired"], true);
    assert_eq!(stale["layers"]["daemon"]["installedVersion"], "9.9.9");
    assert!(stale["diagnosis"]["nextAction"].as_str().unwrap().contains("Reconnect"), "{stale}");

    assert_eq!(counts(port), (0, 0), "diagnostics created work");
}
