//! Minimal ACP v1 client over a local stdio child process.
//!
//! This module initializes a connection, normalizes the negotiated
//! capabilities, and can keep that initialized child alive for the session
//! service. It does not send prompts or launch a configured relay agent from
//! a request.
//!
//! The official `agent-client-protocol` crate is not a dependency: its
//! unconditional `serde_json/preserve_order` feature changes this crate's
//! canonical JSON ordering. See `docs/acp/rust-sdk.md`.

use serde_json::{json, Map, Value};
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

/// The only stable ACP protocol version this client speaks.
pub const SUPPORTED_PROTOCOL_VERSION: u16 = 1;

const REQUEST_ID: u64 = 1;
const CHILD_EXIT_GRACE: Duration = Duration::from_millis(500);
const KILL_WAIT: Duration = Duration::from_secs(2);

/// An optional ACP capability is only trusted when the peer advertises it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CapabilityState {
    /// The peer did not advertise the capability. Support is unknown, not false.
    #[default]
    Unknown,
    /// The peer explicitly advertised the capability.
    Advertised,
}

impl CapabilityState {
    fn from_flag(value: Option<&Value>) -> Self {
        if value.and_then(Value::as_bool) == Some(true) {
            Self::Advertised
        } else {
            Self::Unknown
        }
    }

    fn from_object(value: Option<&Value>) -> Self {
        if value.is_some_and(Value::is_object) {
            Self::Advertised
        } else {
            Self::Unknown
        }
    }

    pub fn is_advertised(self) -> bool {
        self == Self::Advertised
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PromptCapabilities {
    pub image: CapabilityState, pub audio: CapabilityState, pub embedded_context: CapabilityState,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct McpCapabilities { pub http: CapabilityState, pub sse: CapabilityState }

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionCapabilities {
    pub list: CapabilityState, pub delete: CapabilityState, pub additional_directories: CapabilityState,
    pub system_prompt: CapabilityState, pub options: CapabilityState, pub title: CapabilityState,
    pub resume: CapabilityState, pub close: CapabilityState,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AuthCapabilities { pub status: CapabilityState, pub logout: CapabilityState }

/// Agent capabilities after initialization. Every optional field starts
/// `Unknown` and becomes `Advertised` only when the response advertises it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NegotiatedCapabilities {
    pub load_session: CapabilityState,
    pub prompt: PromptCapabilities,
    pub mcp: McpCapabilities,
    pub session: SessionCapabilities,
    pub auth: AuthCapabilities,
}

impl NegotiatedCapabilities {
    fn from_agent_json(capabilities: &Map<String, Value>) -> Self {
        let prompt = capabilities
            .get("promptCapabilities")
            .and_then(Value::as_object);
        let mcp = capabilities
            .get("mcpCapabilities")
            .and_then(Value::as_object);
        let session = capabilities
            .get("sessionCapabilities")
            .and_then(Value::as_object);
        let auth = capabilities.get("auth").and_then(Value::as_object);
        let prompt_field = |key: &str| {
            CapabilityState::from_flag(prompt.and_then(|map| map.get(key)))
        };
        let mcp_field = |key: &str| {
            CapabilityState::from_flag(mcp.and_then(|map| map.get(key)))
        };
        let session_field = |key: &str| {
            CapabilityState::from_object(session.and_then(|map| map.get(key)))
        };
        let auth_field = |key: &str| {
            CapabilityState::from_object(auth.and_then(|map| map.get(key)))
        };
        Self {
            load_session: CapabilityState::from_flag(capabilities.get("loadSession")),
            prompt: PromptCapabilities {
                image: prompt_field("image"),
                audio: prompt_field("audio"),
                embedded_context: prompt_field("embeddedContext"),
            },
            mcp: McpCapabilities {
                http: mcp_field("http"),
                sse: mcp_field("sse"),
            },
            session: SessionCapabilities {
                list: session_field("list"),
                delete: session_field("delete"),
                additional_directories: session_field("additionalDirectories"),
                system_prompt: session_field("systemPrompt"),
                options: session_field("options"),
                title: session_field("title"),
                resume: session_field("resume"),
                close: session_field("close"),
            },
            auth: AuthCapabilities {
                status: auth_field("status"),
                logout: auth_field("logout"),
            },
        }
    }
}

/// Result of a successful ACP v1 initialize exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpInitialization {
    pub protocol_version: u16,
    pub capabilities: NegotiatedCapabilities,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpInitializeError {
    /// No reply arrived before the deadline. The child is torn down first.
    Timeout { timeout: Duration },
    /// The peer selected a protocol version this client does not speak.
    UnsupportedProtocolVersion { requested: u16, received: u16 },
    /// The spawn, write, read, JSON-RPC or schema check failed.
    Protocol(String),
}

impl fmt::Display for AcpInitializeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout { timeout } => {
                write!(formatter, "ACP initialize timed out after {timeout:?}")
            }
            Self::UnsupportedProtocolVersion { requested, received } => write!(
                formatter,
                "ACP peer selected protocol version {received}, expected {requested}"
            ),
            Self::Protocol(message) => write!(formatter, "ACP initialize failed: {message}"),
        }
    }
}

