use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    os::unix::{fs::PermissionsExt, io::FromRawFd, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
const TOKEN: &str = "test-owner-token-995";
const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/acp_fixture.sh");
fn bin() -> &'static str { env!("CARGO_BIN_EXE_agent-relay") }
struct Guard(Option<Child>);
impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() { let _ = c.kill(); let _ = c.wait(); }
    }
}
fn tmp(tag: &str) -> PathBuf {
    let d = PathBuf::from("/tmp").join(format!("c995-{tag}-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos()));
    fs::create_dir_all(&d).unwrap();
    fs::canonicalize(&d).unwrap()
}
fn setup(tag: &str, mode: &str, acp: bool) -> (PathBuf, PathBuf, PathBuf, Guard) {
    let dir = tmp(tag);
    let pidfile = dir.join("fixture.pid");
    let reg = dir.join("agents.json");
    fs::write(&reg, json!({"agents":[{"id":"fixture","type":"stdio","command":"/bin/sh",
        "args":[FIXTURE, pidfile.to_str().unwrap(), mode], "cwd":dir.to_str().unwrap(),
        "allowedRoots":[dir.to_str().unwrap()]}]}).to_string()).unwrap();
    let sock = dir.join("state").join("sessions.sock");
    fs::create_dir_all(dir.join("state")).unwrap();
    let mut cmd = Command::new(bin());
    cmd.args(["sessions", "service", "--socket", sock.to_str().unwrap()]);
    if acp { cmd.args(["--acp-agent", "fixture"]); }
    let child = cmd.env("AGENT_RELAY_TOKEN", TOKEN).env("AGENT_RELAY_AGENTS_FILE", &reg)
        .env("AGENT_RELAY_STATE_DIR", dir.join("state")).env("HOME", &dir)
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .env_remove("AGENT_RELAY_TEAM_TOKEN").env_remove("A2A_RELAY_WORKER_TOKEN")
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let svc = Guard(Some(child));
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if matches!(svc_req(&sock, &json!({"token": TOKEN, "op": "list"})), Ok(v) if v["ok"] == true) { break; }
        assert!(Instant::now() < end, "service did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    (dir, sock, pidfile, svc)
}
fn svc_req(sock: &Path, v: &Value) -> Result<Value, String> {
    let mut s = UnixStream::connect(sock).map_err(|e| e.to_string())?;
    s.write_all(format!("{v}\n").as_bytes()).map_err(|e| e.to_string())?;
    let _ = s.shutdown(std::net::Shutdown::Write);
    let mut out = String::new();
    s.read_to_string(&mut out).map_err(|e| e.to_string())?;
    serde_json::from_str(out.trim()).map_err(|e| e.to_string())
}
fn tok(v: Value) -> Value { let mut v = v; v["token"] = json!(TOKEN); v }
fn alive(pid: i32) -> bool { unsafe { libc::kill(pid, 0) == 0 } }
fn wait_gone(pid: i32) {
    let end = Instant::now() + Duration::from_secs(4);
    while alive(pid) {
        assert!(Instant::now() < end, "pid {pid} still alive");
        std::thread::sleep(Duration::from_millis(20));
    }
}
struct Resp { status: u16, headers: Vec<(String, String)>, body: String }
impl Resp {
    fn header(&self, k: &str) -> Option<&str> { self.headers.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str()) }
    fn json(&self) -> Value { serde_json::from_str(&self.body).unwrap_or(Value::Null) }
}
fn http(port: u16, method: &str, path: &str, body: Option<Value>, cookie: Option<&str>, csrf: Option<&str>, origin: Option<&str>) -> Resp {
    let authority = format!("127.0.0.1:{port}");
    let origin = match origin { Some("") => None, Some(o) => Some(o.to_owned()), None => Some(format!("http://{authority}")) };
    let has_body = body.is_some();
    let body_s = body.map(|v| v.to_string()).unwrap_or_default();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n");
    if let Some(o) = origin { req += &format!("Origin: {o}\r\n"); }
    if let Some(c) = cookie { req += &format!("Cookie: {c}\r\n"); }
    if let Some(c) = csrf { req += &format!("X-Console-CSRF: {c}\r\n"); }
    if has_body { req += &format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body_s.len()); }
    req += "\r\n";
    req += &body_s;
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let status: u16 = head.split_whitespace().nth(1).unwrap_or("0").parse().unwrap_or(0);
    let headers = head.lines().skip(1).filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))).collect();
    Resp { status, headers, body: body.to_owned() }
}
fn make_state(dir: &Path, name: &str) {
    let root = dir.join(name);
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let db = rusqlite::Connection::open(root.join("lab.sqlite3")).unwrap();
    db.execute("CREATE TABLE IF NOT EXISTS t(x)", []).unwrap();
    drop(db);
    fs::set_permissions(root.join("lab.sqlite3"), fs::Permissions::from_mode(0o600)).unwrap();
}
struct Console { _guard: Guard, port: u16, cookie: String, csrf: String }
fn start_console(dir: &Path) -> Console {
    make_state(dir, "inbox");
    make_state(dir, "local");
    let profiles = dir.join("inbox/inbox-profiles.json");
    if !profiles.exists() {
        fs::write(&profiles, "[\"safe\"]").unwrap();
        fs::set_permissions(&profiles, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let master_fd = unsafe { libc::posix_openpt(libc::O_RDWR) };
    assert!(master_fd >= 0);
    unsafe { libc::grantpt(master_fd); libc::unlockpt(master_fd); }
    let slave_name = unsafe { libc::ptsname(master_fd) };
    assert!(!slave_name.is_null());
    let slave_path = unsafe { std::ffi::CStr::from_ptr(slave_name) }.to_str().unwrap().to_owned();
    let slave = fs::OpenOptions::new().read(true).write(true).open(&slave_path).unwrap();
    let slave2 = slave.try_clone().unwrap();
    let child = Command::new(bin())
        .args(["console", "--inbox-state", dir.join("inbox").to_str().unwrap(),
            "--local-state", dir.join("local").to_str().unwrap(), "--port", &port.to_string()])
        .env("AGENT_RELAY_TOKEN", TOKEN)
        .env("AGENT_RELAY_STATE_DIR", dir.join("state"))
        .env("HOME", dir)
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN")
        .env_remove("AGENT_RELAY_PARENT_TASK_ID").env_remove("A2A_RELAY_WORKER_TOKEN")
        .stdin(Stdio::null()).stdout(Stdio::from(slave2)).stderr(Stdio::from(slave))
        .spawn().unwrap();
    let mut master = unsafe { fs::File::from_raw_fd(master_fd) };
    let _ = unsafe { libc::fcntl(master_fd, libc::F_SETFL, libc::O_NONBLOCK) };
    let mut text = String::new();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let mut buf = [0u8; 4096];
        match master.read(&mut buf) {
            Ok(0) | Err(_) => {}
            Ok(n) => text.push_str(&String::from_utf8_lossy(&buf[..n])),
        }
        if text.contains("One-time code:") { break; }
        assert!(Instant::now() < deadline, "console did not print code: {text}");
        std::thread::sleep(Duration::from_millis(50));
    }
    let code = text.split("One-time code:").nth(1).unwrap().trim().split_whitespace().next().unwrap().to_owned();
    std::mem::forget(master);
    let guard = Guard(Some(child));
    let login = http(port, "POST", "/api/console/v1/session", Some(json!({"code": code})), None, None, None);
    assert_eq!(login.status, 200, "{}", login.body);
    let cookie = login.header("set-cookie").unwrap().split(';').next().unwrap().to_owned();
    let csrf = login.json()["csrf"].as_str().unwrap().to_owned();
    Console { _guard: guard, port, cookie, csrf }
}
impl Console {
    fn get(&self, path: &str) -> Resp { http(self.port, "GET", path, None, Some(&self.cookie), None, None) }
    fn post(&self, path: &str, body: Value) -> Resp {
        http(self.port, "POST", path, Some(body), Some(&self.cookie), Some(&self.csrf), None)
    }
}
const API: &str = "/api/console/v1";
fn start_chat(c: &Console, dir: &Path) -> Value {
    let r = c.post(&format!("{API}/chat/sessions"), json!({"agentId": "fixture", "cwd": dir}));
    assert_eq!(r.status, 200, "start chat: {}", r.body);
    r.json()["session"].clone()
}
fn poll_events(c: &Console, sid: &str, cursor: &mut u64, acc: &mut Vec<Value>, want: impl Fn(&Value) -> bool) -> Value {
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        let r = c.get(&format!("{API}/chat/sessions/{sid}/events?cursor={cursor}"));
        assert_eq!(r.status, 200, "events: {}", r.body);
        let v = r.json();
        if let Some(events) = v["events"].as_array() {
            for e in events { acc.push(e.clone()); }
        }
        if let Some(next) = v["cursor"].as_u64() { *cursor = next; }
        if want(&v) { return v; }
        assert!(Instant::now() < end, "timeout polling events, last: {v}");
        std::thread::sleep(Duration::from_millis(50));
    }
}
fn request_lines(pf: &Path) -> Vec<String> {
    fs::read_to_string(format!("{}.requests", pf.to_string_lossy())).unwrap_or_default()
        .lines().map(str::to_owned).collect()
}
fn count_method(lines: &[String], method: &str) -> usize {
    lines.iter().filter(|l| l.contains(&format!("\"method\":\"{method}\""))).count()
}

