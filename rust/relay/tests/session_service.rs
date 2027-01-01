use serde_json::{json, Value};
use std::{
    fs, io::{Read, Write},
    net::Shutdown,
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    net::{TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
const TOKEN: &str = "test-owner-token-944";
fn bin() -> &'static str { env!("CARGO_BIN_EXE_agent-relay") }
struct Guard(Option<Child>);
impl Drop for Guard { fn drop(&mut self) { if let Some(mut c) = self.0.take() { let _ = c.kill(); let _ = c.wait(); } } }
fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sess944-{tag}-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos()));
    fs::create_dir_all(&d).unwrap();
    fs::canonicalize(&d).unwrap()
}
const FIXTURE: &str = r#"
import os,sys,shutil
out=os.environ.get("FIXTURE_ENV_OUT")
if out: open(out,"w").write("\n".join(f"{k}={v}" for k,v in sorted(os.environ.items())))
n=0
for line in sys.stdin:
    line=line.strip()
    if line=="state" or line=="inc":
        if line=="inc": n+=1
        print(f"pid={os.getpid()} value={n}",flush=True)
    elif line=="size":
        s=shutil.get_terminal_size(); print(f"SIZE {s.lines} {s.columns}",flush=True)
    elif line.startswith("flood "):
        print("x"*int(line.split()[1]),flush=True)
