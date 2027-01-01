//! A dispatched shell worker without MCP uses the freshly built team CLI.
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const BIN: &str = env!("CARGO_BIN_EXE_agent-relay");
const OWNER: &str = "team-cli-test-owner-credential";

const WORKER: &str = r#"
import json, os, subprocess, sys, time
from pathlib import Path

root = Path(os.environ["CONTROL"])
if os.environ.get("STDIO_WORKER"):
    prompt = json.loads(sys.stdin.readline())["task"]["input"]
else:
    prompt = sys.argv[-1]

def save(path, value):
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(value))
    tmp.replace(path)

keys = ["AGENT_RELAY_URL", "AGENT_RELAY_TEAM_ID", "AGENT_RELAY_TEAM_PARTICIPANT_ID",
        "AGENT_RELAY_TEAM_TOKEN", "AGENT_RELAY_WORKER_TOKEN", "AGENT_RELAY_PARENT_TASK_ID",
        "AGENT_RELAY_TOKEN", "AGENT_RELAY_MCP_CONFIG", "PATH"]
save(root / "ready.json", {
    "context": {k: os.environ[k] for k in keys if k in os.environ},
    "prompt": prompt,
})
deadline = time.monotonic() + 60
n = 0
while time.monotonic() < deadline and not (root.parent / "stop").exists():
    request = root / ("command-%d.json" % n)
    if not request.exists():
        time.sleep(.01)
        continue
    command = json.loads(request.read_text())
    if command.get("exit"):
        break
    env = dict(os.environ)
    for k, v in command.get("env", {}).items():
        if v is None:
            env.pop(k, None)
        else:
            env[k] = v
    result = subprocess.run(
        ["/bin/sh", "-c", 'exec agent-relay "$@"', "sh"] + command["args"],
        env=env, text=True, capture_output=True, timeout=20)
    save(root / ("result-%d.json" % n), {
        "code": result.returncode, "stdout": result.stdout, "stderr": result.stderr})
    n += 1
if os.environ.get("STDIO_WORKER"):
    print(json.dumps({"protocolVersion":"relay.adapter/v1","status":"completed","output":"done"}))
"#;

