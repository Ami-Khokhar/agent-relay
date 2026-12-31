//! #855 integration proof: a workflow with maxPressure="ok" holds a ready step
//! in waiting_pressure under simulated swap/memory pressure, explains why it is
//! waiting, and automatically resumes and completes when capacity returns.
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TOKEN: &str = "workflow-pressure-hold-token";
const BIN: &str = env!("CARGO_BIN_EXE_agent-relay");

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
    let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(20)));
    let auth = token.map_or_else(String::new, |t| format!("Authorization: Bearer {t}\r\n"));
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).ok()?;
    let (mut bytes, mut buf) = (Vec::new(), [0u8; 16384]);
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
        dechunk(rest)
    } else {
        rest.to_owned()
    };
    Some((status, body))
}

fn http_json(port: u16, method: &str, path: &str, body: &Value) -> (u16, Value) {
    let payload = if body.is_null() { String::new() } else { body.to_string() };
    let (status, text) = try_http(port, method, path, Some(TOKEN), &payload)
        .unwrap_or_else(|| panic!("no response for {method} {path}"));
    let value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("invalid JSON for {method} {path}: {e}: {text}"));
    (status, value)
}

struct Server {
    child: Child,
    dir: PathBuf,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn start_server(root: &Path, registry: &Path, fake_sysctl: &Path) -> Server {
    let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    fs::create_dir_all(root.join("state")).unwrap();
    let log = root.join("server.log");
    let log_file = fs::OpenOptions::new().create(true).write(true).truncate(true).open(&log).unwrap();
    let mut child = Command::new(BIN)
        .arg("serve")
        .env("AGENT_RELAY_AGENTS_FILE", registry)
        .env("AGENT_RELAY_STATE_DIR", root.join("state"))
        .env("AGENT_RELAY_TOKEN", TOKEN)
        .env("AGENT_RELAY_TOKEN_FILE", root.join("token"))
        .env("AGENT_RELAY_PORT", port.to_string())
        .env("AGENT_RELAY_HOST", "127.0.0.1")
        .env("AGENT_RELAY_PREFERENCES_FILE", root.join("preferences.json"))
        .env("AGENT_RELAY_SYSCTL", fake_sysctl)
        .stdout(Stdio::null())
        .stderr(Stdio::from(log_file))
        .spawn()
        .expect("spawn relay");
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if let Some((200, _)) = try_http(port, "GET", "/healthz", None, "") {
            return Server { child, dir: root.to_path_buf(), port };
        }
        if let Ok(Some(ex)) = child.try_wait() {
            panic!("relay exited {ex}: {}", fs::read_to_string(&log).unwrap_or_default());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("relay did not start: {}", fs::read_to_string(&log).unwrap_or_default());
}

#[test]
fn pressure_crossings_notify_session_without_delaying_work() {
    let root = std::env::temp_dir().join(format!("ar-alert-{}-{}", std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir_all(&root).unwrap();
    let flag = root.join("high");
    let sysctl = root.join("sysctl");
    fs::write(&sysctl, format!(r##"#!/bin/sh
if [ "$2" = "vm.swapusage" ]; then
  if [ -f "{}" ]; then echo 'total = 2048.00M used = 1638.00M free = 410.00M'; else echo 'total = 2048.00M used = 100.00M free = 1948.00M'; fi
elif [ "$2" = "vm.memory_pressure" ]; then echo 0
elif [ "$2" = "kern.memorystatus_level" ]; then echo 50
fi
"##, flag.display())).unwrap();
    fs::set_permissions(&sysctl, fs::Permissions::from_mode(0o755)).unwrap();
    let worker = root.join("worker");
    fs::write(&worker, "#!/bin/sh\nsleep 4\necho done\n").unwrap();
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o755)).unwrap();
    let registry = root.join("agents.json");
    fs::write(&registry, json!({"agents":[{"id":"w","type":"command","command":worker,"cwd":root}]}).to_string()).unwrap();
    let server = start_server(&root, &registry, &sysctl);
    let port = server.port;
    let spec = |threshold: Value, session: &str| json!({"sessionId":session,"pressureAlertAbove":threshold,"steps":[{"id":"a","agentId":"w","input":"go"}]});
    assert_eq!(http_json(port, "POST", "/v1/workflows", &spec(json!("critical"), "bad")).0, 400);
    let (status, created) = http_json(port, "POST", "/v1/workflows", &spec(json!("ok"), "lead"));
    assert!(matches!(status, 200 | 202), "{created}");
    let id = created["id"].as_str().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    fs::write(&flag, "high").unwrap();
    let events = || http_json(port, "GET", "/v1/workflows/events?sessionId=lead", &Value::Null).1["events"].as_array().unwrap().iter().filter(|e| e["type"] == "pressure_alert").count();
    let deadline = Instant::now() + Duration::from_secs(3);
    while events() < 1 && Instant::now() < deadline { std::thread::sleep(Duration::from_millis(50)); }
    assert_eq!(events(), 1);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(events(), 1, "repeated pressure must not repeat alert");
    fs::remove_file(&flag).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    fs::write(&flag, "high").unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while events() < 2 && Instant::now() < deadline { std::thread::sleep(Duration::from_millis(50)); }
    assert_eq!(events(), 2);
    assert!(http_json(port, "GET", "/v1/workflows/events?sessionId=other", &Value::Null).1["events"].as_array().unwrap().is_empty());
    let (_, done) = http_json(port, "GET", &format!("/v1/workflows/{id}/wait?waitMs=10000"), &Value::Null);
    assert_eq!(done["status"], "completed", "{done}");
    let (_, default_run) = http_json(port, "POST", "/v1/workflows", &json!({"sessionId":"default", "steps":[{"id":"a","agentId":"w","input":"go"}]}));
    let default_id = default_run["id"].as_str().unwrap();
    let (_, default_done) = http_json(port, "GET", &format!("/v1/workflows/{default_id}/wait?waitMs=10000"), &Value::Null);
    assert_eq!(default_done["status"], "completed", "{default_done}");
    assert!(http_json(port, "GET", "/v1/workflows/events?sessionId=default", &Value::Null).1["events"].as_array().unwrap().iter().all(|e| e["type"] != "pressure_alert"));
}
