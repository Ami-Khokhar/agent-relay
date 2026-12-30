//! #895 real-process acceptance proof through the public HTTP interface.
//! Disposable local command workers, a disposable git source, and one loopback
//! native relay process. No provider calls, no paid work, no live state.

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

const TOKEN: &str = "recovery-resume-e2e-owner-token-895";
const BIN: &str = env!("CARGO_BIN_EXE_agent-relay");

fn dechunk(body: &str) -> String {
    let (mut out, mut rest) = (String::new(), body);
    while let Some(end) = rest.find("\r\n") {
        let Ok(size) =
            usize::from_str_radix(rest[..end].trim().split(';').next().unwrap_or(""), 16)
        else {
            break;
        };
        if size == 0 {
            break;
        }
        let Some(chunk) = rest.get(end + 2..end + 2 + size) else {
            break;
        };
        out.push_str(chunk);
        rest = rest.get(end + 2 + size + 2..).unwrap_or("");
    }
    out
}
fn try_http(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &str,
) -> Option<(u16, String)> {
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
    let body = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        dechunk(rest)
    } else {
        rest.to_owned()
    };
    Some((status, body))
}
fn http_json(port: u16, method: &str, path: &str, body: &str) -> (u16, Value) {
    let (status, text) = try_http(port, method, path, Some(TOKEN), body)
        .unwrap_or_else(|| panic!("no response for {method} {path}"));
    let value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("invalid JSON for {method} {path}: {e}: {text}"));
    (status, value)
}
fn get(port: u16, path: &str) -> (u16, Value) {
    http_json(port, "GET", path, "")
}
fn post(port: u16, path: &str, body: Value) -> (u16, Value) {
    http_json(port, "POST", path, &body.to_string())
}
fn wait_until(mut done: impl FnMut() -> bool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}
fn write_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
fn python3() -> String {
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(':') {
            let candidate = Path::new(dir).join("python3");
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }
    "python3".to_owned()
}
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("/usr/bin/git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?}: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}
struct Root(PathBuf);
impl Root {
    fn new(label: &str) -> Root {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("relay-895-{label}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for d in ["home", "state", "source"] {
            fs::create_dir_all(dir.join(d)).unwrap();
        }
        let root = fs::canonicalize(dir).unwrap();
        let source = root.join("source");
        git(&source, &["init", "-q"]);
        git(&source, &["config", "user.email", "test@example.invalid"]);
        git(&source, &["config", "user.name", "Test"]);
        fs::write(source.join("work.txt"), "base\n").unwrap();
        git(&source, &["add", "."]);
        git(&source, &["commit", "-qm", "base"]);
        Root(root)
    }
    fn path(&self) -> &Path {
        &self.0
    }
    fn source(&self) -> PathBuf {
        self.0.join("source")
    }
    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.0.join(name);
        write_script(&path, body);
        path
    }
    fn base(&self) -> String {
        git(&self.source(), &["rev-parse", "HEAD"])
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Server {
    child: Option<Child>,
    port: u16,
}
impl Server {
    fn start(root: &Path, registry: &Path) -> Server {
        Self::start_with_limit(root, registry, None)
    }
    fn start_with_limit(root: &Path, registry: &Path, max_tasks: Option<&str>) -> Server {
        let port = TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let log = root.join("server.log");
        let log_out = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .unwrap();
        let log_err = log_out.try_clone().unwrap();
        let mut command = Command::new(BIN);
        if let Some(limit) = max_tasks {
            command.env("AGENT_RELAY_MAX_TASKS", limit);
        } else {
            command.env_remove("AGENT_RELAY_MAX_TASKS");
        }
        let child = command
            .arg("serve")
            .env("AGENT_RELAY_AGENTS_FILE", registry)
            .env("AGENT_RELAY_STATE_DIR", root.join("state"))
            .env("AGENT_RELAY_TOKEN", TOKEN)
            .env("AGENT_RELAY_TOKEN_FILE", root.join("token"))
            .env("AGENT_RELAY_PORT", port.to_string())
            .env("AGENT_RELAY_HOST", "127.0.0.1")
            .env(
                "AGENT_RELAY_PREFERENCES_FILE",
                root.join("preferences.json"),
            )
            .env("HOME", root.join("home"))
            .env("XDG_STATE_HOME", root.join("xdg"))
            .env_remove("AGENT_RELAY_WORKER_TOKEN")
            .env_remove("AGENT_RELAY_TEAM_TOKEN")
            .env_remove("AGENT_RELAY_TEAM_ID")
            .env_remove("AGENT_RELAY_TEAM_PARTICIPANT_ID")
            .env_remove("AGENT_RELAY_PARENT_TASK_ID")
            .env_remove("AGENT_RELAY_URL")
            .env_remove("A2A_RELAY_URL")
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_out))
            .stderr(Stdio::from(log_err))
            .spawn()
            .unwrap();
        let mut server = Server {
            child: Some(child),
            port,
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(status) = server.child.as_mut().unwrap().try_wait().unwrap() {
                panic!(
                    "server exited {status}: {}",
                    fs::read_to_string(root.join("server.log")).unwrap_or_default()
                );
            }
            if matches!(try_http(port, "GET", "/healthz", None, ""), Some((200, _))) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "server did not start: {}",
                fs::read_to_string(root.join("server.log")).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        server
    }
    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    fn port(&self) -> u16 {
        self.port
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.kill();
    }
}

fn create_build_run(server: &Server, participants: Value) -> String {
    let port = server.port();
    let (status, created) = post(
        port,
        "/v1/teams",
        json!({"objective": "resume interrupted work in the same workspace", "participants": participants}),
    );
    assert_eq!(status, 201, "{created}");
    let run = created["team"]["id"].as_str().unwrap().to_owned();
    let (status, body) = post(
        port,
        &format!("/v1/teams/{run}/phase"),
        json!({"phase": "specification", "spec": "keep newer edits; finish the task", "approved": true}),
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = post(
        port,
        &format!("/v1/teams/{run}/phase"),
        json!({"phase": "build"}),
    );
    assert_eq!(status, 200, "{body}");
    run
}

fn assign_and_dispatch(
    server: &Server,
    root: &Root,
    run: &str,
    participant: &str,
    request: &str,
) -> (String, String) {
    let port = server.port();
    let (status, assigned) = post(
        port,
        &format!("/v1/teams/{run}/assignments"),
        json!({"participantId": participant, "assignment": "edit work.txt and finish", "purpose": "implementation"}),
    );
    assert_eq!(status, 200, "{assigned}");
    let assignment = assigned["team"]["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["participant_id"] == participant)
        .and_then(|a| a["id"].as_str())
        .unwrap()
        .to_owned();
    let (status, dispatched) = post(
        port,
        &format!("/v1/teams/{run}/dispatch"),
        json!({
            "assignmentId": assignment,
            "requestId": request,
            "sourceRepo": root.source().to_string_lossy(),
            "baseCommit": root.base(),
        }),
    );
    assert_eq!(status, 202, "{dispatched}");
    let attempt = dispatched["attempt"]["id"].as_str().unwrap().to_owned();
    (assignment, attempt)
}

fn team_view(server: &Server, run: &str) -> Value {
    let (status, body) = get(server.port(), &format!("/v1/teams/{run}"));
    assert_eq!(status, 200, "{body}");
    body["team"].clone()
}

fn handoff_case(pause_and_cancel: bool, remember: bool, queue_full: bool) {
    let root = Root::new("handoff");
    let python = python3();
    let a = root.script(
        "a.py",
        r#"import os, pathlib, time
p = pathlib.Path(os.getcwd())
(p / "work.txt").write_text("edit1\n")
(p / "ready").write_text("1")
deadline = time.monotonic() + 30
while not (p / "continue").exists() and time.monotonic() < deadline: time.sleep(.02)
(p / "work.txt").write_text("edit2\n")
(p / "edited").write_text("1")
deadline = time.monotonic() + 30
while not (p / "stop").exists() and time.monotonic() < deadline: time.sleep(.02)
print("A_FINISHED_STALE")
"#,
    );
    let b = root.script(
        "b.py",
        r#"import os, pathlib
p = pathlib.Path(os.getcwd())
assert (p / "work.txt").read_text() == "edit1\n"
(p / "b.done").write_text("1")
"#,
    );
    let registry = root.path().join("agents.json");
    fs::write(&registry, json!({"agents":[
        {"id":"a-agent","type":"command","command":python,"args":[a.to_string_lossy()],"cwd":root.path().to_string_lossy(),"allowedRoots":[root.path().to_string_lossy()],"communication":"poll","harness":"a","provider":"local","model":"a"},
        {"id":"b-agent","type":"command","command":python,"args":[b.to_string_lossy()],"cwd":root.path().to_string_lossy(),"allowedRoots":[root.path().to_string_lossy()],"communication":"poll","harness":"b","provider":"local","model":"b"}
    ]}).to_string()).unwrap();
    let mut server = Server::start_with_limit(root.path(), &registry, queue_full.then_some("1"));
    let run = create_build_run(
        &server,
        json!([{"id":"a","agentId":"a-agent"},{"id":"b","agentId":"b-agent"}]),
    );
    let (assignment, prior) = assign_and_dispatch(&server, &root, &run, "a", "request-a");
    let mut worktree = PathBuf::new();
    wait_until(
        || {
            let view = team_view(&server, &run);
            if let Some(w) = view["provenance"]
                .as_array()
                .and_then(|p| p.first())
                .and_then(|p| p["worktree"].as_str())
            {
                worktree = PathBuf::from(w);
                worktree.join("ready").exists()
            } else {
                false
            }
        },
        "first edit",
    );
    let (status, checkpoint) = post(
        server.port(),
        &format!("/v1/teams/{run}/snapshots"),
        json!({"assignmentId":assignment,"attemptId":prior,"worktree":worktree.to_string_lossy(),"kind":"periodic","optIn":true}),
    );
    assert_eq!(status, 200, "{checkpoint}");
    let (status, missing) = post(
        server.port(),
        &format!("/v1/teams/{run}/handoff"),
        json!({"assignmentId":assignment,"agentId":"b-agent","checkpointId":"missing"}),
    );
    assert_eq!(status, 409, "{missing}");
    let (status, request) = post(
        server.port(),
        &format!("/v1/teams/{run}/handoff"),
        json!({"assignmentId":assignment,"agentId":"b-agent"}),
    );
    assert_eq!(status, 202, "{request}");
    fs::write(worktree.join("continue"), "1").unwrap();
    wait_until(|| worktree.join("edited").exists(), "second edit");
    let (status, newer) = post(
        server.port(),
        &format!("/v1/teams/{run}/snapshots"),
        json!({"assignmentId":assignment,"attemptId":prior,"worktree":worktree.to_string_lossy(),"kind":"periodic","optIn":true}),
    );
    assert_eq!(status, 200, "{newer}");
    assert_ne!(request["checkpoint"]["id"], newer["snapshot"]["id"]);
    if pause_and_cancel {
        let (status, marked) = post(
            server.port(),
            &format!("/v1/teams/{run}/recovery"),
            json!({"assignmentId":assignment,"attemptId":prior,"action":"record_side_effect","sideEffectKind":"publication_lost_ack"}),
        );
        assert_eq!(status, 200, "{marked}");
        let (status, refused) = post(
            server.port(),
            &format!("/v1/teams/{run}/handoff/decision"),
            json!({"requestId":request["requestId"],"action":"continue_once"}),
        );
        assert_eq!(status, 409, "{refused}");
        assert_eq!(
            team_view(&server, &run)["attempts"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let (status, paused) = post(
            server.port(),
            &format!("/v1/teams/{run}/handoff/decision"),
            json!({"requestId":request["requestId"],"action":"pause"}),
        );
        assert_eq!(status, 200, "{paused}");
        assert_eq!(paused["state"], "paused");
        server.kill();
        server = Server::start(root.path(), &registry);
        let (status, pending) = get(server.port(), &format!("/v1/teams/{run}/handoff"));
        assert_eq!(status, 200, "{pending}");
        assert!(
            pending
                .to_string()
                .contains(request["requestId"].as_str().unwrap()),
            "{pending}"
        );
        let (status, cancelled) = post(
            server.port(),
            &format!("/v1/teams/{run}/handoff/decision"),
            json!({"requestId":request["requestId"],"action":"cancel"}),
        );
        assert_eq!(status, 200, "{cancelled}");
        let (status, refused) = post(
            server.port(),
            &format!("/v1/teams/{run}/handoff/decision"),
            json!({"requestId":request["requestId"],"action":"continue_once"}),
        );
        assert_eq!(status, 409, "{refused}");
        assert_eq!(
            team_view(&server, &run)["attempts"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        fs::write(worktree.join("stop"), "1").unwrap();
        return;
    }
    if queue_full {
        let path = format!("/v1/teams/{run}/handoff/decision");
        let decision = json!({"requestId":request["requestId"],"action":"continue_once"});
        let (status, refusal) = post(server.port(), &path, decision.clone());
        assert_eq!(status, 429, "{refusal}");
        let view = team_view(&server, &run);
        let attempts = view["attempts"].as_array().unwrap();
        let original = attempts.iter().find(|a| a["id"] == prior).unwrap();
        assert!(original["superseded_at"].is_null(), "{view}");
        assert_eq!(attempts.len(), 2, "{view}");
        let (status, retry) = post(server.port(), &path, decision);
        assert_eq!(status, 200, "{retry}");
        assert_eq!(retry["state"], "admission_refused", "{retry}");
        assert_eq!(retry["successorStatus"], "failed", "{retry}");
        assert_eq!(
            team_view(&server, &run)["attempts"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        fs::write(worktree.join("stop"), "1").unwrap();
        return;
    }
    let (status, decision) = post(
        server.port(),
        &format!("/v1/teams/{run}/handoff/decision"),
        json!({"requestId":request["requestId"],"action":if remember {"remember_fallback"} else {"continue_once"}}),
    );
    assert!(status == 200 || status == 202, "{decision}");
    let db = rusqlite::Connection::open(root.path().join("state/teams.sqlite3")).unwrap();
    let has_rules: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='team_handoff_rules')", [], |r| r.get(0)).unwrap();
    if remember {
        assert!(has_rules);
        let stored: String = db
            .query_row("SELECT scope FROM team_handoff_rules", [], |r| r.get(0))
            .unwrap();
        let (_, listed) = get(server.port(), &format!("/v1/teams/{run}/handoff"));
        let scope = &listed["requests"][0]["scope"];
        let expected = json!([
            scope["sourceAgent"],
            scope["replacementAgent"],
            scope["harness"],
            scope["provider"],
            scope["model"],
            scope["reason"],
            scope["location"],
            scope["sourceRepo"],
            scope["worktree"],
            scope["branch"],
            scope["targetFingerprint"]
        ]);
        assert_eq!(serde_json::from_str::<Value>(&stored).unwrap(), expected);
        assert_eq!(scope["location"], "isolated_snapshot");
    } else if has_rules {
        let count: i64 = db
            .query_row("SELECT count(*) FROM team_handoff_rules", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }
    drop(db);
    wait_until(
        || {
            let view = team_view(&server, &run);
            view["attempts"].as_array().is_some_and(|a| {
                a.iter()
                    .any(|a| a["id"] != prior && a["status"] == "completed")
            })
        },
        "successor completion",
    );
    assert_eq!(
        fs::read_to_string(worktree.join("work.txt")).unwrap(),
        "edit2\n"
    );
    let (duplicate_status, duplicate) = post(
        server.port(),
        &format!("/v1/teams/{run}/handoff/decision"),
        json!({"requestId":request["requestId"],"action":"continue_once"}),
    );
    assert!(
        duplicate_status == 200 || duplicate_status == 409,
        "{duplicate}"
    );
    fs::write(worktree.join("stop"), "1").unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let view = team_view(&server, &run);
    let attempts = view["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{view}");
    assert!(
        attempts
            .iter()
            .any(|a| a["id"] != prior && a["status"] == "completed"),
        "{view}"
    );
    assert_eq!(
        fs::read_to_string(worktree.join("work.txt")).unwrap(),
        "edit2\n"
    );
}

#[test]
fn live_worker_handoff_restores_saved_edit_in_separate_worktree() {
    handoff_case(false, false, false);
}

#[test]
fn paused_request_survives_restart_and_cancel_prevents_dispatch() {
    handoff_case(true, false, false);
}

#[test]
fn remembered_handoff_saves_exact_scope_after_owner_decision() {
    handoff_case(false, true, false);
}

#[test]
fn queue_full_preserves_prior_attempt_and_retry_does_not_claim_success() {
    handoff_case(false, false, true);
}
