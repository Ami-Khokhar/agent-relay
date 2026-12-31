//! #855 integration proof: failed workflow steps expose structured recovery
//! guidance (reason, retrySafe, nextAction, completedStepsPreserved,
//! affectedDependents), and POST /v1/workflows/{id}/steps/{stepId}/retry
//! recovers one failed step + its skipped downstream step without repeating
//! already-completed steps.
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

const TOKEN: &str = "workflow-recovery-owner-token";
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

fn start_server(root: &Path, registry: &Path) -> Server {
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

fn count_lines(path: &Path) -> usize {
    fs::read_to_string(path).map_or(0, |s| s.lines().count())
}

#[test]
fn failed_step_surfaces_recovery_and_single_step_retry_preserves_completed_work() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("ar-855-recovery-{stamp}-{}", std::process::id()));
    let counts = root.join("counts");
    fs::create_dir_all(&counts).unwrap();
    let fail_marker = root.join("fail-step-b");
    fs::write(&fail_marker, "1").unwrap();

    // Disposable worker that records each invocation by tag and fails step_b while fail_marker exists.
    let worker = root.join("worker.sh");
    let script = format!(
        r#"#!/bin/sh
TAG="$(printf '%s' "$1" | cut -d: -f1)"
echo run >> "{}/$TAG.log"
if [ "$TAG" = "step_b" ] && [ -f "{}" ]; then
  echo "transient boom" >&2
  exit 1
fi
echo "done:$1"
"#,
        counts.display(),
        fail_marker.display()
    );
    fs::write(&worker, script).unwrap();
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

    let server = start_server(&root, &registry);
    let port = server.port;

    let (st, created) = http_json(port, "POST", "/v1/workflows", &json!({
        "name": "recovery-test",
        "steps": [
            {"id": "step_a", "agentId": "w", "input": "step_a:init"},
            {"id": "step_b", "agentId": "w", "input": "step_b:{{ step_a.output }}", "needs": ["step_a"]},
            {"id": "step_c", "agentId": "w", "input": "step_c:{{ step_b.output }}", "needs": ["step_b"]}
        ]
    }));
    assert!(matches!(st, 200 | 202), "{st} {created}");
    let wf_id = created["id"].as_str().unwrap().to_owned();

    // Wait for initial run to fail at step_b.
    let (st, failed) = http_json(port, "GET", &format!("/v1/workflows/{wf_id}/wait?waitMs=10000"), &Value::Null);
    assert_eq!(st, 200, "{failed}");
    assert_eq!(failed["status"], "failed", "{failed}");
    assert_eq!(failed["steps"][0]["status"], "completed");
    assert_eq!(failed["steps"][1]["status"], "failed");
    assert_eq!(failed["steps"][2]["status"], "skipped");

    // Verify structured recovery metadata on failed and skipped steps and workflow root.
    assert_eq!(failed["recovery"]["failedSteps"], json!(["step_b"]));
    assert_eq!(failed["recovery"]["skippedSteps"], json!(["step_c"]));
    assert_eq!(failed["recovery"]["completedStepsPreserved"], 1);
    let b_rec = &failed["steps"][1]["recovery"];
    assert_eq!(b_rec["retrySafe"], true, "{b_rec}");
    assert_eq!(b_rec["completedStepsPreserved"], 1);
    assert_eq!(b_rec["affectedDependents"], json!(["step_c"]));
    assert_eq!(b_rec["retryPath"], format!("/v1/workflows/{wf_id}/steps/step_b/retry"));
    let c_rec = &failed["steps"][2]["recovery"];
    assert_eq!(c_rec["retrySafe"], false, "{c_rec}");
    assert_eq!(c_rec["blockedBy"], json!(["step_b"]));

    // Negative controls: completed step, skipped step with failed upstream, and unknown step are refused.
    let (st, err_a) = http_json(port, "POST", &format!("/v1/workflows/{wf_id}/steps/step_a/retry"), &Value::Null);
    assert_eq!(st, 409, "{err_a}");
    assert_eq!(err_a["error"], "step_already_completed");

    let (st, err_c) = http_json(port, "POST", &format!("/v1/workflows/{wf_id}/steps/step_c/retry"), &Value::Null);
    assert_eq!(st, 409, "{err_c}");
    assert_eq!(err_c["error"], "dependency_not_completed");

    let (st, _) = http_json(port, "POST", &format!("/v1/workflows/{wf_id}/steps/unknown/retry"), &Value::Null);
    assert_eq!(st, 404);

    // Clear the transient failure and retry ONLY step_b.
    fs::remove_file(&fail_marker).unwrap();
    let (st, retried) = http_json(port, "POST", &format!("/v1/workflows/{wf_id}/steps/step_b/retry"), &Value::Null);
    assert_eq!(st, 202, "{retried}");

    let (st, done) = http_json(port, "GET", &format!("/v1/workflows/{wf_id}/wait?waitMs=10000"), &Value::Null);
    assert_eq!(st, 200, "{done}");
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(done["steps"][0]["status"], "completed");
    assert_eq!(done["steps"][1]["status"], "completed");
    assert_eq!(done["steps"][2]["status"], "completed");
    assert!(done["steps"][2]["output"].as_str().unwrap().contains("done:step_b:done:step_a:init"), "{done}");

    // Proof that completed work was NOT repeated: step_a ran exactly once!
    assert_eq!(count_lines(&counts.join("step_a.log")), 1);
    assert_eq!(count_lines(&counts.join("step_b.log")), 2);
    assert_eq!(count_lines(&counts.join("step_c.log")), 1);
}