#[test]
fn chat_streams_ordered_events_refuses_duplicate_submit_and_reconnects_without_prompt() {
    let (dir, _sock, pf, _svc) = setup("stream", "valid", true);
    let c = start_console(&dir);
    assert_eq!(http(c.port, "GET", &format!("{API}/chat/agents"), None, None, None, None).status, 401);
    assert_eq!(http(c.port, "POST", &format!("{API}/chat/sessions"), Some(json!({"agentId":"fixture","cwd":dir})), Some(&c.cookie), None, None).status, 403);
    assert_eq!(c.post(&format!("{API}/chat/sessions"), json!({"agentId":"fixture","cwd":dir,"command":"/bin/sh"})).status, 400);
    let agents = c.get(&format!("{API}/chat/agents"));
    assert_eq!(agents.status, 200, "{}", agents.body);
    let entry = &agents.json()["agents"][0];
    assert_eq!(entry["agentId"], "fixture");
    assert_eq!(entry["chatConfigured"], true);
    assert_eq!(entry["storedView"], Value::Null);
    let session = start_chat(&c, &dir);
    let sid = session["sessionId"].as_str().unwrap().to_owned();
    let pid = session["pid"].as_i64().unwrap() as i32;
    assert_eq!(session["transport"], "acp-stdio");
    assert_eq!(session["availableViews"], json!(["chat"]));
    assert!(alive(pid));
    let started = c.post(&format!("{API}/chat/sessions"), json!({"agentId":"fixture","cwd":dir}));
    let started = started.json();
    assert_eq!(started["view"], "chat");
    assert_eq!(started["reason"], "default_verified_chat");
    let second_sid = started["session"]["sessionId"].as_str().unwrap().to_owned();
    let closed_second = c.post(&format!("{API}/chat/sessions/{second_sid}/close"), json!({}));
    assert_eq!(closed_second.status, 200, "close second session: {}", closed_second.body);
    let turn = c.post(&format!("{API}/chat/sessions/{sid}/turn"), json!({"text":"read it","idempotencyKey":"key-1"}));
    assert_eq!(turn.status, 200, "{}", turn.body);
    assert_eq!(turn.json()["turn"]["status"], "running");
    let (mut cursor, mut acc) = (0u64, Vec::new());
    let done = poll_events(&c, &sid, &mut cursor, &mut acc, |v| v["status"] == "completed");
    assert_eq!(done["outcome"]["kind"], "completed");
    assert_eq!(done["outcome"]["stopReason"], "end_turn");
    assert_eq!(acc.len(), 4, "{acc:?}");
    assert_eq!(acc[0]["seq"], 1);
    assert_eq!(acc[0]["kind"], "text");
    assert!(acc[0]["text"].as_str().unwrap().starts_with("chunk-"));
    assert!(acc[0]["text"].as_str().unwrap().ends_with("-a "));
    assert_eq!(acc[1]["kind"], "tool");
    assert_eq!(acc[1]["title"], "read_file");
    assert_eq!(acc[1]["status"], "pending");
    assert_eq!(acc[2]["kind"], "text");
    assert!(acc[2]["text"].as_str().unwrap().ends_with("-b"));
    assert_eq!(acc[3]["kind"], "tool");
    assert_eq!(acc[3]["status"], "completed");
    let mut lines = request_lines(&pf);
    assert_eq!(count_method(&lines, "session/new"), 1);
    assert_eq!(count_method(&lines, "session/prompt"), 1);
    // Reconnect reads the retained turn state without resubmitting.
    let re = c.get(&format!("{API}/chat/sessions/{sid}/events?cursor=0"));
    assert_eq!(re.status, 200);
    assert_eq!(re.json()["events"].as_array().unwrap().len(), 4);
    assert_eq!(re.json()["status"], "completed");
    let tail = c.get(&format!("{API}/chat/sessions/{sid}/events?cursor={cursor}"));
    assert!(tail.json()["events"].as_array().unwrap().is_empty());
    let dup = c.post(&format!("{API}/chat/sessions/{sid}/turn"), json!({"text":"read it","idempotencyKey":"key-1"}));
    assert_eq!((dup.status, dup.json()["error"].clone()), (409, json!("duplicate_submit")), "{}", dup.body);
    let again = c.post(&format!("{API}/chat/sessions/{sid}/turn"), json!({"text":"again","idempotencyKey":"key-2"}));
    assert_eq!((again.status, again.json()["error"].clone()), (409, json!("session_already_used")), "{}", again.body);
    let no_key = c.post(&format!("{API}/chat/sessions/{sid}/turn"), json!({"text":"again"}));
    assert_eq!(no_key.status, 409);
    lines = request_lines(&pf);
    assert_eq!(count_method(&lines, "session/prompt"), 1, "duplicate reached child: {lines:?}");
    let live = c.get(&format!("{API}/chat/agents"));
    let live_agent = &live.json()["agents"][0];
    assert_eq!(live_agent["liveSessionId"], sid);
    assert_eq!(live_agent["decision"]["reason"], "live_session");
    assert_eq!(live_agent["decision"]["view"], "chat");
    assert_eq!(live_agent["availableViews"], json!(["chat"]), "no unverified live view switch");
    let closed = c.post(&format!("{API}/chat/sessions/{sid}/close"), json!({}));
    assert_eq!((closed.status, closed.json()["closed"].clone(), closed.json()["reaped"].clone()), (200, json!(true), json!(true)), "{}", closed.body);
    wait_gone(pid);
}

