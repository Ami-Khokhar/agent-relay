mod ending;

use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TOKEN: &str = "identity-test-token-858";

struct Server {
    child: Child,
    dir: PathBuf,
    port: u16,
    log: PathBuf,
}
impl Drop for Server {
    fn drop(&mut self) {
        ending::end(&mut self.child, &self.dir);
    }
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)).unwrap()
}
fn fixture(name: &str) -> Value {
    serde_json::from_slice(&fixture_bytes(name)).unwrap()
}

fn decode_chunked(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    loop {
        let Some(end) = rest.find("\r\n") else { break };
        let Ok(size) = usize::from_str_radix(rest[..end].trim().split(';').next().unwrap_or(""), 16) else { break };
        if size == 0 { break }
        let start = end + 2;
        let Some(chunk) = rest.get(start..start + size) else { break };
        out.push_str(chunk);
        rest = rest.get(start + size + 2..).unwrap_or("");
    }
    out
}

fn try_http(port: u16, method: &str, path: &str, token: Option<&str>, body: &str) -> Option<(u16, String)> {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let auth = token.map_or_else(String::new, |t| format!("Authorization: Bearer {t}\r\n"));
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).ok()?;
    let mut bytes = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => bytes.extend_from_slice(&buf[..n]),
        }
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let (head, rest) = text.split_once("\r\n\r\n")?;
    let status: u16 = head.split_whitespace().nth(1)?.parse().ok()?;
    let body = if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        decode_chunked(rest)
    } else {
        rest.to_owned()
    };
    Some((status, body))
}

fn http(port: u16, method: &str, path: &str, token: Option<&str>, body: &str) -> (u16, String) {
    try_http(port, method, path, token, body).unwrap_or_else(|| panic!("no response for {method} {path}"))
}
fn http_json(port: u16, method: &str, path: &str, token: Option<&str>, body: &str) -> (u16, String, Value) {
    let (status, text) = http(port, method, path, token, body);
    let value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("invalid JSON for {method} {path}: {e}: {text}"));
    (status, text, value)
}

fn start() -> Server {
    let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().subsec_nanos();
    let dir = std::env::temp_dir().join(format!("relay-agent-identity-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    // SQLite NOFOLLOW refuses a path through the symlinked macOS temp root.
    let dir = fs::canonicalize(&dir).unwrap();
    fs::create_dir_all(dir.join("state")).unwrap();
    let agents = dir.join("agents.json");
    fs::write(&agents, fixture_bytes("agent_connectivity.json")).unwrap();
    let log = dir.join("server.log");
    let log_file = fs::OpenOptions::new().create(true).write(true).truncate(true).open(&log).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_agent-relay"))
        .arg("serve")
        .env("HOME", &dir)
        .env("AGENT_RELAY_AGENTS_FILE", &agents)
        .env("AGENT_RELAY_STATE_DIR", dir.join("state"))
        .env("AGENT_RELAY_TOKEN", TOKEN)
        .env("AGENT_RELAY_TOKEN_FILE", dir.join("token"))
        .env("AGENT_RELAY_PORT", port.to_string())
        .env("AGENT_RELAY_HOST", "127.0.0.1")
        .env("AGENT_RELAY_PREFERENCES_FILE", dir.join("preferences.json"))
        .env("AGENT_RELAY_MAX_COMMAND_INPUT_BYTES", "65536")
        .env_remove("AGENT_RELAY_WORKER_TOKEN")
        .env_remove("AGENT_RELAY_TEAM_TOKEN")
        .env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .env_remove("A2A_RELAY_WORKER_TOKEN")
        .env_remove("A2A_RELAY_TEAM_TOKEN")
        .env_remove("A2A_RELAY_PARENT_TASK_ID")
        .stdout(Stdio::from(log_file.try_clone().unwrap()))
        .stderr(Stdio::from(log_file))
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            let text = fs::read_to_string(&log).unwrap_or_default();
            let _ = fs::remove_dir_all(&dir);
            panic!("server exited {status}: {text}");
        }
        if matches!(try_http(port, "GET", "/healthz", None, ""), Some((200, _))) {
            break;
        }
        assert!(Instant::now() < deadline, "server did not answer /healthz");
        std::thread::sleep(Duration::from_millis(50));
    }
    Server { child, dir, port, log }
}

fn assert_no_secret_material(body: &str, secrets: &[String]) {
    for secret in secrets {
        assert!(!body.contains(secret.as_str()), "secret leaked: {secret}");
    }
    for key in ["\"command\":", "\"args\":", "\"env\":", "\"url\":"] {
        assert!(!body.contains(key), "key leaked: {key}");
    }
}

fn find_agent<'a>(agents: &'a [Value], id: &str) -> &'a Value {
    agents.iter().find(|a| a["id"] == id).unwrap_or_else(|| panic!("agent {id} missing"))
}

