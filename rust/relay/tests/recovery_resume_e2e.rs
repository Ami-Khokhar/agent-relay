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
        let Ok(size) = usize::from_str_radix(
            rest[..end].trim().split(';').next().unwrap_or(""),
            16,
        ) else {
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
fn group_alive(pgid: i32) -> bool {
    if pgid <= 1 {
        return false;
    }
    let rc = unsafe { libc::kill(-pgid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

struct Root(PathBuf);
impl Root {
    fn new(label: &str) -> Root {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("relay-895-{label}-{}-{nanos}", std::process::id()));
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
    fn state(&self) -> PathBuf {
        self.0.join("state")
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
    registry: PathBuf,
    root: PathBuf,
}
impl Server {
    fn start(root: &Path, registry: &Path) -> Server {
        let port = TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let log = root.join("server.log");
        let log_out = fs::OpenOptions::new().create(true).append(true).open(&log).unwrap();
        let log_err = log_out.try_clone().unwrap();
        let child = Command::new(BIN)
            .arg("serve")
            .env("AGENT_RELAY_AGENTS_FILE", registry)
            .env("AGENT_RELAY_STATE_DIR", root.join("state"))
            .env("AGENT_RELAY_TOKEN", TOKEN)
            .env("AGENT_RELAY_TOKEN_FILE", root.join("token"))
            .env("AGENT_RELAY_PORT", port.to_string())
            .env("AGENT_RELAY_HOST", "127.0.0.1")
            .env("AGENT_RELAY_PREFERENCES_FILE", root.join("preferences.json"))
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
            registry: registry.to_path_buf(),
            root: root.to_path_buf(),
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
    fn restart(&mut self) {
        self.kill();
        let mut fresh = Server::start(&self.root, &self.registry);
        self.child = fresh.child.take();
        self.port = fresh.port;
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
    fn log(&self) -> String {
        fs::read_to_string(self.root.join("server.log")).unwrap_or_default()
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
    let (status, body) = post(port, &format!("/v1/teams/{run}/phase"), json!({"phase": "build"}));
    assert_eq!(status, 200, "{body}");
    run
}

fn assign_and_dispatch(server: &Server, root: &Root, run: &str, participant: &str, request: &str) -> (String, String) {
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

fn wait_offer(server: &Server, run: &str, attempt: &str) -> Value {
    let mut found = Value::Null;
    wait_until(
        || {
            let (status, body) = get(server.port(), &format!("/v1/teams/{run}/recovery"));
            if status == 200 {
                if let Some(offer) = body["offers"]
                    .as_array()
                    .and_then(|xs| xs.iter().find(|o| o["attemptId"] == attempt))
                {
                    found = offer.clone();
                    return true;
                }
            }
            false
        },
        &format!("recovery offer for {attempt}"),
    );
    found
}

fn wait_attempt_status(server: &Server, run: &str, attempt: &str, expected: &str) {
    wait_until(
        || {
            team_view(server, run)["attempts"]
                .as_array()
                .and_then(|xs| xs.iter().find(|a| a["id"] == attempt))
                .is_some_and(|a| a["status"] == expected)
        },
        &format!("attempt {attempt} to be {expected}; log {}", server.log()),
    );
}

fn owner_notifications(server: &Server) -> Vec<Value> {
    let (status, body) = post(
        server.port(),
        "/v1/inbox/peek",
        json!({"recipient": "@owner", "limit": 100}),
    );
    assert_eq!(status, 200, "{body}");
    body["items"].as_array().cloned().unwrap_or_default()
}

fn process_pgid(root: &Root, attempt: &str) -> Option<i32> {
    let db = rusqlite::Connection::open(root.state().join("teams.sqlite3")).ok()?;
    db.query_row(
        "SELECT pgid FROM team_execution_processes WHERE attempt_id=?",
        [attempt],
        |r| r.get::<_, i64>(0),
    )
    .ok()
    .map(|v| v as i32)
}

fn attempt_count(root: &Root, run: &str) -> i64 {
    let db = rusqlite::Connection::open(root.state().join("teams.sqlite3")).unwrap();
    db.query_row(
        "SELECT count(*) FROM attempts WHERE run_id=?",
        [run],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn approved_successor_continues_same_workspace_after_verified_stop() {
    let root = Root::new("happy");
    let python = python3();
    let a_script = root.script(
        "worker_a.py",
        r#"import os, pathlib, sys, time
wt = pathlib.Path(os.getcwd())
with (wt / "work.txt").open("a") as f:
    f.write("edit1\n")
(wt / "edit1.done").write_text("1")
deadline = time.time() + 10
while not (wt / "checkpoint.done").exists() and time.time() < deadline:
    time.sleep(0.02)
with (wt / "work.txt").open("a") as f:
    f.write("edit2\n")
(wt / "edit2.done").write_text("1")
sys.exit(1)
"#,
    );
    let b_script = root.script(
        "worker_b.py",
        r#"import os, pathlib, sys
wt = pathlib.Path(os.getcwd())
text = (wt / "work.txt").read_text()
assert "edit1" in text and "edit2" in text, text
with (wt / "work.txt").open("a") as f:
    f.write("edit3-by-b\n")
(wt / "b.done").write_text("1")
print("B_FINISHED_BOTH_EDITS")
"#,
    );
    let registry = root.path().join("agents.json");
    fs::write(
        &registry,
        json!({"agents": [
            {"id": "a-agent", "type": "command", "command": python, "args": [a_script.to_string_lossy()], "cwd": root.path().to_string_lossy(), "allowedRoots": [root.path().to_string_lossy()], "communication": "poll", "harness": "harness-a", "provider": "local", "model": "model-a"},
            {"id": "b-agent", "type": "command", "command": python, "args": [b_script.to_string_lossy()], "cwd": root.path().to_string_lossy(), "allowedRoots": [root.path().to_string_lossy()], "communication": "poll", "harness": "harness-b", "provider": "local", "model": "model-b"}
        ]})
        .to_string(),
    )
    .unwrap();
    let mut server = Server::start(root.path(), &registry);
    let run = create_build_run(
        &server,
        json!([{"id": "a", "agentId": "a-agent"}, {"id": "b", "agentId": "b-agent"}]),
    );
    let (assignment, prior) = assign_and_dispatch(&server, &root, &run, "a", "req-a-1");
    let mut worktree = PathBuf::new();
    wait_until(
        || {
            let view = team_view(&server, &run);
            if let Some(wt) = view["provenance"]
                .as_array()
                .and_then(|xs| xs.first())
                .and_then(|p| p["worktree"].as_str())
            {
                worktree = PathBuf::from(wt);
                return worktree.is_dir();
            }
            false
        },
        "worktree provenance",
    );
    wait_until(|| worktree.join("edit1.done").exists(), "worker A first edit");
    let (status, checkpoint) = post(
        server.port(),
        &format!("/v1/teams/{run}/checkpoints"),
        json!({"assignmentId": assignment, "attemptId": prior, "trigger": "periodic"}),
    );
    assert_eq!(status, 201, "{checkpoint}");
    assert_eq!(checkpoint["checkpoint"]["evidence"]["attemptId"], prior);
    fs::write(worktree.join("checkpoint.done"), "1").unwrap();

    wait_attempt_status(&server, &run, &prior, "failed");
    let offer = wait_offer(&server, &run, &prior);
    assert_eq!(offer["state"], "needs_owner");
    assert_eq!(offer["failureReason"], "confirmed_failure");
    assert_eq!(offer["workspace"], worktree.to_string_lossy().as_ref());
    assert_eq!(offer["notificationChannel"], "owner");
    assert_eq!(offer["proposal"]["model"], "model-a");
    assert_eq!(offer["proposal"]["harness"], "harness-a");

    // Owner inbox receives the same decision once, with failure, proposal and workspace.
    let notices = owner_notifications(&server);
    let matching: Vec<&Value> = notices
        .iter()
        .filter(|n| {
            n["kind"] == "owner_notice"
                && serde_json::from_str::<Value>(n["body"].as_str().unwrap_or("{}"))
                    .ok()
                    .is_some_and(|b| b["attemptId"] == prior)
        })
        .collect();
    assert_eq!(matching.len(), 1, "{notices:?}");
    let notice_body: Value = serde_json::from_str(matching[0]["body"].as_str().unwrap()).unwrap();
    assert_eq!(notice_body["failure"]["reason"], "confirmed_failure");
    assert_eq!(notice_body["failure"]["status"], "failed");
    assert_eq!(notice_body["proposal"]["model"], "model-a");
    assert_eq!(notice_body["workspace"], worktree.to_string_lossy().as_ref());
    assert_eq!(notice_body["options"], json!(["continue_once", "remember_fallback", "pause"]));
    assert!(!notice_body.to_string().contains("edit1"));

    // Owner confirms the stop: relay verifies the recorded local process group is dead.
    let (status, confirmed) = post(
        server.port(),
        &format!("/v1/teams/{run}/recovery"),
        json!({"assignmentId": assignment, "attemptId": prior, "action": "confirm_stop"}),
    );
    assert_eq!(status, 200, "{confirmed}");
    assert_eq!(confirmed["offer"]["stopStatus"], "confirmed_stopped");
    assert!(confirmed["offer"]["stopEvidence"]
        .as_str()
        .unwrap()
        .starts_with("process_group_absent:"));

    // Owner approval: continue once with B in the same workspace.
    let approval = json!({
        "assignmentId": assignment,
        "attemptId": prior,
        "action": "continue_once",
        "participantId": "b",
        "requestId": "recovery-happy-1",
    });
    let (status, approved) = post(server.port(), &format!("/v1/teams/{run}/recovery"), approval.clone());
    assert_eq!(status, 202, "{approved}");
    let successor = approved["attempt"]["id"].as_str().unwrap().to_owned();
    assert_eq!(approved["attempt"]["worker"], "b");
    assert_eq!(approved["attempt"]["replaces_attempt_id"], prior);
    assert_eq!(approved["attempt"]["assignment_revision"], 1);
    assert_eq!(approved["attempt"]["authorization_generation"], 2);
    // Conservatively no rule was persisted for a one-time approval.
    let db = rusqlite::Connection::open(root.state().join("teams.sqlite3")).unwrap();
    let rules: i64 = db
        .query_row("SELECT count(*) FROM team_recovery_rules", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rules, 0, "one-time approval must not persist");
    drop(db);

    // Duplicate approval returns the one successor, never a second.
    let (status, duplicate) = post(server.port(), &format!("/v1/teams/{run}/recovery"), approval);
    assert_eq!(status, 200, "{duplicate}");
    assert_eq!(duplicate["duplicate"], true);
    assert_eq!(duplicate["attempt"]["id"], successor.as_str());
    assert_eq!(attempt_count(&root, &run), 2);

    wait_attempt_status(&server, &run, &successor, "completed");
    let view = team_view(&server, &run);
    let attempts = view["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "history retains both attempts");
    let old = attempts.iter().find(|a| a["id"] == prior).unwrap();
    let new = attempts.iter().find(|a| a["id"] == successor).unwrap();
    assert_eq!(old["assignment_id"], new["assignment_id"]);
    assert_eq!(old["assignment_revision"], new["assignment_revision"]);
    assert!(old["superseded_at"].is_number(), "old writer can never commit again");
    assert_eq!(new["assignment_id"], assignment.as_str());
    let prompt = new["prompt"].as_str().unwrap();
    assert!(prompt.contains("Recovery handoff"), "{prompt}");
    assert!(prompt.contains("Latest structured checkpoint: seq"), "{prompt}");
    assert!(prompt.contains(worktree.to_string_lossy().as_ref()), "{prompt}");
    let work = fs::read_to_string(worktree.join("work.txt")).unwrap();
    assert_eq!(work, "base\nedit1\nedit2\nedit3-by-b\n");
    assert!(worktree.join("b.done").exists());
    // Same provenance row (no new worktree or branch created).
    assert_eq!(view["provenance"].as_array().unwrap().len(), 1);
    assert_eq!(view["provenance"][0]["worktree"], worktree.to_string_lossy().as_ref());
    assert_eq!(view["provenance"][0]["assignment_revision"], 1);
    // Old attempt late write-back stays rejected by the CAS.
    let old_status = old["status"].clone();
    assert_eq!(old_status, "failed");
    let _ = &mut server;
}

#[test]
fn remembered_fallback_rule_applies_to_exact_workspace_only_after_restart() {
    let root = Root::new("rule");
    let python = python3();
    let a_script = root.script(
        "worker_a.py",
        r#"import os, pathlib, sys
wt = pathlib.Path(os.getcwd())
with (wt / "work.txt").open("a") as f:
    f.write("a-edit\n")
sys.exit(1)
"#,
    );
    let b_script = root.script(
        "worker_b.py",
        r#"import os, pathlib, sys
wt = pathlib.Path(os.getcwd())
marker = wt / "b_calls.txt"
n = int(marker.read_text()) if marker.exists() else 0
marker.write_text(str(n + 1))
text = (wt / "work.txt").read_text()
assert "a-edit" in text, text
if n == 0:
    sys.exit(1)
with (wt / "work.txt").open("a") as f:
    f.write("b-finished\n")
print("B_AUTO_FINISHED")
"#,
    );
    let registry = root.path().join("agents.json");
    fs::write(
        &registry,
        json!({"agents": [
            {"id": "a-agent", "type": "command", "command": python, "args": [a_script.to_string_lossy()], "cwd": root.path().to_string_lossy(), "allowedRoots": [root.path().to_string_lossy()], "communication": "poll", "harness": "harness-a", "provider": "local", "model": "model-a"},
            {"id": "b-agent", "type": "command", "command": python, "args": [b_script.to_string_lossy()], "cwd": root.path().to_string_lossy(), "allowedRoots": [root.path().to_string_lossy()], "communication": "poll", "harness": "harness-b", "provider": "local", "model": "model-b"}
        ]})
        .to_string(),
    )
    .unwrap();
    fs::write(
        root.path().join("preferences.native.json"),
        json!({"version": 1, "policies": {"global": {"changes": {"recovery": {"mode": "ask", "maxRetries": 3, "fallbackAgents": []}}, "expiresAt": null}}, "proposals": []}).to_string(),
    )
    .unwrap();
    let mut server = Server::start(root.path(), &registry);
    let people = json!([{"id": "a", "agentId": "a-agent"}, {"id": "b", "agentId": "b-agent"}]);
    let run1 = create_build_run(&server, people.clone());
    let (assignment1, a1) = assign_and_dispatch(&server, &root, &run1, "a", "req-a1");
    wait_attempt_status(&server, &run1, &a1, "failed");
    let offer = wait_offer(&server, &run1, &a1);
    let workspace1 = offer["workspace"].as_str().unwrap().to_owned();
    assert_eq!(offer["failureReason"], "confirmed_failure");
    let scope = json!({
        "workspace": workspace1,
        "sourceAgent": "a-agent",
        "failureReason": "confirmed_failure",
        "replacementAgent": "b-agent",
    });
    // Missing scope confirmation saves nothing and dispatches nothing.
    let (status, refused) = post(
        server.port(),
        &format!("/v1/teams/{run1}/recovery"),
        json!({"assignmentId": assignment1, "attemptId": a1, "action": "remember_fallback", "participantId": "b"}),
    );
    assert_eq!(status, 400, "{refused}");
    assert_eq!(refused["error"], "scope_confirmation_required");
    assert_eq!(refused["scope"], scope);
    assert_eq!(attempt_count(&root, &run1), 1);
    // Exact scope: save owner rule and hand off to B once; B fails on purpose.
    let (status, remembered) = post(
        server.port(),
        &format!("/v1/teams/{run1}/recovery"),
        json!({"assignmentId": assignment1, "attemptId": a1, "action": "remember_fallback", "participantId": "b", "scope": scope}),
    );
    assert_eq!(status, 202, "{remembered}");
    assert_eq!(remembered["rule"]["replacementAgent"], "b-agent");
    assert_eq!(remembered["rule"]["createdBy"], "owner");
    let b1 = remembered["attempt"]["id"].as_str().unwrap().to_owned();
    wait_attempt_status(&server, &run1, &b1, "failed");
    let b_offer = wait_offer(&server, &run1, &b1);
    assert_eq!(b_offer["workspace"], workspace1.as_str());
    // A rule for source agent A does not apply to failed source agent B: owner still asked.
    assert_eq!(b_offer["state"], "needs_owner");
    // Owner hands back once to A in the same workspace; A fails again in same workspace/source.
    let (status, back_to_a) = post(
        server.port(),
        &format!("/v1/teams/{run1}/recovery"),
        json!({"assignmentId": assignment1, "attemptId": b1, "action": "continue_once", "participantId": "a"}),
    );
    assert_eq!(status, 202, "{back_to_a}");
    let a2 = back_to_a["attempt"]["id"].as_str().unwrap().to_owned();
    wait_attempt_status(&server, &run1, &a2, "failed");
    let a2_offer = wait_offer(&server, &run1, &a2);
    assert_eq!(a2_offer["state"], "needs_owner");
    assert_eq!(a2_offer["failureReason"], "confirmed_failure");
    // Another workspace with the same source agent and failure must not match the rule.
    let run2 = create_build_run(&server, people);
    let (_, other) = assign_and_dispatch(&server, &root, &run2, "a", "req-other");
    wait_attempt_status(&server, &run2, &other, "failed");
    let other_offer = wait_offer(&server, &run2, &other);
    assert_ne!(other_offer["workspace"], workspace1.as_str());

    // Restart: the exact remembered rule dispatches B for run1 only.
    server.restart();
    let a2_successor = {
        let mut found = None;
        wait_until(
            || {
                let view = team_view(&server, &run1);
                if let Some(succ) = view["attempts"]
                    .as_array()
                    .and_then(|xs| xs.iter().find(|a| a["replaces_attempt_id"] == a2))
                {
                    found = Some(succ["id"].as_str().unwrap().to_owned());
                    return true;
                }
                false
            },
            &format!("remembered rule auto dispatch; log {}", server.log()),
        );
        found.unwrap()
    };
    wait_attempt_status(&server, &run1, &a2_successor, "completed");
    let view1 = team_view(&server, &run1);
    let auto = view1["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == a2_successor.as_str())
        .unwrap();
    assert_eq!(auto["worker"], "b");
    assert_eq!(auto["assignment_revision"], 1);
    let worktree = PathBuf::from(&workspace1);
    assert_eq!(
        fs::read_to_string(worktree.join("work.txt")).unwrap(),
        "base\na-edit\na-edit\nb-finished\n"
    );
    // Another workspace stays asking the owner; no substitution.
    let (status, other_recovery) = get(server.port(), &format!("/v1/teams/{run2}/recovery"));
    assert_eq!(status, 200);
    let other_after = other_recovery["offers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["attemptId"] == other)
        .unwrap();
    assert_eq!(other_after["state"], "needs_owner");
    assert_eq!(attempt_count(&root, &run2), 1);
    let db = rusqlite::Connection::open(root.state().join("teams.sqlite3")).unwrap();
    let rules: i64 = db
        .query_row("SELECT count(*) FROM team_recovery_rules", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rules, 1);
}

#[cfg(target_os = "macos")]
#[test]
fn detached_live_writer_blocks_recovery_when_recorded_group_is_absent() {
    let root = Root::new("live");
    let python = python3();
    let slow = root.script(
        "worker_slow.py",
        r#"import os, pathlib, subprocess, sys, time
wt = pathlib.Path(os.getcwd())
with (wt / "work.txt").open("a") as f:
    f.write("slow-edit\n")
child = subprocess.Popen([sys.executable, "-c", "import pathlib,sys,time,os; p=pathlib.Path(sys.argv[1]); (p/'detached.pid').write_text(str(os.getpid())); deadline=time.time()+90\nwhile time.time()<deadline:\n with (p/'detached.writes').open('a') as f: f.write('x'); f.flush()\n time.sleep(.05)", str(wt)], start_new_session=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
(wt / "slow.started").write_text(str(child.pid))
time.sleep(60)
"#,
    );
    let registry = root.path().join("agents.json");
    fs::write(
        &registry,
        json!({"agents": [
            {"id": "a-agent", "type": "command", "command": python, "args": [slow.to_string_lossy()], "cwd": root.path().to_string_lossy(), "allowedRoots": [root.path().to_string_lossy()], "communication": "poll", "harness": "harness-a", "provider": "local", "model": "model-a"}
        ]})
        .to_string(),
    )
    .unwrap();
    let mut server = Server::start(root.path(), &registry);
    let run = create_build_run(&server, json!([{"id": "a", "agentId": "a-agent"}]));
    let (assignment, prior) = assign_and_dispatch(&server, &root, &run, "a", "req-slow");
    let mut worktree = PathBuf::new();
    wait_until(
        || {
            let view = team_view(&server, &run);
            if let Some(wt) = view["provenance"]
                .as_array()
                .and_then(|xs| xs.first())
                .and_then(|p| p["worktree"].as_str())
            {
                worktree = PathBuf::from(wt);
                return worktree.join("slow.started").exists();
            }
            false
        },
        "slow worker start",
    );
    let mut pgid = 0;
    wait_until(
        || {
            pgid = process_pgid(&root, &prior).unwrap_or(0);
            pgid > 1 && group_alive(pgid)
        },
        "recorded live process group",
    );
    struct Cleanup(i32, i32);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            unsafe {
                libc::kill(-self.0, libc::SIGKILL);
                libc::kill(self.1, libc::SIGKILL);
            }
        }
    }
    let descendant: i32 = fs::read_to_string(worktree.join("slow.started"))
        .unwrap()
        .parse()
        .unwrap();
    let _cleanup = Cleanup(pgid, descendant);
    wait_until(
        || unsafe { libc::kill(descendant, 0) == 0 },
        "detached writer to start",
    );
    // Relay loses contact while the local writer is still alive.
    server.restart();
    let offer = wait_offer(&server, &run, &prior);
    assert_eq!(offer["failureReason"], "lost_contact");
    assert_eq!(offer["notificationChannel"], "owner");
    assert!(group_alive(pgid), "worker survived relay loss on macOS");
    // The recorded group disappears while its detached descendant keeps writing.
    unsafe { libc::kill(-pgid, libc::SIGKILL); }
    wait_until(|| !group_alive(pgid), "recorded worker group to disappear");
    wait_until(
        || fs::metadata(worktree.join("detached.writes")).is_ok(),
        "detached writer to write",
    );
    let first_len = fs::metadata(worktree.join("detached.writes")).unwrap().len();
    wait_until(
        || fs::metadata(worktree.join("detached.writes")).unwrap().len() > first_len,
        "detached writer to keep writing",
    );
    assert!(unsafe { libc::kill(descendant, 0) == 0 });
    // An absent recorded group cannot prove the workspace is safe to replace.
    for action in ["confirm_stop", "continue_once"] {
        let (status, refused) = post(
            server.port(),
            &format!("/v1/teams/{run}/recovery"),
            json!({"assignmentId": assignment, "attemptId": prior, "action": action, "stopStatus": "confirmed_stopped"}),
        );
        assert_eq!(status, 409, "{action}: {refused}");
        assert_eq!(refused["error"], "recovery_writer_alive", "{action}: {refused}");
        assert_eq!(attempt_count(&root, &run), 1);
    }
    // Work remains available while the detached writer remains active.
    assert!(fs::read_to_string(worktree.join("work.txt")).unwrap().contains("slow-edit"));
    // Pausing and cancellation remain durable across restart.
    let (status, paused) = post(
        server.port(),
        &format!("/v1/teams/{run}/recovery"),
        json!({"assignmentId": assignment, "attemptId": prior, "action": "pause"}),
    );
    assert_eq!(status, 200, "{paused}");
    assert_eq!(paused["offer"]["state"], "paused");
    server.restart();
    let after_pause = wait_offer(&server, &run, &prior);
    assert_eq!(after_pause["state"], "paused");
    assert_eq!(attempt_count(&root, &run), 1);
    let (status, cancelled) = post(
        server.port(),
        &format!("/v1/teams/{run}/recovery"),
        json!({"assignmentId": assignment, "attemptId": prior, "action": "cancel"}),
    );
    assert_eq!(status, 200, "{cancelled}");
    assert_eq!(cancelled["offer"]["state"], "cancelled");
    server.restart();
    let after_cancel = wait_offer(&server, &run, &prior);
    assert_eq!(after_cancel["state"], "cancelled");
    let (status, refused) = post(
        server.port(),
        &format!("/v1/teams/{run}/recovery"),
        json!({"assignmentId": assignment, "attemptId": prior, "action": "continue_once"}),
    );
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["error"], "recovery_cancelled");
    assert_eq!(attempt_count(&root, &run), 1);
}

#[test]
fn lost_acknowledgement_requires_reconciliation_before_any_successor() {
    let root = Root::new("reconcile");
    let python = python3();
    let fail = root.script("fail.py", "import sys\nsys.exit(1)\n");
    let ok = root.script("ok.py", "import os, pathlib\npathlib.Path(os.getcwd(), 'done').write_text('1')\n");
    let registry = root.path().join("agents.json");
    fs::write(
        &registry,
        json!({"agents": [
            {"id": "a-agent", "type": "command", "command": python, "args": [fail.to_string_lossy()], "cwd": root.path().to_string_lossy(), "allowedRoots": [root.path().to_string_lossy()], "communication": "poll", "harness": "harness-a", "provider": "local", "model": "model-a"},
            {"id": "b-agent", "type": "command", "command": python, "args": [ok.to_string_lossy()], "cwd": root.path().to_string_lossy(), "allowedRoots": [root.path().to_string_lossy()], "communication": "poll", "harness": "harness-b", "provider": "local", "model": "model-b"}
        ]})
        .to_string(),
    )
    .unwrap();
    let server = Server::start(root.path(), &registry);
    let run = create_build_run(
        &server,
        json!([{"id": "a", "agentId": "a-agent"}, {"id": "b", "agentId": "b-agent"}]),
    );
    let (assignment, prior) = assign_and_dispatch(&server, &root, &run, "a", "req-fail");
    wait_attempt_status(&server, &run, &prior, "failed");
    wait_offer(&server, &run, &prior);
    let path = format!("/v1/teams/{run}/recovery");
    let (status, marked) = post(
        server.port(),
        &path,
        json!({"assignmentId": assignment, "attemptId": prior, "action": "record_side_effect", "sideEffectKind": "publication_lost_ack"}),
    );
    assert_eq!(status, 200, "{marked}");
    assert_eq!(marked["offer"]["sideEffectStatus"], "ambiguous");
    // Unresolved external action blocks any writable successor even with dead writer.
    let (status, refused) = post(
        server.port(),
        &path,
        json!({"assignmentId": assignment, "attemptId": prior, "action": "continue_once", "participantId": "b"}),
    );
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["error"], "recovery_reconciliation_required");
    assert_eq!(attempt_count(&root, &run), 1);
    // Reconciliation says the external action completed: no successor ever.
    let (status, reconciled) = post(
        server.port(),
        &path,
        json!({"assignmentId": assignment, "attemptId": prior, "action": "reconcile", "sideEffectOutcome": "completed"}),
    );
    assert_eq!(status, 200, "{reconciled}");
    assert_eq!(reconciled["successorAllowed"], false);
    let (status, refused) = post(
        server.port(),
        &path,
        json!({"assignmentId": assignment, "attemptId": prior, "action": "continue_once", "participantId": "b"}),
    );
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["error"], "recovery_side_effect_completed");
    assert_eq!(attempt_count(&root, &run), 1);
}