#[test]
fn chat_cancel_ends_turn_once_and_marks_permissions_cancelled() {
    let (dir, _sock, pf, _svc) = setup("cancel", "cancel_wait", true);
    let c = start_console(&dir);
    let session = start_chat(&c, &dir);
    let sid = session["sessionId"].as_str().unwrap().to_owned();
    let pid = session["pid"].as_i64().unwrap() as i32;
    let turn = c.post(&format!("{API}/chat/sessions/{sid}/turn"), json!({"text":"slow","idempotencyKey":"slow-1"}));
    assert_eq!(turn.status, 200, "{}", turn.body);
    let (mut cursor, mut acc) = (0u64, Vec::new());
    poll_events(&c, &sid, &mut cursor, &mut acc, |v| v["events"].as_array().is_some_and(|e| !e.is_empty()));
    let cancel = c.post(&format!("{API}/chat/sessions/{sid}/cancel"), json!({}));
    assert_eq!(cancel.status, 200, "{}", cancel.body);
    assert_eq!(cancel.json()["cancelRequested"], true);
    let done = poll_events(&c, &sid, &mut cursor, &mut acc, |v| matches!(v["status"].as_str(), Some("cancelled" | "failed")));
    assert_eq!(done["status"], "cancelled", "{}", done);
    assert_eq!(done["outcome"]["kind"], "cancelled");
    let again = c.post(&format!("{API}/chat/sessions/{sid}/cancel"), json!({}));
    assert_eq!((again.status, again.json()["cancelRequested"].clone()), (200, json!(false)));
    let lines = request_lines(&pf);
    assert_eq!(count_method(&lines, "session/prompt"), 1);
    assert_eq!(count_method(&lines, "session/cancel"), 1);
    let closed = c.post(&format!("{API}/chat/sessions/{sid}/close"), json!({}));
    assert_eq!(closed.status, 200);
    wait_gone(pid);
}

