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
#[rustfmt::skip]
struct State {
    tasks: HashMap<String, Value>,
    deny: HashSet<String>,
    revoke_after_wait: HashSet<String>,
    denied_reads: usize,
    shutdown: bool,
    next: usize,
}

#[rustfmt::skip]
struct Fixture {
    url: String,
    shared: Arc<(Mutex<State>, Condvar)>,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

#[rustfmt::skip]
impl Fixture {
    fn new() -> Self {
        let shared = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (shared_thread, stop_thread) = (shared.clone(), stop.clone());
        let addr = listener.local_addr().unwrap();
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
        Self { url: format!("http://{addr}"), shared, stop, join: Some(join) }
    }

    fn update(&self, change: impl FnOnce(&mut State)) {
        {
            let mut state = self.shared.0.lock().unwrap();
            change(&mut state);
        }
        self.shared.1.notify_all();
    }

    fn add(&self, id: &str, status: &str, parent: Option<&str>) {
        let mut task = json!({"id":id,"status":status,"input":format!("prompt-secret-{id}"),"output":format!("result-secret-{id}")});
        if let Some(parent) = parent {
            task["parentTaskId"] = json!(parent);
        }
        self.update(|state| {
            state.tasks.insert(id.to_owned(), task);
        });
    }

    fn set(&self, id: &str, status: &str) {
        self.update(|state| state.tasks.get_mut(id).unwrap()["status"] = json!(status));
    }