"#;
fn setup(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
    let dir = tmp(tag);
    let script = dir.join("fixture.py"); fs::write(&script, FIXTURE).unwrap();
    let reg = dir.join("agents.json");
    fs::write(&reg, json!({"agents":[{"id":"fixture","type":"command","command":"python3","args":[script.to_str().unwrap()],"cwd":dir.to_str().unwrap(),"allowedRoots":[dir.to_str().unwrap()]}]}).to_string()).unwrap();
    let sock = dir.join("sessions.sock"); (dir, reg, sock)
}
fn start_service(dir: &Path, reg: &Path, sock: &Path, stderr: Stdio) -> Guard {
    let c = Command::new(bin()).args(["sessions", "service", "--socket", sock.to_str().unwrap()])
        .env("AGENT_RELAY_TOKEN", TOKEN).env("AGENT_RELAY_AGENTS_FILE", reg)
        .env("AGENT_RELAY_STATE_DIR", dir.join("state")).env("HOME", dir)
        .env("FIXTURE_ENV_OUT", dir.join("env.txt"))
        .env("AGENT_RELAY_WORKER_TOKEN", "leak-me").env("AGENT_RELAY_TEAM_TOKEN", "leak-me")
        .env("AGENT_RELAY_URL", "http://leak").env("A2A_RELAY_TOKEN", "leak-me")
        .env("HARNESS_ACCOUNT", "keep-me")
        .stdin(Stdio::null()).stderr(stderr).spawn().unwrap();
    let mut g = Guard(Some(c));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match req(sock, &json!({"token": TOKEN, "op": "list"})) { Ok(v) if v["ok"] == true => break, _ => {} }
        if let Some(c) = g.0.as_mut() { if let Some(s) = c.try_wait().unwrap() { panic!("service exited early: {s}"); } }
        assert!(Instant::now() < deadline, "service did not become ready");
        std::thread::sleep(Duration::from_millis(50));
    } g
}
fn req(sock: &Path, v: &Value) -> Result<Value, String> {
    let mut s = UnixStream::connect(sock).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(Duration::from_secs(10))).map_err(|e| e.to_string())?;
    s.write_all(format!("{v}\n").as_bytes()).map_err(|e| e.to_string())?;
    let _ = s.shutdown(Shutdown::Write);
    let mut out = String::new(); s.read_to_string(&mut out).map_err(|e| e.to_string())?;
    serde_json::from_str(out.trim()).map_err(|e| e.to_string())
}
fn call(sock: &Path, v: Value) -> Value { req(sock, &v).unwrap_or_else(|e| panic!("req failed: {e}")) }
fn tok(v: Value) -> Value { let mut v = v; v["token"] = json!(TOKEN); v }
fn read_all(sock: &Path, id: &str) -> String {
    let mut cursor = 0u64; let mut text = String::new();
    loop {
        let r = call(sock, tok(json!({"op": "read", "sessionId": id, "cursor": cursor, "limit": 8192})));
        if r["ok"] != true || r["data"].as_str().unwrap_or("").is_empty() { break; }
        text.push_str(r["data"].as_str().unwrap()); cursor = r["cursor"].as_u64().unwrap();
        if cursor >= r["oldestOffset"].as_u64().unwrap() + u64::try_from(text.len()).unwrap_or(0) { break; }
    } text
}
fn wait_contains(sock: &Path, id: &str, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if read_all(sock, id).contains(needle) { return; }
        assert!(Instant::now() < deadline, "timeout waiting for {needle}");
        std::thread::sleep(Duration::from_millis(100));
    }
}
fn alive(pid: i32) -> bool { unsafe { libc::kill(pid, 0) == 0 } }
fn start_relay(dir: &Path) -> Child {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let reg = dir.join("relay-agents.json");
    fs::write(&reg, r#"{"agents":[{"id":"echo","command":"/bin/echo"}]}"#).unwrap();
    let c = Command::new(bin()).arg("serve")
        .env("AGENT_RELAY_PORT", port.to_string()).env("AGENT_RELAY_TOKEN", "relay-restart-token")
        .env("AGENT_RELAY_STATE_DIR", dir.join(format!("relay-state-{port}")))
        .env("AGENT_RELAY_AGENTS_FILE", &reg).env("AGENT_RELAY_PREFERENCES_FILE", dir.join("prefs.json"))
        .env("HOME", dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < deadline, "relay did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    c
}
#[test]
fn session_service_survives_client_close_and_relay_restart_env_resize_and_stop() {
    let (dir, reg, sock) = setup("main");
    let _svc = start_service(&dir, &reg, &sock, Stdio::null());
    let r = call(&sock, tok(json!({"op": "start", "agentId": "fixture", "cwd": dir.to_str().unwrap()})));
    assert_eq!(r["ok"], true, "{r}");
    let (id, pid) = (r["sessionId"].as_str().unwrap().to_owned(), r["pid"].as_i64().unwrap() as i32);
    assert!(alive(pid));
    // Sanitized env reaches harness; account config + HOME/PATH preserved.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let dump = fs::read_to_string(dir.join("env.txt")).unwrap_or_default();
        if dump.contains("HARNESS_ACCOUNT=") { break; }
        assert!(Instant::now() < deadline, "no env dump"); std::thread::sleep(Duration::from_millis(50));
    }
    let dump = fs::read_to_string(dir.join("env.txt")).unwrap();
    for bad in ["AGENT_RELAY_TOKEN=", "A2A_RELAY_TOKEN=", "AGENT_RELAY_WORKER_TOKEN=", "AGENT_RELAY_TEAM_TOKEN=", "AGENT_RELAY_URL=", "A2A_RELAY_URL="] {
        assert!(!dump.contains(bad), "secret leaked: {bad}");
    }
    assert!(dump.contains("HOME=") && dump.contains("PATH=") && dump.contains("HARNESS_ACCOUNT=keep-me"), "{dump}");
    call(&sock, tok(json!({"op": "write", "sessionId": id, "data": "inc\n"})));
    wait_contains(&sock, &id, "value=1");
    // A real Relay process stops and restarts; the session service and child are unaffected.
    let mut relay = start_relay(&dir);
    relay.kill().unwrap(); relay.wait().unwrap();
    let mut relay = start_relay(&dir);
    let list = call(&sock, tok(json!({"op": "list"})));
    assert_eq!(list["sessions"][0]["pid"], pid); assert_eq!(list["sessions"][0]["alive"], true);
    assert!(read_all(&sock, &id).contains("value=1"));
    relay.kill().unwrap(); relay.wait().unwrap();
    // Reattach: same owner writes/reads same session; resize takes effect.
    assert_eq!(call(&sock, tok(json!({"op": "resize", "sessionId": id, "rows": 40, "cols": 100})))["ok"], true);
    call(&sock, tok(json!({"op": "write", "sessionId": id, "data": "size\n"})));
    wait_contains(&sock, &id, "SIZE 40 100");
    call(&sock, tok(json!({"op": "write", "sessionId": id, "data": "inc\n"})));
    wait_contains(&sock, &id, "value=2");
    // Explicit stop reaps the child.
    let stop = call(&sock, tok(json!({"op": "stop", "sessionId": id})));
    assert_eq!((stop["stopped"].clone(), stop["reaped"].clone()), (json!(true), json!(true)));
    assert!(!alive(pid), "pid still exists after stop (zombie or running)");
    let list = call(&sock, tok(json!({"op": "list"})));
    assert_eq!(list["sessions"][0]["alive"], false);
}
#[test]
fn session_service_unauthorized_and_socket_is_owner_only() {
    let (dir, reg, sock) = setup("auth");
    let _svc = start_service(&dir, &reg, &sock, Stdio::null());
    for bad in [json!({"op": "list"}), json!({"token": "wrong", "op": "list"}),
                json!({"token": "wrong", "op": "start", "agentId": "fixture", "cwd": dir.to_str().unwrap()})] {
        let r = call(&sock, bad); assert_eq!((r["ok"].clone(), r["error"].clone()), (json!(false), json!("unauthorized")), "{r}");
    }
    assert_eq!(call(&sock, tok(json!({"op": "list"})))["sessions"].as_array().unwrap().len(), 0);
    assert_eq!(fs::metadata(&sock).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(call(&sock, tok(json!({"op": "start", "agentId": "nope", "cwd": dir.to_str().unwrap()})))["error"], "unknown_agent");
    assert_eq!(call(&sock, tok(json!({"op": "start", "agentId": "fixture", "cwd": "/etc"})))["error"], "cwd_not_allowed");
    assert_eq!(call(&sock, tok(json!({"op": "bogus"})))["error"], "unknown_op");
    assert_eq!(call(&sock, tok(json!({"op": "read", "sessionId": "nope"})))["error"], "unknown_session");
}
#[test]
fn session_service_bounded_socket_cleanup_and_no_respawn() {
    let (dir, reg, sock) = setup("bound");
    let mut svc = start_service(&dir, &reg, &sock, Stdio::null());
    let r = call(&sock, tok(json!({"op": "start", "agentId": "fixture", "cwd": dir.to_str().unwrap()})));
    let (id, pid) = (r["sessionId"].as_str().unwrap().to_owned(), r["pid"].as_i64().unwrap() as i32);
    call(&sock, tok(json!({"op": "write", "sessionId": id, "data": "flood 200000\n"})));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let l = call(&sock, tok(json!({"op": "list"})));
        if l["sessions"][0]["totalBytes"].as_u64().unwrap() >= 200_000 { break; }
        assert!(Instant::now() < deadline, "flood not fully read: {l}"); std::thread::sleep(Duration::from_millis(100));
    }
    let l = call(&sock, tok(json!({"op": "list"})));
    assert!(l["sessions"][0]["retainedBytes"].as_u64().unwrap() <= 65_536);
    assert!(l["sessions"][0]["oldestOffset"].as_u64().unwrap() > 0);
    let first = call(&sock, tok(json!({"op": "read", "sessionId": id, "cursor": 0, "limit": 100})));
    assert!(first["data"].as_str().unwrap().len() <= 100);
    assert!(first["droppedBytes"].as_u64().unwrap() > 0, "{first}");
    // A second service on the live socket refuses.
    let mut dup = Command::new(bin()).args(["sessions", "service", "--socket", sock.to_str().unwrap()])
        .env("AGENT_RELAY_TOKEN", TOKEN).env("AGENT_RELAY_AGENTS_FILE", &reg)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(s) = dup.try_wait().unwrap() { break s; }
        assert!(Instant::now() < deadline, "duplicate service kept running"); std::thread::sleep(Duration::from_millis(50));
    };
    assert!(!status.success());
    let mut err = String::new(); dup.stderr.as_mut().unwrap().read_to_string(&mut err).unwrap();
    assert!(err.contains("already running"), "{err}");
    // SIGKILL leaves the socket; a fresh service rebinds it and respawns nothing.
    svc.0.as_mut().unwrap().kill().unwrap(); svc.0.as_mut().unwrap().wait().unwrap();
    assert!(sock.exists());
    let _svc2 = start_service(&dir, &reg, &sock, Stdio::null());
    assert_eq!(call(&sock, tok(json!({"op": "list"})))["sessions"].as_array().unwrap().len(), 0);
    unsafe { libc::kill(pid, libc::SIGKILL); }
}
/// On failure, kills the harness children first: macOS cannot end a service that is closing a PTY its child still holds.
struct KillOnPanic(Vec<i32>);
impl Drop for KillOnPanic { fn drop(&mut self) { if std::thread::panicking() { for pid in &self.0 { unsafe { libc::kill(*pid, libc::SIGKILL); } } } } }
#[test]
fn session_service_read_refuses_a_future_cursor_and_keeps_other_sessions_usable() {
    let (dir, reg, sock) = setup("cursor");
    let _svc = start_service(&dir, &reg, &sock, Stdio::null());
    let mut children = KillOnPanic(vec![]);
    let mut start = || {
        let r = call(&sock, tok(json!({"op": "start", "agentId": "fixture", "cwd": dir.to_str().unwrap()})));
        children.0.push(r["pid"].as_i64().unwrap() as i32); r["sessionId"].as_str().unwrap().to_owned()
    };
    let (id, other) = (start(), start());
    let read = |cursor: u64| req(&sock, &tok(json!({"op": "read", "sessionId": id, "cursor": cursor, "limit": 8192})));
    call(&sock, tok(json!({"op": "write", "sessionId": id, "data": "flood 200000\nstate\n"})));
    let deadline = Instant::now() + Duration::from_secs(20);
    let (oldest, end) = loop {
        let list = call(&sock, tok(json!({"op": "list"})));
        let s = list["sessions"].as_array().unwrap().iter().find(|s| s["sessionId"] == id.as_str()).unwrap();
        let (oldest, end) = (s["oldestOffset"].as_u64().unwrap(), s["totalBytes"].as_u64().unwrap());
        // The state line is the fixture's last output, so nothing moves the offsets after it.
        if read(end.saturating_sub(9)).unwrap()["data"] == "value=0\r\n" { break (oldest, end); }
        assert!(Instant::now() < deadline, "flood not fully read: {s}"); std::thread::sleep(Duration::from_millis(50));
    };
    assert!(oldest > 0);
    for (step, cursor) in [end, end + 1, u64::MAX, 0, oldest - 1].into_iter().enumerate() {
        let r = read(cursor).unwrap_or_else(|e| panic!("read at {cursor} of {end} got no reply: {e}"));
        if cursor > end {
            assert_eq!(r, json!({"ok": false, "error": "invalid_cursor", "oldestOffset": oldest, "totalBytes": end}), "read at {cursor}");
        } else {
            let len = if cursor == end { 0 } else { 8192 };
            assert_eq!((r["ok"].clone(), r["data"].as_str().unwrap().len() as u64, r["cursor"].clone(), r["droppedBytes"].clone()),
                (json!(true), len, json!(cursor.max(oldest) + len), json!(oldest.saturating_sub(cursor))), "read at {cursor}");
        }
        call(&sock, tok(json!({"op": "write", "sessionId": other, "data": "inc\n"})));
        wait_contains(&sock, &other, &format!("value={}", step + 1));
    }
    for id in [&id, &other] { assert_eq!(call(&sock, tok(json!({"op": "stop", "sessionId": id})))["reaped"], true); }
}
#[test]
fn session_service_ends_on_sigterm_and_stops_its_live_session() {
    let (dir, reg, sock) = setup("sigterm");
    let mut svc = start_service(&dir, &reg, &sock, Stdio::null());
    let r = call(&sock, tok(json!({"op": "start", "agentId": "fixture", "cwd": dir.to_str().unwrap()})));
    let pid = r["pid"].as_i64().unwrap() as i32;
    let _children = KillOnPanic(vec![pid]);
    let service = svc.0.as_mut().unwrap();
    unsafe { libc::kill(service.id() as i32, libc::SIGTERM); }
    let deadline = Instant::now() + Duration::from_secs(5);
    while service.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the service is still running after SIGTERM"); std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!alive(pid), "the session's child is still running"); assert!(!sock.exists());
}