#[test]
fn chat_permissions_offer_allow_and_deny_once_for_bound_owner_only() {
    let (dir, sock, pf, _svc) = setup("permissions", "permission_twice", true);
    let c = start_console(&dir);
    let session = start_chat(&c, &dir);
    let sid = session["sessionId"].as_str().unwrap().to_owned();
    let pid = session["pid"].as_i64().unwrap() as i32;
    let turn = c.post(&format!("{API}/chat/sessions/{sid}/turn"), json!({"text":"tools","idempotencyKey":"perm-key"}));
    assert_eq!(turn.status, 200, "{}", turn.body);
    let permissions = |sid: &str| c.get(&format!("{API}/chat/sessions/{sid}/permissions"));
    let end = Instant::now() + Duration::from_secs(10);
    let first = loop {
        let r = permissions(&sid);
        assert_eq!(r.status, 200, "{}", r.body);
        let list = r.json()["decisions"].as_array().cloned().unwrap_or_default();
        if !list.is_empty() { break list[0].clone(); }
        assert!(Instant::now() < end, "no pending permission: {}", r.body);
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(first["status"], "pending");
    assert_eq!(first["toolCall"]["title"], "write_file");
    let options: Vec<&str> = first["options"].as_array().unwrap().iter().filter_map(|o| o["optionId"].as_str()).collect();
    assert_eq!(options, vec!["allow-once", "allow-always", "reject-once"]);
    let decision_id = first["decisionId"].as_str().unwrap().to_owned();
    let html = format!("{API}/chat/sessions/{sid}/permissions/answer");
    assert_eq!(http(c.port, "GET", &format!("{API}/chat/sessions/{sid}/permissions"), None, None, None, None).status, 401);
    assert_eq!(http(c.port, "POST", &html, Some(json!({"decisionId":decision_id,"optionId":"allow-once"})), Some(&c.cookie), Some("wrong"), None).status, 403);
    let wrong = svc_req(&sock, &json!({"token":"wrong-owner","op":"chat-answer","sessionId":sid,"decisionId":decision_id,"optionId":"allow-once"})).unwrap();
    assert_eq!((wrong["ok"].clone(), wrong["error"].clone()), (json!(false), json!("unauthorized")));
    assert!(!pf.with_extension("permission.replies").exists(), "wrong owner wrote to child");
    let bad_option = c.post(&html, json!({"decisionId":decision_id,"optionId":"bogus"}));
    assert_eq!((bad_option.status, bad_option.json()["error"].clone()), (400, json!("unknown_option")), "{}", bad_option.body);
    let allowed = c.post(&html, json!({"decisionId":decision_id,"optionId":"allow-once"}));
    assert_eq!(allowed.status, 200, "{}", allowed.body);
    assert_eq!(allowed.json()["decision"]["status"], "answered");
    assert_eq!(allowed.json()["decision"]["selectedOptionId"], "allow-once");
    let repeat = c.post(&html, json!({"decisionId":decision_id,"optionId":"allow-once"}));
    assert_eq!((repeat.status, repeat.json()["error"].clone()), (409, json!("already_answered")), "{}", repeat.body);
    let second = loop {
        let r = permissions(&sid);
        let list = r.json()["decisions"].as_array().cloned().unwrap_or_default();
        if list.len() == 2 { break list[1].clone(); }
        assert!(Instant::now() < end, "no second permission: {}", r.body);
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(second["status"], "pending");
    let second_id = second["decisionId"].as_str().unwrap().to_owned();
    let denied = c.post(&html, json!({"decisionId":second_id,"optionId":"reject-once"}));
    assert_eq!(denied.status, 200, "{}", denied.body);
    assert_eq!(denied.json()["decision"]["selectedOptionId"], "reject-once");
    let (mut cursor, mut acc) = (0u64, Vec::new());
    let done = poll_events(&c, &sid, &mut cursor, &mut acc, |v| v["status"] == "completed");
    assert_eq!(done["outcome"]["kind"], "completed");
    let text: String = acc.iter().filter(|e| e["kind"] == "text").filter_map(|e| e["text"].as_str()).collect();
    assert!(text.contains("perm-1-allow") && text.contains("perm-2-reject"), "{text:?}");
    let executions = fs::read_to_string(format!("{}.tool_executions", pf.to_string_lossy())).unwrap_or_default();
    assert_eq!(executions.lines().collect::<Vec<_>>(), vec!["perm-1"], "{executions}");
    let closed = c.post(&format!("{API}/chat/sessions/{sid}/close"), json!({}));
    assert_eq!(closed.status, 200);
    wait_gone(pid);
}

#[test]
fn cancelled_and_stale_permission_answers_are_refused() {
    let (dir, _sock, pf, _svc) = setup("perm-cancel", "permission_cancel", true);
    let c = start_console(&dir);
    let session = start_chat(&c, &dir);
    let sid = session["sessionId"].as_str().unwrap().to_owned();
    let pid = session["pid"].as_i64().unwrap() as i32;
    assert_eq!(c.post(&format!("{API}/chat/sessions/{sid}/turn"), json!({"text":"ask"})).status, 200);
    let end = Instant::now() + Duration::from_secs(10);
    let decision = loop {
        let r = c.get(&format!("{API}/chat/sessions/{sid}/permissions"));
        let list = r.json()["decisions"].as_array().cloned().unwrap_or_default();
        if !list.is_empty() { break list[0].clone(); }
        assert!(Instant::now() < end, "no permission");
        std::thread::sleep(Duration::from_millis(50));
    };
    let decision_id = decision["decisionId"].as_str().unwrap().to_owned();
    assert_eq!(c.post(&format!("{API}/chat/sessions/{sid}/cancel"), json!({})).status, 200);
    let (mut cursor, mut acc) = (0u64, Vec::new());
    let done = poll_events(&c, &sid, &mut cursor, &mut acc, |v| v["status"] == "cancelled");
    assert_eq!(done["status"], "cancelled");
    let after = c.get(&format!("{API}/chat/sessions/{sid}/permissions"));
    assert_eq!(after.json()["decisions"][0]["status"], "cancelled");
    let late = c.post(&format!("{API}/chat/sessions/{sid}/permissions/answer"),
        json!({"decisionId":decision_id,"optionId":"allow-once"}));
    assert_eq!((late.status, late.json()["error"].clone()), (409, json!("cancelled")), "{}", late.body);
    assert!(!pf.with_extension("tool_executions").exists());
    assert_eq!(c.post(&format!("{API}/chat/sessions/{sid}/close"), json!({})).status, 200);
    wait_gone(pid);

    let (dir2, _sock2, pf2, _svc2) = setup("perm-stale", "permission_disconnect", true);
    let c2 = start_console(&dir2);
    let session2 = start_chat(&c2, &dir2);
    let sid2 = session2["sessionId"].as_str().unwrap().to_owned();
    let pid2 = session2["pid"].as_i64().unwrap() as i32;
    assert_eq!(c2.post(&format!("{API}/chat/sessions/{sid2}/turn"), json!({"text":"ask"})).status, 200);
    let end = Instant::now() + Duration::from_secs(10);
    let decision2 = loop {
        let r = c2.get(&format!("{API}/chat/sessions/{sid2}/permissions"));
        let list = r.json()["decisions"].as_array().cloned().unwrap_or_default();
        if !list.is_empty() { break list[0].clone(); }
        assert!(Instant::now() < end, "no permission");
        std::thread::sleep(Duration::from_millis(50));
    };
    let decision_id2 = decision2["decisionId"].as_str().unwrap().to_owned();
    let (mut cursor2, mut acc2) = (0u64, Vec::new());
    let done2 = poll_events(&c2, &sid2, &mut cursor2, &mut acc2, |v| v["status"] == "failed");
    assert_eq!(done2["status"], "failed");
    let stale = loop {
        let r = c2.get(&format!("{API}/chat/sessions/{sid2}/permissions"));
        let list = r.json()["decisions"].as_array().cloned().unwrap_or_default();
        if list.first().is_some_and(|d| d["status"] == "stale") { break list[0].clone(); }
        assert!(Instant::now() < end, "decision not stale: {}", r.body);
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(stale["decisionId"], decision_id2);
    let late2 = c2.post(&format!("{API}/chat/sessions/{sid2}/permissions/answer"),
        json!({"decisionId":decision_id2,"optionId":"allow-once"}));
    assert_eq!((late2.status, late2.json()["error"].clone()), (409, json!("stale")), "{}", late2.body);
    assert!(!pf2.with_extension("permission.replies").exists());
    assert!(!alive(pid2));
}

#[test]
fn unsafe_model_and_tool_output_stays_json_text() {
    let (dir, _sock, _pf, _svc) = setup("unsafe", "unsafe", true);
    let c = start_console(&dir);
    let session = start_chat(&c, &dir);
    let sid = session["sessionId"].as_str().unwrap().to_owned();
    let pid = session["pid"].as_i64().unwrap() as i32;
    assert_eq!(c.post(&format!("{API}/chat/sessions/{sid}/turn"), json!({"text":"show <b>unsafe</b>"})).status, 200);
    let (mut cursor, mut acc) = (0u64, Vec::new());
    poll_events(&c, &sid, &mut cursor, &mut acc, |v| v["status"] == "completed");
    let r = c.get(&format!("{API}/chat/sessions/{sid}/events?cursor=0"));
    assert_eq!(r.status, 200);
    assert!(r.header("content-type").unwrap().contains("application/json"));
    assert!(r.body.starts_with('{'), "chat events must not be HTML: {}", r.body);
    let events = r.json()["events"].as_array().cloned().unwrap();
    let text = events.iter().find(|e| e["kind"] == "text").unwrap();
    assert_eq!(text["text"], "<script>alert(\"x\")</script> & \"quoted\"");
    let tools: Vec<&Value> = events.iter().filter(|e| e["kind"] == "tool").collect();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0]["title"], "<img src=x onerror=alert(1)>");
    assert_eq!(tools[0]["status"], "<b>pending</b>");
    assert_eq!(tools[1]["status"], "<b>done</b>");
    assert_eq!(c.post(&format!("{API}/chat/sessions/{sid}/close"), json!({})).status, 200);
    wait_gone(pid);
}

#[test]
fn terminal_only_fallback_without_verified_chat_or_handshake() {
    let (dir, sock, pf, _svc) = setup("fallback-pty", "valid", false);
    let c = start_console(&dir);
    let agents = c.get(&format!("{API}/chat/agents"));
    assert_eq!(agents.status, 200, "{}", agents.body);
    let entry = &agents.json()["agents"][0];
    assert_eq!(entry["chatCapability"], "unsupported");
    assert_eq!(entry["availableViews"], json!(["terminal"]));
    assert_eq!(entry["decision"]["view"], "terminal");
    assert_eq!(entry["decision"]["reason"], "default_terminal_chat_unsupported");
    let start = c.post(&format!("{API}/chat/sessions"), json!({"agentId":"fixture","cwd":dir}));
    assert_eq!(start.status, 409, "{}", start.body);
    let body = start.json();
    assert_eq!(body["error"], "chat_not_verified");
    assert_eq!(body["view"], "terminal");
    assert_eq!(body["reason"], "default_terminal_chat_unsupported");
    assert_eq!(body["fallback"], true);
    assert_eq!(body["availableViews"], json!(["terminal"]));
    assert!(!pf.exists(), "fallback launched a child");
    let listed = svc_req(&sock, &tok(json!({"op":"list"}))).unwrap();
    assert_eq!(listed["sessions"].as_array().unwrap().len(), 0);
    let pref = c.post(&format!("{API}/chat/preference"), json!({"agentId":"fixture","view":"chat"}));
    assert_eq!(pref.status, 200, "{}", pref.body);
    let fallback = c.post(&format!("{API}/chat/sessions"), json!({"agentId":"fixture","cwd":dir}));
    assert_eq!(fallback.status, 409);
    assert_eq!(fallback.json()["reason"], "preference_unavailable_fallback");
    assert_eq!(fallback.json()["view"], "terminal");
    assert_eq!(fallback.json()["decision"]["reason"], "preference_unavailable_fallback");
    assert!(!pf.exists());

    let (dir2, sock2, pf2, _svc2) = setup("fallback-fail", "exit_immediately", true);
    let c2 = start_console(&dir2);
    let failed = c2.post(&format!("{API}/chat/sessions"), json!({"agentId":"fixture","cwd":dir2}));
    assert_eq!(failed.status, 409, "{}", failed.body);
    assert_eq!(failed.json()["error"], "chat_not_verified");
    assert_eq!(failed.json()["view"], "terminal");
    assert_eq!(failed.json()["reason"], "default_terminal_chat_unsupported");
    let listed2 = svc_req(&sock2, &tok(json!({"op":"list"}))).unwrap();
    assert_eq!(listed2["sessions"].as_array().unwrap().len(), 0);
    if pf2.exists() {
        if let Ok(t) = fs::read_to_string(&pf2) { if let Ok(pid) = t.trim().parse::<i32>() { wait_gone(pid); } }
    }
}

#[test]
fn preference_persists_across_console_restart_and_controls_offered_view() {
    let (dir, _sock, pf, _svc) = setup("pref", "valid", true);
    let c = start_console(&dir);
    let agents = c.get(&format!("{API}/chat/agents"));
    assert_eq!(agents.json()["agents"][0]["storedView"], Value::Null);
    let set_terminal = c.post(&format!("{API}/chat/preference"), json!({"agentId":"fixture","view":"terminal"}));
    assert_eq!(set_terminal.status, 200, "{}", set_terminal.body);
    let store = dir.join("state/session_view_preferences.json");
    assert_eq!(fs::metadata(&store).unwrap().permissions().mode() & 0o777, 0o600);
    let text = fs::read_to_string(&store).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), json!({"version":1,"views":{"fixture":"terminal"}}));
    let after = c.get(&format!("{API}/chat/agents"));
    assert_eq!(after.json()["agents"][0]["storedView"], "terminal");
    assert_eq!(after.json()["agents"][0]["decision"]["reason"], "stored_preference");
    let preferred = c.post(&format!("{API}/chat/sessions"), json!({"agentId":"fixture","cwd":dir}));
    assert_eq!(preferred.status, 409, "{}", preferred.body);
    assert_eq!(preferred.json()["error"], "terminal_view_preferred");
    assert_eq!(preferred.json()["view"], "terminal");
    assert!(!pf.exists(), "terminal preference launched chat child");
    drop(c);
    let c2 = start_console(&dir);
    let reloaded = c2.get(&format!("{API}/chat/agents"));
    assert_eq!(reloaded.json()["agents"][0]["storedView"], "terminal");
    assert_eq!(reloaded.json()["agents"][0]["decision"]["view"], "terminal");
    assert_eq!(reloaded.json()["agents"][0]["decision"]["reason"], "stored_preference");
    let set_chat = c2.post(&format!("{API}/chat/preference"), json!({"agentId":"fixture","view":"chat"}));
    assert_eq!(set_chat.status, 200, "{}", set_chat.body);
    let started = c2.post(&format!("{API}/chat/sessions"), json!({"agentId":"fixture","cwd":dir}));
    assert_eq!(started.status, 200, "{}", started.body);
    assert_eq!(started.json()["view"], "chat");
    assert_eq!(started.json()["reason"], "stored_preference");
    let sid = started.json()["session"]["sessionId"].as_str().unwrap().to_owned();
    let pid = started.json()["session"]["pid"].as_i64().unwrap() as i32;
    assert!(alive(pid));
    assert_eq!(c2.post(&format!("{API}/chat/sessions/{sid}/close"), json!({})).status, 200);
    wait_gone(pid);
}