    fn wait_denied(&self, count: usize) -> bool {
        let deadline = Instant::now() + TIMEOUT;
        let mut state = self.shared.0.lock().unwrap();
        while state.denied_reads < count {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            state = self.shared.1.wait_timeout(state, deadline - now).unwrap().0;
        }
        true
    }
}

#[rustfmt::skip]
impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.shared.0.lock().unwrap().shutdown = true;
        self.shared.1.notify_all();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[rustfmt::skip]
fn handle(mut stream: TcpStream, shared: Arc<(Mutex<State>, Condvar)>) {
    // macOS hands the listener's non-blocking mode to the accepted socket.
    stream.set_nonblocking(false).unwrap();
    let _ = stream.set_read_timeout(Some(TIMEOUT));
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        let n = match stream.read(&mut chunk) {
            Ok(n) if n > 0 => n,
            _ => return,
        };
        buffer.extend_from_slice(&chunk[..n]);
        if let Some(index) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            break index + 4;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut request = lines.next().unwrap_or("").split(' ');
    let (method, target) = (request.next().unwrap_or(""), request.next().unwrap_or(""));
    let (mut length, mut token) = (0usize, String::new());
    for line in lines {
        if let Some((key, value)) = line.split_once(':') {
            match key.trim().to_ascii_lowercase().as_str() {
                "content-length" => length = value.trim().parse().unwrap_or(0),
                "authorization" => token = value.trim().strip_prefix("Bearer ").unwrap_or("").into(),
                _ => {}
            }
        }
    }
    while buffer.len() < end + length {
        match stream.read(&mut chunk) {
            Ok(n) if n > 0 => buffer.extend_from_slice(&chunk[..n]),
            _ => break,
        }
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let body = &buffer[end..buffer.len().min(end + length)];
    let (status, response) = route(shared.0.lock().unwrap(), &shared.1, method, path, query, &token, body);
    let payload = response.to_string();
    let _ = write!(stream, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}", payload.len());
    let _ = stream.flush();
}

#[rustfmt::skip]
fn access(state: &mut State, token: &str, id: &str) -> Result<Value, (u16, Value)> {
    if token != "owner-token" && token != "worker-token" {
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

#[rustfmt::skip]
fn route(mut state: MutexGuard<'_, State>, cond: &Condvar, method: &str, path: &str, query: &str, token: &str, body: &[u8]) -> (u16, Value) {
    if method == "POST" && path == "/v1/tasks" {
        if !["owner-token", "worker-token"].contains(&token) {
            return (401, json!({"error":"unauthorized"}));
        }
        let request: Value = serde_json::from_slice(body).unwrap_or(json!({}));
        let id = format!("task-{}", state.next);
        state.next += 1;
        state.tasks.insert(id.clone(), json!({"id":id,"status":"running","output":"","input":request["input"].as_str().unwrap_or("")}));
        return (202, json!({"id":id,"status":"running"}));
    }
    let Some(id) = path.strip_prefix("/v1/tasks/") else {
        return (404, json!({"error":"not_found"}));
    };
    if method != "GET" || id.contains('/') {
        return (404, json!({"error":"not_found"}));
    }
    let wait_ms = query.split('&').find_map(|p| p.strip_prefix("waitMs=").and_then(|v| v.parse::<u64>().ok()));
    let include_input = query.split('&').any(|p| p == "includeInput=true");
    let deadline = wait_ms.map(|ms| Instant::now() + Duration::from_millis(ms.min(20_000)));
    let mut task = loop {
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
        let Some(deadline) = deadline else { break task };
        if !matches!(task["status"].as_str(), Some("queued" | "running")) {
            break task;
        }
        let now = Instant::now();
        if now >= deadline {
            break task;
        }
        state = cond.wait_timeout(state, deadline - now).unwrap().0;
    };
    if wait_ms.is_some() && !matches!(task["status"].as_str(), Some("queued" | "running")) && state.revoke_after_wait.remove(id) {
        state.deny.insert(id.to_owned());
    }
    if let Some(object) = task.as_object_mut() {
        if !include_input {
            object.remove("input");
        }
    }
    (200, task)
}

#[rustfmt::skip]
struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
}

#[rustfmt::skip]
impl Mcp {
    fn start(envs: &[(&str, &str)]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_agent-relay"));
        command.args(["mcp"]).env_clear().stdin(Stdio::piped()).stdout(Stdio::piped());
        command.stderr(Stdio::inherit());
        for (key, value) in envs {
            command.env(key, value);
        }
        let mut child = command.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self { child, stdin: Some(stdin), lines }
    }

    fn send(&mut self, value: &Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{value}").unwrap();
        stdin.flush().unwrap();
    }

    fn raw(&self) -> String {
        self.lines.recv_timeout(TIMEOUT).expect("MCP output")
    }

    fn req(&mut self, id: u64, method: &str, params: Option<Value>) -> Value {
        let mut request = json!({"jsonrpc":"2.0","id":id,"method":method});
        if let Some(params) = params {
            request["params"] = params;
        }
        self.send(&request);
        let reply: Value = serde_json::from_str(&self.raw()).expect("valid JSON line");
        assert_eq!(reply["id"], json!(id), "{reply}");
        reply
    }

    fn close_stdin(&mut self) {
        self.stdin.take();
    }

    fn wait_ok(&mut self) -> bool {
        for _ in 0..500 {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.success();
            }
            thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn quiet(&self) {
        assert!(self.lines.recv_timeout(Duration::from_millis(200)).is_err());
    }
}

#[rustfmt::skip]
impl Drop for Mcp {
    fn drop(&mut self) {
        self.stdin.take();
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[rustfmt::skip]
fn owner(fixture: &Fixture) -> Mcp {
    Mcp::start(&[("AGENT_RELAY_URL", fixture.url.as_str()), ("AGENT_RELAY_TOKEN", "owner-token")])
}

#[rustfmt::skip]
fn worker(fixture: &Fixture) -> Mcp {
    Mcp::start(&[("AGENT_RELAY_URL", fixture.url.as_str()), ("AGENT_RELAY_WORKER_TOKEN", "worker-token"), ("AGENT_RELAY_PARENT_TASK_ID", "parent-worker")])
}

#[rustfmt::skip]
fn uri(task: &str) -> String {
    format!("relay://tasks/{task}")
}

#[rustfmt::skip]
fn sub(mcp: &mut Mcp, id: u64, task: &str) -> Value {
    mcp.req(id, "resources/subscribe", Some(json!({"uri":uri(task)})))
}

#[rustfmt::skip]
fn update(mcp: &Mcp) -> Value {
    let value: Value = serde_json::from_str(&mcp.raw()).expect("valid JSON line");
    assert_eq!(value["method"], "notifications/resources/updated");
    value
}

#[rustfmt::skip]
fn task_body(value: &Value) -> Value {
    serde_json::from_str(value["result"]["contents"][0]["text"].as_str().unwrap()).unwrap()
}

#[rustfmt::skip]
fn sub_ok(m: &mut Mcp, id: u64, task: &str) {
    assert_eq!(sub(m, id, task)["result"], json!({}));
}

#[rustfmt::skip]
fn ping(m: &mut Mcp, id: u64) {
    assert_eq!(m.req(id, "ping", None)["result"], json!({}));
}

#[rustfmt::skip]
fn read_task(m: &mut Mcp, id: u64, task: &str) -> Value {
    raw_uri(m, id, "resources/read", &uri(task))
}

#[rustfmt::skip]
fn raw_uri(m: &mut Mcp, id: u64, method: &str, value: &str) -> Value {
    m.req(id, method, Some(json!({"uri":value})))
}

#[rustfmt::skip]
fn call(m: &mut Mcp, id: u64, name: &str, args: Value) -> Value {
    m.req(id, "tools/call", Some(json!({"name":name,"arguments":args})))
}

#[rustfmt::skip]
fn fail(v: &Value, code: i64) {
    assert_eq!(v["error"]["code"], code, "{v}");
}

#[test]
#[rustfmt::skip]
fn subscribes_to_delegated_task_and_notifies_on_completion() {
    let fixture = Fixture::new();
    let mut mcp = owner(&fixture);
    let init = mcp.req(1, "initialize", Some(json!({})));
    assert_eq!(init["result"]["capabilities"]["resources"]["subscribe"], true);
    assert_eq!(mcp.req(2, "resources/templates/list", None)["result"]["resourceTemplates"][0]["uriTemplate"], "relay://tasks/{taskId}");
    assert_eq!(mcp.req(3, "resources/list", None)["result"]["resources"], json!([]));
    let delegated = call(&mut mcp, 4, "delegate", json!({"agentId":"echo","input":"subscribed prompt"}));
    let id = delegated["result"]["structuredContent"]["id"].as_str().unwrap().to_string();
    let item_uri = uri(&id);
    let link = delegated["result"]["content"].as_array().unwrap().iter().find(|item| item["type"] == "resource_link").expect("resource link");
    assert_eq!(link["uri"], item_uri.as_str());
    assert_eq!(link["mimeType"], "application/json");
    sub_ok(&mut mcp, 5, &id);
    sub_ok(&mut mcp, 6, &id);
    assert_eq!(call(&mut mcp, 7, "get_task", json!({"taskId":id}))["result"]["structuredContent"]["status"], "running");
    fixture.set(&id, "completed");
    let raw = mcp.raw();
    let notice: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(notice, json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":{"uri":item_uri}}));
    for secret in ["owner-token", "prompt-secret", "result-secret"] {
        assert!(!raw.contains(secret), "notification leaked {secret}");
    }
    let read = raw_uri(&mut mcp, 8, "resources/read", &item_uri);
    let contents = read["result"]["contents"].as_array().unwrap();
    assert_eq!(contents.len(), 1);
    assert_eq!(contents[0]["uri"], item_uri.as_str());
    assert_eq!(contents[0]["mimeType"], "application/json");
    let task = task_body(&read);
    assert_eq!(task["id"], id.as_str());
    assert_eq!(task["status"], "completed");
    assert!(task.get("input").is_none());
    let fetched = call(&mut mcp, 28, "get_task", json!({"taskId":id}));
    assert_eq!(contents[0]["text"].as_str().unwrap(), fetched["result"]["structuredContent"].to_string());
    ping(&mut mcp, 9);
    assert_eq!(raw_uri(&mut mcp, 10, "resources/unsubscribe", &item_uri)["result"], json!({}));
    sub_ok(&mut mcp, 11, &id);
    assert_eq!(update(&mcp)["params"]["uri"], item_uri.as_str());
    ping(&mut mcp, 12);
    let bad = "relay://tasks/ relay://tasks/.. relay://tasks/a/b relay://tasks/a?waitMs=1 \
               relay://tasks/%2e%2e relay://other/task";
    for (index, value) in bad.split_whitespace().chain([""]).enumerate() {
        let index = index as u64;
        fail(&raw_uri(&mut mcp, 20 + index, "resources/subscribe", value), -32602);
        fail(&raw_uri(&mut mcp, 40 + index, "resources/read", value), -32602);
    }
    let denied = sub(&mut mcp, 60, "missing");
    let denied_read = raw_uri(&mut mcp, 61, "resources/read", &uri("missing"));
    assert_eq!(denied["error"], denied_read["error"]);
    assert_eq!(denied["error"], json!({"code":-32602,"message":"Task unavailable"}));
    mcp.close_stdin();
    assert!(mcp.wait_ok());
}

#[test]
#[rustfmt::skip]
fn terminal_states_worker_scope_and_revocation() {
    let fixture = Fixture::new();
    let states = [("failed-task", "failed"), ("cancelled-task", "cancelled"), ("timed-out-task", "timed_out")];
    for (id, status) in states {
        fixture.add(id, status, None);
    }
    let mut owner = owner(&fixture);
    owner.req(1, "initialize", Some(json!({})));
    let mut id = 2;
    for (task, status) in states {
        sub_ok(&mut owner, id, task);
        id += 1;
        assert_eq!(update(&owner)["params"]["uri"], uri(task).as_str());
        assert_eq!(task_body(&read_task(&mut owner, id, task))["status"], status);
        id += 1;
        sub_ok(&mut owner, id, task);
        ping(&mut owner, id + 1);
        id += 2;
    }
    owner.close_stdin();
    assert!(owner.wait_ok());
    fixture.add("parent-1", "running", None);
    for id in ["child-1", "child-2", "child-3"] {
        fixture.add(id, "running", Some("parent-worker"));
    }
    let mut worker = worker(&fixture);
    worker.req(1, "initialize", Some(json!({})));
    sub_ok(&mut worker, 2, "child-1");
    let denied = sub(&mut worker, 3, "parent-1");
    assert_eq!(denied["error"], json!({"code":-32602,"message":"Task unavailable"}));
    assert_eq!(raw_uri(&mut worker, 4, "resources/read", &uri("parent-1"))["error"], denied["error"]);
    assert_eq!(sub(&mut worker, 5, "missing")["error"], denied["error"]);
    assert_eq!(task_body(&read_task(&mut worker, 6, "child-1"))["id"], "child-1");
    fixture.set("child-1", "completed");
    assert_eq!(update(&worker)["params"]["uri"], uri("child-1").as_str());
    sub_ok(&mut worker, 7, "child-2");
    fixture.update(|state| {
        state.deny.insert("child-2".into());
        state.tasks.get_mut("child-2").unwrap()["status"] = json!("completed");
    });
    assert!(fixture.wait_denied(1), "watch did not stop on denied wait");
    sub_ok(&mut worker, 8, "child-3");
    fixture.update(|state| {
        state.revoke_after_wait.insert("child-3".into());
        state.tasks.get_mut("child-3").unwrap()["status"] = json!("completed");
    });
    assert!(fixture.wait_denied(2), "delivery did not recheck authorization");
    ping(&mut worker, 9);
    worker.quiet();
    worker.close_stdin();
    assert!(worker.wait_ok());
}

#[test]
#[rustfmt::skip]
fn bounds_watches_serializes_framing_and_stops_promptly() {
    let fixture = Fixture::new();
    for index in 0..17 {
        fixture.add(&format!("task-{index}"), "running", None);
    }
    let mut mcp = owner(&fixture);
    mcp.req(1, "initialize", Some(json!({})));
    for index in 0..16u64 {
        sub_ok(&mut mcp, 2 + index, &format!("task-{index}"));
    }
    sub_ok(&mut mcp, 18, "task-0");
    assert_eq!(sub(&mut mcp, 19, "task-16")["error"]["code"], -32603);
    assert_eq!(raw_uri(&mut mcp, 20, "resources/unsubscribe", &uri("task-3"))["result"], json!({}));
    fixture.update(|state| {
        for id in ["task-0", "task-1", "task-2", "task-3", "task-4"] {
            state.tasks.get_mut(id).unwrap()["status"] = json!("completed");
        }
        state.deny.insert("task-1".into());
        state.revoke_after_wait.insert("task-4".into());
    });
    let mut updates = Vec::new();
    while updates.len() < 2 {
        updates.push(update(&mcp)["params"]["uri"].as_str().unwrap().to_string());
    }
    updates.sort();
    assert_eq!(updates, vec![uri("task-0"), uri("task-2")]);
    assert!(fixture.wait_denied(2), "revoked watches did not stop");
    ping(&mut mcp, 21);
    mcp.quiet();
    mcp.close_stdin();
    assert!(mcp.wait_ok(), "MCP did not stop while watches were active");
}

#[test]
#[rustfmt::skip]
fn notify_modes_filter_subscription_updates() {
    let fixture = Fixture::new();
    let add = |id: &str, status: &str, notify: &str| {
        fixture.update(|state| {
            state.tasks.insert(id.to_owned(), json!({"id":id,"status":status,"notify":notify,"output":format!("result-secret-{id}")}));
        });
    };
    add("silent-done", "completed", "silent");
    add("failure-done", "completed", "failure");
    add("failure-bad", "failed", "failure");
    add("completion-bad", "failed", "completion");
    add("running-silent", "running", "silent");
    let mut mcp = owner(&fixture);
    mcp.req(1, "initialize", Some(json!({})));
    sub_ok(&mut mcp, 2, "silent-done");
    sub_ok(&mut mcp, 3, "failure-done");
    sub_ok(&mut mcp, 4, "completion-bad");
    sub_ok(&mut mcp, 5, "running-silent");
    fixture.set("running-silent", "completed");
    sub_ok(&mut mcp, 6, "failure-bad");
    assert_eq!(update(&mcp)["params"]["uri"], uri("failure-bad").as_str());
    ping(&mut mcp, 7);
    mcp.quiet();
    assert_eq!(task_body(&read_task(&mut mcp, 8, "silent-done"))["status"], "completed");
    mcp.close_stdin();
    assert!(mcp.wait_ok());
}

#[test]
#[rustfmt::skip]
fn stale_terminal_task_generates_no_notification() {
    let fixture = Fixture::new();
    fixture.add("stale-task", "completed", None);
    fixture.update(|state| {
        state.tasks.get_mut("stale-task").unwrap()["stale"] = json!(true);
    });
    let mut mcp = owner(&fixture);
    mcp.req(1, "initialize", Some(json!({})));
    sub_ok(&mut mcp, 2, "stale-task");
    ping(&mut mcp, 3);
    mcp.quiet();
    assert_eq!(task_body(&read_task(&mut mcp, 4, "stale-task"))["stale"], true);
    fixture.add("running-stale", "running", None);
    sub_ok(&mut mcp, 5, "running-stale");
    fixture.update(|state| {
        let task = state.tasks.get_mut("running-stale").unwrap();
        task["status"] = json!("completed");
        task["stale"] = json!(true);
    });
    ping(&mut mcp, 6);
    mcp.quiet();
    mcp.close_stdin();
    assert!(mcp.wait_ok());
}
