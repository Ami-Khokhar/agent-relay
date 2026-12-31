//! #990: scoped ACP credentials obey existing Relay team authorization.
use serde_json::{json, Value};
use std::{fs, net::{TcpListener, TcpStream}, path::PathBuf, process::{Child, Command, Stdio}, time::{Duration, Instant}};

const OWNER: &str = "synthetic-owner-990";
struct Server { child: Child, dir: PathBuf, port: u16 }
impl Drop for Server {
    fn drop(&mut self) { let _ = self.child.kill(); let _ = self.child.wait(); let _ = fs::remove_dir_all(&self.dir); }
}

fn call(port: u16, method: &str, path: &str, token: Option<&str>, body: &str) -> (u16, Value) {
    let url = format!("http://127.0.0.1:{port}{path}");
    let mut req = if method == "GET" { ureq::get(&url) } else { ureq::post(&url) };
    if let Some(token) = token { req = req.set("Authorization", &format!("Bearer {token}")); }
    let result = if body.is_empty() { req.call() } else { req.set("Content-Type", "application/json").send_string(body) };
    match result {
        Ok(r) => (r.status(), r.into_json().unwrap()),
        Err(ureq::Error::Status(code, r)) => (code, r.into_json().unwrap_or(Value::Null)),
        Err(e) => panic!("{method} {path}: {e}"),
    }
}

fn start_server() -> Server {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos();
    let dir = std::env::temp_dir().join(format!("relay-acp-mcp-990-{}-{nanos}", std::process::id()));
    fs::create_dir_all(dir.join("state")).unwrap();
    let dir = fs::canonicalize(&dir).unwrap();
    let agents = dir.join("agents.json");
    fs::write(&agents, json!({"roles": {"worker": {"description": "Worker", "prompt": "Work."}},
        "agents": [{"id": "worker-agent", "type": "command", "command": "/bin/true", "cwd": "/", "communication": "poll"}]}).to_string()).unwrap();
    let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    let log = fs::File::create(dir.join("server.log")).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_agent-relay")).arg("serve")
        .env("AGENT_RELAY_PORT", port.to_string()).env("AGENT_RELAY_HOST", "127.0.0.1")
        .env("AGENT_RELAY_TOKEN", OWNER).env("AGENT_RELAY_TOKEN_FILE", dir.join("unused-token"))
        .env("AGENT_RELAY_AGENTS_FILE", &agents).env("AGENT_RELAY_STATE_DIR", dir.join("state"))
        .env("AGENT_RELAY_PREFERENCES_FILE", dir.join("preferences.json"))
        .env("HOME", dir.join("home")).env("XDG_STATE_HOME", dir.join("xdg"))
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN")
        .env_remove("AGENT_RELAY_TEAM_ID").env_remove("AGENT_RELAY_TEAM_PARTICIPANT_ID")
        .env_remove("AGENT_RELAY_PARENT_TASK_ID").env_remove("A2A_RELAY_TOKEN")
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::from(log)).spawn().unwrap();
    let mut server = Server { child, dir, port };
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() && matches!(call(port, "GET", "/healthz", None, ""), (200, _)) { break; }
        if let Some(status) = server.child.try_wait().unwrap() {
            let text = fs::read_to_string(server.dir.join("server.log")).unwrap_or_default();
            panic!("server exited {status}: {text}");
        }
        assert!(Instant::now() < deadline, "relay did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    server
}

fn create_team(port: u16, objective: &str) -> String {
    let body = json!({"objective": objective, "participants": [{"id": "worker", "agentId": "worker-agent", "role": "worker"}]}).to_string();
    let (status, created) = call(port, "POST", "/v1/teams", Some(OWNER), &body);
    assert_eq!(status, 201, "{created}");
    created["team"]["id"].as_str().unwrap().to_owned()
}
fn mint(port: u16, run: &str) -> String {
    let (status, minted) = call(port, "POST", &format!("/v1/teams/{run}/credentials"), Some(OWNER), &json!({"participantId": "worker"}).to_string());
    assert_eq!(status, 201, "{minted}");
    minted["token"].as_str().unwrap().to_owned()
}
fn inbox(port: u16, run: &str, token: &str) -> (u16, Value) {
    call(port, "GET", &format!("/v1/teams/{run}/inbox"), Some(token), "")
}

#[test]
fn scoped_participant_tokens_cannot_cross_teams_and_remint_revokes_the_old_token() {
    let server = start_server();
    let port = server.port;
    let (team_a, team_b) = (create_team(port, "team a"), create_team(port, "team b"));
    let (token_a, token_b) = (mint(port, &team_a), mint(port, &team_b));
    for (run, text) in [(&team_a, "only-team-a"), (&team_b, "only-team-b")] {
        let (status, sent) = call(port, "POST", &format!("/v1/teams/{run}/messages"), Some(OWNER), &json!({"recipientId": "worker", "body": text}).to_string());
        assert_eq!(status, 200, "{sent}");
    }
    let (status, own_a) = inbox(port, &team_a, &token_a);
    assert_eq!(status, 200, "{own_a}");
    assert!(own_a.to_string().contains("only-team-a") && !own_a.to_string().contains("only-team-b"));
    let (status, denied) = inbox(port, &team_b, &token_a);
    assert_eq!((status, denied["error"].clone()), (403, json!("forbidden")), "{denied}");
    let (status, denied) = inbox(port, &team_a, &token_b);
    assert_eq!((status, denied["error"].clone()), (403, json!("forbidden")), "{denied}");
    let fresh_a = mint(port, &team_a);
    assert_ne!(token_a, fresh_a);
    assert_eq!(inbox(port, &team_a, &token_a).0, 403, "old token still accepted after re-mint");
    assert_eq!(inbox(port, &team_a, &fresh_a).0, 200);
    let (status, own_b) = inbox(port, &team_b, &token_b);
    assert_eq!(status, 200, "{own_b}");
    assert!(own_b.to_string().contains("only-team-b"));
}
