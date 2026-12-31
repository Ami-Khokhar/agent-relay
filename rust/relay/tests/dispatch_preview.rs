//! #855 integration proof: POST /v1/tasks/preview checks requested restrictions
//! (readOnly, cwd, options, option-like input), flags unknown identity/limits,
//! reports outbound transfer details, and launches zero tasks.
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

const TOKEN: &str = "dispatch-preview-owner-token";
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
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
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
        .env("AGENT_RELAY_MAX_COMMAND_INPUT_BYTES", "1024")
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

fn task_count(port: u16) -> usize {
    let (st, v) = http_json(port, "GET", "/v1/tasks", &Value::Null);
    assert_eq!(st, 200, "{v}");
    v["tasks"].as_array().map_or(0, Vec::len)
}

#[test]
fn task_preview_verifies_restrictions_flags_unknowns_and_launches_nothing() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("ar-855-preview-{stamp}-{}", std::process::id()));
    let allowed = root.join("allowed");
    let forbidden = root.join("forbidden");
    fs::create_dir_all(&allowed).unwrap();
    fs::create_dir_all(&forbidden).unwrap();
    let worker = root.join("worker.sh");
    fs::write(&worker, "#!/bin/sh\necho ok\n").unwrap();
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o755)).unwrap();

    let registry = root.join("agents.json");
    fs::write(
        &registry,
        json!({
            "agents": [
                {
                    "id": "plain",
                    "type": "command",
                    "command": worker,
                    "cwd": allowed,
                    "options": {"mode": {"fast": ["--fast"]}}
                },
                {
                    "id": "ro-args",
                    "type": "command",
                    "command": worker,
                    "cwd": allowed,
                    "harness": "pi",
                    "provider": "local",
                    "model": "qwen-2.5",
                    "readOnly": {"args": ["--read-only"]}
                },
                {
                    "id": "remote",
                    "type": "http",
                    "url": "http://127.0.0.1:9/agent?key=secret-never-shown",
                    "provider": "hosted"
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let server = start_server(&root, &registry);
    let port = server.port;

    // 1. Negative control: readOnly requested on an agent with no readOnly profile must fail preview.
    let (st, pv) = http_json(port, "POST", "/v1/tasks/preview", &json!({
        "agentId": "plain",
        "input": "check repo",
        "readOnly": true
    }));
    assert_eq!(st, 200, "{pv}");
    assert_eq!(pv["canRun"], false, "{pv}");
    assert_eq!(pv["refusal"]["code"], "read_only_unsupported", "{pv}");
    assert_eq!(pv["restrictions"]["readOnly"]["requested"], true);
    assert_eq!(pv["restrictions"]["readOnly"]["supported"], false);
    assert_eq!(pv["restrictions"]["readOnly"]["enforceable"], false);
    assert_eq!(pv["restrictions"]["readOnly"]["mode"], "unsupported");
    // Undeclared provider/model/harness are flagged explicitly in unknowns.
    let unknowns: Vec<&str> = pv["unknowns"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(unknowns.contains(&"provider"), "{pv}");
    assert!(unknowns.contains(&"model"), "{pv}");
    assert!(unknowns.contains(&"harness"), "{pv}");

    // 2. Negative control: disallowed cwd is caught by preview before dispatch.
    let (st, pv) = http_json(port, "POST", "/v1/tasks/preview", &json!({
        "agentId": "plain",
        "input": "check repo",
        "cwd": forbidden
    }));
    assert_eq!(st, 200, "{pv}");
    assert_eq!(pv["canRun"], false, "{pv}");
    assert_eq!(pv["refusal"]["code"], "cwd_not_allowed", "{pv}");
    assert_eq!(pv["restrictions"]["cwd"]["allowed"], false);

    // 3. Negative control: invalid option value is caught by preview.
    let (st, pv) = http_json(port, "POST", "/v1/tasks/preview", &json!({
        "agentId": "plain",
        "input": "check repo",
        "options": {"mode": "turbo"}
    }));
    assert_eq!(st, 200, "{pv}");
    assert_eq!(pv["canRun"], false, "{pv}");
    assert_eq!(pv["restrictions"]["options"]["requested"], true);
    assert_eq!(pv["restrictions"]["options"]["valid"], false);

    // 4. Negative control: option-like input on readOnly args agent without inputSeparator.
    let (st, pv) = http_json(port, "POST", "/v1/tasks/preview", &json!({
        "agentId": "ro-args",
        "input": "--write-everything",
        "readOnly": true
    }));
    assert_eq!(st, 200, "{pv}");
    assert_eq!(pv["canRun"], false, "{pv}");
    assert_eq!(pv["refusal"]["code"], "invalid_input", "{pv}");
    assert_eq!(pv["restrictions"]["readOnly"]["enforceable"], false);

    // 5. Positive case: valid readOnly + declared identity + allowed cwd succeeds.
    let (st, pv) = http_json(port, "POST", "/v1/tasks/preview", &json!({
        "agentId": "ro-args",
        "input": "summarize status",
        "readOnly": true,
        "cwd": allowed
    }));
    assert_eq!(st, 200, "{pv}");
    assert_eq!(pv["canRun"], true, "{pv}");
    assert_eq!(pv["identity"], json!({"harness": "pi", "provider": "local", "model": "qwen-2.5"}));
    assert_eq!(pv["restrictions"]["readOnly"]["enforceable"], true);
    assert_eq!(pv["restrictions"]["readOnly"]["mode"], "args");
    assert_eq!(pv["restrictions"]["cwd"]["allowed"], true);
    assert_eq!(pv["outbound"]["externalTransfer"], false);
    let unknowns: Vec<&str> = pv["unknowns"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(!unknowns.contains(&"provider"), "{pv}");
    assert!(!unknowns.contains(&"model"), "{pv}");

    // 6. Remote HTTP adapter flags external transfer, unverified launchability, unknown model, and leaks no URL secret.
    let (st, pv) = http_json(port, "POST", "/v1/tasks/preview", &json!({
        "agentId": "remote",
        "input": "aggregate summary"
    }));
    assert_eq!(st, 200, "{pv}");
    assert_eq!(pv["canRun"], true, "{pv}");
    assert_eq!(pv["outbound"]["externalTransfer"], true);
    assert_eq!(pv["outbound"]["externalApprovalRequired"], true);
    assert_eq!(pv["outbound"]["fieldsForwarded"], json!(["input"]));
    let unknowns: Vec<&str> = pv["unknowns"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(unknowns.contains(&"model"), "{pv}");
    assert!(unknowns.contains(&"launchability"), "{pv}");
    assert!(!pv.to_string().contains("secret-never-shown"));

    // Zero tasks launched across all previews.
    assert_eq!(task_count(port), 0);
}

fn workflow_count(port: u16) -> usize {
    let (st, v) = http_json(port, "GET", "/v1/workflows", &Value::Null);
    assert_eq!(st, 200, "{v}");
    v["workflows"].as_array().map_or(0, Vec::len)
}

#[test]
fn workflow_preview_checks_every_step_reports_external_transfers_and_launches_nothing() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("ar-855-wf-preview-{stamp}-{}", std::process::id()));
    let allowed = root.join("allowed");
    fs::create_dir_all(&allowed).unwrap();
    let worker = root.join("worker.sh");
    fs::write(&worker, "#!/bin/sh\necho ok\n").unwrap();
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o755)).unwrap();

    let registry = root.join("agents.json");
    fs::write(
        &registry,
        json!({
            "agents": [
                {
                    "id": "plain",
                    "type": "command",
                    "command": worker,
                    "cwd": allowed
                },
                {
                    "id": "ro-args",
                    "type": "command",
                    "command": worker,
                    "cwd": allowed,
                    "harness": "pi",
                    "provider": "local",
                    "model": "qwen-2.5",
                    "readOnly": {"args": ["--read-only"]}
                },
                {
                    "id": "remote",
                    "type": "http",
                    "url": "http://127.0.0.1:9/agent?key=secret-never-shown",
                    "provider": "hosted"
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let server = start_server(&root, &registry);
    let port = server.port;

    // 1. Negative control: oversized step + unsupported readOnly step + unknown agent are all reported at once.
    let big = "x".repeat(2048);
    let (st, pv) = http_json(port, "POST", "/v1/workflows/preview", &json!({
        "name": "bad-swarm",
        "steps": [
            {"id": "ok-step", "agentId": "ro-args", "input": "gather", "readOnly": true},
            {"id": "oversized", "agentId": "plain", "input": big, "needs": ["ok-step"]},
            {"id": "bad-ro", "agentId": "plain", "input": "check", "readOnly": true},
            {"id": "missing", "agentId": "ghost", "input": "hi"}
        ]
    }));
    assert_eq!(st, 200, "{pv}");
    assert_eq!(pv["canRun"], false, "{pv}");
    assert_eq!(pv["previewOnly"], true);
    assert_eq!(pv["stepCount"], 4);
    assert_eq!(pv["blockedSteps"], json!(["oversized", "bad-ro", "missing"]), "{pv}");
    assert_eq!(pv["steps"][0]["canRun"], true);
    assert_eq!(pv["steps"][1]["canRun"], false);
    assert_eq!(pv["steps"][1]["refusal"]["code"], "command_input_too_large");
    assert!(pv["steps"][1]["overBy"].as_u64().unwrap() > 0);
    assert_eq!(pv["steps"][2]["canRun"], false);
    assert_eq!(pv["steps"][2]["refusal"]["code"], "read_only_unsupported");
    assert_eq!(pv["steps"][3]["canRun"], false);
    assert_eq!(pv["steps"][3]["refusal"]["code"], "unknown_agent");

    // 2. Positive case: valid swarm with dynamic template step and remote HTTP step.
    let (st, pv) = http_json(port, "POST", "/v1/workflows/preview", &json!({
        "name": "good-swarm",
        "steps": [
            {"id": "gather", "agentId": "ro-args", "input": "collect metrics", "readOnly": true, "cwd": allowed},
            {"id": "synth", "agentId": "plain", "input": "combine: {{ gather.output }}", "needs": ["gather"]},
            {"id": "publish", "agentId": "remote", "input": "summary: {{ synth.output }}", "needs": ["synth"]}
        ]
    }));
    assert_eq!(st, 200, "{pv}");
    assert_eq!(pv["canRun"], true, "{pv}");
    assert_eq!(pv["blockedSteps"], json!([]));
    assert_eq!(pv["externalTransfers"], json!(["publish"]));
    assert_eq!(pv["steps"][0]["inputDynamic"], false);
    assert_eq!(pv["steps"][1]["inputDynamic"], true);
    assert!(pv["steps"][1]["unknowns"].as_array().unwrap().iter().any(|v| v == "templateExpandedSize"));
    assert_eq!(pv["steps"][2]["outbound"]["externalApprovalRequired"], true);
    assert!(!pv.to_string().contains("secret-never-shown"));

    // 3. Invalid workflow spec still returns 400.
    let (st, _) = http_json(port, "POST", "/v1/workflows/preview", &json!({"steps": []}));
    assert_eq!(st, 400);

    // Zero workflows or tasks created across all previews.
    assert_eq!(workflow_count(port), 0);
    assert_eq!(task_count(port), 0);
}
