//! Owner-only local session service (#944, #989): one explicitly selected
//! registered harness per session behind a Unix socket. PTY sessions are the
//! default; a service started with `--acp-agent <id>` runs only that
//! configured agent as a persistent ACP stdio session. Sessions live only in
//! this process; service death loses them (no restart).
use crate::acp_client::{AcpInitialization, AcpPermissionError, AcpSession, AcpStreamStats, AcpTurnError, AcpTurnEvent, AcpTurnOutcome, AcpTurnPoll};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    ffi::{CString, OsString},
    io::{BufRead, BufReader, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, PermissionsExt},
        io::AsRawFd,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};
const CAP: usize = 64 * 1024;
const ACP_INIT_TIMEOUT: Duration = Duration::from_secs(5);
const ACP_TURN_START_TIMEOUT: Duration = Duration::from_secs(5);
const CHAT_TEXT_MAX: usize = 8192;
const CHAT_KEY_MAX: usize = 256;
static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn on_signal(_: libc::c_int) { STOP.store(true, Ordering::SeqCst) }

pub struct SpawnSpec { pub command: String, pub args: Vec<String>, pub cwd: PathBuf, pub env: Vec<(OsString, OsString)> }
pub trait BackendChild: Send + Sync {
    fn pid(&self) -> i32;
    fn fd(&self) -> i32;
    fn write_all(&self, data: &[u8]) -> Result<(), String>;
    fn resize(&self, rows: u16, cols: u16) -> Result<(), String>;
    fn poll_exit(&self) -> Option<i32>;
    fn terminate_and_reap(&self) -> i32;
}
pub trait SessionBackend: Send + Sync { fn spawn(&self, s: &SpawnSpec) -> Result<Arc<dyn BackendChild>, String>; }
pub struct PtyBackend;
struct PtyChild { pid: i32, master: i32, exit: Mutex<Option<i32>> }
impl Drop for PtyChild { fn drop(&mut self) { unsafe { libc::close(self.master); } } }
fn decode(status: i32) -> i32 {
    if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) }
    else if libc::WIFSIGNALED(status) { 128 + libc::WTERMSIG(status) } else { -1 }
}
impl BackendChild for PtyChild {
    fn pid(&self) -> i32 { self.pid }
    fn fd(&self) -> i32 { self.master }
    fn write_all(&self, b: &[u8]) -> Result<(), String> {
        let mut off = 0;
        while off < b.len() {
            let n = unsafe { libc::write(self.master, b[off..].as_ptr().cast(), b.len() - off) };
            if n < 0 { let e = std::io::Error::last_os_error(); if e.raw_os_error() == Some(libc::EINTR) { continue; } return Err("write failed".into()); }
            off += n as usize;
        } Ok(())
    }
    fn resize(&self, rows: u16, cols: u16) -> Result<(), String> {
        let ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
        if unsafe { libc::ioctl(self.master, libc::TIOCSWINSZ, &ws) } != 0 { return Err("resize failed".into()); } Ok(())
    }
    fn poll_exit(&self) -> Option<i32> {
        if let Some(c) = *self.exit.lock().unwrap() { return Some(c); }
        let mut st = 0;
        let r = unsafe { libc::waitpid(self.pid, &mut st, libc::WNOHANG) };
        if r == self.pid { let c = decode(st); *self.exit.lock().unwrap() = Some(c); return Some(c); }
        if r < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD) {
            *self.exit.lock().unwrap() = Some(-1); return Some(-1);
        } None
    }
    fn terminate_and_reap(&self) -> i32 {
        if let Some(c) = self.poll_exit() { return c; }
        unsafe { libc::kill(self.pid, libc::SIGTERM); }
        let end = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(c) = self.poll_exit() { return c; }
            if Instant::now() >= end { break; }
            std::thread::sleep(Duration::from_millis(20));
        }
        unsafe { libc::kill(self.pid, libc::SIGKILL); }
        let mut st = 0;
        loop {
            let r = unsafe { libc::waitpid(self.pid, &mut st, 0) };
            if r == self.pid || (r < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR)) { break; }
        }
        let c = decode(st); *self.exit.lock().unwrap() = Some(c); c
    }
}
fn resolve_program(s: &SpawnSpec) -> OsString {
    if s.command.contains('/') {
        let p = Path::new(&s.command);
        (if p.is_absolute() { p.to_path_buf() } else { s.cwd.join(p) }).into_os_string()
    } else {
        let path = s.env.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.clone()).unwrap_or_default();
        let mut found = OsString::from(&s.command);
        for d in std::env::split_paths(&path) {
            let cand = (if d.is_absolute() { d } else { s.cwd.join(d) }).join(&s.command);
            if cand.is_file() { found = cand.into_os_string(); break; }
        }
        found
    }
}
impl SessionBackend for PtyBackend {
    fn spawn(&self, s: &SpawnSpec) -> Result<Arc<dyn BackendChild>, String> {
        let cstr = |b: &[u8]| CString::new(b).map_err(|_| "invalid spawn argument".to_string());
        let prog = resolve_program(s);
        let prog_c = cstr(prog.as_bytes())?;
        let mut argv: Vec<CString> = vec![cstr(s.command.as_bytes())?];
        for a in &s.args { argv.push(cstr(a.as_bytes())?); }
        let envs: Vec<CString> = s.env.iter().map(|(k, v)| { let mut b = k.as_bytes().to_vec(); b.push(b'='); b.extend(v.as_bytes()); cstr(&b) }).collect::<Result<_, _>>()?;
        let upl = |v: &[CString]| v.iter().map(|c| c.as_ptr()).chain(std::iter::once(std::ptr::null())).collect::<Vec<_>>();
        let (argvp, envp) = (upl(&argv), upl(&envs));
        let cwd_c = cstr(s.cwd.as_os_str().as_bytes())?;
        let mut master: libc::c_int = -1;
        let mut ws = libc::winsize { ws_row: 24, ws_col: 80, ws_xpixel: 0, ws_ypixel: 0 };
        let pid = unsafe { libc::forkpty(&mut master, std::ptr::null_mut(), std::ptr::null_mut(), &mut ws) };
        if pid < 0 { return Err("forkpty failed".into()); }
        if pid == 0 {
            if unsafe { libc::chdir(cwd_c.as_ptr()) } != 0 { unsafe { libc::_exit(127); } }
            unsafe { libc::execve(prog_c.as_ptr(), argvp.as_ptr(), envp.as_ptr()); libc::_exit(127); }
        }
        Ok(Arc::new(PtyChild { pid, master, exit: Mutex::new(None) }))
    }
}
struct AcpChild { session: Arc<AcpSession> }
impl BackendChild for AcpChild {
    fn pid(&self) -> i32 { self.session.pid() as i32 }
    fn fd(&self) -> i32 { -1 }
    fn write_all(&self, _: &[u8]) -> Result<(), String> { Err("unsupported".into()) }
    fn resize(&self, _: u16, _: u16) -> Result<(), String> { Err("unsupported".into()) }
    fn poll_exit(&self) -> Option<i32> { self.session.poll_exit() }
    fn terminate_and_reap(&self) -> i32 { self.session.terminate_and_reap() }
}
fn chat_from_initialization(initialization: &AcpInitialization) -> Value {
    match crate::harness_profile::chat_availability(initialization) {
        Ok(()) => json!({"available": true}),
        Err(unavailable) => json!({"available": false, "reason": unavailable.reason, "capability": unavailable.capability}),
    }
}
fn spawn_acp(spec: &SpawnSpec) -> Result<(Arc<dyn BackendChild>, Arc<AcpSession>, AcpInitialization), String> {
    let mut command = Command::new(resolve_program(spec));
    command.args(&spec.args).current_dir(&spec.cwd).env_clear();
    for (key, value) in &spec.env { command.env(key, value); }
    let session = Arc::new(AcpSession::start(&mut command, ACP_INIT_TIMEOUT).map_err(|e| e.to_string())?);
    let initialization = session.initialization().clone();
    Ok((Arc::new(AcpChild { session: Arc::clone(&session) }), session, initialization))
}
fn launch_profile(
    profile: &'static crate::harness_profile::HarnessProfile,
    cwd: &str,
    spec: &SpawnSpec,
) -> Result<(Arc<AcpSession>, AcpInitialization, Value), Value> {
    let Some(executable) = crate::harness_profile::resolve_executable(profile, &spec.env) else {
        return Err(crate::harness_profile::missing_executable(profile));
    };
    let mut command = crate::harness_profile::command(profile, &executable, Path::new(cwd), &spec.env);
    let session = match AcpSession::start(&mut command, ACP_INIT_TIMEOUT) {
        Ok(session) => session,
        Err(error) => return Err(crate::harness_profile::initialize_unavailable(profile, &error)),
    };
    let initialization = session.initialization().clone();
    if let Err(unavailable) = crate::harness_profile::chat_availability(&initialization) {
        session.terminate_and_reap();
        return Err(crate::harness_profile::capability_unavailable(profile, &unavailable));
    }
    Ok((Arc::new(session), initialization, crate::harness_profile::chat_available(profile)))
}