impl std::error::Error for AcpInitializeError {}

/// Spawn `command`, send ACP v1 `initialize`, and return the negotiated result.
///
/// The command's stdin and stdout are connected to the client. On every exit
/// path the child is closed, given a short grace period to exit, then killed
/// with its process group and reaped.
pub fn initialize(
    command: &mut Command,
    timeout: Duration,
) -> Result<AcpInitialization, AcpInitializeError> {
    let child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|error| AcpInitializeError::Protocol(format!("cannot spawn child: {error}")))?;
    let mut child = ChildGuard::new(child);
    exchange(&mut child, timeout)
}

/// A persistent ACP v1 session over one stdio child.
///
/// A successful [`AcpSession::start`] keeps the initialized child and its
/// stdin open until [`AcpSession::terminate_and_reap`] or drop. The session
/// never sends another request, never replays `initialize` and never spawns a
/// replacement child after it exits.
#[derive(Debug)]
pub struct AcpSession {
    pid: u32,
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    initialization: AcpInitialization,
    exit: Mutex<Option<i32>>,
    reader: Mutex<Option<ReplyReader>>,
}

fn exit_code(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        code
    } else {
        status.signal().map_or(-1, |signal| 128 + signal)
    }
}

/// The child leads its own process group, so this also stops its descendants.
fn kill_group(pid: u32) {
    unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL); }
}

/// Kill the child, even if it left its process group, and that group. Then reap
/// the child. The wait is bounded: the kernel can hold a killed child, for
/// example while it closes a terminal.
fn kill_and_wait_child(child: &mut Child) {
    let _ = child.kill();
    kill_group(child.id());
    let deadline = Instant::now() + KILL_WAIT;
    while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Child stdout that reads as EOF once the reader is stopped. A descendant that
/// left the process group can hold the pipe open, so its own EOF may never come.
struct ReplyPipe {
    stdout: ChildStdout,
    stopped: UnixStream,
}

impl Read for ReplyPipe {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let mut ready = [self.stopped.as_raw_fd(), self.stdout.as_raw_fd()]
            .map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
        while unsafe { libc::poll(ready.as_mut_ptr(), 2, -1) } < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        if ready[0].revents != 0 {
            return Ok(0);
        }
        self.stdout.read(buffer)
    }
}

#[derive(Debug)]
struct ReplyReader {
    thread: std::thread::JoinHandle<()>,
    stop: UnixStream,
}

/// The two ends that stop a [`ReplyReader`]: the handle's and the pipe's.
fn stop_pair() -> Result<(UnixStream, UnixStream), AcpInitializeError> {
    UnixStream::pair()
        .map_err(|error| AcpInitializeError::Protocol(format!("cannot create the reader stop socket: {error}")))
}

impl ReplyReader {
    /// Stop the thread and join it. It only waits in `ReplyPipe`, so this returns promptly.
    fn finish(self) {
        let _ = self.stop.shutdown(Shutdown::Both);
        let _ = self.thread.join();
    }
}