fn wait_for(mut condition: impl FnMut() -> bool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn read_json(path: PathBuf) -> Value {
    serde_json::from_slice(&fs::read(&path).unwrap()).unwrap()
}

struct Relay {
    child: Child,
    root: PathBuf,
    port: u16,
    url: String,
}

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = fs::write(self.root.join("stop"), "");
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Relay {
    fn start() -> Self {
        let root = std::env::temp_dir().join(format!("relay-team-cli-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("home/.config/agent-relay")).unwrap();
        fs::create_dir_all(root.join("old-bin")).unwrap();
        fs::write(root.join("worker.py"), WORKER).unwrap();
        let owner_file = root.join("home/.config/agent-relay/token");
        fs::write(&owner_file, OWNER).unwrap();
        fs::set_permissions(&owner_file, fs::Permissions::from_mode(0o600)).unwrap();
        let old = root.join("old-bin/agent-relay");
        fs::write(&old, "#!/bin/sh\necho old relay >&2\nexit 99\n").unwrap();
        fs::set_permissions(&old, fs::Permissions::from_mode(0o755)).unwrap();

        let python = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|p| p.join("python3"))
            .find(|p| p.is_file())
            .expect("python3 is required for the synthetic worker");
        let mut agents = Vec::new();
        for name in ["shell", "silent", "ordinary", "stdio"] {
            let control = root.join(name);
            fs::create_dir(&control).unwrap();
            let mut env = json!({"CONTROL":control, "AGENT_RELAY_TEAM_TOKEN":"stale-team-token"});
            if name == "stdio" {
                env["STDIO_WORKER"] = json!("1");
            }
            let mut agent = json!({
                "id":name,
                "type": if name == "stdio" {"stdio"} else {"command"},
                "command":python,
                "args":[root.join("worker.py")],
                "cwd":root,
                "env":env,
                "readOnly":{"args":["--read-only"]}
            });
            if name == "silent" {
                agent["communication"] = json!("none");
            }
            agents.push(agent);
        }
        agents.push(json!({"id":"quick","type":"command","command":"/bin/echo","cwd":root,
            "readOnly":{"args":["--read-only"]}}));
        fs::write(root.join("agents.json"), json!({"agents":agents}).to_string()).unwrap();
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut relay = Self {
            child: Self::serve(&root, port),
            root,
            port,
            url: format!("http://127.0.0.1:{port}"),
        };
        relay.wait_until_healthy();
        relay
    }

    fn serve(root: &Path, port: u16) -> Child {
        let log = fs::File::create(root.join("server.log")).unwrap();
        Command::new(BIN)
            .arg("serve")
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", root.join("old-bin").display()),
            )
            .env("HOME", root.join("home"))
            .env("XDG_STATE_HOME", root.join("xdg"))
            .env("AGENT_RELAY_AGENTS_FILE", root.join("agents.json"))
            .env("AGENT_RELAY_STATE_DIR", root.join("state"))
            .env("AGENT_RELAY_TOKEN", OWNER)
            .env("AGENT_RELAY_PORT", port.to_string())
            .env("AGENT_RELAY_HOST", "127.0.0.1")
            .env("AGENT_RELAY_PREFERENCES_FILE", root.join("preferences.json"))
            .env("AGENT_RELAY_SYSCTL", "")
            .env("AGENT_RELAY_PMSET", "")
            .current_dir(root)
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log))
            .spawn()
            .unwrap()
    }

    fn wait_until_healthy(&mut self) {
        wait_for(
            || {
                assert!(
                    self.child.try_wait().unwrap().is_none(),
                    "relay exited: {}",
                    fs::read_to_string(self.root.join("server.log")).unwrap_or_default()
                );
                ureq::get(&format!("{}/healthz", self.url)).call().is_ok()
            },
            "relay startup",
        );
    }

    fn restart(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        self.child = Self::serve(&self.root, self.port);
        self.wait_until_healthy();
    }

    fn teams_db(&self) -> rusqlite::Connection {
        let db = rusqlite::Connection::open(self.root.join("state/teams.sqlite3")).unwrap();
        db.busy_timeout(Duration::from_secs(10)).unwrap();
        db
    }

    fn a_day_passes(&self, team: &str) {
        self.teams_db()
            .execute_batch(&format!(
                "UPDATE runs SET created=created-86400,window_started=window_started-86400 WHERE id='{team}';
                 UPDATE events SET created=created-86400 WHERE run_id='{team}';"
            ))
            .unwrap();
    }

    fn api(&self, method: &str, path: &str, token: &str, body: Option<Value>) -> (u16, Value) {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(10))
            .build();
        let req = agent
            .request(method, &format!("{}{}", self.url, path))
            .set("Authorization", &format!("Bearer {token}"));
        let response = match body {
            Some(body) => req.send_json(body),
            None => req.call(),
        };
        match response {
            Ok(r) | Err(ureq::Error::Status(_, r)) => {
                let status = r.status();
                (status, r.into_json().unwrap_or(Value::Null))
            }
            Err(e) => panic!("{method} {path}: {e}"),
        }
    }

    fn ok(&self, method: &str, path: &str, body: Option<Value>) -> Value {
        let (status, value) = self.api(method, path, OWNER, body);
        assert!((200..300).contains(&status), "{method} {path}: {status} {value}");
        value
    }

    fn create_team(&self, worker: &str) -> (String, String) {
        let created = self.ok(
            "POST",
            "/v1/teams",
            Some(json!({"objective":"Shell worker test","participants":[
                {"id":"worker","agentId":worker},
                {"id":"peer","agentId":"ordinary"}
            ]})),
        );
        let id = created["team"]["id"].as_str().unwrap().to_owned();
        let assigned = self.ok(
            "POST",
            &format!("/v1/teams/{id}/assignments"),
            Some(json!({"participantId":"worker","assignment":"Inspect the project","purpose":"research"})),
        );
        let assignment = assigned["team"]["assignments"][0]["id"]
            .as_str()
            .or_else(|| assigned["assignment"]["id"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                self.view(&id)["assignments"][0]["id"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            });
        (id, assignment)
    }

    fn view(&self, team: &str) -> Value {
        self.ok("GET", &format!("/v1/teams/{team}"), None)["team"].clone()
    }

    fn dispatch(&self, team: &str, assignment: &str, worker: &str) -> String {
        let result = self.ok(
            "POST",
            &format!("/v1/teams/{team}/dispatch"),
            Some(json!({"assignmentId":assignment,"requestId":"dispatch"})),
        );
        self.ready(worker);
        result["attempt"]["task_id"].as_str().unwrap().to_owned()
    }

    fn finished_team(&self, objective_worker: &str) -> (String, String) {
        let (team, assignment) = self.create_team(objective_worker);
        self.ok(
            "POST",
            &format!("/v1/teams/{team}/dispatch"),
            Some(json!({"assignmentId":assignment,"requestId":"dispatch"})),
        );
        self.completed_attempts(&team, 1);
        (team, assignment)
    }

    fn attempts(&self, team: &str) -> Vec<Value> {
        self.view(team)["attempts"].as_array().unwrap().clone()
    }

    fn completed_attempts(&self, team: &str, count: usize) -> Vec<Value> {
        wait_for(
            || {
                let attempts = self.attempts(team);
                attempts.len() >= count && attempts.iter().all(|a| a["status"] == "completed")
            },
            &format!("{count} completed attempts"),
        );
        let attempts = self.attempts(team);
        assert_eq!(attempts.len(), count, "{attempts:?}");
        attempts
    }

    fn unread(&self, team: &str, token: &str) -> Vec<Value> {
        let path = format!("/v1/teams/{team}/inbox?unreadOnly=true");
        let (status, inbox) = self.api("GET", &path, token, None);
        assert_eq!(status, 200, "{inbox}");
        inbox["events"].as_array().unwrap().clone()
    }

    fn credential(&self, team: &str, participant: &str) -> String {
        self.ok(
            "POST",
            &format!("/v1/teams/{team}/credentials"),
            Some(json!({"participantId":participant})),
        )["token"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn ask(&self, team: &str, token: &str, recipient: &str, question: &str) -> String {
        let assignment = self.view(team)["assignments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["participant_id"] != recipient)
            .unwrap()["id"]
            .clone();
        let (status, asked) = self.api(
            "POST",
            &format!("/v1/teams/{team}/messages"),
            token,
            Some(json!({"recipientId":recipient,"body":question,"kind":"question","assignmentId":assignment})),
        );
        assert_eq!(status, 200, "{asked}");
        event(&self.view(team), question)["id"].as_str().unwrap().to_owned()
    }

    fn ready(&self, worker: &str) -> Value {
        let path = self.root.join(worker).join("ready.json");
        wait_for(|| path.exists(), &format!("{worker} worker"));
        read_json(path)
    }

    fn context(&self, worker: &str) -> BTreeMap<String, String> {
        serde_json::from_value(self.ready(worker)["context"].clone()).unwrap()
    }

    fn run_worker(&self, worker: &str, request: Value) -> Option<Value> {
        let dir = self.root.join(worker);
        let mut index = 0;
        while dir.join(format!("command-{index}.json")).exists() {
            index += 1;
        }
        let tmp = dir.join("request.tmp");
        fs::write(&tmp, request.to_string()).unwrap();
        fs::rename(tmp, dir.join(format!("command-{index}.json"))).unwrap();
        if request["exit"] == true {
            return None;
        }
        let result = dir.join(format!("result-{index}.json"));
        wait_for(|| result.exists(), "worker command");
        let value = read_json(result);
        let output = format!("{}{}", value["stdout"], value["stderr"]);
        assert!(!output.contains(OWNER), "owner credential leaked");
        let context = self.context(worker);
        for key in ["AGENT_RELAY_TEAM_TOKEN", "AGENT_RELAY_WORKER_TOKEN"] {
            if let Some(token) = context.get(key).filter(|t| !t.is_empty()) {
                assert!(!output.contains(token), "worker credential leaked");
            }
        }
        Some(value)
    }

    fn cli(&self, worker: &str, args: &[&str], env: Value) -> Value {
        self.run_worker(worker, json!({"args":args,"env":env}))
            .unwrap()
    }

    fn success(&self, worker: &str, args: &[&str]) -> Value {
        let result = self.cli(worker, args, json!({}));
        assert_eq!(result["code"], 0, "{args:?}: {result}");
        serde_json::from_str(result["stdout"].as_str().unwrap()).unwrap()
    }

    fn denied(&self, worker: &str, args: &[&str], env: Value) -> String {
        let result = self.cli(worker, args, env);
        assert_ne!(result["code"], 0, "command unexpectedly succeeded: {args:?}");
        assert_eq!(result["stdout"], "", "denied command printed data");
        result["stderr"].as_str().unwrap().to_owned()
    }

    fn finish(&self, worker: &str, task: &str) {
        self.run_worker(worker, json!({"exit":true}));
        wait_for(
            || {
                let value = self.ok("GET", &format!("/v1/tasks/{task}"), None);
                value["status"] == "completed"
                    || value["status"] == "failed"
                    || value["status"] == "cancelled"
            },
            "worker completion",
        );
    }

    fn direct(&self, context: &BTreeMap<String, String>, args: &[&str]) -> std::process::Output {
        Command::new(BIN)
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.root.join("home"))
            .envs(context)
            .current_dir(&self.root)
            .output()
            .unwrap()
    }
}

fn event<'a>(team: &'a Value, body: &str) -> &'a Value {
    team["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["body"] == body)
        .unwrap_or_else(|| panic!("event not found: {body}"))
}

fn two_wake_rounds() {
    std::thread::sleep(Duration::from_secs(5));
}

const EXACT: &str = "\n  Linux only:\n\t- naïve ✓  \n\n";

#[test]
fn an_answer_reaches_the_inbox_of_the_lead_that_asked_in_its_exact_words() {
    let relay = Relay::start();
    let (team, _) = relay.create_team("quick");
    let questions = format!("/v1/teams/{team}/questions");
    relay.ok("POST", &questions, Some(json!({"question":"Which platform?"})));
    let question = event(&relay.view(&team), "Which platform?")["id"].clone();
    let answer = format!("{questions}/{}", question.as_str().unwrap());
    assert_eq!(relay.api("POST", &answer, OWNER, Some(json!({"answer":" \n"}))).0, 400);
    relay.ok("POST", &answer, Some(json!({"answer":EXACT})));

    let (status, repeated) = relay.api("POST", &answer, OWNER, Some(json!({"answer":EXACT})));
    assert_eq!((status, &repeated["error"]), (409, &json!("question_resolved")));
    let unread = relay.unread(&team, OWNER);
    assert_eq!(unread.len(), 1, "{unread:?}");
    assert_eq!(unread[0]["kind"], "user_answer");
    assert_eq!(unread[0]["body"], EXACT);
    assert_eq!(unread[0]["thread_id"], question);
    let worker = relay.credential(&team, "worker");
    let (_, shared) = relay.api("GET", &format!("/v1/teams/{team}"), &worker, None);
    assert_eq!(event(&shared["team"], EXACT)["kind"], "user_answer");
}

#[test]
fn only_an_answer_passes_the_time_limit() {
    let relay = Relay::start();
    let (team, assignment) = relay.create_team("quick");
    let base = format!("/v1/teams/{team}");
    for question in ["Which platform?", "Which version?"] {
        relay.ok("POST", &format!("{base}/questions"), Some(json!({"question":question})));
    }
    let question = event(&relay.view(&team), "Which platform?")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let worker = relay.credential(&team, "worker");
    let request = relay.ask(&team, &worker, "lead", "Is this enough?");
    relay.a_day_passes(&team);
    relay.ok(
        "POST",
        &format!("{base}/questions/{question}"),
        Some(json!({"answer":"Linux"})),
    );
    assert_eq!(relay.unread(&team, OWNER).last().unwrap()["body"], "Linux");

    for (action, body) in [
        ("messages", json!({"recipientId":"worker","body":"One more thing"})),
        ("messages", json!({"recipientId":"worker","body":"More","replyTo":request,"kind":"request"})),
        ("messages", json!({"recipientId":"worker","body":"More","replyTo":request,"requestKind":"question"})),
        ("assignments", json!({"participantId":"peer","assignment":"More","purpose":"research"})),
        ("dispatch", json!({"assignmentId":assignment,"requestId":"late"})),
        ("questions", json!({"question":"Another one?"})),
        ("summary", json!({"summary":"Late"})),
    ] {
        let (status, refused) =
            relay.api("POST", &format!("{base}/{action}"), OWNER, Some(body));
        assert_eq!((status, &refused["error"]), (409, &json!("time_limit")), "{action}");
    }

    let open = event(&relay.view(&team), "Which version?")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let answer = format!("{base}/questions/{open}");
    relay.ok("POST", &format!("{base}/close"), Some(json!({})));
    let (status, refused) = relay.api("POST", &answer, OWNER, Some(json!({"answer":"2"})));
    assert_eq!((status, &refused["error"]), (409, &json!("run_closed")));
    relay.ok("POST", &format!("{base}/reopen"), Some(json!({"phase":"review"})));
    relay.ok("POST", &answer, Some(json!({"answer":"2"})));
}

#[test]
fn a_late_answer_starts_the_idle_asker_once() {
    let mut relay = Relay::start();
    let (team, assignment) = relay.finished_team("quick");
    let worker = relay.credential(&team, "worker");
    let question = relay.ask(&team, &worker, "lead", "Which version?");
    let claimed = relay.ok("POST", "/v1/inbox/claim", Some(json!({"recipient":"lead"})));
    let receipt = claimed["items"][0]["receipt"].clone();
    let questions = format!("/v1/teams/{team}/questions");
    relay.ok("POST", &questions, Some(json!({"question":"The worker needs a version"})));
    let for_owner = event(&relay.view(&team), "The worker needs a version")["id"].clone();

    relay.a_day_passes(&team);
    relay
        .teams_db()
        .execute_batch(&format!(
            "INSERT INTO events(id,run_id,kind,actor,recipient,body,created) VALUES('new work','{team}','message','lead','worker','One more thing',unixepoch());
             INSERT INTO deliveries(event_id,recipient) VALUES('new work','worker');"
        ))
        .unwrap();
    let messages = format!("/v1/teams/{team}/messages");
    let late = json!({"recipientId":"lead","body":"Anyone?","assignmentId":assignment});
    let (status, refused) = relay.api("POST", &messages, &worker, Some(late));
    assert_eq!((status, &refused["error"]), (409, &json!("time_limit")));

    relay.ok(
        "POST",
        &format!("{questions}/{}", for_owner.as_str().unwrap()),
        Some(json!({"answer":"Version 2"})),
    );
    relay.ok(
        "POST",
        &messages,
        Some(json!({"recipientId":"worker","replyTo":question,"body":EXACT})),
    );
    let woken = relay.completed_attempts(&team, 2);
    let words = json!(EXACT).to_string();
    assert!(woken[1]["prompt"].as_str().unwrap().contains(&words), "{woken:?}");
    let unread = relay.unread(&team, &worker);
    assert_eq!(unread.iter().filter(|e| e["body"] == EXACT).count(), 1, "{unread:?}");
    let for_lead = relay.unread(&team, OWNER);
    assert_eq!(for_lead.len(), 1, "{for_lead:?}");
    assert_eq!(for_lead[0]["body"], "Version 2");
    relay.ok(
        "POST",
        "/v1/inbox/ack",
        Some(json!({"recipient":"lead","surface":"team","sourceId":team,"id":question,"receipt":receipt})),
    );

    relay.restart();
    two_wake_rounds();
    relay.completed_attempts(&team, 2);
}

#[test]
fn an_answer_from_before_the_time_limit_starts_nobody_after_it() {
    let mut relay = Relay::start();
    let (team, assignment) = relay.create_team("shell");
    let task = relay.dispatch(&team, &assignment, "shell");
    let worker = relay.context("shell")["AGENT_RELAY_TEAM_TOKEN"].clone();
    let question = relay.ask(&team, &worker, "lead", "Which version?");
    relay.ok(
        "POST",
        &format!("/v1/teams/{team}/messages"),
        Some(json!({"recipientId":"worker","replyTo":question,"body":"Version 2"})),
    );
    relay.a_day_passes(&team);
    relay.finish("shell", &task);
    relay.restart();
    two_wake_rounds();
    relay.completed_attempts(&team, 1);
    assert_eq!(relay.unread(&team, &relay.credential(&team, "worker"))[1]["body"], "Version 2");
}

#[test]
fn a_blocker_and_a_review_request_each_start_an_idle_teammate_once() {
    let relay = Relay::start();
    let (team, _) = relay.finished_team("quick");
    for (index, kind) in ["blocker", "review_request"].into_iter().enumerate() {
        let sent = relay.ok(
            "POST",
            &format!("/v1/teams/{team}/messages"),
            Some(json!({"recipientId":"worker","body":kind,"kind":kind})),
        );
        let woken = sent["wake"].as_array().unwrap().iter().filter(|w| w["status"] == "dispatched");
        assert_eq!(woken.count(), 1, "{kind}: {}", sent["wake"]);
        relay.completed_attempts(&team, index + 2);
    }
    two_wake_rounds();
    relay.completed_attempts(&team, 3);
}

#[test]
fn a_message_the_worker_replied_to_or_acknowledged_starts_no_second_run() {
    let relay = Relay::start();
    for (worker, command) in [("shell", "reply"), ("stdio", "ack")] {
        let (team, assignment) = relay.create_team(worker);
        let task = relay.dispatch(&team, &assignment, worker);
        relay.ok(
            "POST",
            &format!("/v1/teams/{team}/messages"),
            Some(json!({"recipientId":"worker","body":"Which version?","kind":"question"})),
        );
        let id = event(&relay.view(&team), "Which version?")["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut args = vec!["team", command, &id];
        if command == "reply" {
            args.push("Version 2");
        }
        relay.success(worker, &args);
        relay.finish(worker, &task);
        two_wake_rounds();
        assert_eq!(relay.attempts(&team).len(), 1, "{command}");
    }
}

#[test]
fn a_question_that_the_lead_answered_for_a_busy_teammate_starts_no_run_for_it() {
    let relay = Relay::start();
    let (team, assignment) = relay.create_team("shell");
    relay.ok(
        "POST",
        &format!("/v1/teams/{team}/assignments"),
        Some(json!({"participantId":"peer","assignment":"Review the project","purpose":"research"})),
    );
    let task = relay.dispatch(&team, &assignment, "shell");
    let peer = relay.credential(&team, "peer");
    let question = relay.ask(&team, &peer, "worker", "Which version?");
    relay.ok(
        "POST",
        &format!("/v1/teams/{team}/messages"),
        Some(json!({"recipientId":"peer","replyTo":question,"body":"Version 2"})),
    );
    relay.finish("shell", &task);
    two_wake_rounds();
    relay.completed_attempts(&team, 1);
}

#[test]
fn dispatched_shell_worker_reads_replies_and_sends_without_mcp() {
    let relay = Relay::start();
    for worker in ["shell", "stdio"] {
        let (team, assignment) = relay.create_team(worker);
        let base = format!("/v1/teams/{team}");
        relay.ok(
            "POST",
            &format!("{base}/assignments"),
            Some(json!({"participantId":"peer","assignment":"Review the project","purpose":"research"})),
        );
        let peer_assignment = relay.view(&team)["assignments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["participant_id"] == "peer")
            .unwrap()["id"]
            .clone();
        let minted = relay.ok(
            "POST",
            &format!("{base}/credentials"),
            Some(json!({"participantId":"peer"})),
        );
        let peer = minted["token"].as_str().unwrap();
        let (status, sent) = relay.api(
            "POST",
            &format!("{base}/messages"),
            peer,
            Some(json!({"recipientId":"worker","body":"Which version?","requestKind":"question","assignmentId":peer_assignment})),
        );
        assert_eq!(status, 200, "{sent}");
        let request = event(&relay.view(&team), "Which version?").clone();
        let request_id = request["id"].as_str().unwrap();

        relay.ok(
            "POST",
            &format!("{base}/messages"),
            Some(json!({"recipientId":"worker","body":"Already handled"})),
        );
        let handled = event(&relay.view(&team), "Already handled")["id"].clone();
        relay.ok(
            "POST",
            &format!("{base}/messages"),
            Some(json!({"recipientId":"peer","body":"Private message for peer"})),
        );

        let task = relay.dispatch(&team, &assignment, worker);
        let context = relay.context(worker);
        assert!(!context.contains_key("AGENT_RELAY_TOKEN"));
        assert!(relay.ready(worker)["prompt"]
            .as_str()
            .unwrap()
            .contains("If team MCP tools are unavailable"));

        let (status, ack) = relay.api(
            "POST",
            &format!("{base}/ack"),
            &context["AGENT_RELAY_TEAM_TOKEN"],
            Some(json!({"eventId":handled})),
        );
        assert_eq!(status, 200, "{ack}");

        let status = relay.success(worker, &["team", "status"]);
        assert_eq!(status["teamId"], team);
        assert_eq!(status["participantId"], "worker");
        assert_eq!(status["participants"], json!(["lead", "peer"]));

        let inbox = relay.success(worker, &["team", "inbox"]);
        let events = inbox["events"].as_array().unwrap();
        assert!(events.iter().any(|e| e["id"] == request_id), "{inbox}");
        assert!(events.iter().all(|e| e["recipient"] == "worker"), "{inbox}");
        assert!(!events.iter().any(|e| e["id"] == handled), "{inbox}");
        assert_eq!(relay.success(worker, &["team", "inbox"]), inbox);
        assert!(event(&relay.view(&team), "Which version?")["acknowledged"].is_null());

        relay.success(worker, &["team", "reply", request_id, "Use version 2"]);
        relay.success(worker, &["team", "send", "peer", "- new shell message"]);
        let before = relay.view(&team);
        relay.denied(worker, &["team", "reply", request_id, "Duplicate answer"], json!({}));

        let (status, peer_inbox) =
            relay.api("GET", &format!("{base}/inbox?unreadOnly=true"), peer, None);
        assert_eq!(status, 200);
        let received = peer_inbox["events"].as_array().unwrap();
        let reply = received.iter().find(|e| e["body"] == "Use version 2").unwrap();
        assert_eq!(reply["actor"], "worker");
        assert_eq!(reply["recipient"], "peer");
        assert_eq!(reply["reply_to"], request_id);
        assert_eq!(reply["thread_id"], request["thread_id"]);
        assert_eq!(reply["assignment_id"], peer_assignment);
        let message = received
            .iter()
            .find(|e| e["body"] == "- new shell message")
            .unwrap();
        assert_eq!(message["actor"], "worker");
        assert_eq!(message["assignment_id"], assignment);
        assert_eq!(relay.view(&team)["events"], before["events"]);
        assert!(!before["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["body"] == "Duplicate answer"));
        assert_eq!(
            relay.ok("GET", &format!("{base}/requests"), None)["requests"],
            json!([])
        );

        // Existing participant MCP still reaches the same inbox.
        let mcp_input = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"get_team_inbox","arguments":{"teamId":team,"unreadOnly":true}}});
        let mut child = Command::new(BIN)
            .arg("mcp")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", relay.root.join("home"))
            .env("AGENT_RELAY_URL", &relay.url)
            .env("AGENT_RELAY_TEAM_TOKEN", peer)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        writeln!(child.stdin.take().unwrap(), "{mcp_input}").unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("Use version 2"));

        relay.finish(worker, &task);
        let output = relay.direct(&context, &["team", "status"]);
        assert!(!output.status.success(), "finished worker retained access");
        assert!(!String::from_utf8_lossy(&output.stderr)
            .contains(&context["AGENT_RELAY_TEAM_TOKEN"]));
    }

    let owner = BTreeMap::from([
        ("AGENT_RELAY_URL".to_owned(), relay.url.clone()),
        ("AGENT_RELAY_TOKEN".to_owned(), OWNER.to_owned()),
    ]);
    let inbox = relay.direct(&owner, &["inbox", "peek", "--as", "lead", "--json"]);
    assert!(
        inbox.status.success(),
        "{}",
        String::from_utf8_lossy(&inbox.stderr)
    );
}

#[test]
fn team_cli_fails_closed_without_owner_fallback() {
    let relay = Relay::start();
    let (team, assignment) = relay.create_team("shell");
    let (other, _) = relay.create_team("silent");
    let base = format!("/v1/teams/{team}");
    let other_base = format!("/v1/teams/{other}");
    relay.ok(
        "POST",
        &format!("{other_base}/messages"),
        Some(json!({"recipientId":"worker","body":"Other team secret","requestKind":"question"})),
    );
    let other_request = event(&relay.view(&other), "Other team secret")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    relay.ok(
        "POST",
        &format!("{base}/messages"),
        Some(json!({"recipientId":"worker","body":"Answer me","requestKind":"question"})),
    );
    let request = event(&relay.view(&team), "Answer me")["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let task = relay.dispatch(&team, &assignment, "shell");
    let context = relay.context("shell");
    let token = context["AGENT_RELAY_TEAM_TOKEN"].clone();
    let other_token = relay.ok(
        "POST",
        &format!("{other_base}/credentials"),
        Some(json!({"participantId":"worker"})),
    )["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let commands: Vec<Vec<&str>> = vec![
        vec!["team", "status"],
        vec!["team", "inbox"],
        vec!["team", "send", "lead", "Unauthorized message"],
        vec!["team", "reply", &request, "Unauthorized reply"],
        vec!["team", "ack", &request],
    ];
    let owner_env = json!({
        "AGENT_RELAY_TOKEN":OWNER,
        "A2A_RELAY_TOKEN":OWNER,
        "AGENT_RELAY_TOKEN_FILE":relay.root.join("home/.config/agent-relay/token"),
        "A2A_RELAY_URL":relay.url
    });
    let with = |key: &str, value: Value| {
        let mut env = owner_env.clone();
        env[key] = value;
        env
    };
    let mut invalid = Vec::new();
    for key in [
        "AGENT_RELAY_URL",
        "AGENT_RELAY_TEAM_ID",
        "AGENT_RELAY_TEAM_PARTICIPANT_ID",
        "AGENT_RELAY_TEAM_TOKEN",
    ] {
        invalid.push(with(key, Value::Null));
        invalid.push(with(key, json!("")));
    }
    invalid.extend([
        with("AGENT_RELAY_TEAM_ID", json!(other)),
        with("AGENT_RELAY_TEAM_ID", json!("../tasks")),
        with("AGENT_RELAY_TEAM_TOKEN", json!(other_token)),
        with("AGENT_RELAY_TEAM_TOKEN", json!("invalid-team-token")),
        with("AGENT_RELAY_TEAM_TOKEN", json!(OWNER)),
        with("AGENT_RELAY_TEAM_TOKEN", json!(format!("{token}\ninvalid"))),
        with("AGENT_RELAY_TEAM_PARTICIPANT_ID", json!("peer")),
        with("AGENT_RELAY_WORKER_TOKEN", json!(token)),
        with("AGENT_RELAY_PARENT_TASK_ID", json!("ordinary-task")),
        with("AGENT_RELAY_URL", json!("http://example.com")),
        with(
            "AGENT_RELAY_URL",
            json!(format!("http://user:{token}@127.0.0.1:1")),
        ),
    ]);
    let before = (relay.view(&team)["events"].clone(), relay.view(&other)["events"].clone());
    for env in invalid {
        for command in &commands {
            let error = relay.denied("shell", command, env.clone());
            assert!(!error.contains(&other_token));
        }
    }
    for args in [
        vec!["team", "status", "--team-id", other.as_str()],
        vec!["team", "send", "lead", "spoof", "--sender", "lead"],
        vec!["team", "reply", request.as_str(), "spoof", "--participant-id", "peer"],
        vec!["team", "status", "--token", token.as_str()],
        vec!["team", "inbox", "lead"],
        vec!["team", "reply", other_request.as_str(), "Cross-team reply"],
        vec!["team", "ack", other_request.as_str()],
        vec!["team", "send", "outsider", "Unknown recipient"],
        vec!["inbox", "peek", "--as", "lead", "--json"],
    ] {
        relay.denied("shell", &args, json!({}));
    }
    assert_eq!(
        before,
        (relay.view(&team)["events"].clone(), relay.view(&other)["events"].clone())
    );

    // A secret accidentally included in a message is not echoed by the CLI.
    relay.ok(
        "POST",
        &format!("{base}/messages"),
        Some(json!({"recipientId":"worker","body":format!("accidental {token}")})),
    );
    let redacted = relay.cli("shell", &["team", "inbox"], owner_env.clone());
    assert_eq!(redacted["code"], 0, "{redacted}");
    assert!(redacted["stdout"].as_str().unwrap().contains("[redacted]"));

    // The existing database's read-only restriction still applies to writes.
    let database = relay.root.join("state/teams.sqlite3");
    let writable = fs::metadata(&database).unwrap().permissions();
    fs::set_permissions(&database, fs::Permissions::from_mode(0o444)).unwrap();
    let can_write = fs::OpenOptions::new().write(true).open(&database).is_ok();
    if !can_write {
        relay.success("shell", &["team", "inbox"]);
        relay.denied("shell", &["team", "send", "lead", "Read-only message"], json!({}));
        relay.denied("shell", &["team", "reply", &request, "Read-only reply"], json!({}));
    }
    fs::set_permissions(&database, writable).unwrap();

    relay.ok("POST", &format!("{base}/close"), Some(json!({"summary":"Done"})));
    for command in &commands {
        relay.denied("shell", command, owner_env.clone());
    }
    relay.ok(
        "POST",
        &format!("{base}/reopen"),
        Some(json!({"phase":"exploration"})),
    );
    for command in &commands {
        relay.denied("shell", command, owner_env.clone());
    }
    relay.finish("shell", &task);

    // A non-team worker has no team context. Neither worker can access another team.
    let silent_team = relay.create_team("silent");
    relay.dispatch(&silent_team.0, &silent_team.1, "silent");
    let submitted = relay.ok(
        "POST",
        "/v1/tasks",
        Some(json!({"agentId":"ordinary","input":"Wait for instructions"})),
    );
    assert!(submitted["id"].is_string());
    relay.ready("ordinary");
    for worker in ["silent", "ordinary"] {
        if worker == "silent" {
            // Native Relay retains a participant credential scoped to this worker's own team.
            assert_eq!(relay.success(worker, &["team", "status"])["teamId"], silent_team.0);
            for command in &commands {
                relay.denied(worker, command, json!({"AGENT_RELAY_TEAM_ID":team}));
            }
        } else {
            for command in &commands {
                relay.denied(worker, command, owner_env.clone());
            }
        }
        let context = relay.context(worker);
        let token = if worker == "ordinary" {
            assert!(!context.contains_key("AGENT_RELAY_TEAM_TOKEN"));
            &context["AGENT_RELAY_WORKER_TOKEN"]
        } else {
            &context["AGENT_RELAY_TEAM_TOKEN"]
        };
        let mut forged = context.clone();
        forged.remove("AGENT_RELAY_PARENT_TASK_ID");
        forged.remove("AGENT_RELAY_WORKER_TOKEN");
        forged.insert("AGENT_RELAY_TEAM_ID".into(), team.clone());
        forged.insert("AGENT_RELAY_TEAM_PARTICIPANT_ID".into(), "worker".into());
        forged.insert("AGENT_RELAY_TEAM_TOKEN".into(), token.clone());
        for command in &commands {
            let output = relay.direct(&forged, command);
            assert!(!output.status.success());
            assert!(output.stdout.is_empty());
            assert!(!String::from_utf8_lossy(&output.stderr).contains(token));
        }
    }
}
