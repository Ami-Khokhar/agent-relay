use serde_json::{json, Value};
use std::{fs, io::{Read, Write}, net::Shutdown, os::unix::{fs::PermissionsExt, net::UnixStream}, path::{Path, PathBuf}, process::{Child, Command, Stdio}, time::{Duration, Instant}};
const TOKEN: &str = "test-owner-token-993";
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

struct Setup { dir: PathBuf, reg: PathBuf, sock: PathBuf, pidfile: PathBuf, args: PathBuf, cwd: PathBuf, env: PathBuf }
fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sess993-{tag}-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos()));
    fs::create_dir_all(&d).unwrap(); fs::canonicalize(&d).unwrap()
}
fn setup(tag: &str, mode: &str, with_opencode: bool) -> Setup {
    let dir = tmp(tag); let bin_dir = dir.join("bin"); fs::create_dir_all(&bin_dir).unwrap();
    let (pidfile, args, cwd, env) = (dir.join("fixture.pid"), dir.join("opencode.args"), dir.join("opencode.cwd"), dir.join("opencode.env"));
    if with_opencode {
        let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\npwd >> '{}'\nenv >> '{}'\nexec /bin/sh '{}' '{}' '{}' \"$@\"\n",
            args.display(), cwd.display(), env.display(), FIXTURE, pidfile.display(), mode);
        let exe = bin_dir.join("opencode");
        fs::write(&exe, script).unwrap(); fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let reg = dir.join("agents.json");
    fs::write(&reg, json!({"agents":[{"id":"opencode","name":"OpenCode","harness":"opencode","provider":"local","model":"fixture-model",
        "command":"opencode","args":["run","--model","fixture/model"],"cwd":dir.to_str().unwrap(),"allowedRoots":[dir.to_str().unwrap()],"communication":"poll"}]}).to_string()).unwrap();
    let sock = dir.join("sessions.sock");
    Setup { dir, reg, sock, pidfile, args, cwd, env }
}
fn start_service(s: &Setup) -> Guard {
    let inherited = std::env::var("PATH").unwrap_or_default();
    let path = if s.dir.join("bin/opencode").exists() { format!("{}:{inherited}", s.dir.join("bin").display()) } else { s.dir.join("bin").display().to_string() };
    let c = Command::new(bin()).args(["sessions", "service", "--socket", s.sock.to_str().unwrap()])
        .env("AGENT_RELAY_TOKEN", TOKEN).env("AGENT_RELAY_AGENTS_FILE", &s.reg).env("AGENT_RELAY_STATE_DIR", s.dir.join("state"))
        .env("HOME", s.dir.join("home")).env("XDG_CONFIG_HOME", s.dir.join("xdg-config")).env("HARNESS_ACCOUNT", "keep-me")
        .env("PATH", path).env("AGENT_RELAY_WORKER_TOKEN", "leak-me")
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let mut g = Guard(Some(c)); let end = Instant::now() + Duration::from_secs(10);
    loop {
        if matches!(req(&s.sock, &json!({"token": TOKEN, "op": "list"})), Ok(v) if v["ok"] == true) { break; }
        if let Some(status) = g.0.as_mut().unwrap().try_wait().unwrap() { panic!("service exited early: {status}"); }
        assert!(Instant::now() < end, "service did not become ready");
        std::thread::sleep(Duration::from_millis(50));
    }
    g
}
fn req(sock: &Path, v: &Value) -> Result<Value, String> {
    let mut stream = UnixStream::connect(sock).map_err(|e| e.to_string())?;
    stream.write_all(format!("{v}\n").as_bytes()).map_err(|e| e.to_string())?;
    let _ = stream.shutdown(Shutdown::Write);
    let mut out = String::new(); stream.read_to_string(&mut out).map_err(|e| e.to_string())?;
    serde_json::from_str(out.trim()).map_err(|e| e.to_string())
}
fn call(sock: &Path, v: Value) -> Value {
    let mut v = v; v["token"] = json!(TOKEN);
    req(sock, &v).unwrap_or_else(|e| panic!("request failed: {e}"))
}
fn alive(pid: i32) -> bool { unsafe { libc::kill(pid, 0) == 0 } }
fn wait_gone(pid: i32, label: &str) {
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        if !alive(pid) { return; }
        assert!(Instant::now() < end, "{label}: pid {pid} still exists");
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn init_count(pf: &Path) -> usize { fs::read_to_string(format!("{}.initializes", pf.to_string_lossy())).unwrap_or_default().lines().count() }
fn start(sock: &Path, dir: &Path) -> Value { call(sock, json!({"op": "start", "agentId": "opencode", "cwd": dir.to_str().unwrap()})) }

#[test]
fn opencode_harness_launches_acp_session_offers_chat_and_isolates_new_sessions() {
    let s = setup("launch", "advertised", true);
    let _svc = start_service(&s);
    let first = start(&s.sock, &s.dir);
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!((first["transport"].clone(), first["state"].clone(), first["protocolVersion"].clone()),
        (json!("acp-stdio"), json!("initialized"), json!(1)), "{first}");
    assert_eq!((first["harness"].clone(), first["chat"].clone()), (json!("opencode"), json!({"available": true, "harness": "opencode"})));
    let (id1, pid1) = (first["sessionId"].as_str().unwrap().to_owned(), first["pid"].as_i64().unwrap() as i32);
    assert!(alive(pid1));
    assert_eq!(fs::read_to_string(&s.pidfile).unwrap().trim(), pid1.to_string());
    assert_eq!(init_count(&s.pidfile), 1);
    assert_eq!(fs::read_to_string(&s.args).unwrap().lines().collect::<Vec<_>>(), vec!["acp"]);
    assert_eq!(fs::read_to_string(&s.cwd).unwrap().trim(), s.dir.to_str().unwrap());
    let env = fs::read_to_string(&s.env).unwrap();
    assert!(env.contains(&format!("HOME={}", s.dir.join("home").display())) && env.contains("HARNESS_ACCOUNT=keep-me"), "{env}");
    for leaked in ["AGENT_RELAY_TOKEN=", "A2A_RELAY_TOKEN=", "AGENT_RELAY_WORKER_TOKEN=", "leak-me"] {
        assert!(!env.contains(leaked), "relay credential leaked: {leaked}");
    }
    let second = start(&s.sock, &s.dir);
    assert_eq!(second["ok"], true, "{second}");
    assert_eq!(second["chat"], json!({"available": true, "harness": "opencode"}));
    let (id2, pid2) = (second["sessionId"].as_str().unwrap().to_owned(), second["pid"].as_i64().unwrap() as i32);
    assert_ne!(id1, id2); assert_ne!(pid1, pid2); assert!(alive(pid1) && alive(pid2), "sessions are not isolated live launches");
    assert_eq!(init_count(&s.pidfile), 2, "expected one initialize per new session");
    assert_eq!(fs::read_to_string(&s.args).unwrap().lines().collect::<Vec<_>>(), vec!["acp", "acp"]);
    let view = call(&s.sock, json!({"op": "list"}));
    let sessions = view["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2);
    assert!(sessions.iter().all(|session| session["chat"]["available"] == true && session["transport"] == "acp-stdio"));
    let stop1 = call(&s.sock, json!({"op": "stop", "sessionId": id1}));
    assert_eq!((stop1["ok"].clone(), stop1["state"].clone()), (json!(true), json!("closed")), "{stop1}");
    wait_gone(pid1, "first stop");
    assert!(alive(pid2), "stopping first session disturbed second");
    let stop2 = call(&s.sock, json!({"op": "stop", "sessionId": id2}));
    assert_eq!(stop2["ok"], true, "{stop2}"); wait_gone(pid2, "second stop");
}

#[test]
fn missing_opencode_returns_explicit_unavailable_without_spawning_or_pty_fallback() {
    let s = setup("missing", "advertised", false);
    let _svc = start_service(&s);
    let r = start(&s.sock, &s.dir);
    assert_eq!((r["ok"].clone(), r["error"].clone()), (json!(false), json!("missing_executable")), "{r}");
    assert_eq!(r["chat"], json!({"available": false, "reason": "missing_executable", "harness": "opencode", "nextAction": "Install opencode or add its executable to PATH."}), "{r}");
    assert!(!s.pidfile.exists() && !s.args.exists(), "missing executable launched a child");
    let list = call(&s.sock, json!({"op": "list"}));
    assert_eq!(list["sessions"].as_array().unwrap().len(), 0, "missing executable left a session: {list}");
}

#[test]
fn capability_gate_refuses_missing_false_and_unsupported_capabilities_without_pty_fallback() {
    for (tag, mode, error, reason) in [
        ("m", "minimal", "unsupported", "missing_capability"),
        ("f", "falsecaps", "unsupported", "missing_capability"),
        ("u", "unsupported", "unsupported", "unsupported_protocol_version"),
    ] {
        let s = setup(tag, mode, true);
        let _svc = start_service(&s);
        let r = start(&s.sock, &s.dir);
        assert_eq!((r["ok"].clone(), r["error"].clone(), r["chat"]["available"].clone(), r["chat"]["reason"].clone()),
            (json!(false), json!(error), json!(false), json!(reason)), "{mode}: {r}");
        if reason == "missing_capability" { assert_eq!(r["chat"]["capability"], "loadSession", "{mode}: {r}"); }
        let list = call(&s.sock, json!({"op": "list"}));
        assert_eq!(list["sessions"].as_array().unwrap().len(), 0, "{mode} left a session: {list}");
        assert_eq!(init_count(&s.pidfile), 1, "{mode}: expected one initialize attempt");
        let pid = fs::read_to_string(&s.pidfile).unwrap().trim().parse::<i32>().unwrap();
        wait_gone(pid, mode);
        assert_eq!(fs::read_to_string(&s.args).unwrap().lines().collect::<Vec<_>>(), vec!["acp"]);
    }
}