impl AcpSession {
    /// Spawn the command, complete ACP v1 `initialize`, and keep the child
    /// alive. On failure the child is killed and reaped before returning.
    pub fn start(
        command: &mut Command,
        timeout: Duration,
    ) -> Result<Self, AcpInitializeError> {
        let (stop, stopped) = stop_pair()?;
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|error| AcpInitializeError::Protocol(format!("cannot spawn child: {error}")))?;
        let pid = child.id();
        let Some(mut stdin) = child.stdin.take() else {
            kill_and_wait_child(&mut child);
            return Err(AcpInitializeError::Protocol(
                "child stdin is unavailable".into(),
            ));
        };
        let Some(stdout) = child.stdout.take() else {
            drop(stdin);
            kill_and_wait_child(&mut child);
            return Err(AcpInitializeError::Protocol(
                "child stdout is unavailable".into(),
            ));
        };

        let request = json!({
            "jsonrpc": "2.0",
            "id": REQUEST_ID,
            "method": "initialize",
            "params": {
                "protocolVersion": SUPPORTED_PROTOCOL_VERSION,
                "clientCapabilities": {}
            }
        });
        let mut line = match serde_json::to_string(&request) {
            Ok(line) => line,
            Err(error) => {
                drop(stdin);
                kill_and_wait_child(&mut child);
                return Err(AcpInitializeError::Protocol(format!(
                    "cannot encode request: {error}"
                )));
            }
        };
        line.push('\n');
        if let Err(error) = stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()) {
            drop(stdin);
            kill_and_wait_child(&mut child);
            return Err(AcpInitializeError::Protocol(format!(
                "cannot write initialize request: {error}"
            )));
        }

        let (sender, receiver) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let mut reader = BufReader::new(ReplyPipe { stdout, stopped });
            let mut reply = String::new();
            let first = match reader.read_line(&mut reply) {
                Ok(0) => Err("child closed stdout before replying".to_string()),
                Ok(_) => Ok(reply),
                Err(error) => Err(format!("cannot read reply: {error}")),
            };
            let _ = sender.send(first);
            // Keep the pipe drained so a live child never blocks on stdout.
            loop {
                let mut ignored = String::new();
                match reader.read_line(&mut ignored) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        });
        let reader = ReplyReader { thread, stop };

        let received = receiver.recv_timeout(timeout);
        let outcome = match received {
            Ok(Ok(reply)) => parse_reply(&reply),
            Ok(Err(message)) => Err(AcpInitializeError::Protocol(message)),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err(AcpInitializeError::Timeout { timeout })
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(AcpInitializeError::Protocol(
                "reply reader stopped without a reply".into(),
            )),
        };
        match outcome {
            Ok(initialization) => Ok(Self {
                pid,
                child: Mutex::new(child),
                stdin: Mutex::new(Some(stdin)),
                initialization,
                exit: Mutex::new(None),
                reader: Mutex::new(Some(reader)),
            }),
            Err(error) => {
                drop(stdin);
                kill_and_wait_child(&mut child);
                reader.finish();
                Err(error)
            }
        }
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn initialization(&self) -> &AcpInitialization {
        &self.initialization
    }

    /// Return the child exit code once it has exited, reaping it on first notice.
    pub fn poll_exit(&self) -> Option<i32> {
        if let Some(code) = *self.exit.lock().unwrap() {
            return Some(code);
        }
        let result = {
            let mut child = self.child.lock().unwrap();
            child.try_wait()
        };
        match result {
            Ok(Some(status)) => {
                kill_group(self.pid);
                let code = exit_code(status);
                *self.exit.lock().unwrap() = Some(code);
                Some(code)
            }
            Ok(None) => None,
            Err(_) => {
                *self.exit.lock().unwrap() = Some(-1);
                Some(-1)
            }
        }
    }

    pub fn is_alive(&self) -> bool {
        self.poll_exit().is_none()
    }

    fn finish_reader(&self) {
        if let Some(reader) = self.reader.lock().unwrap().take() {
            reader.finish();
        }
    }

    /// Close stdin, terminate the child if it stays alive, reap it, kill what is
    /// left of its process group, and stop the stdout reader. Repeated calls
    /// return the first recorded exit code. The result is -1 when the kernel has
    /// not ended the killed child yet; `poll_exit` then reaps it later.
    pub fn terminate_and_reap(&self) -> i32 {
        if let Some(code) = self.poll_exit() {
            let _ = self.stdin.lock().unwrap().take();
            self.finish_reader();
            return code;
        }
        let _ = self.stdin.lock().unwrap().take();
        if let Some(code) = self.poll_exit() {
            self.finish_reader();
            return code;
        }
        unsafe {
            libc::kill(self.pid as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(code) = self.poll_exit() {
                self.finish_reader();
                return code;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        kill_and_wait_child(&mut self.child.lock().unwrap());
        self.finish_reader();
        self.poll_exit().unwrap_or(-1)
    }
}

impl Drop for AcpSession {
    fn drop(&mut self) {
        if self.poll_exit().is_none() {
            self.terminate_and_reap();
        } else {
            let _ = self.stdin.lock().unwrap().take();
            self.finish_reader();
        }
    }
}

struct ChildGuard {
    child: Child,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child }
    }

    fn kill_and_wait(&mut self) {
        kill_and_wait_child(&mut self.child);
    }

    fn finish(&mut self) {
        let deadline = Instant::now() + CHILD_EXIT_GRACE;
        loop {
            match self.child.try_wait() {
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => {
                    self.kill_and_wait();
                    return;
                }
            }
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

fn exchange(
    child: &mut ChildGuard,
    timeout: Duration,
) -> Result<AcpInitialization, AcpInitializeError> {
    let (stop, stopped) = stop_pair()?;
    let mut stdin = child
        .child
        .stdin
        .take()
        .ok_or_else(|| AcpInitializeError::Protocol("child stdin is unavailable".into()))?;
    let stdout = child
        .child
        .stdout
        .take()
        .ok_or_else(|| AcpInitializeError::Protocol("child stdout is unavailable".into()))?;

    let request = json!({
        "jsonrpc": "2.0",
        "id": REQUEST_ID,
        "method": "initialize",
        "params": {
            "protocolVersion": SUPPORTED_PROTOCOL_VERSION,
            "clientCapabilities": {}
        }
    });
    let mut line = serde_json::to_string(&request)
        .map_err(|error| AcpInitializeError::Protocol(format!("cannot encode request: {error}")))?;
    line.push('\n');
    if let Err(error) = stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()) {
        drop(stdin);
        child.kill_and_wait();
        return Err(AcpInitializeError::Protocol(format!(
            "cannot write initialize request: {error}"
        )));
    }

    let (sender, receiver) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let mut reader = BufReader::new(ReplyPipe { stdout, stopped });
        let mut reply = String::new();
        match reader.read_line(&mut reply) {
            Ok(0) => {
                let _ = sender.send(Err("child closed stdout before replying".to_string()));
            }
            Ok(_) => {
                let _ = sender.send(Ok(reply));
            }
            Err(error) => {
                let _ = sender.send(Err(format!("cannot read reply: {error}")));
            }
        }
    });
    let reader = ReplyReader { thread, stop };

    let received = receiver.recv_timeout(timeout);
    drop(stdin);
    let timed_out = matches!(received, Err(mpsc::RecvTimeoutError::Timeout));
    let outcome = match received {
        Ok(Ok(reply)) => parse_reply(&reply),
        Ok(Err(message)) => Err(AcpInitializeError::Protocol(message)),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            Err(AcpInitializeError::Timeout { timeout })
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(AcpInitializeError::Protocol(
            "reply reader stopped without a reply".into(),
        )),
    };
    if timed_out {
        child.kill_and_wait();
    } else {
        child.finish();
    }
    reader.finish();
    outcome
}

