use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct State {
    tasks: HashMap<String, Value>,
    deny: HashSet<String>,
    revoke_after_wait: HashSet<String>,
    denied_reads: usize,
    worker_revoked: bool,
    shutdown: bool,
    next: usize,
}

struct Fixture {
    url: String,
    shared: Arc<(Mutex<State>, Condvar)>,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl Fixture {
    fn new() -> Self {
        let shared = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let (shared_thread, stop_thread) = (shared.clone(), stop.clone());
        let join = thread::spawn(move || {
            while !stop_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let shared = shared_thread.clone();
                        thread::spawn(move || handle(stream, shared));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            url,
            shared,
            stop,
            join: Some(join),
        }
    }

    fn add_task(&self, id: &str, status: &str, parent: Option<&str>) {
        let mut state = self.shared.0.lock().unwrap();
        let mut task = json!({
            "id": id,
            "status": status,
            "input": format!("prompt-secret-{id}"),
            "output": format!("result-secret-{id}")
        });
        if let Some(parent) = parent {
            task["parentTaskId"] = json!(parent);
        } else {
            task["rootTaskId"] = json!(id);
        }
        state.tasks.insert(id.to_owned(), task);
        drop(state);
        self.shared.1.notify_all();
    }

    fn complete(&self, id: &str, status: &str) {
        let mut state = self.shared.0.lock().unwrap();
        if let Some(task) = state.tasks.get_mut(id) {
            task["status"] = json!(status);
        }
        drop(state);
        self.shared.1.notify_all();
    }

    fn update(&self, change: impl FnOnce(&mut State)) {
        let mut state = self.shared.0.lock().unwrap();
        change(&mut state);
        drop(state);
        self.shared.1.notify_all();
    }

    fn wait_denied(&self, count: usize, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.shared.0.lock().unwrap();
        while state.denied_reads < count {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, _) = self.shared.1.wait_timeout(state, deadline - now).unwrap();
            state = next;
        }
        true
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        {
            let mut state = self.shared.0.lock().unwrap();
            state.shutdown = true;
        }
        self.shared.1.notify_all();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn handle(mut stream: TcpStream, shared: Arc<(Mutex<State>, Condvar)>) {
    let _ = stream.set_read_timeout(Some(TIMEOUT));
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                buffer.extend_from_slice(&chunk[..n]);
                if let Some(index) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                    break index + 4;
                }
            }
        }
    };
    let head = String::from_utf8_lossy(&buffer[..end]).to_string();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let mut content_length = 0;
    let mut token = String::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            match name.trim().to_ascii_lowercase().as_str() {
                "content-length" => content_length = value.trim().parse().unwrap_or(0),
                "authorization" => {
                    token = value
                        .trim()
                        .strip_prefix("Bearer ")
                        .unwrap_or("")
                        .to_string()
                }
                _ => {}
            }
        }
    }
    while buffer.len() < end + content_length {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
        }
    }
    let body = &buffer[end..buffer.len().min(end + content_length)];
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let guard = shared.0.lock().unwrap();
    let (status, response) = route(guard, &shared.1, method, path, query, &token, body);
    let payload = response.to_string();
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Error",
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    let _ = stream.flush();
}

fn access(state: &mut State, token: &str, id: &str) -> Result<Value, (u16, Value)> {
    if token != "owner-token" && token != "worker-token" {
        return Err((401, json!({"error":"unauthorized"})));
    }
    if token == "worker-token" && state.worker_revoked {
        return Err((401, json!({"error":"unauthorized"})));
    }
    let Some(task) = state.tasks.get(id).cloned() else {
        return Err((404, json!({"error":"unknown_task"})));
    };
    if token == "worker-token" && task["parentTaskId"] != "parent-worker" {
        return Err((403, json!({"error":"forbidden"})));
    }
    if state.deny.contains(id) {
        state.denied_reads += 1;
        return Err((403, json!({"error":"forbidden"})));
    }
    Ok(task)
}

