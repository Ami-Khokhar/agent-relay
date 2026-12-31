//! D1 (#994): disposable end-to-end proof for the combined console chat and
//! terminal experience. Real relay binaries over loopback plus the
//! deterministic ACP/PTY fixtures; no provider credentials or paid inference.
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
const TOKEN: &str = "test-owner-token-994";
const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/acp_fixture.sh");
fn bin() -> &'static str { env!("CARGO_BIN_EXE_agent-relay") }

struct Guard(Option<Child>);
impl Guard {
    fn shutdown_clean(&mut self) -> bool {
        let Some(mut c) = self.0.take() else { return true; };
        unsafe { libc::kill(c.id() as libc::pid_t, libc::SIGTERM); }
        let end = Instant::now() + Duration::from_secs(3);
        loop {
            if c.try_wait().unwrap().is_some() { return true; }
            if Instant::now() < end { std::thread::sleep(Duration::from_millis(20)); continue; }
            let _ = c.kill(); let _ = c.wait(); return false;
        }
    }
}
impl Drop for Guard { fn drop(&mut self) { self.shutdown_clean(); } }

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        // /tmp keeps the Unix socket path under the 104-byte macOS limit.
        let path = PathBuf::from("/tmp").join(format!("r994-{tag}-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos() % 1_000_000_000));
        fs::create_dir_all(&path).unwrap();
        Self(fs::canonicalize(&path).unwrap())
    }
    fn path(&self) -> &Path { &self.0 }
}
impl Drop for TempDir { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

fn shim(dir: &Path, mode: &str, pidfile: &Path, argsfile: &Path) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\nexec /bin/sh '{}' '{}' '{}' \"$@\"\n",
        argsfile.display(), FIXTURE, pidfile.display(), mode
    );
    let exe = dir.join("opencode");
    fs::write(&exe, script).unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    dir.to_path_buf()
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