#[test]
fn agent_identity_and_detail_route_match_fixtures() {
    let registry = fixture("agent_connectivity.json");
    let expected = fixture("agent_connectivity_expected.json");
    let mut secrets = Vec::new();
    for agent in registry["agents"].as_array().unwrap() {
        if let Some(env) = agent["env"].as_object() {
            secrets.extend(env.values().filter_map(Value::as_str).map(str::to_owned));
        }
        if let Some(args) = agent["args"].as_array() {
            secrets.extend(args.iter().filter_map(Value::as_str).map(str::to_owned));
        }
        if let Some(url) = agent["url"].as_str() {
            secrets.push(url.to_owned());
            if let Some(query) = url.split("key=").nth(1) {
                secrets.push(query.to_owned());
            }
        }
    }
    assert!(!secrets.is_empty());
    let server = start();
    let port = server.port;
    let _ = &server.log;

    let (status, body, listed) = http_json(port, "GET", "/v1/agents", Some(TOKEN), "");
    assert_eq!(status, 200);
    assert_no_secret_material(&body, &secrets);
    let agents = listed["agents"].as_array().unwrap();
    assert_eq!(agents.len(), 6);

    let pi = find_agent(agents, "pi-coder");
    let opencode = find_agent(agents, "opencode-coder");
    assert_ne!(pi["id"], opencode["id"]);
    assert_eq!(pi["harness"], "pi");
    assert_eq!(pi["provider"], "local");
    assert_eq!(opencode["harness"], "opencode");
    assert_eq!(opencode["provider"], "local");
    assert_eq!(pi["model"], opencode["model"]);

    let fast = find_agent(agents, "pi-fast");
    let deep = find_agent(agents, "pi-deep");
    assert_ne!(fast["id"], deep["id"]);
    assert_eq!(fast["harness"], deep["harness"]);
    assert_eq!(fast["provider"], deep["provider"]);
    assert_ne!(fast["model"], deep["model"]);

    let legacy = find_agent(agents, "legacy-reviewer");
    assert!(legacy.get("harness").is_none());
    assert!(legacy.get("provider").is_none());
    assert_eq!(legacy["roles"], json!(["reviewer"]));
    assert_eq!(legacy["readOnly"], "supported");
    assert_eq!(legacy["launchability"]["status"], "launchable");
    assert_eq!(legacy["capabilities"]["cancellation"], "process_signal");

    let (status, _, tagged) = http_json(port, "GET", "/v1/agents?tag=legacy", Some(TOKEN), "");
    assert_eq!(status, 200);
    let tagged_ids: Vec<&str> = tagged["agents"].as_array().unwrap().iter().filter_map(|a| a["id"].as_str()).collect();
    assert_eq!(tagged_ids, ["legacy-reviewer"]);

    for want in expected["agents"].as_array().unwrap() {
        let id = want["id"].as_str().unwrap();
        let (status, body, detail) = http_json(port, "GET", &format!("/v1/agents/{id}"), Some(TOKEN), "");
        assert_eq!(status, 200, "{id}");
        assert_no_secret_material(&body, &secrets);
        let agent = &detail["agent"];
        assert_eq!(agent["id"], id);
        assert_eq!(agent["identity"], want["identity"], "{id} identity");
        assert_eq!(agent["effective"]["identity"], want["identity"], "{id} effective identity");
        for (key, value) in want["effective"].as_object().unwrap() {
            assert_eq!(&agent["effective"][key], value, "{id} effective.{key}");
        }
        assert_eq!(agent["effective"]["cancellation"]["mode"], agent["capabilities"]["cancellation"], "{id} cancellation");
        assert_eq!(agent["effective"]["communication"]["mode"], agent["effective"]["policy"]["communication"], "{id} communication mode");
        assert_eq!(agent["effective"]["communication"]["teamMessaging"], agent["effective"]["policy"]["teamMessaging"], "{id} teamMessaging");
        assert_eq!(agent["effective"]["communication"]["livePush"], "unknown", "{id} livePush");
        assert_eq!(agent["launchability"], agent["effective"]["launchability"], "{id} launchability");
        assert_eq!(agent["readOnly"], agent["effective"]["policy"]["readOnly"], "{id} readOnly");
        assert_eq!(agent["adapter"], agent["effective"]["adapter"], "{id} adapter");
        assert_eq!(detail["revision"], listed["revision"], "{id} revision");
    }

    let (status, _, value) = http_json(port, "GET", "/v1/agents/nope", Some(TOKEN), "");
    assert_eq!(status, 404);
    assert_eq!(value["error"], "unknown_agent");
    let message = value["message"].as_str().unwrap();
    assert!(message.contains("\"nope\"") && message.contains("pi-coder"), "{message}");

    let (status, _, value) = http_json(port, "GET", "/v1/agents/pi-coder/extra", Some(TOKEN), "");
    assert_eq!(status, 404);
    assert_eq!(value, json!({"error":"not_found"}));

    let (status, _, value) = http_json(port, "POST", "/v1/agents/pi-coder", Some(TOKEN), "{}");
    assert_eq!(status, 405);
    assert_eq!(value, json!({"error":"method_not_allowed"}));

    let (status, _, value) = http_json(port, "GET", "/v1/agents/pi-coder", None, "");
    assert_eq!(status, 401);
    assert_eq!(value, json!({"error":"unauthorized"}));
}
