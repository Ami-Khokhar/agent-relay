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
fn workflow_holds_ready_step_under_pressure_and_resumes_when_capacity_returns() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("ar-855-pressure-{stamp}-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let pressure_flag = root.join("high-swap");
    let step2_ran = root.join("step2-ran");

    // Fake sysctl that reports warn swap pressure (80% used) while pressure_flag exists, else ok.
    let fake_sysctl = root.join("fake-sysctl.sh");
    let sysctl_script = format!(
        r#"#!/bin/sh
if [ "$2" = "vm.swapusage" ]; then
  if [ -f "{}" ]; then
    echo "total = 2048.00M  used = 1638.00M  free = 410.00M  (encrypted)"
  else
    echo "total = 2048.00M  used = 100.00M  free = 1948.00M  (encrypted)"
  fi
elif [ "$2" = "vm.memory_pressure" ]; then
  echo "0"
elif [ "$2" = "kern.memorystatus_level" ]; then
  echo "50"
fi
"#,
        pressure_flag.display()
    );
    fs::write(&fake_sysctl, sysctl_script).unwrap();
    fs::set_permissions(&fake_sysctl, fs::Permissions::from_mode(0o755)).unwrap();

    // Worker: step1 enables simulated swap pressure before returning; step2 writes step2_ran marker.
    let worker = root.join("worker.sh");
    let worker_script = format!(
        r#"#!/bin/sh
if [ "$1" = "step1" ]; then
  touch "{}"
  echo "step1-ok"
else
  touch "{}"
  echo "step2-ok:$1"
fi
"#,
        pressure_flag.display(),
        step2_ran.display()
    );
    fs::write(&worker, worker_script).unwrap();
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o755)).unwrap();

    let registry = root.join("agents.json");
    fs::write(
        &registry,
        json!({
            "agents": [{
                "id": "w",
                "type": "command",
                "command": worker,
                "cwd": root
            }]
        })
        .to_string(),
    )
    .unwrap();

    let server = start_server(&root, &registry, &fake_sysctl);
    let port = server.port;

    // Negative control: invalid maxPressure value is rejected with 400.
    let (st, err) = http_json(port, "POST", "/v1/workflows", &json!({
        "maxPressure": "critical",
        "steps": [{"id": "a", "agentId": "w", "input": "step1"}]
    }));
    assert_eq!(st, 400, "{err}");

    // Submit 2-step workflow with maxPressure: "ok".
    let (st, created) = http_json(port, "POST", "/v1/workflows", &json!({
        "name": "pressure-aware-swarm",
        "maxPressure": "ok",
        "steps": [
            {"id": "step1", "agentId": "w", "input": "step1"},
            {"id": "step2", "agentId": "w", "input": "{{ step1.output }}", "needs": ["step1"]}
        ]
    }));
    assert!(matches!(st, 200 | 202), "{st} {created}");
    assert_eq!(created["maxPressure"], "ok");
    let wf_id = created["id"].as_str().unwrap().to_owned();

    // Poll until step1 is completed and step2 is held in waiting_pressure.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut held = Value::Null;
    while Instant::now() < deadline {
        let (st, cur) = http_json(port, "GET", &format!("/v1/workflows/{wf_id}"), &Value::Null);
        assert_eq!(st, 200, "{cur}");
        if cur["steps"][1]["status"] == "waiting_pressure" {
            held = cur;
            break;
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    assert_eq!(held["steps"][0]["status"], "completed", "{held}");
    assert_eq!(held["steps"][1]["status"], "waiting_pressure", "{held}");
    assert_eq!(held["steps"][1]["waitReason"], "host_pressure", "{held}");
    assert_eq!(held["steps"][1]["waitDetail"]["maxPressure"], "ok", "{held}");
    assert_eq!(held["steps"][1]["waitDetail"]["verdict"], "warn", "{held}");
    assert!(!step2_ran.exists(), "step2 must not run while swap pressure is above maxPressure");

    // Preview while under warn pressure also reports wouldWait=true for maxPressure="ok".
    let (st, pv) = http_json(port, "POST", "/v1/workflows/preview", &json!({
        "maxPressure": "ok",
        "steps": [{"id": "a", "agentId": "w", "input": "hi"}]
    }));
    assert_eq!(st, 200, "{pv}");
    assert_eq!(pv["pressure"]["wouldWait"], true, "{pv}");

    // Release pressure: step2 should automatically resume and complete.
    fs::remove_file(&pressure_flag).unwrap();
    let (st, done) = http_json(port, "GET", &format!("/v1/workflows/{wf_id}/wait?waitMs=10000"), &Value::Null);
    assert_eq!(st, 200, "{done}");
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(done["steps"][1]["status"], "completed", "{done}");
    assert!(done["steps"][1].get("waitReason").is_none(), "{done}");
    assert!(step2_ran.exists(), "step2 should have run after pressure cleared");
    assert_eq!(done["steps"][1]["output"].as_str().unwrap().trim(), "step2-ok:step1-ok");
}