fn parse_reply(line: &str) -> Result<AcpInitialization, AcpInitializeError> {
    let message: Value = serde_json::from_str(line)
        .map_err(|error| AcpInitializeError::Protocol(format!("malformed JSON reply: {error}")))?;
    if !message.is_object() {
        return Err(AcpInitializeError::Protocol(
            "reply is not a JSON object".into(),
        ));
    }
    if message.get("id").and_then(Value::as_u64) != Some(REQUEST_ID) {
        return Err(AcpInitializeError::Protocol(
            "reply id does not match initialize request".into(),
        ));
    }
    if let Some(error) = message.get("error") {
        let code = error
            .get("code")
            .and_then(Value::as_i64)
            .map_or_else(|| "unknown".to_string(), |code| code.to_string());
        let text = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("no message");
        return Err(AcpInitializeError::Protocol(format!(
            "JSON-RPC error {code}: {text}"
        )));
    }
    let result = message
        .get("result")
        .and_then(Value::as_object)
        .ok_or_else(|| AcpInitializeError::Protocol("reply has no result object".into()))?;
    let version_value = result
        .get("protocolVersion")
        .ok_or_else(|| AcpInitializeError::Protocol("reply has no protocolVersion".into()))?;
    let received = version_value
        .as_u64()
        .and_then(|value| u16::try_from(value).ok())
        .ok_or_else(|| {
            AcpInitializeError::Protocol("protocolVersion is not an unsigned 16-bit integer".into())
        })?;
    if received != SUPPORTED_PROTOCOL_VERSION {
        return Err(AcpInitializeError::UnsupportedProtocolVersion {
            requested: SUPPORTED_PROTOCOL_VERSION,
            received,
        });
    }
    let capabilities = match result.get("agentCapabilities") {
        Some(Value::Object(map)) => NegotiatedCapabilities::from_agent_json(map),
        Some(Value::Null) | None => NegotiatedCapabilities::default(),
        Some(_) => {
            return Err(AcpInitializeError::Protocol(
                "agentCapabilities is not an object".into(),
            ))
        }
    };
    Ok(AcpInitialization {
        protocol_version: received,
        capabilities,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/acp_fixture.sh");
    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let n = NEXT_DIR.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!("relay-acp-{}-{}-{label}", std::process::id(), n));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    fn fixture_command(dir: &Path, mode: &str) -> (Command, PathBuf) {
        let pidfile = dir.join("fixture.pid");
        let mut command = Command::new("/bin/sh");
        command.arg(FIXTURE).arg(pidfile.to_string_lossy().into_owned()).arg(mode);
        (command, pidfile)
    }

    fn process_exists(pid: u32) -> bool {
        let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
        result == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }

    fn assert_child_gone(pidfile: &Path) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(pid) = fs::read_to_string(pidfile).ok().and_then(|t| t.trim().parse::<u32>().ok()) {
                if !process_exists(pid) { return; }
                assert!(Instant::now() < deadline, "fixture child {pid} is still running");
            } else {
                assert!(Instant::now() < deadline, "fixture did not write {}", pidfile.display());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn initialize_negotiates_protocol_and_advertised_capabilities() {
        let dir = TempDir::new("advertised");
        let (mut command, pidfile) = fixture_command(&dir.0, "advertised");
        let result = initialize(&mut command, Duration::from_secs(5)).unwrap();
        let caps = &result.capabilities;
        assert_eq!(result.protocol_version, SUPPORTED_PROTOCOL_VERSION);
        assert_eq!(
            (caps.load_session, caps.prompt.image, caps.mcp.http, caps.session.list, caps.auth.logout),
            (CapabilityState::Advertised, CapabilityState::Advertised, CapabilityState::Advertised, CapabilityState::Advertised, CapabilityState::Advertised)
        );
        assert_eq!(
            (caps.prompt.audio, caps.mcp.sse, caps.session.delete, caps.auth.status),
            (CapabilityState::Unknown, CapabilityState::Unknown, CapabilityState::Unknown, CapabilityState::Unknown)
        );

        let request = fs::read_to_string(pidfile.with_extension("pid.request")).unwrap();
        assert!(request.contains("\"method\":\"initialize\""), "{request}");
        assert!(request.contains("\"protocolVersion\":1"), "{request}");
        assert_child_gone(&pidfile);
    }

    #[test]
    fn initialize_keeps_optional_capabilities_unknown_unless_advertised() {
        let minimal_dir = TempDir::new("minimal");
        let (mut minimal_command, minimal_pid) = fixture_command(&minimal_dir.0, "minimal");
        let minimal = initialize(&mut minimal_command, Duration::from_secs(5)).unwrap();
        assert_eq!(minimal.protocol_version, SUPPORTED_PROTOCOL_VERSION);
        assert_eq!(minimal.capabilities, NegotiatedCapabilities::default());
        assert_child_gone(&minimal_pid);

        let false_dir = TempDir::new("falsecaps");
        let (mut false_command, false_pid) = fixture_command(&false_dir.0, "falsecaps");
        let explicit_false = initialize(&mut false_command, Duration::from_secs(5)).unwrap();
        assert_eq!(explicit_false.capabilities, NegotiatedCapabilities::default());
        assert_child_gone(&false_pid);
    }

    #[test]
    fn initialize_rejects_unsupported_protocol_version_and_cleans_up_child() {
        let dir = TempDir::new("unsupported");
        let (mut command, pidfile) = fixture_command(&dir.0, "unsupported");
        let error = initialize(&mut command, Duration::from_secs(5)).unwrap_err();
        assert_eq!(error, AcpInitializeError::UnsupportedProtocolVersion { requested: 1, received: 2 });
        assert_child_gone(&pidfile);
    }

    #[test]
    fn initialize_reports_malformed_reply_and_cleans_up_child() {
        for mode in ["malformed", "badjson"] {
            let dir = TempDir::new(mode);
            let (mut command, pidfile) = fixture_command(&dir.0, mode);
            let error = initialize(&mut command, Duration::from_secs(5)).unwrap_err();
            assert!(matches!(error, AcpInitializeError::Protocol(_)), "unexpected error for {mode}: {error:?}");
            assert_child_gone(&pidfile);
        }
    }

    #[test]
    fn persistent_session_stays_alive_and_close_reaps_child() {
        let dir = TempDir::new("persistent_alive");
        let (mut command, pidfile) = fixture_command(&dir.0, "advertised");
        let session = AcpSession::start(&mut command, Duration::from_secs(5)).unwrap();
        assert_eq!(session.initialization().protocol_version, SUPPORTED_PROTOCOL_VERSION);
        assert_eq!(session.initialization().capabilities.load_session, CapabilityState::Advertised);
        let pid = fs::read_to_string(&pidfile).unwrap().trim().parse::<u32>().unwrap();
        assert_eq!(session.pid(), pid);
        assert!(session.is_alive());
        assert!(process_exists(pid));
        let init_count = || fs::read_to_string(pidfile.with_extension("pid.initializes")).unwrap_or_default().lines().count();
        assert_eq!(init_count(), 1);
        assert_eq!(session.poll_exit(), None);
        assert_eq!(init_count(), 1);
        let code = session.terminate_and_reap();
        assert_child_gone(&pidfile);
        assert_eq!(init_count(), 1);
        assert!(code != -1);
        assert_eq!(session.terminate_and_reap(), code);
    }

    #[test]
    fn a_child_that_left_its_process_group_is_still_killed_on_close() {
        let dir = TempDir::new("leave_group");
        let (mut command, pidfile) = fixture_command(&dir.0, "leave_group");
        let session = AcpSession::start(&mut command, Duration::from_secs(5)).unwrap();
        let pid = session.pid() as libc::pid_t;
        assert_ne!(unsafe { libc::getpgid(pid) }, pid, "the fixture did not leave its group");
        assert_eq!(session.terminate_and_reap(), 128 + libc::SIGKILL);
        assert_child_gone(&pidfile);
    }

    #[test]
    fn persistent_session_reports_dead_child_without_replaying() {
        let dir = TempDir::new("persistent_dead");
        let (mut command, pidfile) = fixture_command(&dir.0, "exit_after_init");
        let session = AcpSession::start(&mut command, Duration::from_secs(5)).unwrap();
        let pid = session.pid();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(code) = session.poll_exit() {
                assert_eq!(code, 0);
                break;
            }
            assert!(Instant::now() < deadline, "fixture did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!session.is_alive());
        assert!(!process_exists(pid));
        let init_count = fs::read_to_string(pidfile.with_extension("pid.initializes")).unwrap_or_default().lines().count();
        assert_eq!(init_count, 1);
        assert_eq!(session.terminate_and_reap(), 0);
        let init_count = fs::read_to_string(pidfile.with_extension("pid.initializes")).unwrap_or_default().lines().count();
        assert_eq!(init_count, 1);
    }

    #[test]
    fn persistent_session_failed_initialize_cleans_up_child() {
        for mode in ["unsupported", "exit_immediately"] {
            let dir = TempDir::new(&format!("persistent_fail_{mode}"));
            let (mut command, pidfile) = fixture_command(&dir.0, mode);
            let error = AcpSession::start(&mut command, Duration::from_millis(400)).unwrap_err();
            assert!(matches!(error, AcpInitializeError::Protocol(_) | AcpInitializeError::Timeout { .. } | AcpInitializeError::UnsupportedProtocolVersion { .. }), "unexpected error for {mode}: {error:?}");
            assert_child_gone(&pidfile);
        }
    }

    #[test]
    fn initialize_times_out_and_kills_child() {
        let dir = TempDir::new("timeout");
        let (mut command, pidfile) = fixture_command(&dir.0, "timeout");
        let started = Instant::now();
        let error = initialize(&mut command, Duration::from_millis(300)).unwrap_err();
        assert_eq!(error, AcpInitializeError::Timeout { timeout: Duration::from_millis(300) });
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert!(started.elapsed() < Duration::from_secs(2), "timeout did not fire promptly: {:?}", started.elapsed());
        assert_child_gone(&pidfile);
    }

    /// Fails instead of hanging when `run` does not return in time.
    fn within<T: Send + 'static>(limit: Duration, run: impl FnOnce() -> T + Send + 'static) -> T {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || { let _ = sender.send(run()); });
        receiver.recv_timeout(limit).expect("the call is still blocked at its deadline")
    }

    /// The descendant in the child's process group is gone. The one that left the
    /// group still holds stdout, which shows that nothing waited for it.
    fn assert_only_detached_holder_left(pidfile: &Path) {
        assert_child_gone(pidfile);
        assert_child_gone(&pidfile.with_extension("pid.holder"));
        let detached = fs::read_to_string(pidfile.with_extension("pid.detached")).unwrap().trim().parse::<u32>().unwrap();
        assert!(process_exists(detached), "the detached holder {detached} ended early");
        unsafe { libc::kill(detached as libc::pid_t, libc::SIGKILL); }
    }

    #[test]
    fn a_descendant_holding_stdout_cannot_block_initialize_or_its_timeout() {
        type Run = fn(&mut Command, Duration) -> Result<(), AcpInitializeError>;
        let one_shot: Run = |command, timeout| initialize(command, timeout).map(|_| ());
        let persistent: Run = |command, timeout| AcpSession::start(command, timeout).map(|_| ());
        let timeout = Duration::from_secs(1);
        for (label, run, mode, expected) in [
            ("one-shot timeout", one_shot, "hold_stdout_timeout", Err(AcpInitializeError::Timeout { timeout })),
            ("persistent timeout", persistent, "hold_stdout_timeout", Err(AcpInitializeError::Timeout { timeout })),
            ("one-shot reply", one_shot, "hold_stdout", Ok(())),
        ] {
            let dir = TempDir::new("hold");
            let (mut command, pidfile) = fixture_command(&dir.0, mode);
            let outcome = within(Duration::from_secs(4), move || run(&mut command, timeout));
            assert_eq!(outcome, expected, "{label}");
            assert_only_detached_holder_left(&pidfile);
        }
    }
}