#[test]
fn chat_never_reads_pty_output_and_terminal_view_still_lists_it() {
    let dir = tmp("pty");
    let script = dir.join("fixture.py");
    fs::write(&script, "import sys\nfor line in sys.stdin:\n    line=line.strip()\n    if line.startswith('echo '): print(line[5:], flush=True)\n").unwrap();
    let reg = dir.join("agents.json");
    fs::write(&reg, json!({"agents":[{"id":"fixture","type":"command","command":"python3",
        "args":[script.to_str().unwrap()], "cwd":dir.to_str().unwrap(),
        "allowedRoots":[dir.to_str().unwrap()]}]}).to_string()).unwrap();
    let sock = dir.join("state").join("sessions.sock");
    fs::create_dir_all(dir.join("state")).unwrap();
    let svc_child = Command::new(bin())
        .args(["sessions", "service", "--socket", sock.to_str().unwrap()])
        .env("AGENT_RELAY_TOKEN", TOKEN).env("AGENT_RELAY_AGENTS_FILE", &reg)
        .env("AGENT_RELAY_STATE_DIR", dir.join("state")).env("HOME", &dir)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let _svc = Guard(Some(svc_child));
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if matches!(svc_req(&sock, &json!({"token":TOKEN,"op":"list"})), Ok(v) if v["ok"] == true) { break; }
        assert!(Instant::now() < end, "service did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let started = svc_req(&sock, &tok(json!({"op":"start","agentId":"fixture","cwd":dir}))).unwrap();
    assert_eq!(started["ok"], true, "{started}");
    let sid = started["sessionId"].as_str().unwrap().to_owned();
    let pid = started["pid"].as_i64().unwrap() as i32;
    assert_eq!(svc_req(&sock, &tok(json!({"op":"write","sessionId":sid,"data":"echo from-pty\n"}))).unwrap()["ok"], true);
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let r = svc_req(&sock, &tok(json!({"op":"read","sessionId":sid}))).unwrap();
        if r["data"].as_str().unwrap_or("").contains("from-pty") { break; }
        assert!(Instant::now() < end, "pty output missing");
        std::thread::sleep(Duration::from_millis(50));
    }
    let c = start_console(&dir);
    let chats = c.get(&format!("{API}/chat/sessions"));
    assert_eq!(chats.status, 200, "{}", chats.body);
    assert!(chats.json()["sessions"].as_array().unwrap().iter().all(|s| s["sessionId"] != sid));
    let events = c.get(&format!("{API}/chat/sessions/{sid}/events?cursor=0"));
    assert_eq!((events.status, events.json()["error"].clone()), (400, json!("unsupported_op")), "{}", events.body);
    let perms = c.get(&format!("{API}/chat/sessions/{sid}/permissions"));
    assert_eq!((perms.status, perms.json()["error"].clone()), (400, json!("unsupported_op")));
    let turn = c.post(&format!("{API}/chat/sessions/{sid}/turn"), json!({"text":"read pty"}));
    assert_eq!((turn.status, turn.json()["error"].clone()), (400, json!("unsupported_op")));
    let term = c.get(&format!("{API}/terminal/sessions"));
    assert_eq!(term.status, 200, "{}", term.body);
    assert_eq!(term.json()["views"], json!(["terminal"]));
    let entry = term.json()["sessions"].as_array().unwrap().iter().find(|s| s["sessionId"] == sid).cloned().unwrap();
    assert_eq!(entry["availableViews"], json!(["terminal"]));
    assert_eq!(c.post(&format!("{API}/terminal/sessions/{sid}/exit"), json!({})).status, 403);
    let attach = c.post(&format!("{API}/terminal/sessions/{sid}/attach"), json!({}));
    assert_eq!(attach.status, 200, "{}", attach.body);
    let attached = attach.json();
    let aid = attached["attachId"].as_str().unwrap();
    let exit = c.post(&format!("{API}/terminal/sessions/{sid}/exit"), json!({"attachId": aid}));
    assert_eq!(exit.status, 200, "{}", exit.body);
    wait_gone(pid);
}
