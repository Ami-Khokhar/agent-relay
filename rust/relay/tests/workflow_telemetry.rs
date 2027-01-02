//! #855 integration proof: managed workflow steps report live lastProgress,
//! process resource usage (RSS), queue/runtime timings, and provider-reported
//! token usage, explicitly marking unavailable usage when a worker reports none.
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

const TOKEN: &str = "workflow-telemetry-owner-token";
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

fn start_server(root: &Path, registry: &Path, sampling: bool) -> Server {
    let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    fs::create_dir_all(root.join("state")).unwrap();
    let log = root.join("server.log");
    let log_file = fs::OpenOptions::new().create(true).write(true).truncate(true).open(&log).unwrap();
    let mut child = Command::new(BIN)
        .arg("serve")
        .env("HOME", root)
        .env_remove("AGENT_RELAY_WORKFLOW_RESOURCE_SAMPLING")
        .envs(if sampling { vec![("AGENT_RELAY_WORKFLOW_RESOURCE_SAMPLING", "1")] } else { vec![] })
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

#[test]
fn workflow_reports_live_progress_resources_timings_and_explicit_usage() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("ar-855-telemetry-{stamp}-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();

    // Command worker: sleeps one second so live progress & RSS are sampled; reports no token usage.
    let cmd_worker = root.join("cmd-worker.sh");
    fs::write(&cmd_worker, "#!/bin/sh\nsleep 1\necho \"cmd-ok:$1\"\n").unwrap();
    fs::set_permissions(&cmd_worker, fs::Permissions::from_mode(0o755)).unwrap();

    // Stdio worker: returns relay.adapter/v1 response with explicit provider token usage.
    let stdio_worker = root.join("stdio-worker.sh");
    fs::write(
        &stdio_worker,
        r#"#!/bin/sh
cat >/dev/null
printf '{"protocolVersion":"relay.adapter/v1","status":"completed","output":"stdio-ok","usage":{"inputTokens":120,"outputTokens":45,"costUsd":0.12}}
'
"#,
    )
    .unwrap();
    fs::set_permissions(&stdio_worker, fs::Permissions::from_mode(0o755)).unwrap();

    let registry = root.join("agents.json");
    fs::write(
        &registry,
        json!({
            "agents": [
                {"id": "cmd", "type": "command", "command": cmd_worker, "cwd": root},
                {"id": "stdio", "type": "stdio", "command": stdio_worker, "cwd": root}
            ]
        })
        .to_string(),
    )
    .unwrap();

    let server = start_server(&root, &registry, true);
    let port = server.port;

    // 1. Mixed workflow: cmd step (no usage, live RSS) -> stdio step (provider usage).
    let (st, created) = http_json(port, "POST", "/v1/workflows", &json!({
        "name": "telemetry-mixed",
        "steps": [
            {"id": "scan", "agentId": "cmd", "input": "work"},
            {"id": "summarize", "agentId": "stdio", "input": "{{ scan.output }}", "needs": ["scan"]}
        ]
    }));
    assert!(matches!(st, 200 | 202), "{st} {created}");
    let wf_id = created["id"].as_str().unwrap().to_owned();

    // Observe live progress and RSS while scan is running.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_live = false;
    while Instant::now() < deadline {
        let (st, cur) = http_json(port, "GET", &format!("/v1/workflows/{wf_id}"), &Value::Null);
        assert_eq!(st, 200, "{cur}");
        if cur["steps"][0]["lastProgress"]["phase"] == "running"
            && cur["steps"][0]["resources"]["available"] == true
            && cur["steps"][0]["resources"]["rssBytes"].as_u64().unwrap_or(0) > 0
        {
            saw_live = true;
            break;
        }
        if cur["status"] == "completed" {
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(saw_live, "expected live lastProgress and RSS sample while scan was running");
    // Live telemetry is in memory; scheduler polls must not rewrite snapshots.
    let snapshot = root.join("state/workflows-native").join(format!("{wf_id}.json"));
    let before = fs::read(&snapshot).unwrap();
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(fs::read(&snapshot).unwrap(), before);


    let (st, done) = http_json(port, "GET", &format!("/v1/workflows/{wf_id}/wait?waitMs=10000"), &Value::Null);
    assert_eq!(st, 200, "{done}");
    assert_eq!(done["status"], "completed", "{done}");

    // Step 0 (cmd): runtimeMs >= 200, peakRssBytes > 0, usage explicitly unavailable.
    let s0 = &done["steps"][0];
    assert!(s0["timings"]["queueMs"].is_u64(), "{s0}");
    assert!(s0["timings"]["runtimeMs"].as_u64().unwrap_or(0) >= 200, "{s0}");
    assert_eq!(s0["resources"]["available"], true, "{s0}");
    assert!(s0["resources"]["peakRssBytes"].as_u64().unwrap_or(0) > 0, "{s0}");
    assert_eq!(s0["usage"]["available"], false, "{s0}");
    assert_eq!(s0["usage"]["reason"], "provider_usage_unavailable", "{s0}");
    assert_eq!(s0["lastProgress"]["phase"], "completed", "{s0}");

    // Step 1 (stdio): provider-reported token usage present.
    let s1 = &done["steps"][1];
    assert_eq!(s1["usage"]["available"], true, "{s1}");
    assert_eq!(s1["usage"]["inputTokens"], 120, "{s1}");
    assert_eq!(s1["usage"]["outputTokens"], 45, "{s1}");
    assert!(s1["usage"]["totalTokens"].is_null(), "{s1}");
    assert_eq!(s1["usage"]["costUsd"], 0.12, "{s1}");

    // Workflow root summary aggregates timings and usage across steps.
    assert!(done["summary"]["runtimeMs"].as_u64().unwrap_or(0) >= 200, "{done}");
    assert_eq!(done["summary"]["usage"]["available"], true, "{done}");
    assert!(done["summary"]["usage"]["totalTokens"].is_null(), "{done}");
    assert!(done["summary"]["usage"]["costUsd"].is_null(), "{done}");
    assert_eq!(done["summary"]["usage"]["stepsWithUsage"], 1, "{done}");
    assert_eq!(done["summary"]["usage"]["stepsWithoutUsage"], 1, "{done}");

    // 2. Negative control: workflow with no provider usage marks summary.usage.available=false explicitly.
    let (st, c2) = http_json(port, "POST", "/v1/workflows", &json!({
        "name": "no-usage",
        "steps": [{"id": "only", "agentId": "cmd", "input": "fast"}]
    }));
    assert!(matches!(st, 200 | 202), "{st} {c2}");
    let wf2 = c2["id"].as_str().unwrap().to_owned();
    let (st, d2) = http_json(port, "GET", &format!("/v1/workflows/{wf2}/wait?waitMs=10000"), &Value::Null);
    assert_eq!(st, 200, "{d2}");
    assert_eq!(d2["summary"]["usage"]["available"], false, "{d2}");
    assert_eq!(d2["summary"]["usage"]["reason"], "provider_usage_unavailable", "{d2}");
    assert_eq!(d2["summary"]["usage"]["stepsWithoutUsage"], 1, "{d2}");
}

#[test]
fn resource_sampling_is_disabled_by_default() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("ar-855-no-sampling-{stamp}-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let worker = root.join("worker.sh");
    fs::write(&worker, "#!/bin/sh\nsleep 0.35\necho ok\n").unwrap();
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o755)).unwrap();
    let registry = root.join("agents.json");
    fs::write(&registry, json!({"agents":[{"id":"cmd","type":"command","command":worker,"cwd":root}]}).to_string()).unwrap();
    let server = start_server(&root, &registry, false);
    let (_, created) = http_json(server.port, "POST", "/v1/workflows", &json!({"name":"default", "steps":[{"id":"only","agentId":"cmd","input":"work"}]}));
    let id = created["id"].as_str().unwrap();
    let (_, done) = http_json(server.port, "GET", &format!("/v1/workflows/{id}/wait?waitMs=10000"), &Value::Null);
    assert_eq!(done["steps"][0]["resources"]["reason"], "sampling_disabled", "{done}");
    assert!(done["steps"][0]["timings"]["runtimeMs"].is_u64(), "{done}");
}