fn req(sock: &Path, v: &Value) -> Result<Value, String> {
    let mut s = UnixStream::connect(sock).map_err(|e| e.to_string())?;
    s.write_all(format!("{v}\n").as_bytes()).map_err(|e| e.to_string())?;
    let _ = s.shutdown(std::net::Shutdown::Write);
    let mut out = String::new();
    s.read_to_string(&mut out).map_err(|e| e.to_string())?;
    serde_json::from_str(out.trim()).map_err(|e| e.to_string())
}
fn svc(sock: &Path, v: Value) -> Value {
    let mut v = v;
    v["token"] = json!(TOKEN);
    req(sock, &v).unwrap_or_else(|e| panic!("service request failed: {e}"))
}
fn start_service(dir: &Path, reg: &Path, sock: &Path) -> Guard {
    let child = Command::new(bin()).args(["sessions", "service", "--socket", sock.to_str().unwrap()])
        .env("AGENT_RELAY_TOKEN", TOKEN).env("AGENT_RELAY_AGENTS_FILE", reg)
        .env("AGENT_RELAY_STATE_DIR", dir.join("state")).env("HOME", dir)
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .env_remove("AGENT_RELAY_TEAM_TOKEN").env_remove("A2A_RELAY_WORKER_TOKEN")
        .env_remove("A2A_RELAY_PARENT_TASK_ID")
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let mut g = Guard(Some(child));
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if matches!(req(sock, &json!({"token": TOKEN, "op": "list"})), Ok(v) if v["ok"] == true) { break; }
        if let Some(status) = g.0.as_mut().unwrap().try_wait().unwrap() { panic!("service exited early: {status}"); }
        assert!(Instant::now() < end, "session service did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    g
}

struct Resp { status: u16, headers: Vec<(String, String)>, body: String }
impl Resp {
    fn header(&self, k: &str) -> Option<&str> { self.headers.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str()) }
    fn json(&self) -> Value { serde_json::from_str(&self.body).unwrap_or(Value::Null) }
}
#[allow(clippy::too_many_arguments)]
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
struct Console { _guard: Guard, port: u16, cookie: String, csrf: String }
fn start_console(dir: &Path) -> Console {
    make_state(dir, "inbox");
    make_state(dir, "local");
    let profiles = dir.join("inbox/inbox-profiles.json");
    fs::write(&profiles, "[\"safe\"]").unwrap();
    fs::set_permissions(&profiles, fs::Permissions::from_mode(0o600)).unwrap();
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
        .env_remove("A2A_RELAY_PARENT_TASK_ID")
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

fn alive(pid: i32) -> bool { unsafe { libc::kill(pid, 0) == 0 } }
fn wait_gone(pid: i32, label: &str) {
    let end = Instant::now() + Duration::from_secs(4);
    while alive(pid) {
        assert!(Instant::now() < end, "{label}: pid {pid} still alive");
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn init_count(pidfile: &Path) -> usize {
    fs::read_to_string(format!("{}.initializes", pidfile.to_string_lossy())).unwrap_or_default().lines().count()
}
fn request_lines(pidfile: &Path) -> Vec<String> {
    fs::read_to_string(format!("{}.requests", pidfile.to_string_lossy())).unwrap_or_default()
        .lines().map(str::to_owned).collect()
}
fn count_method(lines: &[String], method: &str) -> usize {
    lines.iter().filter(|l| l.contains(&format!("\"method\":\"{method}\""))).count()
}
fn poll_chat_events(c: &Console, sid: &str, cursor: &mut u64, acc: &mut Vec<Value>, want: impl Fn(&Value) -> bool) -> Value {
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
        assert!(Instant::now() < end, "timeout polling chat events, last: {v}");
        std::thread::sleep(Duration::from_millis(40));
    }
}
fn poll_terminal_output(c: &Console, sid: &str, aid: &str, cursor: &mut u64, acc: &mut String, needle: &str) {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let r = c.get(&format!("{API}/terminal/sessions/{sid}/output?attachId={aid}&cursor={cursor}&limit=8192"));
        assert_eq!(r.status, 200, "terminal output: {}", r.body);
        let v = r.json();
        if let Some(data) = v["data"].as_str() { acc.push_str(data); }
        if let Some(next) = v["cursor"].as_u64() { *cursor = next; }
        if acc.contains(needle) { return; }
        assert!(Instant::now() < end, "timeout waiting for {needle:?}; got {acc:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}


#[test]
fn verified_chat_honors_preferences_reconnects_with_one_child_and_cancels() {
    let tmp = TempDir::new("chat");
    let dir = tmp.path();
    let chat_pf = dir.join("chat.pid");
    let chat_args = dir.join("chat.args");
    let cancel_pf = dir.join("cancel.pid");
    let cancel_args = dir.join("cancel.args");
    let chat_bin = shim(&dir.join("bin-chat"), "chat", &chat_pf, &chat_args);
    let cancel_bin = shim(&dir.join("bin-cancel"), "chat_cancel", &cancel_pf, &cancel_args);
    let reg = dir.join("agents.json");
    fs::write(&reg, json!({"agents":[
        {"id":"oc-chat","name":"Chat","harness":"opencode","provider":"local","model":"fixture-model",
         "command":"opencode","args":["run"],"cwd":dir.to_str().unwrap(),"allowedRoots":[dir.to_str().unwrap()],
         "env":{"PATH": format!("{}:/usr/bin:/bin", chat_bin.display())}},
        {"id":"oc-cancel","name":"Cancel","harness":"opencode","provider":"local","model":"fixture-model",
         "command":"opencode","args":["run"],"cwd":dir.to_str().unwrap(),"allowedRoots":[dir.to_str().unwrap()],
         "env":{"PATH": format!("{}:/usr/bin:/bin", cancel_bin.display())}}
    ]}).to_string()).unwrap();
    let sock = dir.join("state/sessions.sock");
    let _svc = start_service(dir, &reg, &sock);
    let c = start_console(dir);

    // No stored preference: a verified chat-capable ACP fixture resolves to chat.
    let agents = c.get(&format!("{API}/chat/agents"));
    assert_eq!(agents.status, 200, "{}", agents.body);
    let chat_entry = agents.json()["agents"].as_array().unwrap().iter().find(|a| a["agentId"] == "oc-chat").cloned().unwrap();
    assert_eq!(chat_entry["chatConfigured"], true);
    assert_eq!(chat_entry["storedView"], Value::Null);
    let started = c.post(&format!("{API}/chat/sessions"), json!({"agentId":"oc-chat","cwd":dir}));
    assert_eq!(started.status, 200, "{}", started.body);
    let started = started.json();
    assert_eq!((started["view"].clone(), started["reason"].clone()), (json!("chat"), json!("default_verified_chat")), "{started}");
    let sid = started["session"]["sessionId"].as_str().unwrap().to_owned();
    let pid = started["session"]["pid"].as_i64().unwrap() as i32;
    assert_eq!(started["session"]["transport"], "acp-stdio");
    assert!(alive(pid));
    assert_eq!(fs::read_to_string(&chat_pf).unwrap().trim(), pid.to_string());
    assert_eq!(fs::read_to_string(&chat_args).unwrap().lines().collect::<Vec<_>>(), vec!["acp"]);
    assert_eq!(init_count(&chat_pf), 1);

    // One prompt turn streams ordered events and five minutes of reconnect is GET-only.
    let turn = c.post(&format!("{API}/chat/sessions/{sid}/turn"), json!({"text":"hello fixture","idempotencyKey":"e2e-1"}));
    assert_eq!(turn.status, 200, "{}", turn.body);
    let (mut cursor, mut acc) = (0u64, Vec::new());
    let done = poll_chat_events(&c, &sid, &mut cursor, &mut acc, |v| v["status"] == "completed");
    assert_eq!(done["outcome"]["kind"], "completed");
    assert_eq!(done["session"]["sessionId"], json!(sid));
    assert_eq!(done["session"]["pid"], json!(pid));
    assert_eq!(acc.len(), 4, "expected two text chunks and two tool updates: {acc:?}");
    assert_eq!((acc[0]["kind"].clone(), acc[1]["kind"].clone(), acc[2]["kind"].clone(), acc[3]["kind"].clone()),
        (json!("text"), json!("tool"), json!("text"), json!("tool")));
    let re = c.get(&format!("{API}/chat/sessions/{sid}/events?cursor=0"));
    assert_eq!(re.status, 200, "{}", re.body);
    assert_eq!(re.json()["session"]["sessionId"], json!(sid));
    assert_eq!(re.json()["session"]["pid"], json!(pid));
    assert_eq!(re.json()["events"].as_array().unwrap().len(), 4, "reconnect replayed the turn twice?");
    let re_tail = c.get(&format!("{API}/chat/sessions/{sid}/events?cursor={cursor}"));
    assert!(re_tail.json()["events"].as_array().unwrap().is_empty());
    let listed = c.get(&format!("{API}/chat/sessions"));
    let live_entry = listed.json()["sessions"].as_array().unwrap().iter().find(|s| s["sessionId"] == sid).cloned().unwrap();
    assert_eq!(live_entry["pid"], json!(pid));
    let lines = request_lines(&chat_pf);
    assert_eq!((count_method(&lines, "session/new"), count_method(&lines, "session/prompt")), (1, 1), "{lines:?}");
    let dup = c.post(&format!("{API}/chat/sessions/{sid}/turn"), json!({"text":"hello fixture","idempotencyKey":"e2e-1"}));
    assert_eq!((dup.status, dup.json()["error"].clone()), (409, json!("duplicate_submit")), "{}", dup.body);
    assert_eq!(count_method(&request_lines(&chat_pf), "session/prompt"), 1, "duplicate reached the ACP child");
    assert_eq!(init_count(&chat_pf), 1);

    // A live session takes precedence over a stored preference.
    let pref = c.post(&format!("{API}/chat/preference"), json!({"agentId":"oc-chat","view":"terminal"}));
    assert_eq!(pref.status, 200, "{}", pref.body);
    let live_agents = c.get(&format!("{API}/chat/agents"));
    let live_entry = live_agents.json()["agents"].as_array().unwrap().iter().find(|a| a["agentId"] == "oc-chat").cloned().unwrap();
    assert_eq!(live_entry["storedView"], "terminal");
    assert_eq!((live_entry["decision"]["view"].clone(), live_entry["decision"]["reason"].clone()), (json!("chat"), json!("live_session")), "{live_entry}");
    assert_eq!(live_entry["liveSessionId"], json!(sid));
    assert_eq!(live_entry["availableViews"], json!(["chat"]));
    assert_eq!(fs::read_to_string(dir.join("state/session_view_preferences.json")).unwrap().trim(), r#"{"version":1,"views":{"oc-chat":"terminal"}}"#);

    let closed = c.post(&format!("{API}/chat/sessions/{sid}/close"), json!({}));
    assert_eq!(closed.status, 200, "{}", closed.body);
    wait_gone(pid, "chat close");

    // With the stored terminal preference and no live session, chat start is refused
    // and reports the terminal fallback without launching a second child.
    let refused = c.post(&format!("{API}/chat/sessions"), json!({"agentId":"oc-chat","cwd":dir}));
    assert_eq!(refused.status, 409, "{}", refused.body);
    let body = refused.json();
    assert_eq!(body["error"], "terminal_view_preferred", "{body}");
    assert_eq!(body["view"], "terminal", "{body}");
    assert_eq!(body["availableViews"], json!(["terminal"]));
    assert_eq!(body["decision"]["reason"], "stored_preference", "{body}");
    assert_eq!(init_count(&chat_pf), 1, "stored terminal preference launched chat child");

    // Cancellation ends the turn once on the same child and never starts a second one.
    let cancel_start = c.post(&format!("{API}/chat/sessions"), json!({"agentId":"oc-cancel","cwd":dir}));
    assert_eq!(cancel_start.status, 200, "{}", cancel_start.body);
    let cancel_json = cancel_start.json();
    assert_eq!((cancel_json["view"].clone(), cancel_json["reason"].clone()), (json!("chat"), json!("default_verified_chat")));
    let csid = cancel_json["session"]["sessionId"].as_str().unwrap().to_owned();
    let cpid = cancel_json["session"]["pid"].as_i64().unwrap() as i32;
    assert!(alive(cpid));
    let cturn = c.post(&format!("{API}/chat/sessions/{csid}/turn"), json!({"text":"cancel me","idempotencyKey":"e2e-cancel"}));
    assert_eq!(cturn.status, 200, "{}", cturn.body);
    let (mut ccursor, mut cacc) = (0u64, Vec::new());
    poll_chat_events(&c, &csid, &mut ccursor, &mut cacc, |v| v["events"].as_array().is_some_and(|e| !e.is_empty()));
    let cancel = c.post(&format!("{API}/chat/sessions/{csid}/cancel"), json!({}));
    assert_eq!(cancel.status, 200, "{}", cancel.body);
    assert_eq!(cancel.json()["cancelRequested"], true);
    let cancelled = poll_chat_events(&c, &csid, &mut ccursor, &mut cacc, |v| v["status"] == "cancelled");
    assert_eq!(cancelled["outcome"]["kind"], "cancelled");
    assert_eq!(cancelled["session"]["sessionId"], json!(csid));
    assert_eq!(cancelled["session"]["pid"], json!(cpid));
    assert!(alive(cpid), "cancel killed the live ACP child");
    let clines = request_lines(&cancel_pf);
    assert_eq!((count_method(&clines, "session/new"), count_method(&clines, "session/prompt"), count_method(&clines, "session/cancel")),
        (1, 1, 1), "{clines:?}");
    assert_eq!(init_count(&cancel_pf), 1);
    let closed = c.post(&format!("{API}/chat/sessions/{csid}/close"), json!({}));
    assert_eq!(closed.status, 200, "{}", closed.body);
    wait_gone(cpid, "cancel close");
    assert_eq!((init_count(&chat_pf), init_count(&cancel_pf)), (1, 1));
}

#[test]
fn pty_attach_still_works_and_failed_acp_launch_never_spawns_a_duplicate() {
    let tmp = TempDir::new("pty");
    let dir = tmp.path();
    let empty_bin = dir.join("bin-empty");
    fs::create_dir_all(&empty_bin).unwrap();
    let bad_pf = dir.join("bad.pid");
    let bad_args = dir.join("bad.args");
    let bad_bin = shim(&dir.join("bin-bad"), "exit_immediately", &bad_pf, &bad_args);
    let bad_launches = dir.join("bad.launches");
    // Record every shim launch so a duplicate ACP or PTY fallback is visible.
    let bad_exe = bad_bin.join("opencode");
    let script = fs::read_to_string(&bad_exe).unwrap()
        .replace("#!/bin/sh\n", &format!("#!/bin/sh\necho launch >> '{}'\n", bad_launches.display()));
    fs::write(&bad_exe, script).unwrap();
    fs::set_permissions(&bad_exe, fs::Permissions::from_mode(0o755)).unwrap();
    let reg = dir.join("agents.json");
    fs::write(&reg, json!({"agents":[
        {"id":"pty-only","name":"PTY","type":"command","command":"/bin/sh",
         "args":["-c","while IFS= read -r line; do printf 'PTY-REPLY:%s\\n' \"$line\"; done"],
         "cwd":dir.to_str().unwrap(),"allowedRoots":[dir.to_str().unwrap()]},
        {"id":"oc-missing","name":"Missing","harness":"opencode","provider":"local","model":"fixture-model",
         "command":"opencode","args":["run"],"cwd":dir.to_str().unwrap(),"allowedRoots":[dir.to_str().unwrap()],
         "env":{"PATH": empty_bin.to_str().unwrap()}},
        {"id":"oc-badinit","name":"BadInit","harness":"opencode","provider":"local","model":"fixture-model",
         "command":"opencode","args":["run"],"cwd":dir.to_str().unwrap(),"allowedRoots":[dir.to_str().unwrap()],
         "env":{"PATH": format!("{}:/usr/bin:/bin", bad_bin.display())}}
    ]}).to_string()).unwrap();
    let sock = dir.join("state/sessions.sock");
    let _svc = start_service(dir, &reg, &sock);
    let c = start_console(dir);

    // A PTY-only session starts through the service while agents are still unmatched.
    let pty_start = svc(&sock, json!({"op":"start","agentId":"pty-only","cwd":dir}));
    assert_eq!((pty_start["ok"].clone(), pty_start["transport"].clone()), (json!(true), json!("pty")), "{pty_start}");
    let psid = pty_start["sessionId"].as_str().unwrap().to_owned();
    let ppid = pty_start["pid"].as_i64().unwrap() as i32;
    assert!(alive(ppid));

    // Missing executable: explicit unavailable status, zero spawn, no PTY fallback.
    let missing = svc(&sock, json!({"op":"start","agentId":"oc-missing","cwd":dir}));
    assert_eq!((missing["ok"].clone(), missing["error"].clone()), (json!(false), json!("missing_executable")), "{missing}");
    assert_eq!((missing["chat"]["available"].clone(), missing["chat"]["reason"].clone()), (json!(false), json!("missing_executable")));
    let missing_console = c.post(&format!("{API}/chat/sessions"), json!({"agentId":"oc-missing","cwd":dir}));
    assert_eq!((missing_console.status, missing_console.json()["error"].clone()), (503, json!("missing_executable")), "{}", missing_console.body);

    // Failing initialize: explicit unavailable status, the single spawned child is reaped,
    // and neither a duplicate ACP child nor a PTY fallback process is started.
    let bad = svc(&sock, json!({"op":"start","agentId":"oc-badinit","cwd":dir}));
    assert_eq!(bad["ok"], false, "{bad}");
    assert_eq!(bad["error"], "capability_unavailable", "{bad}");
    assert_eq!((bad["chat"]["available"].clone(), bad["chat"]["reason"].clone()), (json!(false), json!("initialize_failed")), "{bad}");
    let bad_console = c.post(&format!("{API}/chat/sessions"), json!({"agentId":"oc-badinit","cwd":dir}));
    assert_eq!((bad_console.status, bad_console.json()["error"].clone()), (503, json!("capability_unavailable")), "{}", bad_console.body);
    assert_eq!(fs::read_to_string(&bad_launches).unwrap_or_default().lines().count(), 2,
        "expected one launch per explicit start, no duplicate or PTY fallback");
    let bad_pid = fs::read_to_string(&bad_pf).unwrap().trim().parse::<i32>().unwrap();
    wait_gone(bad_pid, "failed initialize child");
    // The fixture exits before reading initialize, so no initialize line is recorded.
    assert_eq!(init_count(&bad_pf), 0);
    let sessions = svc(&sock, json!({"op":"list"}));
    let sessions = sessions["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "failed ACP starts left sessions behind: {sessions:?}");
    assert_eq!((sessions[0]["sessionId"].clone(), sessions[0]["transport"].clone()), (json!(psid), json!("pty")));
    assert!(alive(ppid), "failed ACP attempt disturbed the PTY session");

    // The PTY-only agent is not chat-verified and still attaches through the console terminal.
    let agents = c.get(&format!("{API}/chat/agents"));
    let pty_entry = agents.json()["agents"].as_array().unwrap().iter().find(|a| a["agentId"] == "pty-only").cloned().unwrap();
    assert_eq!((pty_entry["chatCapability"].clone(), pty_entry["availableViews"].clone(), pty_entry["decision"]["view"].clone()),
        (json!("unsupported"), json!(["terminal"]), json!("terminal")), "{pty_entry}");
    let chat_list = c.get(&format!("{API}/chat/sessions"));
    assert!(chat_list.json()["sessions"].as_array().unwrap().iter().all(|s| s["sessionId"] != psid));
    let events = c.get(&format!("{API}/chat/sessions/{psid}/events?cursor=0"));
    assert_eq!((events.status, events.json()["error"].clone()), (400, json!("unsupported_op")), "{}", events.body);
    let turn = c.post(&format!("{API}/chat/sessions/{psid}/turn"), json!({"text":"parse pty"}));
    assert_eq!((turn.status, turn.json()["error"].clone()), (400, json!("unsupported_op")), "{}", turn.body);
    let term = c.get(&format!("{API}/terminal/sessions"));
    assert_eq!(term.status, 200, "{}", term.body);
    assert_eq!(term.json()["views"], json!(["terminal"]));
    let entry = term.json()["sessions"].as_array().unwrap().iter().find(|s| s["sessionId"] == psid).cloned().unwrap();
    assert_eq!(entry["availableViews"], json!(["terminal"]));
    let attach = c.post(&format!("{API}/terminal/sessions/{psid}/attach"), json!({}));
    assert_eq!(attach.status, 200, "{}", attach.body);
    let aid = attach.json()["attachId"].as_str().unwrap().to_owned();
    assert_eq!(attach.json()["pid"], json!(ppid));
    let input = c.post(&format!("{API}/terminal/sessions/{psid}/input"), json!({"attachId": aid, "data": "hello-pty\n"}));
    assert_eq!(input.status, 200, "{}", input.body);
    let (mut acc, mut cursor) = (String::new(), 0u64);
    poll_terminal_output(&c, &psid, &aid, &mut cursor, &mut acc, "PTY-REPLY:hello-pty");
    assert!(!acc.contains("chunk-"), "chat text leaked into PTY output: {acc:?}");
    let exit = c.post(&format!("{API}/terminal/sessions/{psid}/exit"), json!({"attachId": aid}));
    assert_eq!(exit.status, 200, "{}", exit.body);
    wait_gone(ppid, "pty exit");
}