fn route(
    mut state: MutexGuard<'_, State>,
    cond: &Condvar,
    method: &str,
    path: &str,
    query: &str,
    token: &str,
    body: &[u8],
) -> (u16, Value) {
    if path == "/v1/tasks" && method == "POST" {
        if token != "owner-token" && token != "worker-token" {
            return (401, json!({"error":"unauthorized"}));
        }
        let request: Value = serde_json::from_slice(body).unwrap_or(json!({}));
        let id = format!("task-{}", state.next);
        state.next += 1;
        state.tasks.insert(
            id.clone(),
            json!({
                "id": id,
                "status": "running",
                "output": "",
                "input": request["input"].as_str().unwrap_or("")
            }),
        );
        return (202, json!({"id":id,"status":"running"}));
    }
    let Some(id) = path.strip_prefix("/v1/tasks/") else {
        return (404, json!({"error":"not_found"}));
    };
    if method != "GET" || id.contains('/') {
        return (404, json!({"error":"not_found"}));
    }
    let wait_ms: Option<u64> = query.split('&').find_map(|part| {
        part.strip_prefix("waitMs=")
            .and_then(|value| value.parse().ok())
    });
    let include_input = query.split('&').any(|part| part == "includeInput=true");
    let deadline = wait_ms.map(|ms| Instant::now() + Duration::from_millis(ms.min(20_000)));
    let (mut task, timed_out) = loop {
        if state.shutdown {
            return (503, json!({"error":"shutdown"}));
        }
        let task = match access(&mut state, token, id) {
            Ok(task) => task,
            Err(error) => {
                cond.notify_all();
                return error;
            }
        };
        let Some(deadline) = deadline else {
            break (task, false);
        };
        if !matches!(task["status"].as_str(), Some("queued" | "running")) {
            break (task, false);
        }
        let now = Instant::now();
        if now >= deadline {
            break (task, true);
        }
        let (next, _) = cond.wait_timeout(state, deadline - now).unwrap();
        state = next;
    };
    if wait_ms.is_some()
        && !matches!(task["status"].as_str(), Some("queued" | "running"))
        && state.revoke_after_wait.remove(id)
    {
        state.deny.insert(id.to_owned());
    }
    if let Some(object) = task.as_object_mut() {
        if !include_input {
            object.remove("input");
        }
        if timed_out {
            object.insert("waitExpired".into(), json!(true));
        }
    }
    (200, task)
}

struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
}