struct TurnRecord {
    turn_id: String, session_id: String, prompt: String, idempotency_key: Option<String>,
    events: Vec<Value>, next_seq: u64, status: String, outcome: Option<Value>,
    stats: Option<Value>, cancel_requested: bool,
}
impl TurnRecord {
    fn view(&self) -> Value {
        json!({"turnId": self.turn_id, "sessionId": self.session_id, "prompt": self.prompt,
            "status": self.status, "outcome": self.outcome, "stats": self.stats,
            "cancelRequested": self.cancel_requested})
    }
}
struct TurnSlot { state: Mutex<TurnRecord> }
fn stats_json(stats: AcpStreamStats) -> Value {
    json!({"retainedEvents": stats.retained_events, "retainedTextBytes": stats.retained_text_bytes,
        "droppedTextBytes": stats.dropped_text_bytes, "droppedEvents": stats.dropped_events,
        "permissionRequestsDenied": stats.permission_requests_denied,
        "permissionRequestsPending": stats.permission_requests_pending})
}
fn outcome_json(outcome: &AcpTurnOutcome) -> (String, Value) {
    match outcome {
        AcpTurnOutcome::Completed { stop_reason, stats } => ("completed".into(),
            json!({"kind": "completed", "stopReason": stop_reason, "stats": stats_json(*stats)})),
        AcpTurnOutcome::Cancelled { stop_reason, stats } => ("cancelled".into(),
            json!({"kind": "cancelled", "stopReason": stop_reason, "stats": stats_json(*stats)})),
        AcpTurnOutcome::AuthenticationRequired { reason, stats } => ("failed".into(),
            json!({"kind": "authentication_required", "reason": reason, "stats": stats_json(*stats)})),
        AcpTurnOutcome::Failed { reason, stats } => ("failed".into(),
            json!({"kind": "failed", "reason": reason, "stats": stats_json(*stats)})),
    }
}
fn turn_error_code(error: &AcpTurnError) -> &'static str {
    match error {
        AcpTurnError::SessionAlreadyUsed => "session_already_used",
        AcpTurnError::DuplicateSubmit { .. } => "duplicate_submit",
        AcpTurnError::InvalidCwd => "invalid_cwd",
        AcpTurnError::AuthenticationRequired => "authentication_required",
        AcpTurnError::TimedOut { phase: "prompt", .. } => "turn_timeout",
        AcpTurnError::TimedOut { .. } => "turn_start_timeout",
        AcpTurnError::Io(_) => "io_error",
        AcpTurnError::Protocol(_) => "protocol_error",
    }
}
fn permission_error_code(error: AcpPermissionError) -> &'static str {
    match error {
        AcpPermissionError::Unauthorized => "unauthorized",
        AcpPermissionError::UnknownDecision => "unknown_decision",
        AcpPermissionError::UnknownOption => "unknown_option",
        AcpPermissionError::AlreadyAnswered => "already_answered",
        AcpPermissionError::Cancelled => "cancelled",
        AcpPermissionError::Stale => "stale",
    }
}

