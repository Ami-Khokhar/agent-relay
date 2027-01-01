//! Owner-only local session service (#944): one explicitly selected registered
//! interactive harness per session, in a Unix PTY, behind a Unix socket.
//! Sessions live only in this process; service death loses them (no restart).
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    ffi::{CString, OsString},
    io::{BufRead, BufReader, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, PermissionsExt},
        io::AsRawFd,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
const CAP: usize = 64 * 1024;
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
impl SessionBackend for PtyBackend {
    fn spawn(&self, s: &SpawnSpec) -> Result<Arc<dyn BackendChild>, String> {
        let cstr = |b: &[u8]| CString::new(b).map_err(|_| "invalid spawn argument".to_string());
        let prog = if s.command.contains('/') {
            let p = Path::new(&s.command); (if p.is_absolute() { p.to_path_buf() } else { s.cwd.join(p) }).into_os_string()
        } else {
            let path = s.env.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.clone()).unwrap_or_default();
            let mut found = OsString::from(&s.command);
            for d in std::env::split_paths(&path) {
                let cand = (if d.is_absolute() { d } else { s.cwd.join(d) }).join(&s.command);
                if cand.is_file() { found = cand.into_os_string(); break; }
            } found
        };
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
struct Service { backend: Arc<dyn SessionBackend>, sessions: Mutex<HashMap<String, Arc<Session>>> }
impl Service {
    fn session(&self, id: &str) -> Result<Arc<Session>, Value> {
        self.sessions.lock().unwrap().get(id).cloned().ok_or_else(|| err("unknown_session"))
    }
    fn view(&self, s: &Session) -> Value {
        let r = s.ring.lock().unwrap(); let exit = s.child.poll_exit();
        json!({"sessionId": s.id, "agentId": s.agent, "pid": s.child.pid(), "cwd": s.cwd,
               "alive": exit.is_none(), "createdAt": s.created, "retainedBytes": r.data.len(),
               "oldestOffset": r.oldest(), "totalBytes": r.total})
    }
    fn handle(&self, req: &Value) -> Value {
        match req["op"].as_str().unwrap_or("") {
            "start" => self.start(req),
            "list" => { let m = self.sessions.lock().unwrap(); json!({"ok": true, "sessions": m.values().map(|s| self.view(s)).collect::<Vec<_>>()}) }
            "read" => self.read(req),
            "write" => match self.session(req["sessionId"].as_str().unwrap_or("")) {
                Ok(s) => match s.child.write_all(req["data"].as_str().unwrap_or("").as_bytes()) { Ok(()) => json!({"ok": true}), Err(_) => err("write_failed") },
                Err(e) => e,
            },
            "resize" => match self.session(req["sessionId"].as_str().unwrap_or("")) {
                Ok(s) => {
                    let (r, c) = (req["rows"].as_u64(), req["cols"].as_u64());
                    if !matches!((r, c), (Some(1..=1000), Some(1..=1000))) { err("invalid_request") }
                    else { match s.child.resize(r.unwrap() as u16, c.unwrap() as u16) { Ok(()) => json!({"ok": true}), Err(_) => err("resize_failed") } }
                } Err(e) => e,
            },
            "stop" => match self.session(req["sessionId"].as_str().unwrap_or("")) {
                Ok(s) => { s.child.terminate_and_reap(); json!({"ok": true, "stopped": true, "reaped": true}) }
                Err(e) => e,
            },
            _ => err("unknown_op"),
        }
    }
    fn start(&self, req: &Value) -> Value {
        let (Some(agent_id), Some(cwd_s)) = (req["agentId"].as_str(), req["cwd"].as_str()) else { return err("invalid_request"); };
        if !Path::new(cwd_s).is_absolute() { return err("cwd_not_allowed"); }
        let agents = match crate::service::load_registry() { Ok((a, _)) => a, Err(_) => return err("registry_unavailable") };
        let Some(agent) = agents.iter().find(|a| a["id"] == agent_id) else { return err("unknown_agent"); };
        if agent["type"] == "http" || agent["command"].as_str().is_none_or(|c| c.is_empty()) { return err("unsupported_agent"); }
        let cwd = match crate::engine::resolve_cwd(agent, &json!(cwd_s)) {
            Ok(c) => c, Err((_, v)) => return err(v["error"].as_str().unwrap_or("cwd_not_allowed")),
        };
        let spec = SpawnSpec { command: agent["command"].as_str().unwrap().into(), args: agent["args"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default(), cwd: PathBuf::from(&cwd), env: sanitize_env(agent) };
        let child = match self.backend.spawn(&spec) { Ok(c) => c, Err(_) => return err("spawn_failed") };
        let id = format!("sess-{}", uuid::Uuid::new_v4());
        let ring = Arc::new(Mutex::new(Ring::default()));
        let (fd, r2) = (child.fd(), ring.clone());
        std::thread::spawn(move || { let mut buf = [0u8; 4096]; loop { let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) }; if n <= 0 { break; } r2.lock().unwrap().push(&buf[..n as usize]); } });
        let s = Arc::new(Session { id: id.clone(), agent: agent_id.into(), cwd, created: chrono::Utc::now().to_rfc3339(), child, ring });
        let pid = s.child.pid();
        self.sessions.lock().unwrap().insert(id.clone(), s);
        json!({"ok": true, "sessionId": id, "pid": pid})
    }
    fn read(&self, req: &Value) -> Value {
        let Ok(s) = self.session(req["sessionId"].as_str().unwrap_or("")) else { return err("unknown_session"); };
        let limit = req["limit"].as_u64().unwrap_or(4096).min(8192) as usize;
        let req_cursor = req["cursor"].as_u64().unwrap_or(0);
        let r = s.ring.lock().unwrap(); let oldest = r.oldest();
        if req_cursor > r.total { return json!({"ok": false, "error": "invalid_cursor", "oldestOffset": oldest, "totalBytes": r.total}); }
        let start = req_cursor.max(oldest);
        let off = (start - oldest) as usize;
        let take = limit.min(r.data.len() - off);
        let data = String::from_utf8_lossy(&r.data[off..off + take]).into_owned();
        let exit = s.child.poll_exit();
        json!({"ok": true, "data": data, "cursor": start + take as u64, "oldestOffset": oldest,
               "droppedBytes": oldest.saturating_sub(req_cursor), "alive": exit.is_none(), "exitCode": exit})
    }
}
pub fn run(socket: Option<PathBuf>) -> Result<(), String> {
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
    let svc = Service { backend: Arc::new(PtyBackend), sessions: Mutex::new(HashMap::new()) };
    let euid = unsafe { libc::geteuid() };
    let result = (|| loop {
        if STOP.load(Ordering::SeqCst) { break Ok(()); }
        match listener.accept() {
            Ok((mut stream, _)) => {
                // macOS hands the listener's O_NONBLOCK to the accepted stream, which cuts a reply at the socket buffer.
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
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
    for s in svc.sessions.lock().unwrap().values() { s.child.terminate_and_reap(); }
    let _ = std::fs::remove_file(&path);
    result
}