impl Mcp {
    fn start(envs: &[(&str, &str)]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_agent-relay"));
        command
            .arg("mcp")
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        for (key, value) in envs {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("start agent-relay mcp");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(line) => {
                        if sender.send(line).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            child,
            stdin: Some(stdin),
            lines,
        }
    }

    fn send(&mut self, value: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{value}").unwrap();
        stdin.flush().unwrap();
    }

    fn read_raw(&self, timeout: Duration) -> String {
        self.lines
            .recv_timeout(timeout)
            .expect("timed out waiting for MCP output")
    }

    fn request(&mut self, id: u64, method: &str, params: Option<Value>) -> Value {
        let mut request = json!({"jsonrpc":"2.0","id":id,"method":method});
        if let Some(params) = params {
            request["params"] = params;
        }
        self.send(&request);
        let reply: Value = serde_json::from_str(&self.read_raw(TIMEOUT)).expect("valid JSON");
        assert_eq!(reply["id"], json!(id), "{reply}");
        reply
    }

    fn close_stdin(&mut self) {
        self.stdin.take();
    }

    fn wait_success(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.success();
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn expect_quiet(&self, wait: Duration) {
        assert!(
            self.lines.recv_timeout(wait).is_err(),
            "unexpected MCP output"
        );
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        self.stdin.take();
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn owner(fixture: &Fixture) -> Mcp {
    Mcp::start(&[
        ("AGENT_RELAY_URL", fixture.url.as_str()),
        ("AGENT_RELAY_TOKEN", "owner-token"),
    ])
}

fn worker(fixture: &Fixture) -> Mcp {
    Mcp::start(&[
        ("AGENT_RELAY_URL", fixture.url.as_str()),
        ("AGENT_RELAY_WORKER_TOKEN", "worker-token"),
        ("AGENT_RELAY_PARENT_TASK_ID", "parent-worker"),
    ])
}

#[test]
fn subscribes_to_delegated_task_and_notifies_on_completion() {
    let fixture = Fixture::new();
    let mut mcp = owner(&fixture);
    let init = mcp.request(1, "initialize", Some(json!({})));
    assert_eq!(
        init["result"]["capabilities"]["resources"]["subscribe"],
        json!(true)
    );
    let templates = mcp.request(2, "resources/templates/list", None);
    assert_eq!(
        templates["result"]["resourceTemplates"][0]["uriTemplate"],
        "relay://tasks/{taskId}"
    );
    assert_eq!(
        mcp.request(3, "resources/list", None)["result"]["resources"],
        json!([])
    );
    let delegated = mcp.request(
        4,
        "tools/call",
        Some(json!({"name":"delegate","arguments":{"agentId":"echo","input":"subscribed prompt"}})),
    );
    let task = &delegated["result"]["structuredContent"];
    let id = task["id"].as_str().unwrap().to_string();
    let uri = format!("relay://tasks/{id}");
    let link = delegated["result"]["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "resource_link")
        .expect("delegate result has a resource link");
    assert_eq!(link["uri"].as_str(), Some(uri.as_str()));
    assert_eq!(link["mimeType"], "application/json");
    assert_eq!(
        mcp.request(5, "resources/subscribe", Some(json!({"uri":uri})))["result"],
        json!({})
    );
    assert_eq!(
        mcp.request(6, "resources/subscribe", Some(json!({"uri":uri})))["result"],
        json!({})
    );
    let busy = mcp.request(
        7,
        "tools/call",
        Some(json!({"name":"get_task","arguments":{"taskId":id}})),
    );
    assert_eq!(busy["result"]["structuredContent"]["status"], "running");
    fixture.complete(&id, "completed");
    let raw = mcp.read_raw(TIMEOUT);
    let update: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        update,
        json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":{"uri":uri}})
    );
    assert!(!raw.contains("owner-token"));
    assert!(!raw.contains("prompt-secret"));
    assert!(!raw.contains("result-secret"));
    let read = mcp.request(8, "resources/read", Some(json!({"uri":uri})));
    let contents = read["result"]["contents"].as_array().unwrap();
    assert_eq!(contents.len(), 1);
    assert_eq!(contents[0]["uri"].as_str(), Some(uri.as_str()));
    assert_eq!(contents[0]["mimeType"], "application/json");
    let read_task: Value = serde_json::from_str(contents[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(read_task["id"], id.as_str());
    assert_eq!(read_task["status"], "completed");
    assert!(read_task.get("input").is_none());
    assert_eq!(mcp.request(9, "ping", None)["result"], json!({}));
    assert_eq!(
        mcp.request(10, "resources/unsubscribe", Some(json!({"uri":uri})))["result"],
        json!({})
    );
    assert_eq!(
        mcp.request(11, "resources/subscribe", Some(json!({"uri":uri})))["result"],
        json!({})
    );
    let late: Value = serde_json::from_str(&mcp.read_raw(TIMEOUT)).unwrap();
    assert_eq!(late["method"], "notifications/resources/updated");
    assert_eq!(late["params"]["uri"].as_str(), Some(uri.as_str()));
    assert_eq!(mcp.request(12, "ping", None)["result"], json!({}));
    for (index, uri) in [
        "relay://tasks/",
        "relay://tasks/..",
        "relay://tasks/a/b",
        "relay://tasks/a?waitMs=1",
        "relay://tasks/%2e%2e",
        "relay://other/task",
        "",
    ]
    .iter()
    .enumerate()
    {
        let offset = index as u64;
        let reply = mcp.request(20 + offset, "resources/subscribe", Some(json!({"uri":uri})));
        assert_eq!(reply["error"]["code"], -32602, "{uri}: {reply}");
        let reply = mcp.request(40 + offset, "resources/read", Some(json!({"uri":uri})));
        assert_eq!(reply["error"]["code"], -32602, "{uri}: {reply}");
    }
    let missing_sub = mcp.request(
        60,
        "resources/subscribe",
        Some(json!({"uri":"relay://tasks/missing"})),
    );
    let missing_read = mcp.request(
        61,
        "resources/read",
        Some(json!({"uri":"relay://tasks/missing"})),
    );
    assert_eq!(missing_sub["error"]["code"], -32602);
    assert_eq!(missing_sub["error"], missing_read["error"]);
    assert_eq!(missing_sub["error"]["message"], "Task unavailable");
    mcp.close_stdin();
    assert!(mcp.wait_success(Duration::from_secs(3)));
}

#[test]
fn terminal_states_late_registration_and_worker_scope() {
    let fixture = Fixture::new();
    for (id, status) in [
        ("failed-task", "failed"),
        ("cancelled-task", "cancelled"),
        ("timed-out-task", "timed_out"),
    ] {
        fixture.add_task(id, status, None);
    }
    let mut owner = owner(&fixture);
    owner.request(1, "initialize", Some(json!({})));
    let mut id = 2;
    for (task, status) in [
        ("failed-task", "failed"),
        ("cancelled-task", "cancelled"),
        ("timed-out-task", "timed_out"),
    ] {
        let uri = format!("relay://tasks/{task}");
        assert_eq!(
            owner.request(id, "resources/subscribe", Some(json!({"uri":uri})))["result"],
            json!({})
        );
        id += 1;
        let update: Value = serde_json::from_str(&owner.read_raw(TIMEOUT)).unwrap();
        assert_eq!(update["method"], "notifications/resources/updated");
        assert_eq!(update["params"]["uri"].as_str(), Some(uri.as_str()));
        let read = owner.request(id, "resources/read", Some(json!({"uri":uri})));
        id += 1;
        let body: Value =
            serde_json::from_str(read["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["status"], status);
        assert_eq!(
            owner.request(id, "resources/subscribe", Some(json!({"uri":uri})))["result"],
            json!({})
        );
        id += 1;
        assert_eq!(owner.request(id, "ping", None)["result"], json!({}));
        id += 1;
    }
    owner.close_stdin();
    assert!(owner.wait_success(Duration::from_secs(3)));

    fixture.add_task("parent-1", "running", None);
    fixture.add_task("child-1", "running", Some("parent-worker"));
    fixture.add_task("child-2", "running", Some("parent-worker"));
    fixture.add_task("child-3", "running", Some("parent-worker"));
    let mut worker = worker(&fixture);
    worker.request(1, "initialize", Some(json!({})));
    assert_eq!(
        worker.request(
            2,
            "resources/subscribe",
            Some(json!({"uri":"relay://tasks/child-1"}))
        )["result"],
        json!({})
    );
    let denied = worker.request(
        3,
        "resources/subscribe",
        Some(json!({"uri":"relay://tasks/parent-1"})),
    );
    assert_eq!(denied["error"]["code"], -32602);
    assert_eq!(denied["error"]["message"], "Task unavailable");
    let denied_read = worker.request(
        4,
        "resources/read",
        Some(json!({"uri":"relay://tasks/parent-1"})),
    );
    assert_eq!(denied_read["error"], denied["error"]);
    let missing = worker.request(
        5,
        "resources/subscribe",
        Some(json!({"uri":"relay://tasks/missing"})),
    );
    assert_eq!(missing["error"], denied["error"]);
    let child_read = worker.request(
        6,
        "resources/read",
        Some(json!({"uri":"relay://tasks/child-1"})),
    );
    let body: Value = serde_json::from_str(
        child_read["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["id"], "child-1");
    fixture.complete("child-1", "completed");
    let update: Value = serde_json::from_str(&worker.read_raw(TIMEOUT)).unwrap();
    assert_eq!(update["params"]["uri"], "relay://tasks/child-1");
    assert_eq!(
        worker.request(
            7,
            "resources/subscribe",
            Some(json!({"uri":"relay://tasks/child-2"}))
        )["result"],
        json!({})
    );
    fixture.update(|state| {
        state.deny.insert("child-2".into());
        state.tasks.get_mut("child-2").unwrap()["status"] = json!("completed");
    });
    assert!(
        fixture.wait_denied(1, TIMEOUT),
        "watch did not stop on a denied wait"
    );
    assert_eq!(
        worker.request(
            8,
            "resources/subscribe",
            Some(json!({"uri":"relay://tasks/child-3"}))
        )["result"],
        json!({})
    );
    fixture.update(|state| {
        state.revoke_after_wait.insert("child-3".into());
        state.tasks.get_mut("child-3").unwrap()["status"] = json!("completed");
    });
    assert!(
        fixture.wait_denied(2, TIMEOUT),
        "delivery did not recheck task authorization"
    );
    assert_eq!(worker.request(9, "ping", None)["result"], json!({}));
    worker.expect_quiet(Duration::from_millis(200));
    worker.close_stdin();
    assert!(worker.wait_success(Duration::from_secs(3)));
}

#[test]
fn bounds_watches_serializes_updates_and_shuts_down_promptly() {
    let fixture = Fixture::new();
    for index in 0..17 {
        fixture.add_task(&format!("task-{index}"), "running", None);
    }
    let mut mcp = owner(&fixture);
    mcp.request(1, "initialize", Some(json!({})));
    for index in 0..16u64 {
        let uri = format!("relay://tasks/task-{index}");
        let reply = mcp.request(2 + index, "resources/subscribe", Some(json!({"uri":uri})));
        assert_eq!(reply["result"], json!({}), "task-{index}: {reply}");
    }
    assert_eq!(
        mcp.request(
            18,
            "resources/subscribe",
            Some(json!({"uri":"relay://tasks/task-0"}))
        )["result"],
        json!({})
    );
    let over = mcp.request(
        19,
        "resources/subscribe",
        Some(json!({"uri":"relay://tasks/task-16"})),
    );
    assert_eq!(over["error"]["code"], -32603);
    assert_eq!(
        mcp.request(
            20,
            "resources/unsubscribe",
            Some(json!({"uri":"relay://tasks/task-3"}))
        )["result"],
        json!({})
    );
    fixture.update(|state| {
        for id in ["task-0", "task-1", "task-2", "task-3", "task-4"] {
            if let Some(task) = state.tasks.get_mut(id) {
                task["status"] = json!("completed");
            }
        }
        state.deny.insert("task-1".into());
        state.revoke_after_wait.insert("task-4".into());
    });
    let mut updates = Vec::new();
    while updates.len() < 2 {
        let raw = mcp.read_raw(TIMEOUT);
        let value: Value = serde_json::from_str(&raw).expect("valid JSON framing");
        assert_eq!(value["method"], "notifications/resources/updated");
        updates.push(value["params"]["uri"].as_str().unwrap().to_string());
    }
    updates.sort();
    assert_eq!(
        updates,
        vec![
            "relay://tasks/task-0".to_string(),
            "relay://tasks/task-2".to_string()
        ]
    );
    assert!(
        fixture.wait_denied(2, TIMEOUT),
        "revoked watches did not stop"
    );
    assert_eq!(mcp.request(21, "ping", None)["result"], json!({}));
    mcp.expect_quiet(Duration::from_millis(200));
    mcp.close_stdin();
    assert!(
        mcp.wait_success(Duration::from_secs(3)),
        "MCP did not stop while watches were active"
    );
}