#[derive(Default)]
struct Ring { data: Vec<u8>, total: u64 }
impl Ring {
    fn push(&mut self, b: &[u8]) {
        self.data.extend_from_slice(b); self.total += b.len() as u64;
        if self.data.len() > CAP { let drop = self.data.len() - CAP; self.data.drain(..drop); }
    }
    fn oldest(&self) -> u64 { self.total - self.data.len() as u64 }
}
struct Session {
    id: String, agent: String, cwd: String, created: String,
    child: Arc<dyn BackendChild>, ring: Arc<Mutex<Ring>>,
    transport: &'static str, acp_protocol: Option<u16>, closed: AtomicBool,
    acp: Option<Arc<AcpSession>>, turn: Mutex<Option<Arc<TurnSlot>>>, chat: Value,
}
fn sanitize_env(agent: &Value) -> Vec<(OsString, OsString)> {
    let relay = |k: &std::ffi::OsStr| { let k = k.to_string_lossy(); k.starts_with("AGENT_RELAY_") || k.starts_with("A2A_RELAY_") };
    let mut out: Vec<(OsString, OsString)> = std::env::vars_os().filter(|(k, _)| !relay(k)).collect();
    if let Some(o) = agent["env"].as_object() {
        for (k, v) in o { if !relay(std::ffi::OsStr::new(k)) { if let Some(v) = v.as_str() { out.retain(|(ek, _)| ek != std::ffi::OsStr::new(k)); out.push((k.into(), v.into())); } } }
    }
    if !out.iter().any(|(k, _)| k == "TERM") { out.push(("TERM".into(), "xterm-256color".into())); }
    out
}
pub fn default_socket() -> PathBuf {
    let dir = std::env::var_os("AGENT_RELAY_STATE_DIR").or_else(|| std::env::var_os("A2A_RELAY_STATE_DIR"))
        .map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state/agent-relay"));
    dir.join("sessions.sock")
}
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    #[cfg(target_os = "macos")]
    // egid must be non-null: passing NULL segfaults on current macOS.
    unsafe { let (mut uid, mut gid): (libc::uid_t, libc::gid_t) = (0, 0); (libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) == 0).then_some(uid) }
    #[cfg(target_os = "linux")]
    unsafe {
        let mut cred: libc::ucred = std::mem::zeroed();
        let mut len = std::mem::size_of_val(&cred) as libc::socklen_t;
        (libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred as *mut _ as *mut _, &mut len) == 0).then_some(cred.uid)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    { let _ = stream; Some(unsafe { libc::geteuid() }) }
}
fn err(e: &str) -> Value { json!({"ok": false, "error": e}) }
struct Service { backend: Arc<dyn SessionBackend>, acp_agent: Option<String>, verified_acp: Mutex<HashSet<String>>, sessions: Mutex<HashMap<String, Arc<Session>>> }
impl Service {
    fn session(&self, id: &str) -> Result<Arc<Session>, Value> {
        self.sessions.lock().unwrap().get(id).cloned().ok_or_else(|| err("unknown_session"))
    }
    fn bound_session(&self, req: &Value) -> Result<Arc<Session>, Value> {
        let s = self.session(req["sessionId"].as_str().unwrap_or(""))?;
        if let Some(agent) = req["agentId"].as_str() {
            if agent != s.agent { return Err(err("agent_mismatch")); }
        }
        for key in ["cwd", "workspace"] {
            if let Some(value) = req.get(key).filter(|v| !v.is_null()) {
                let Some(path) = value.as_str() else { return Err(err("workspace_mismatch")); };
                if !Path::new(path).is_absolute() { return Err(err("workspace_mismatch")); }
                let real = crate::engine::realpath(Path::new(path));
                if real.to_str() != Some(s.cwd.as_str()) { return Err(err("workspace_mismatch")); }
            }
        }
        Ok(s)
    }
    fn state(s: &Session, exit: Option<i32>) -> &'static str {
        if s.closed.load(Ordering::SeqCst) { "closed" }
        else if exit.is_some() { "dead" }
        else if s.transport == "acp-stdio" { "initialized" }
        else { "running" }
    }
    fn view(&self, s: &Session) -> Value {
        let r = s.ring.lock().unwrap(); let exit = s.child.poll_exit();
        let closed = s.closed.load(Ordering::SeqCst);
        let mut v = json!({"sessionId": s.id, "agentId": s.agent, "pid": s.child.pid(), "cwd": s.cwd,
               "transport": s.transport, "state": Self::state(s, exit),
               "alive": exit.is_none() && !closed, "createdAt": s.created, "retainedBytes": r.data.len(),
               "oldestOffset": r.oldest(), "totalBytes": r.total});
        if let Some(version) = s.acp_protocol { v["protocolVersion"] = json!(version); }
        if s.transport == "acp-stdio" { v["chatCapability"] = json!("verified"); }
        v["chat"] = s.chat.clone();
        v
    }
    fn handle(&self, req: &Value) -> Value {
        match req["op"].as_str().unwrap_or("") {
            "start" => self.start(req),
            "chat-agents" => self.chat_agents(),
            "chat-start" => self.start_chat(req),
            "chat-turn" => self.chat_turn(req),
            "chat-events" => self.chat_events(req),
            "chat-cancel" => self.chat_cancel(req),
            "chat-permissions" => self.chat_permissions(req),
            "chat-answer" => self.chat_answer(req),
            "list" => { let m = self.sessions.lock().unwrap(); json!({"ok": true, "sessions": m.values().map(|s| self.view(s)).collect::<Vec<_>>()}) }
            "read" => self.read(req),
            "write" => match self.bound_session(req) {
                Ok(s) if s.transport == "acp-stdio" => err("unsupported_op"),
                Ok(s) => match s.child.write_all(req["data"].as_str().unwrap_or("").as_bytes()) { Ok(()) => json!({"ok": true}), Err(_) => err("write_failed") },
                Err(e) => e,
            },
            "resize" => match self.bound_session(req) {
                Ok(s) if s.transport == "acp-stdio" => err("unsupported_op"),
                Ok(s) => {
                    let (r, c) = (req["rows"].as_u64(), req["cols"].as_u64());
                    if !matches!((r, c), (Some(1..=1000), Some(1..=1000))) { err("invalid_request") }
                    else { match s.child.resize(r.unwrap() as u16, c.unwrap() as u16) { Ok(()) => json!({"ok": true}), Err(_) => err("resize_failed") } }
                } Err(e) => e,
            },
            "stop" | "close" => match self.bound_session(req) {
                Ok(s) => {
                    if s.transport == "acp-stdio" {
                        let already = s.closed.swap(true, Ordering::SeqCst);
                        if !already { s.child.terminate_and_reap(); }
                        json!({"ok": true, "stopped": true, "reaped": true, "state": "closed"})
                    } else {
                        s.child.terminate_and_reap();
                        json!({"ok": true, "stopped": true, "reaped": true})
                    }
                }
                Err(e) => e,
            },
            _ => err("unknown_op"),
        }
    }
    fn prepare_agent(&self, req: &Value) -> Result<(String, String, SpawnSpec, Value), Value> {
        let (Some(agent_id), Some(cwd_s)) = (req["agentId"].as_str(), req["cwd"].as_str()) else { return Err(err("invalid_request")); };
        if !Path::new(cwd_s).is_absolute() { return Err(err("cwd_not_allowed")); }
        let agents = match crate::service::load_registry() { Ok((a, _)) => a, Err(_) => return Err(err("registry_unavailable")) };
        let Some(agent) = agents.iter().find(|a| a["id"] == agent_id) else { return Err(err("unknown_agent")); };
        if agent["type"] == "http" || agent["command"].as_str().is_none_or(|c| c.is_empty()) { return Err(err("unsupported_agent")); }
        let cwd = match crate::engine::resolve_cwd(agent, &json!(cwd_s)) {
            Ok(c) => c, Err((_, v)) => return Err(err(v["error"].as_str().unwrap_or("cwd_not_allowed"))),
        };
        let spec = SpawnSpec { command: agent["command"].as_str().unwrap().into(), args: agent["args"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default(), cwd: PathBuf::from(&cwd), env: sanitize_env(agent) };
        Ok((agent_id.to_owned(), cwd, spec, agent.clone()))
    }
    fn start(&self, req: &Value) -> Value {
        let (agent_id, cwd, spec, agent) = match self.prepare_agent(req) { Ok(v) => v, Err(e) => return e };
        let id = format!("sess-{}", uuid::Uuid::new_v4());
        if let Some(profile) = crate::harness_profile::for_agent(&agent) {
            let (acp, initialization, chat) = match launch_profile(profile, &cwd, &spec) { Ok(v) => v, Err(e) => return e };
            self.verified_acp.lock().unwrap().insert(agent_id.clone());
            let child: Arc<dyn BackendChild> = Arc::new(AcpChild { session: Arc::clone(&acp) });
            let pid = child.pid();
            let s = Arc::new(Session { id: id.clone(), agent: agent_id.clone(), cwd: cwd.clone(), created: chrono::Utc::now().to_rfc3339(),
                child, ring: Arc::new(Mutex::new(Ring::default())), transport: "acp-stdio",
                acp_protocol: Some(initialization.protocol_version), closed: AtomicBool::new(false),
                acp: Some(acp), turn: Mutex::new(None), chat: chat.clone() });
            self.sessions.lock().unwrap().insert(id.clone(), s);
            return json!({"ok": true, "sessionId": id, "pid": pid, "transport": "acp-stdio",
                "state": "initialized", "protocolVersion": initialization.protocol_version,
                "harness": profile.harness, "chat": chat});
        }
        if self.acp_agent.as_deref() == Some(agent_id.as_str()) {
            let (child, acp, initialization) = match spawn_acp(&spec) { Ok(v) => v, Err(_) => return err("acp_initialize_failed") };
            self.verified_acp.lock().unwrap().insert(agent_id.clone());
            let pid = child.pid();
            let chat = chat_from_initialization(&initialization);
            let s = Arc::new(Session { id: id.clone(), agent: agent_id, cwd, created: chrono::Utc::now().to_rfc3339(),
                child, ring: Arc::new(Mutex::new(Ring::default())), transport: "acp-stdio",
                acp_protocol: Some(initialization.protocol_version), closed: AtomicBool::new(false),
                acp: Some(acp), turn: Mutex::new(None), chat: chat.clone() });
            self.sessions.lock().unwrap().insert(id.clone(), s);
            return json!({"ok": true, "sessionId": id, "pid": pid, "transport": "acp-stdio",
                "state": "initialized", "protocolVersion": initialization.protocol_version, "chat": chat});
        }
        let child = match self.backend.spawn(&spec) { Ok(c) => c, Err(_) => return err("spawn_failed") };
        let ring = Arc::new(Mutex::new(Ring::default()));
        let (fd, r2) = (child.fd(), ring.clone());
        std::thread::spawn(move || { let mut buf = [0u8; 4096]; loop { let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) }; if n <= 0 { break; } r2.lock().unwrap().push(&buf[..n as usize]); } });
        let s = Arc::new(Session { id: id.clone(), agent: agent_id, cwd, created: chrono::Utc::now().to_rfc3339(),
            child, ring, transport: "pty", acp_protocol: None, closed: AtomicBool::new(false),
            acp: None, turn: Mutex::new(None), chat: json!({"available": false, "reason": "not_acp"}) });
        let pid = s.child.pid();
        self.sessions.lock().unwrap().insert(id.clone(), s);
        json!({"ok": true, "sessionId": id, "pid": pid, "transport": "pty"})
    }
    fn chat_agents(&self) -> Value {
        let agents = match crate::service::load_registry() { Ok((a, _)) => a, Err(_) => return err("registry_unavailable") };
        let verified = self.verified_acp.lock().unwrap();
        let list: Vec<Value> = agents.iter().filter_map(|agent| {
            let id = agent["id"].as_str()?;
            if agent["type"] == "http" || agent["command"].as_str().is_none_or(|c| c.is_empty()) { return None; }
            let configured = self.acp_agent.as_deref() == Some(id) || crate::harness_profile::for_agent(agent).is_some();
            let capability = if configured {
                if verified.contains(id) { "verified" } else { "unknown" }
            } else { "unsupported" };
            Some(json!({"agentId": id, "chatConfigured": configured, "chatCapability": capability, "terminal": true}))
        }).collect();
        json!({"ok": true, "agents": list})
    }
    fn start_chat(&self, req: &Value) -> Value {
        let (agent_id, cwd, spec, agent) = match self.prepare_agent(req) { Ok(v) => v, Err(e) => return e };
        let id = format!("sess-{}", uuid::Uuid::new_v4());
        if let Some(profile) = crate::harness_profile::for_agent(&agent) {
            let (acp, initialization, chat) = match launch_profile(profile, &cwd, &spec) { Ok(v) => v, Err(e) => return e };
            self.verified_acp.lock().unwrap().insert(agent_id.clone());
            let child: Arc<dyn BackendChild> = Arc::new(AcpChild { session: Arc::clone(&acp) });
            let pid = child.pid();
            let s = Arc::new(Session { id: id.clone(), agent: agent_id.clone(), cwd: cwd.clone(), created: chrono::Utc::now().to_rfc3339(),
                child, ring: Arc::new(Mutex::new(Ring::default())), transport: "acp-stdio",
                acp_protocol: Some(initialization.protocol_version), closed: AtomicBool::new(false),
                acp: Some(acp), turn: Mutex::new(None), chat: chat.clone() });
            self.sessions.lock().unwrap().insert(id.clone(), s);
            return json!({"ok": true, "sessionId": id, "agentId": agent_id, "cwd": cwd, "pid": pid, "transport": "acp-stdio",
                "state": "initialized", "protocolVersion": initialization.protocol_version, "harness": profile.harness,
                "chat": chat, "chatCapability": "verified"});
        }
        if self.acp_agent.as_deref() != Some(agent_id.as_str()) { return err("chat_not_verified"); }
        let (child, acp, initialization) = match spawn_acp(&spec) { Ok(v) => v, Err(_) => return err("acp_initialize_failed") };
        self.verified_acp.lock().unwrap().insert(agent_id.clone());
        let pid = child.pid();
        let chat = chat_from_initialization(&initialization);
        let s = Arc::new(Session { id: id.clone(), agent: agent_id.clone(), cwd: cwd.clone(), created: chrono::Utc::now().to_rfc3339(),
            child, ring: Arc::new(Mutex::new(Ring::default())), transport: "acp-stdio",
            acp_protocol: Some(initialization.protocol_version), closed: AtomicBool::new(false),
            acp: Some(acp), turn: Mutex::new(None), chat });
        self.sessions.lock().unwrap().insert(id.clone(), s);
        json!({"ok": true, "sessionId": id, "agentId": agent_id, "cwd": cwd, "pid": pid, "transport": "acp-stdio",
            "state": "initialized", "protocolVersion": initialization.protocol_version, "chatCapability": "verified"})
    }
    fn chat_turn(&self, req: &Value) -> Value {
        let s = match self.bound_session(req) { Ok(s) => s, Err(e) => return e };
        if s.transport != "acp-stdio" { return err("unsupported_op"); }
        if s.closed.load(Ordering::SeqCst) { return err("session_closed"); }
        let Some(acp) = s.acp.clone() else { return err("unsupported_op"); };
        let Some(text) = req["text"].as_str() else { return err("invalid_request"); };
        if text.trim().is_empty() || text.len() > CHAT_TEXT_MAX { return err("invalid_request"); }
        let key = match req.get("idempotencyKey") {
            None | Some(Value::Null) => None,
            Some(Value::String(k)) if !k.is_empty() && k.len() <= CHAT_KEY_MAX => Some(k.clone()),
            _ => return err("invalid_request"),
        };
        let slot = {
            let mut guard = s.turn.lock().unwrap();
            if let Some(existing) = guard.as_ref() {
                let st = existing.state.lock().unwrap();
                let code = match (&key, &st.idempotency_key) {
                    (Some(a), Some(b)) if a == b => "duplicate_submit",
                    _ => "session_already_used",
                };
                return err(code);
            }
            let slot = Arc::new(TurnSlot { state: Mutex::new(TurnRecord {
                turn_id: String::new(), session_id: String::new(), prompt: text.to_string(),
                idempotency_key: key.clone(), events: Vec::new(), next_seq: 0,
                status: "starting".into(), outcome: None, stats: None, cancel_requested: false,
            }) });
            *guard = Some(Arc::clone(&slot));
            slot
        };
        let (tx, rx) = mpsc::channel::<Result<(String, String), String>>();
        let thread_slot = Arc::clone(&slot);
        let owner = req["token"].as_str().unwrap_or("").to_owned();
        let agent = s.agent.clone();
        let cwd = s.cwd.clone();
        let text_thread = text.to_string();
        let key_thread = key.clone();
        std::thread::spawn(move || {
            let accepted = acp.start_turn(Path::new(&cwd), &text_thread, key_thread.as_deref(), ACP_TURN_START_TIMEOUT, &owner, &agent);
            let mut turn = match accepted {
                Ok(turn) => {
                    let (sid, tid) = (turn.session_id().to_string(), turn.turn_id().to_string());
                    {
                        let mut st = thread_slot.state.lock().unwrap();
                        st.session_id = sid.clone(); st.turn_id = tid.clone(); st.status = "running".into();
                    }
                    let _ = tx.send(Ok((sid, tid)));
                    turn
                }
                Err(error) => {
                    let code = turn_error_code(&error);
                    {
                        let mut st = thread_slot.state.lock().unwrap();
                        st.status = "failed".into();
                        st.outcome = Some(json!({"kind": "failed", "reason": code}));
                    }
                    let _ = tx.send(Err(code.to_string()));
                    return;
                }
            };
            let mut cancel_sent = false;
            loop {
                let cancel = {
                    let st = thread_slot.state.lock().unwrap();
                    st.cancel_requested && !cancel_sent
                };
                if cancel {
                    match turn.cancel() {
                        Ok(sent) => { cancel_sent = cancel_sent || sent; }
                        Err(_) => { cancel_sent = true; }
                    }
                }
                match turn.next(Duration::from_millis(50)) {
                    Ok(AcpTurnPoll::Event(event)) => {
                        let mut st = thread_slot.state.lock().unwrap();
                        st.next_seq += 1;
                        let seq = st.next_seq;
                        let ev = match event {
                            AcpTurnEvent::Text { text, truncated } => json!({"seq": seq, "kind": "text", "text": text, "truncated": truncated}),
                            AcpTurnEvent::ToolStatus { tool_call_id, title, status } => json!({"seq": seq, "kind": "tool", "toolCallId": tool_call_id, "title": title, "status": status}),
                        };
                        st.events.push(ev);
                    }
                    Ok(AcpTurnPoll::Finished(outcome)) => {
                        let (status, outcome_value) = outcome_json(&outcome);
                        let mut st = thread_slot.state.lock().unwrap();
                        st.status = status;
                        if let Some(stats) = outcome_value.get("stats") { st.stats = Some(stats.clone()); }
                        st.outcome = Some(outcome_value);
                        break;
                    }
                    Err(AcpTurnError::TimedOut { .. }) => continue,
                    Err(error) => {
                        let code = turn_error_code(&error);
                        let mut st = thread_slot.state.lock().unwrap();
                        st.status = "failed".into();
                        st.outcome = Some(json!({"kind": "failed", "reason": code}));
                        break;
                    }
                }
            }
        });
        match rx.recv_timeout(ACP_TURN_START_TIMEOUT + Duration::from_secs(2)) {
            Ok(Ok(_)) => {
                let st = slot.state.lock().unwrap();
                json!({"ok": true, "turn": st.view()})
            }
            Ok(Err(code)) => err(&code),
            Err(_) => err("turn_start_timeout"),
        }
    }
    fn chat_events(&self, req: &Value) -> Value {
        let s = match self.bound_session(req) { Ok(s) => s, Err(e) => return e };
        if s.transport != "acp-stdio" { return err("unsupported_op"); }
        let slot = match s.turn.lock().unwrap().clone() {
            Some(slot) => slot,
            None => return json!({"ok": true, "session": self.view(&s), "turn": null, "events": [],
                "cursor": 0, "status": "idle", "outcome": null, "stats": null}),
        };
        let cursor = req["cursor"].as_u64().unwrap_or(0);
        let (turn, events, cursor_out, status, outcome, stats) = {
            let st = slot.state.lock().unwrap();
            let events: Vec<Value> = st.events.iter()
                .filter(|event| event["seq"].as_u64().unwrap_or(0) > cursor).cloned().collect();
            let next = events.last().and_then(|e| e["seq"].as_u64()).unwrap_or(cursor);
            (st.view(), events, next, st.status.clone(), st.outcome.clone(), st.stats.clone())
        };
        json!({"ok": true, "session": self.view(&s), "turn": turn, "events": events,
            "cursor": cursor_out, "status": status, "outcome": outcome, "stats": stats})
    }
    fn chat_cancel(&self, req: &Value) -> Value {
        let s = match self.bound_session(req) { Ok(s) => s, Err(e) => return e };
        if s.transport != "acp-stdio" { return err("unsupported_op"); }
        let slot = match s.turn.lock().unwrap().clone() {
            Some(slot) => slot,
            None => return err("no_active_turn"),
        };
        let mut st = slot.state.lock().unwrap();
        if st.outcome.is_some() || matches!(st.status.as_str(), "completed" | "cancelled" | "failed") {
            return json!({"ok": true, "cancelRequested": false, "status": st.status});
        }
        st.cancel_requested = true;
        json!({"ok": true, "cancelRequested": true, "status": st.status})
    }
    fn chat_permissions(&self, req: &Value) -> Value {
        let s = match self.bound_session(req) { Ok(s) => s, Err(e) => return e };
        if s.transport != "acp-stdio" { return err("unsupported_op"); }
        let Some(acp) = s.acp.clone() else { return err("unsupported_op"); };
        let token = req["token"].as_str().unwrap_or("");
        match acp.permission_decisions(token) {
            Ok(decisions) => json!({"ok": true, "sessionId": s.id, "decisions": decisions}),
            Err(e) => err(permission_error_code(e)),
        }
    }
    fn chat_answer(&self, req: &Value) -> Value {
        let s = match self.bound_session(req) { Ok(s) => s, Err(e) => return e };
        if s.transport != "acp-stdio" { return err("unsupported_op"); }
        let Some(acp) = s.acp.clone() else { return err("unsupported_op"); };
        let Some(decision_id) = req["decisionId"].as_str().filter(|v| !v.is_empty()) else { return err("invalid_request"); };
        let Some(option_id) = req["optionId"].as_str().filter(|v| !v.is_empty()) else { return err("invalid_request"); };
        let token = req["token"].as_str().unwrap_or("");
        match acp.answer_permission(token, decision_id, option_id) {
            Ok(decision) => json!({"ok": true, "decision": decision}),
            Err(e) => err(permission_error_code(e)),
        }
    }
    fn read(&self, req: &Value) -> Value {
        let s = match self.bound_session(req) { Ok(s) => s, Err(e) => return e };
        let limit = req["limit"].as_u64().unwrap_or(4096).min(8192) as usize;
        let req_cursor = req["cursor"].as_u64().unwrap_or(0);
        let r = s.ring.lock().unwrap(); let oldest = r.oldest();
        let start = req_cursor.max(oldest);
        let off = (start - oldest) as usize;
        let take = limit.min(r.data.len().saturating_sub(off));
        let data = String::from_utf8_lossy(&r.data[off..off + take]).into_owned();
        let exit = s.child.poll_exit();
        let closed = s.closed.load(Ordering::SeqCst);
        json!({"ok": true, "data": data, "cursor": start + take as u64, "oldestOffset": oldest,
               "droppedBytes": oldest.saturating_sub(req_cursor), "alive": exit.is_none() && !closed,
               "exitCode": exit, "state": Self::state(&s, exit), "transport": s.transport})
    }
}
pub fn run(socket: Option<PathBuf>, acp_agent: Option<String>) -> Result<(), String> {
    let path = socket.unwrap_or_else(default_socket);
    if let Some(p) = path.parent() { if !p.as_os_str().is_empty() { std::fs::DirBuilder::new().recursive(true).mode(0o700).create(p).map_err(|e| e.to_string())?; } }
    if path.exists() {
        if UnixStream::connect(&path).is_ok() { return Err(format!("session service already running at {}", path.display())); }
        std::fs::remove_file(&path).map_err(|e| format!("cannot remove stale socket {}: {e}", path.display()))?;
    }
    let listener = UnixListener::bind(&path).map_err(|e| format!("cannot bind {}: {e}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    unsafe { libc::signal(libc::SIGTERM, handler); libc::signal(libc::SIGINT, handler); }
    let svc = Service { backend: Arc::new(PtyBackend), acp_agent, verified_acp: Mutex::new(HashSet::new()), sessions: Mutex::new(HashMap::new()) };
    let euid = unsafe { libc::geteuid() };
    let result = (|| loop {
        if STOP.load(Ordering::SeqCst) { break Ok(()); }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let resp = if peer_uid(&stream) != Some(euid) { err("unauthorized") } else {
                    let mut line = String::new();
                    if let Ok(clone) = stream.try_clone() { let _ = BufReader::new(clone).read_line(&mut line); }
                    match serde_json::from_str::<Value>(line.trim()) {
                        Ok(req) if crate::client::token().is_ok_and(|t| req["token"].as_str() == Some(t.as_str())) => svc.handle(&req),
                        _ => err("unauthorized"),
                    }
                };
                let _ = stream.write_all(format!("{resp}\n").as_bytes());
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => break Err(e.to_string()),
        }
    })();
    let sessions: Vec<Arc<Session>> = svc.sessions.lock().unwrap().values().cloned().collect();
    for session in sessions {
        session.closed.store(true, Ordering::SeqCst);
        session.child.terminate_and_reap();
    }
    let _ = std::fs::remove_file(&path);
    result
}
