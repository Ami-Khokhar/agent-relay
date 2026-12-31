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
const TOKEN: &str = "test-owner-token-951";
fn bin() -> &'static str { env!("CARGO_BIN_EXE_agent-relay") }
struct Guard(Option<Child>);
impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() { let _ = c.kill(); let _ = c.wait(); }
    }
}
fn tmp(tag: &str) -> PathBuf {
    let d = PathBuf::from("/tmp").join(format!("t951-{tag}-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos() % 1_000_000_000));
    fs::create_dir_all(&d).unwrap();
    fs::canonicalize(&d).unwrap()
}
const FIXTURE: &str = r#"
import os,sys,shutil
n=0
for line in sys.stdin:
    line=line.rstrip("\n")
    if line in ("state","inc"):
        if line=="inc": n+=1
        print(f"pid={os.getpid()} value={n}",flush=True)
    elif line=="size":
        s=shutil.get_terminal_size(); print(f"SIZE {s.lines} {s.columns}",flush=True)
    elif line.startswith("echo "):
        print(line[5:],flush=True)
"#;
fn svc_req(sock: &Path, v: &Value) -> Value {
    let mut s = UnixStream::connect(sock).unwrap();
    s.write_all(format!("{v}\n").as_bytes()).unwrap();
    let _ = s.shutdown(std::net::Shutdown::Write);
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    serde_json::from_str(out.trim()).unwrap()
}
fn tok(v: Value) -> Value { let mut v = v; v["token"] = json!(TOKEN); v }
fn alive(pid: i32) -> bool { unsafe { libc::kill(pid, 0) == 0 } }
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
fn start_console(dir: &Path, port: u16) -> (Guard, String) {
    let master_fd = unsafe { libc::posix_openpt(libc::O_RDWR) };
    assert!(master_fd >= 0, "posix_openpt failed");
    unsafe { libc::grantpt(master_fd); libc::unlockpt(master_fd); }
    let slave_name = unsafe { libc::ptsname(master_fd) };
    assert!(!slave_name.is_null());
    let slave_path = unsafe { std::ffi::CStr::from_ptr(slave_name) }.to_str().unwrap().to_owned();
    let slave = fs::OpenOptions::new().read(true).write(true).open(&slave_path).unwrap();
    let slave2 = slave.try_clone().unwrap();
    let inbox = dir.join("inbox"); let local = dir.join("local");
    let child = Command::new(bin())
        .args(["console", "--inbox-state", inbox.to_str().unwrap(), "--local-state", local.to_str().unwrap(), "--port", &port.to_string()])
        .env("AGENT_RELAY_TOKEN", TOKEN)
        .env("AGENT_RELAY_STATE_DIR", dir.join("state"))
        .env("HOME", dir)
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN").env_remove("AGENT_RELAY_PARENT_TASK_ID")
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
    (Guard(Some(child)), code)
}
fn make_state(dir: &Path, name: &str) {
    let root = dir.join(name);
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let db = rusqlite::Connection::open(root.join("lab.sqlite3")).unwrap();
    db.execute("CREATE TABLE t(x)", []).unwrap();
    drop(db);
    fs::set_permissions(root.join("lab.sqlite3"), fs::Permissions::from_mode(0o600)).unwrap();
}
fn poll_output(port: u16, cookie: &str, sid: &str, aid: &str, acc: &mut String, cursor: &mut u64, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let r = http(port, "GET", &format!("/api/console/v1/terminal/sessions/{sid}/output?attachId={aid}&cursor={cursor}&limit=8192"), None, Some(cookie), None, None);
        assert_eq!(r.status, 200, "output poll: {}", r.body);
        let v = r.json();
        if let Some(d) = v["data"].as_str() { acc.push_str(d); }
        if let Some(c) = v["cursor"].as_u64() { *cursor = c; }
        if acc.contains(needle) { return; }
        assert!(Instant::now() < deadline, "timeout waiting for {needle:?}; got {acc:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}
#[test]
fn console_terminal_attach_takeover_detach_exit_and_auth() {
    let dir = tmp("main");
    let script = dir.join("fixture.py");
    fs::write(&script, FIXTURE).unwrap();
    let reg = dir.join("agents.json");
    fs::write(&reg, json!({"agents":[{"id":"fixture","type":"command","command":"python3","args":[script.to_str().unwrap()],"cwd":dir.to_str().unwrap(),"allowedRoots":[dir.to_str().unwrap()]}]}).to_string()).unwrap();
    let state_dir = dir.join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let sock = state_dir.join("sessions.sock");
    let svc_child = Command::new(bin()).args(["sessions", "service", "--socket", sock.to_str().unwrap()])
        .env("AGENT_RELAY_TOKEN", TOKEN).env("AGENT_RELAY_AGENTS_FILE", &reg)
        .env("AGENT_RELAY_STATE_DIR", &state_dir).env("HOME", &dir)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let _svc = Guard(Some(svc_child));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(s) = UnixStream::connect(&sock) { drop(s); break; }
        assert!(Instant::now() < deadline, "service did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let started = svc_req(&sock, &tok(json!({"op": "start", "agentId": "fixture", "cwd": dir.to_str().unwrap()})));
    assert_eq!(started["ok"], true, "{started}");
    let (sid, pid) = (started["sessionId"].as_str().unwrap().to_owned(), started["pid"].as_i64().unwrap() as i32);
    assert!(alive(pid));
    make_state(&dir, "inbox");
    make_state(&dir, "local");
    let profiles = dir.join("inbox/inbox-profiles.json");
    fs::write(&profiles, "[\"safe\"]").unwrap();
    fs::set_permissions(&profiles, fs::Permissions::from_mode(0o600)).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let (_console, code) = start_console(&dir, port);
    let api = "/api/console/v1";
    let term = format!("{api}/terminal/sessions/{sid}");
    let js = http(port, "GET", "/console/vendor/xterm.js", None, None, None, Some(""));
    assert_eq!(js.status, 200);
    assert_eq!(http(port, "GET", "/console/vendor/xterm.css", None, None, None, Some("")).status, 200);
    let page = http(port, "GET", "/console/", None, None, None, Some(""));
    assert!(page.body.contains("/console/vendor/xterm.js"), "index missing xterm script");
    let client = http(port, "GET", "/console/console.js", None, None, None, Some("")).body;
    for good in ["term.write", "scrollback:1000", "allowProposedApi:false", "availableViews", "Structured chat unavailable"] {
        assert!(client.contains(good), "console.js missing {good}");
    }
    for bad in ["navigator.clipboard", "execCommand"] {
        assert!(!client.contains(bad), "console.js must not use clipboard API {bad}");
    }
    assert_eq!(http(port, "GET", &format!("{api}/terminal/sessions"), None, None, None, None).status, 401);
    assert_eq!(http(port, "POST", &format!("{term}/attach"), Some(json!({})), None, None, Some("http://evil.example")).status, 403);
    assert_eq!(http(port, "POST", &format!("{term}/attach"), Some(json!({})), None, None, Some("")).status, 403);
    let login = http(port, "POST", &format!("{api}/session"), Some(json!({"code": code})), None, None, None);
    assert_eq!(login.status, 200, "{}", login.body);
    let cookie = login.header("set-cookie").unwrap().split(';').next().unwrap().to_owned();
    let csrf = login.json()["csrf"].as_str().unwrap().to_owned();
    let post = |path: &str, body: Value| http(port, "POST", path, Some(body), Some(&cookie), Some(&csrf), None);
    assert_eq!(http(port, "POST", &format!("{term}/attach"), Some(json!({})), Some(&cookie), Some("wrong"), None).status, 403);
    let list = http(port, "GET", &format!("{api}/terminal/sessions"), None, Some(&cookie), None, None);
    assert_eq!(list.status, 200, "{}", list.body);
    assert!(list.body.contains(&sid) && list.body.contains(&pid.to_string()), "{}", list.body);
    assert!(!list.body.contains("command"), "list must not leak launch command: {}", list.body);
    assert_eq!(list.json()["views"], json!(["terminal"]));
    let listed = list.json()["sessions"].as_array().unwrap().clone();
    assert_eq!(listed.len(), 1, "{}", list.body);
    assert_eq!(listed[0]["sessionId"], json!(sid));
    assert_eq!(listed[0]["availableViews"], json!(["terminal"]), "unsupported session must expose only the terminal view");
    let list2 = http(port, "GET", &format!("{api}/terminal/sessions"), None, Some(&cookie), None, None);
    assert_eq!(list2.json()["sessions"].as_array().unwrap().len(), 1, "listing must never launch a process: {}", list2.body);
    assert!(alive(pid));
    assert_eq!(http(port, "GET", &format!("{api}/terminal/sessions"), None, Some("relay_console=bogus"), None, None).status, 401);
    let a1 = post(&format!("{term}/attach"), json!({}));
    assert_eq!(a1.status, 200, "{}", a1.body);
    let aid1 = a1.json()["attachId"].as_str().unwrap().to_owned();
    assert_eq!(a1.json()["pid"], json!(pid));
    let conflict = post(&format!("{term}/attach"), json!({}));
    assert_eq!(conflict.status, 409, "{}", conflict.body);
    assert_eq!(conflict.json()["error"], "writer_conflict");
    assert_eq!(post(&format!("{term}/input"), json!({"attachId": "attach-bogus", "data": "inc\n"})).status, 403);
    assert_eq!(http(port, "GET", &format!("{term}/output?attachId=attach-bogus"), None, Some(&cookie), None, None).status, 403);
    assert_eq!(post(&format!("{term}/input"), json!({"attachId": aid1, "data": "inc\n"})).status, 200);
    let (mut acc, mut cursor) = (String::new(), 0u64);
    poll_output(port, &cookie, &sid, &aid1, &mut acc, &mut cursor, "value=1");
    assert_eq!(post(&format!("{term}/resize"), json!({"attachId": aid1, "rows": 40, "cols": 100})).status, 200);
    assert_eq!(post(&format!("{term}/resize"), json!({"attachId": aid1, "rows": 0, "cols": 100})).status, 400);
    assert_eq!(post(&format!("{term}/input"), json!({"attachId": aid1, "data": "size\n"})).status, 200);
    poll_output(port, &cookie, &sid, &aid1, &mut acc, &mut cursor, "SIZE 40 100");
    assert_eq!(post(&format!("{term}/input"), json!({"attachId": aid1, "data": "echo <b>hi</b> \u{001b}[2J\n"})).status, 200);
    poll_output(port, &cookie, &sid, &aid1, &mut acc, &mut cursor, "<b>hi</b>");
    assert!(acc.contains("\u{001b}[2J"), "escape payload missing: {acc:?}");
    let out = http(port, "GET", &format!("{term}/output?attachId={aid1}&cursor={cursor}"), None, Some(&cookie), None, None);
    assert!(out.header("content-type").unwrap().contains("application/json"));
    let a2 = post(&format!("{term}/attach"), json!({"takeover": true}));
    assert_eq!(a2.status, 200, "{}", a2.body);
    let aid2 = a2.json()["attachId"].as_str().unwrap().to_owned();
    assert_ne!(aid1, aid2);
    assert_eq!(post(&format!("{term}/input"), json!({"attachId": aid1, "data": "inc\n"})).status, 403);
    assert_eq!(post(&format!("{term}/input"), json!({"attachId": aid2, "data": "inc\n"})).status, 200);
    poll_output(port, &cookie, &sid, &aid2, &mut acc, &mut cursor, "value=2");
    let d = post(&format!("{term}/detach"), json!({"attachId": aid2}));
    assert_eq!((d.status, d.json()["detached"].clone()), (200, json!(true)));
    assert_eq!(post(&format!("{term}/input"), json!({"attachId": aid2, "data": "inc\n"})).status, 403);
    assert_eq!(post(&format!("{term}/resize"), json!({"attachId": aid2, "rows": 10, "cols": 10})).status, 403);
    assert_eq!(http(port, "GET", &format!("{term}/output?attachId={aid2}"), None, Some(&cookie), None, None).status, 403);
    assert!(alive(pid), "child died on detach");
    let a3 = post(&format!("{term}/attach"), json!({}));
    assert_eq!(a3.json()["pid"], json!(pid));
    let aid3 = a3.json()["attachId"].as_str().unwrap().to_owned();
    let retained = http(port, "GET", &format!("{term}/output?attachId={aid3}&cursor=0&limit=8192"), None, Some(&cookie), None, None);
    assert!(retained.json()["data"].as_str().unwrap().contains("value=2"), "{}", retained.body);
    let x = post(&format!("{term}/exit"), json!({"attachId": aid3}));
    assert_eq!((x.status, x.json()["exited"].clone(), x.json()["reaped"].clone()), (200, json!(true), json!(true)));
    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(pid) { assert!(Instant::now() < deadline, "child not reaped"); std::thread::sleep(Duration::from_millis(50)); }
    assert_eq!(post(&format!("{term}/exit"), json!({"attachId": aid3})).status, 403);
    let after = http(port, "GET", &format!("{api}/terminal/sessions"), None, Some(&cookie), None, None);
    assert!(after.json()["sessions"].as_array().unwrap().iter().all(|s| s["alive"] != true), "{}", after.body);
}
