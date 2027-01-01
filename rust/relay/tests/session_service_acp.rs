use serde_json::{json, Value};
use std::{fs, io::{Read, Write}, net::Shutdown, os::unix::{net::UnixStream, process::CommandExt}, path::{Path, PathBuf},
    process::{Child, Command, Stdio}, time::{Duration, Instant}};
const TOKEN: &str = "test-owner-token-989";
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
fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sess989-{tag}-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos()));
    fs::create_dir_all(&d).unwrap(); fs::canonicalize(&d).unwrap()
}
fn setup(tag: &str, mode: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let dir = tmp(tag); let pidfile = dir.join("fixture.pid"); let reg = dir.join("agents.json");
    register(&dir, &reg, &pidfile, mode);
    let sock = dir.join("sessions.sock"); (dir, reg, sock, pidfile)
}
fn register(dir: &Path, reg: &Path, pidfile: &Path, mode: &str) {
    fs::write(reg, json!({"agents":[{"id":"fixture","type":"stdio","command":"/bin/sh",
        "args":[FIXTURE, pidfile.to_str().unwrap(), mode], "cwd":dir.to_str().unwrap(),
        "allowedRoots":[dir.to_str().unwrap()]}]}).to_string()).unwrap();
}
fn start_service(dir: &Path, reg: &Path, sock: &Path) -> Guard { start_service_from(Command::new(bin()), dir, reg, sock) }
fn start_service_from(mut command: Command, dir: &Path, reg: &Path, sock: &Path) -> Guard {
    let c = command
        .args(["sessions", "service", "--socket", sock.to_str().unwrap(), "--acp-agent", "fixture"])
        .env("AGENT_RELAY_TOKEN", TOKEN).env("AGENT_RELAY_AGENTS_FILE", reg)
        .env("AGENT_RELAY_STATE_DIR", dir.join("state")).env("HOME", dir)
        .env("AGENT_RELAY_WORKER_TOKEN", "leak-me")
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let mut g = Guard(Some(c)); let end = Instant::now() + Duration::from_secs(10);
    loop {
        if matches!(req(sock, &json!({"token": TOKEN, "op": "list"})), Ok(v) if v["ok"] == true) { break; }
        if let Some(s) = g.0.as_mut().unwrap().try_wait().unwrap() { panic!("service exited early: {s}"); }
        assert!(Instant::now() < end, "service did not become ready");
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
fn call(sock: &Path, v: Value) -> Value { req(sock, &v).unwrap_or_else(|e| panic!("request failed: {e}")) }
fn tok(v: Value) -> Value { let mut v = v; v["token"] = json!(TOKEN); v }
fn alive(pid: i32) -> bool { unsafe { libc::kill(pid, 0) == 0 } }
fn wait_gone(pid: i32, label: &str) {
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        if !alive(pid) { return; }
        assert!(Instant::now() < end, "{label}: pid {pid} still exists");
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn init_count(pf: &Path) -> usize {
    fs::read_to_string(format!("{}.initializes", pf.to_string_lossy())).unwrap_or_default().lines().count()
}
fn pid_text(pf: &Path) -> String { fs::read_to_string(pf).unwrap_or_default().trim().to_owned() }
fn start_fixture(sock: &Path, dir: &Path) -> (String, i32) {
    let r = call(sock, tok(json!({"op":"start","agentId":"fixture","cwd":dir.to_str().unwrap()})));
    assert_eq!(r["ok"], true, "{r}");
    (r["sessionId"].as_str().unwrap().to_owned(), r["pid"].as_i64().unwrap() as i32)
}
#[test]
fn acp_session_survives_disconnect_and_reattaches_with_same_pid_and_session() {
    let (dir, reg, sock, pf) = setup("reattach", "minimal");
    let _svc = start_service(&dir, &reg, &sock);
    let r = call(&sock, tok(json!({"op":"start","agentId":"fixture","cwd":dir.to_str().unwrap()})));
    assert_eq!((r["ok"].clone(), r["transport"].clone(), r["state"].clone(), r["protocolVersion"].clone()),
        (json!(true), json!("acp-stdio"), json!("initialized"), json!(1)), "{r}");
    let (id, pid) = (r["sessionId"].as_str().unwrap().to_owned(), r["pid"].as_i64().unwrap() as i32);
    assert!(alive(pid)); assert_eq!(pid_text(&pf), pid.to_string()); assert_eq!(init_count(&pf), 1);
    std::thread::sleep(Duration::from_millis(150));
    assert!(alive(pid), "child died after client disconnected");
    let list = call(&sock, tok(json!({"op":"list"})));
    let s = &list["sessions"].as_array().unwrap()[0];
    assert_eq!((s["sessionId"].clone(), s["pid"].clone(), s["transport"].clone(), s["state"].clone(),
        s["alive"].clone(), s["protocolVersion"].clone()),
        (json!(id), json!(pid), json!("acp-stdio"), json!("initialized"), json!(true), json!(1)));
    let read = call(&sock, tok(json!({"op":"read","sessionId":id,"cursor":0,"limit":1024})));
    assert_eq!((read["ok"].clone(), read["alive"].clone(), read["state"].clone()),
        (json!(true), json!(true), json!("initialized")), "{read}");
    assert!(alive(pid)); assert_eq!(pid_text(&pf), pid.to_string());
    assert_eq!(init_count(&pf), 1, "reattach replayed initialize");
    let stop = call(&sock, tok(json!({"op":"stop","sessionId":id,"cwd":dir.to_str().unwrap()})));
    assert_eq!((stop["ok"].clone(), stop["stopped"].clone(), stop["reaped"].clone()),
        (json!(true), json!(true), json!(true)), "{stop}");
    wait_gone(pid, "stop"); assert_eq!(init_count(&pf), 1);
}
#[test]
fn acp_session_refuses_wrong_owner_and_workspace_without_side_effects() {
    let (dir, reg, sock, pf) = setup("auth", "minimal");
    let _svc = start_service(&dir, &reg, &sock);
    let (id, pid) = start_fixture(&sock, &dir);
    for bad in [json!({"op":"list"}), json!({"token":"wrong-owner","op":"list"}),
        json!({"token":"wrong-owner","op":"read","sessionId":id}),
        json!({"token":"wrong-owner","op":"stop","sessionId":id}),
        json!({"token":"wrong-owner","op":"close","sessionId":id}),
        json!({"op":"read","sessionId":id})] {
        let r = call(&sock, bad);
        assert_eq!((r["ok"].clone(), r["error"].clone()), (json!(false), json!("unauthorized")), "{r}");
    }
    assert!(alive(pid), "wrong owner disturbed child");
    let list = call(&sock, tok(json!({"op":"list"})));
    assert_eq!(list["sessions"].as_array().unwrap().len(), 1); assert_eq!(list["sessions"][0]["alive"], true);
    let other = dir.join("other"); fs::create_dir_all(&other).unwrap();
    for bad in [json!({"op":"read","sessionId":id,"cwd":other.to_str().unwrap()}),
        json!({"op":"stop","sessionId":id,"cwd":other.to_str().unwrap()}),
        json!({"op":"close","sessionId":id,"workspace":other.to_str().unwrap()}),
        json!({"op":"read","sessionId":id,"workspace":"/etc"})] {
        let r = call(&sock, tok(bad.clone()));
        assert_eq!((r["ok"].clone(), r["error"].clone()), (json!(false), json!("workspace_mismatch")), "{bad} -> {r}");
    }
    let outside = tmp("outside");
    let r = call(&sock, tok(json!({"op":"start","agentId":"fixture","cwd":outside.to_str().unwrap()})));
    assert_eq!((r["ok"].clone(), r["error"].clone()), (json!(false), json!("cwd_not_allowed")), "{r}");
    assert!(alive(pid), "wrong workspace disturbed child"); assert_eq!(init_count(&pf), 1);
    let list = call(&sock, tok(json!({"op":"list"})));
    assert_eq!(list["sessions"].as_array().unwrap().len(), 1); assert_eq!(list["sessions"][0]["sessionId"], id);
    let read = call(&sock, tok(json!({"op":"read","sessionId":id,"cwd":dir.to_str().unwrap()})));
    assert_eq!(read["ok"], true, "{read}");
    let stop = call(&sock, tok(json!({"op":"stop","sessionId":id,"cwd":dir.to_str().unwrap()})));
    assert_eq!(stop["ok"], true, "{stop}"); wait_gone(pid, "cleanup");
}
#[test]
fn acp_session_close_reaps_child_and_reports_closed() {
    let (dir, reg, sock, pf) = setup("close", "minimal");
    let _svc = start_service(&dir, &reg, &sock);
    let (id, pid) = start_fixture(&sock, &dir);
    let close = call(&sock, tok(json!({"op":"close","sessionId":id})));
    assert_eq!((close["ok"].clone(), close["state"].clone()), (json!(true), json!("closed")), "{close}");
    wait_gone(pid, "close");
    let list = call(&sock, tok(json!({"op":"list"})));
    let s = &list["sessions"].as_array().unwrap()[0];
    assert_eq!((s["state"].clone(), s["alive"].clone()), (json!("closed"), json!(false)));
    let read = call(&sock, tok(json!({"op":"read","sessionId":id})));
    assert_eq!((read["ok"].clone(), read["state"].clone(), read["alive"].clone()), (json!(true), json!("closed"), json!(false)));
    let again = call(&sock, tok(json!({"op":"stop","sessionId":id})));
    assert_eq!((again["ok"].clone(), again["state"].clone()), (json!(true), json!("closed")), "{again}");
    assert_eq!(pid_text(&pf), pid.to_string()); assert_eq!(init_count(&pf), 1);
}
#[test]
fn acp_dead_child_is_reported_dead_without_relaunch_or_replay() {
    let (dir, reg, sock, pf) = setup("dead", "exit_after_init");
    let _svc = start_service(&dir, &reg, &sock);
    let (id, pid) = start_fixture(&sock, &dir);
    let end = Instant::now() + Duration::from_secs(5);
    let entry = loop {
        let list = call(&sock, tok(json!({"op":"list"})));
        if let Some(s) = list["sessions"].as_array().unwrap().iter().find(|s| s["sessionId"] == id) {
            if s["alive"] == false && s["state"] == "dead" { break s.clone(); }
        }
        assert!(Instant::now() < end, "session did not become dead: {list}");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(entry["pid"], pid); assert!(!alive(pid), "dead child was not reaped");
    assert_eq!(init_count(&pf), 1);
    for _ in 0..3 {
        let list = call(&sock, tok(json!({"op":"list"})));
        let s = &list["sessions"].as_array().unwrap()[0];
        assert_eq!((s["state"].clone(), s["alive"].clone(), s["pid"].clone()),
            (json!("dead"), json!(false), json!(pid)));
        let read = call(&sock, tok(json!({"op":"read","sessionId":id})));
        assert_eq!((read["state"].clone(), read["alive"].clone(), read["exitCode"].clone()),
            (json!("dead"), json!(false), json!(0)), "{read}");
    }
    assert_eq!(pid_text(&pf), pid.to_string(), "dead session relaunched child");
    assert_eq!(init_count(&pf), 1, "dead session replayed initialize");
    assert!(!alive(pid));
    let close = call(&sock, tok(json!({"op":"stop","sessionId":id})));
    assert_eq!((close["ok"].clone(), close["state"].clone()), (json!(true), json!("closed")), "{close}");
    let list = call(&sock, tok(json!({"op":"list"})));
    let s = &list["sessions"].as_array().unwrap()[0];
    assert_eq!((s["state"].clone(), s["alive"].clone()), (json!("closed"), json!(false)));
    assert_eq!(pid_text(&pf), pid.to_string()); assert_eq!(init_count(&pf), 1);
}
#[test]
fn acp_initialize_failure_cleans_up_and_clean_shutdown_reaps_live_child() {
    let (dir, reg, sock, pf) = setup("fail", "exit_immediately");
    let svc = start_service(&dir, &reg, &sock);
    let r = call(&sock, tok(json!({"op":"start","agentId":"fixture","cwd":dir.to_str().unwrap()})));
    assert_eq!((r["ok"].clone(), r["error"].clone()), (json!(false), json!("acp_initialize_failed")), "{r}");
    let list = call(&sock, tok(json!({"op":"list"})));
    assert_eq!(list["sessions"].as_array().unwrap().len(), 0);
    if let Ok(t) = fs::read_to_string(&pf) { if let Ok(pid) = t.trim().parse::<i32>() { wait_gone(pid, "failed initialize"); } }
    drop(svc);
    let (dir2, reg2, sock2, pf2) = setup("shutdown", "minimal");
    let mut svc2 = start_service(&dir2, &reg2, &sock2);
    let (_id, pid) = start_fixture(&sock2, &dir2);
    assert!(alive(pid));
    assert!(svc2.shutdown_clean(), "service did not exit on SIGTERM");
    wait_gone(pid, "service clean shutdown");
    assert!(!sock2.exists(), "clean shutdown left socket behind");
    assert_eq!(pid_text(&pf2), pid.to_string()); assert_eq!(init_count(&pf2), 1);
}
fn thread_count(pid: u32) -> usize {
    if cfg!(target_os = "linux") { return fs::read_dir(format!("/proc/{pid}/task")).unwrap().count(); }
    let out = Command::new("/bin/ps").args(["-M", "-p", &pid.to_string()]).output().unwrap();
    String::from_utf8(out.stdout).unwrap().lines().count() - 1
}
#[test]
fn acp_descendants_holding_stdout_leave_other_sessions_processes_and_readers_clean() {
    let (dir, reg, sock, _) = setup("hold", "minimal");
    let svc = start_service(&dir, &reg, &sock);
    let (other, other_pid) = start_fixture(&sock, &dir);
    let service_pid = svc.0.as_ref().unwrap().id();
    let threads = thread_count(service_pid);
    for (cycle, mode) in ["hold_stdout", "hold_stdout_exit", "hold_stdout_timeout", "hold_stdout", "hold_stdout_exit"].into_iter().enumerate() {
        let pf = dir.join(format!("cycle{cycle}.pid"));
        register(&dir, &reg, &pf, mode);
        let start = tok(json!({"op":"start","agentId":"fixture","cwd":dir.to_str().unwrap()}));
        let started = Instant::now();
        let r = req(&sock, &start).unwrap_or_else(|e| panic!("{mode}: start got no reply: {e}"));
        if mode == "hold_stdout_timeout" {
            assert_eq!(r, json!({"ok": false, "error": "acp_initialize_failed"}));
            // The service allows 5 seconds for initialize.
            assert!(started.elapsed() < Duration::from_secs(8), "start took {:?}", started.elapsed());
        } else {
            assert_eq!(r["ok"], true, "{mode}: {r}");
            let closing = Instant::now();
            let close = req(&sock, &tok(json!({"op":"close","sessionId":r["sessionId"]}))).unwrap_or_else(|e| panic!("{mode}: close got no reply: {e}"));
            assert_eq!(close, json!({"ok": true, "stopped": true, "reaped": true, "state": "closed"}), "{mode}");
            assert!(closing.elapsed() < Duration::from_secs(4), "{mode}: close took {:?}", closing.elapsed());
        }
        let pid_in = |suffix: &str| pid_text(&dir.join(format!("cycle{cycle}.pid{suffix}"))).parse::<i32>().unwrap();
        wait_gone(pid_in(""), mode);
        wait_gone(pid_in(".holder"), mode);
        // This one left the process group, so it still holds stdout. Nothing may wait for it.
        assert!(alive(pid_in(".detached")), "{mode}: the detached holder ended early");
        let end = Instant::now() + Duration::from_secs(2);
        while thread_count(service_pid) != threads {
            assert!(Instant::now() < end, "{mode}: a reader thread is left"); std::thread::sleep(Duration::from_millis(20));
        }
        unsafe { libc::kill(pid_in(".detached"), libc::SIGKILL); }
        let read = call(&sock, tok(json!({"op":"read","sessionId":other})));
        assert_eq!((read["state"].clone(), read["alive"].clone()), (json!("initialized"), json!(true)), "{mode}: {read}");
    }
    assert_eq!(call(&sock, tok(json!({"op":"close","sessionId":other})))["reaped"], true);
    wait_gone(other_pid, "other session");
}
/// The service command as a shell starts it: terminal signals at their default, or ignored as `nohup` does.
fn command_with_terminal_signals(disposition: libc::sighandler_t) -> Command {
    let mut c = Command::new(bin());
    unsafe { c.pre_exec(move || { for signal in [libc::SIGHUP, libc::SIGQUIT] { libc::signal(signal, disposition); } Ok(()) }); }
    c
}
#[test]
fn acp_service_ended_by_its_terminal_leaves_no_child_or_descendant() {
    for (label, signal) in [("closed terminal", libc::SIGHUP), ("Ctrl-\\", libc::SIGQUIT)] {
        let (dir, reg, sock, _) = setup("terminal", "hold_stdout");
        let mut svc = start_service_from(command_with_terminal_signals(libc::SIG_DFL), &dir, &reg, &sock);
        let (_, pid) = start_fixture(&sock, &dir);
        let pid_in = |suffix: &str| pid_text(&dir.join(format!("fixture.pid{suffix}"))).parse::<i32>().unwrap();
        unsafe { libc::kill(pid_in(".detached"), libc::SIGKILL); }
        let service = svc.0.as_mut().unwrap();
        unsafe { libc::kill(service.id() as libc::pid_t, signal); }
        let end = Instant::now() + Duration::from_secs(5);
        while service.try_wait().unwrap().is_none() {
            assert!(Instant::now() < end, "{label}: the service is still running"); std::thread::sleep(Duration::from_millis(20));
        }
        wait_gone(pid, label);
        wait_gone(pid_in(".holder"), label);
        assert!(!sock.exists(), "{label}: the socket is left");
    }
}
#[test]
fn acp_service_started_with_nohup_keeps_its_session_when_the_terminal_closes() {
    let (dir, reg, sock, _) = setup("nohup", "minimal");
    let mut svc = start_service_from(command_with_terminal_signals(libc::SIG_IGN), &dir, &reg, &sock);
    let (id, pid) = start_fixture(&sock, &dir);
    unsafe { libc::kill(svc.0.as_ref().unwrap().id() as libc::pid_t, libc::SIGHUP); }
    std::thread::sleep(Duration::from_millis(200));
    let read = call(&sock, tok(json!({"op":"read","sessionId":id})));
    assert_eq!((read["state"].clone(), read["alive"].clone()), (json!("initialized"), json!(true)), "{read}");
    assert!(svc.shutdown_clean(), "service did not exit on SIGTERM");
    wait_gone(pid, "nohup service clean shutdown");
}
