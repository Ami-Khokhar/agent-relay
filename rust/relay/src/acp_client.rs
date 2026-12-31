//! Minimal ACP v1 client over a local stdio child process.
//!
//! This module initializes a connection, normalizes the negotiated
//! capabilities, keeps that initialized child alive for the session service,
//! and runs one prompt turn (`session/new`, one `session/prompt`, streamed
//! updates, cancellation, bounded retained output and final outcome).
//!
//! The official `agent-client-protocol` crate is not a dependency: its
//! unconditional `serde_json/preserve_order` feature changes this crate's
//! canonical JSON ordering. See `docs/acp/rust-sdk.md`.

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The only stable ACP protocol version this client speaks.
pub const SUPPORTED_PROTOCOL_VERSION: u16 = 1;

const REQUEST_ID: u64 = 1;
const SESSION_NEW_ID: u64 = 2;
const PROMPT_ID: u64 = 3;
const CHILD_EXIT_GRACE: Duration = Duration::from_millis(500);
const PERMISSION_DENIED_CODE: i64 = -32001;
const METHOD_NOT_FOUND_CODE: i64 = -32601;
const AUTHENTICATION_REQUIRED_CODE: i64 = -32000;
/// Maximum retained streamed response text per turn.
pub const MAX_RETAINED_TEXT_BYTES: usize = 16 * 1024;
/// Maximum retained streamed events per turn.
pub const MAX_RETAINED_EVENTS: usize = 128;
const MAX_TOOL_FIELD_BYTES: usize = 256;
const MAX_ERROR_BYTES: usize = 512;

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
/// and reaped when it does not.
pub fn initialize(
    command: &mut Command,
    timeout: Duration,
) -> Result<AcpInitialization, AcpInitializeError> {
    let child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| AcpInitializeError::Protocol(format!("cannot spawn child: {error}")))?;
    let mut child = ChildGuard::new(child);
    exchange(&mut child, timeout)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpTurnEvent {
    Text { text: String, truncated: bool },
    ToolStatus { tool_call_id: String, title: Option<String>, status: Option<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AcpStreamStats {
    pub retained_events: usize,
    pub retained_text_bytes: usize,
    pub dropped_text_bytes: u64,
    pub dropped_events: u64,
    pub permission_requests_denied: u64,
    pub permission_requests_pending: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpTurnOutcome {
    Completed { stop_reason: String, stats: AcpStreamStats },
    Cancelled { stop_reason: Option<String>, stats: AcpStreamStats },
    AuthenticationRequired { reason: String, stats: AcpStreamStats },
    Failed { reason: String, stats: AcpStreamStats },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpTurnPoll { Event(AcpTurnEvent), Finished(AcpTurnOutcome) }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpTurnError {
    SessionAlreadyUsed,
    DuplicateSubmit { idempotency_key: String },
    InvalidCwd,
    AuthenticationRequired,
    TimedOut { phase: &'static str, timeout: Duration },
    Io(String),
    Protocol(String),
}

/// Why an owner answer or decision query was refused. No refusal writes to
/// the child or changes a pending decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpPermissionError {
    Unauthorized, UnknownDecision, UnknownOption, AlreadyAnswered, Cancelled, Stale,
}

fn owner_digest(owner_token: &str) -> [u8; 32] {
    Sha256::digest(owner_token.as_bytes()).into()
}

fn digests_equal(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

fn truncate_utf8(text: &str, max_bytes: usize) -> (&str, usize) {
    if text.len() <= max_bytes { return (text, 0); }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) { end -= 1; }
    (&text[..end], text.len() - end)
}

fn bounded_string(text: &str, max_bytes: usize) -> String {
    truncate_utf8(text, max_bytes).0.to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PermissionStatus { Pending, Answered, Cancelled, Stale }

impl PermissionStatus {
    fn as_str(self) -> &'static str {
        match self { Self::Pending => "pending", Self::Answered => "answered", Self::Cancelled => "cancelled", Self::Stale => "stale" }
    }
}

#[derive(Debug, Clone)]
struct TurnBinding { owner_digest: [u8; 32], workspace: String, agent: String, turn_id: String }

#[derive(Debug)]
struct PermissionDecisionRecord {
    decision_id: String, owner_digest: [u8; 32], workspace: String, agent: String,
    session_id: String, turn_id: String, request_id: Value, tool: Value,
    options: Vec<Value>, status: PermissionStatus, selected_option_id: Option<String>,
}

impl PermissionDecisionRecord {
    fn view(&self) -> Value {
        json!({
            "decisionId": self.decision_id, "workspace": self.workspace, "agent": self.agent,
            "sessionId": self.session_id, "turnId": self.turn_id, "requestId": self.request_id,
            "toolCall": self.tool, "options": self.options,
            "status": self.status.as_str(), "selectedOptionId": self.selected_option_id,
        })
    }
}

#[derive(Debug, Default)]
struct AcpInbox {
    events: VecDeque<AcpTurnEvent>,
    responses: HashMap<u64, Value>,
    eof: bool,
    turn_finished: bool,
    session_id: Option<String>,
    binding: Option<TurnBinding>,
    permissions: Vec<PermissionDecisionRecord>,
    stats: AcpStreamStats,
}

impl AcpInbox {
    fn mark_pending(&mut self, status: PermissionStatus) {
        for decision in &mut self.permissions {
            if decision.status == PermissionStatus::Pending {
                decision.status = status;
            }
        }
    }

    fn push_text(&mut self, text: &str) {
        if self.stats.retained_events >= MAX_RETAINED_EVENTS {
            self.stats.dropped_events += 1;
            self.stats.dropped_text_bytes += text.len() as u64;
            return;
        }
        let remaining = MAX_RETAINED_TEXT_BYTES.saturating_sub(self.stats.retained_text_bytes);
        if remaining == 0 {
            self.stats.dropped_events += 1;
            self.stats.dropped_text_bytes += text.len() as u64;
            return;
        }
        let (kept, dropped) = truncate_utf8(text, remaining);
        if kept.is_empty() {
            self.stats.dropped_events += 1;
            self.stats.dropped_text_bytes += text.len() as u64;
            return;
        }
        self.stats.retained_events += 1;
        self.stats.retained_text_bytes += kept.len();
        self.stats.dropped_text_bytes += dropped as u64;
        self.events.push_back(AcpTurnEvent::Text { text: kept.to_string(), truncated: dropped > 0 });
    }

    fn push_tool(&mut self, update: &Map<String, Value>) {
        if self.stats.retained_events >= MAX_RETAINED_EVENTS {
            self.stats.dropped_events += 1;
            return;
        }
        let field = |key: &str| update.get(key).and_then(Value::as_str).map(|v| bounded_string(v, MAX_TOOL_FIELD_BYTES));
        self.stats.retained_events += 1;
        self.events.push_back(AcpTurnEvent::ToolStatus {
            tool_call_id: field("toolCallId").unwrap_or_default(),
            title: field("title"),
            status: field("status"),
        });
    }
}

#[derive(Debug)]
struct AcpShared {
    inbox: Mutex<AcpInbox>,
    ready: Condvar,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
}

impl AcpShared {
    fn new(stdin: Arc<Mutex<Option<ChildStdin>>>) -> Self {
        Self { inbox: Mutex::new(AcpInbox::default()), ready: Condvar::new(), stdin }
    }

    fn write_to_child(&self, value: &Value) -> Result<(), String> {
        let mut line = serde_json::to_string(value).map_err(|error| error.to_string())?;
        line.push('\n');
        let mut guard = self.stdin.lock().map_err(|_| "child stdin lock is poisoned".to_string())?;
        let stdin = guard.as_mut().ok_or_else(|| "ACP child stdin is closed".to_string())?;
        stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()).map_err(|error| error.to_string())
    }

    fn reply_error(&self, id: &Value, code: i64, message: &str) {
        let reply = json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}});
        let _ = self.write_to_child(&reply);
    }

    fn mark_eof(&self) {
        let mut inbox = self.inbox.lock().unwrap();
        inbox.eof = true;
        inbox.mark_pending(PermissionStatus::Stale);
        self.ready.notify_all();
    }

    fn mark_pending_stale(&self) {
        self.inbox.lock().unwrap().mark_pending(PermissionStatus::Stale);
    }

    fn cancel_pending_permissions(&self) {
        let writes = {
            let mut inbox = self.inbox.lock().unwrap();
            let mut writes = Vec::new();
            for decision in &mut inbox.permissions {
                if decision.status == PermissionStatus::Pending {
                    decision.status = PermissionStatus::Cancelled;
                    writes.push(json!({"jsonrpc": "2.0", "id": decision.request_id, "result": {"outcome": {"outcome": "cancelled"}}}));
                }
            }
            self.ready.notify_all();
            writes
        };
        for message in writes { let _ = self.write_to_child(&message); }
    }

    fn handle_permission_request(&self, id: &Value, params: Option<&Value>) {
        let parsed = (|| {
            let params = params?.as_object()?;
            let session_id = params.get("sessionId")?.as_str()?.to_string();
            let mut options = Vec::new();
            for option in params.get("options")?.as_array()? {
                let option = option.as_object()?;
                let (option_id, name, kind) = (option.get("optionId")?.as_str()?, option.get("name")?.as_str()?, option.get("kind")?.as_str()?);
                if option_id.is_empty() || name.is_empty() || kind.is_empty() { return None; }
                options.push(json!({"optionId": option_id, "name": name, "kind": kind}));
            }
            let tool = params.get("toolCall").and_then(Value::as_object);
            let field = |key: &str| tool.and_then(|t| t.get(key)).and_then(Value::as_str)
                .map(|v| bounded_string(v, MAX_TOOL_FIELD_BYTES));
            let tool = json!({"toolCallId": field("toolCallId"), "title": field("title")});
            Some((session_id, tool, options))
        })();
        let Some((session_id, tool, options)) = parsed else {
            self.inbox.lock().unwrap().stats.permission_requests_denied += 1;
            self.reply_error(id, PERMISSION_DENIED_CODE, "malformed permission request");
            return;
        };
        let error = {
            let mut inbox = self.inbox.lock().unwrap();
            let refused = if inbox.session_id.as_deref() != Some(session_id.as_str()) {
                Some("permission request session mismatch")
            } else if inbox.turn_finished || inbox.eof {
                Some("permission request after turn end")
            } else if inbox.binding.is_none() {
                Some("no active turn for permission request")
            } else { None };
            if let Some(message) = refused {
                inbox.stats.permission_requests_denied += 1;
                Some(message)
            } else {
                let binding = inbox.binding.clone().unwrap();
                inbox.stats.permission_requests_pending += 1;
                inbox.permissions.push(PermissionDecisionRecord {
                    decision_id: format!("acp-perm-{}", uuid::Uuid::new_v4()),
                    owner_digest: binding.owner_digest, workspace: binding.workspace, agent: binding.agent,
                    session_id, turn_id: binding.turn_id, request_id: id.clone(), tool, options,
                    status: PermissionStatus::Pending, selected_option_id: None,
                });
                self.ready.notify_all();
                None
            }
        };
        if let Some(message) = error {
            self.reply_error(id, PERMISSION_DENIED_CODE, message);
        }
    }

    fn handle_message(&self, message: Value) {
        let Some(object) = message.as_object() else { return; };
        if let Some(method) = object.get("method").and_then(Value::as_str) {
            if let Some(id) = object.get("id") {
                if method == "session/request_permission" {
                    self.handle_permission_request(id, object.get("params"));
                } else {
                    self.reply_error(id, METHOD_NOT_FOUND_CODE, "client method not supported");
                }
            } else if method == "session/update" {
                self.record_update(object.get("params"));
            }
            return;
        }
        let Some(id) = object.get("id").and_then(Value::as_u64) else { return; };
        if id != SESSION_NEW_ID && id != PROMPT_ID { return; }
        let mut inbox = self.inbox.lock().unwrap();
        if id == PROMPT_ID { inbox.turn_finished = true; }
        inbox.responses.insert(id, message);
        self.ready.notify_all();
    }

    fn record_update(&self, params: Option<&Value>) {
        let Some(params) = params.and_then(Value::as_object) else { return; };
        let Some(update) = params.get("update").and_then(Value::as_object) else { return; };
        let mut inbox = self.inbox.lock().unwrap();
        let Some(expected) = inbox.session_id.as_deref() else { return; };
        if inbox.turn_finished || params.get("sessionId").and_then(Value::as_str) != Some(expected) { return; }
        match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("agent_message_chunk") => {
                let content = update.get("content").and_then(Value::as_object);
                let text = content
                    .filter(|c| c.get("type").and_then(Value::as_str) == Some("text"))
                    .and_then(|c| c.get("text"))
                    .and_then(Value::as_str);
                if let Some(text) = text { inbox.push_text(text); }
            }
            Some("tool_call") | Some("tool_call_update") => inbox.push_tool(update),
            _ => {}
        }
    }
}

/// Result of creating one ACP session with scoped Relay MCP configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpSessionCreation {
    Created { session_id: String, config_options: Vec<Value> },
    McpUnsupported { reason: String },
}

fn write_request_line(stdin: &mut ChildStdin, value: &Value, label: &str) -> Result<(), AcpInitializeError> {
    let mut line = serde_json::to_string(value).map_err(|e| AcpInitializeError::Protocol(format!("cannot encode {label} request: {e}")))?;
    line.push('\n');
    stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush())
        .map_err(|e| AcpInitializeError::Protocol(format!("cannot write {label} request: {e}")))
}

fn read_reply_line(receiver: &mpsc::Receiver<Result<String, String>>, deadline: Instant, timeout: Duration) -> Result<String, AcpInitializeError> {
    let remaining = deadline.checked_duration_since(Instant::now()).filter(|left| !left.is_zero())
        .ok_or(AcpInitializeError::Timeout { timeout })?;
    match receiver.recv_timeout(remaining) {
        Ok(Ok(line)) => Ok(line),
        Ok(Err(message)) => Err(AcpInitializeError::Protocol(message)),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(AcpInitializeError::Timeout { timeout }),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(AcpInitializeError::Protocol("reply reader stopped without a reply".into())),
    }
}

fn parse_new_session_reply(line: &str) -> Result<AcpSessionCreation, AcpInitializeError> {
    let message: Value = serde_json::from_str(line).map_err(|e| AcpInitializeError::Protocol(format!("malformed JSON reply: {e}")))?;
    if !message.is_object() { return Err(AcpInitializeError::Protocol("reply is not a JSON object".into())); }
    if message.get("id").and_then(Value::as_u64) != Some(SESSION_NEW_ID) {
        return Err(AcpInitializeError::Protocol("reply id does not match session/new request".into()));
    }
    if let Some(error) = message.get("error") {
        let code = error.get("code").and_then(Value::as_i64).map_or_else(|| "unknown".to_string(), |c| c.to_string());
        return Err(AcpInitializeError::Protocol(format!("session/new JSON-RPC error {code}")));
    }
    let result = message.get("result").and_then(Value::as_object).ok_or_else(|| AcpInitializeError::Protocol("reply has no result object".into()))?;
    let session_id = result.get("sessionId").and_then(Value::as_str).filter(|id| !id.is_empty())
        .ok_or_else(|| AcpInitializeError::Protocol("reply has no sessionId".into()))?.to_owned();
    let config_options = match result.get("configOptions") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(_) => return Err(AcpInitializeError::Protocol("configOptions is not an array".into())),
    };
    Ok(AcpSessionCreation::Created { session_id, config_options })
}

/// Initialize one ACP child, gate scoped Relay MCP on negotiated capabilities,
/// send `session/new` with the authorized `mcpServers` payload and return
/// `sessionId` with `configOptions`. One shot: the child is always cleaned up.
/// Later slices can compose this request with turns.
pub fn create_session(
    command: &mut Command,
    cwd: &Path,
    credentials: &crate::acp_mcp::ScopedRelayCredentials,
    timeout: Duration,
) -> Result<AcpSessionCreation, AcpInitializeError> {
    if !cwd.is_absolute() { return Err(AcpInitializeError::Protocol("cwd must be an absolute path".into())); }
    let child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
        .map_err(|e| AcpInitializeError::Protocol(format!("cannot spawn child: {e}")))?;
    let mut guard = ChildGuard::new(child);
    let Some(mut stdin) = guard.child.stdin.take() else { return Err(AcpInitializeError::Protocol("child stdin is unavailable".into())); };
    let Some(stdout) = guard.child.stdout.take() else { drop(stdin); return Err(AcpInitializeError::Protocol("child stdout is unavailable".into())); };
    let (sender, receiver) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => { let _ = sender.send(Err("child closed stdout before replying".to_string())); break; }
                Ok(_) => if sender.send(Ok(line)).is_err() { break; },
                Err(e) => { let _ = sender.send(Err(format!("cannot read reply: {e}"))); break; }
            }
        }
    });
    let deadline = Instant::now().checked_add(timeout).unwrap_or_else(Instant::now);
    let outcome = (|| -> Result<AcpSessionCreation, AcpInitializeError> {
        let init = json!({"jsonrpc": "2.0", "id": REQUEST_ID, "method": "initialize", "params": {"protocolVersion": SUPPORTED_PROTOCOL_VERSION, "clientCapabilities": {}}});
        write_request_line(&mut stdin, &init, "initialize")?;
        let reply = read_reply_line(&receiver, deadline, timeout)?;
        let initialization = parse_reply(&reply)?;
        let mcp_servers = match crate::acp_mcp::session_mcp(&initialization.capabilities, credentials)
            .map_err(|e| AcpInitializeError::Protocol(format!("scoped MCP unavailable: {e}")))? {
            crate::acp_mcp::SessionMcp::Unsupported { reason } => return Ok(AcpSessionCreation::McpUnsupported { reason }),
            crate::acp_mcp::SessionMcp::Supported { mcp_servers } => mcp_servers,
        };
        let request = json!({"jsonrpc": "2.0", "id": SESSION_NEW_ID, "method": "session/new", "params": {"cwd": cwd, "mcpServers": mcp_servers}});
        write_request_line(&mut stdin, &request, "session/new")?;
        let reply = read_reply_line(&receiver, deadline, timeout)?;
        parse_new_session_reply(&reply)
    })();
    drop(stdin);
    if matches!(outcome, Err(AcpInitializeError::Timeout { .. })) { guard.kill_and_wait(); } else { guard.finish(); }
    let _ = reader.join();
    outcome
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
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    shared: Arc<AcpShared>,
    turn: Mutex<TurnGate>,
    initialization: AcpInitialization,
    exit: Mutex<Option<i32>>,
    reader: Mutex<Option<std::thread::JoinHandle<()>>>,
}

#[derive(Debug, Default)]
struct TurnGate {
    used: bool,
    idempotency_key: Option<String>,
}

fn exit_code(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        code
    } else {
        status.signal().map_or(-1, |signal| 128 + signal)
    }
}

fn kill_and_wait_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

impl AcpSession {
    /// Spawn the command, complete ACP v1 `initialize`, and keep the child
    /// alive. On failure the child is killed and reaped before returning.
    pub fn start(
        command: &mut Command,
        timeout: Duration,
    ) -> Result<Self, AcpInitializeError> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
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

        let stdin = Arc::new(Mutex::new(Some(stdin)));
        let shared = Arc::new(AcpShared::new(Arc::clone(&stdin)));
        let reader_shared = Arc::clone(&shared);
        let (sender, receiver) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut reply = String::new();
            let first = match reader.read_line(&mut reply) {
                Ok(0) => Err("child closed stdout before replying".to_string()),
                Ok(_) => Ok(reply),
                Err(error) => Err(format!("cannot read reply: {error}")),
            };
            let _ = sender.send(first);
            // Keep draining stdout, routing turn updates and answering server
            // requests fail-closed so a live child never blocks on the pipe.
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => {
                        reader_shared.mark_eof();
                        break;
                    }
                    Ok(_) => {
                        if let Ok(message) = serde_json::from_str::<Value>(&line) {
                            reader_shared.handle_message(message);
                        }
                    }
                }
            }
        });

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
                stdin,
                shared,
                turn: Mutex::new(TurnGate::default()),
                initialization,
                exit: Mutex::new(None),
                reader: Mutex::new(Some(reader)),
            }),
            Err(error) => {
                let _ = shared.stdin.lock().unwrap().take();
                kill_and_wait_child(&mut child);
                let _ = reader.join();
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

    fn write_json(&self, value: &Value) -> Result<(), String> {
        let mut line = serde_json::to_string(value).map_err(|error| format!("cannot encode request: {error}"))?;
        line.push('\n');
        let mut guard = self.stdin.lock().map_err(|_| "child stdin lock is poisoned".to_string())?;
        let stdin = guard.as_mut().ok_or_else(|| "ACP child stdin is closed".to_string())?;
        stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()).map_err(|error| format!("cannot write request: {error}"))
    }

    fn wait_response(&self, id: u64, phase: &'static str, timeout: Duration) -> Result<Value, AcpTurnError> {
        let deadline = Instant::now() + timeout;
        let mut inbox = self.shared.inbox.lock().unwrap();
        loop {
            if let Some(response) = inbox.responses.remove(&id) { return Ok(response); }
            if inbox.eof { return Err(AcpTurnError::Protocol("ACP child closed stdout before replying".into())); }
            let now = Instant::now();
            if now >= deadline { return Err(AcpTurnError::TimedOut { phase, timeout }); }
            inbox = self.shared.ready.wait_timeout(inbox, deadline - now).unwrap().0;
        }
    }

    /// Start the one prompt turn allowed on this session: `session/new` with an
    /// absolute cwd, then exactly one `session/prompt` with one text block. A
    /// duplicate or later submit is refused locally and writes nothing. The
    /// owner credential and agent scope are bound to the turn's permission
    /// decisions; only a SHA-256 digest of the credential is retained.
    pub fn start_turn(&self, cwd: &Path, text: &str, idempotency_key: Option<&str>, timeout: Duration, owner_token: &str, agent: &str) -> Result<AcpPromptTurn<'_>, AcpTurnError> {
        if !cwd.is_absolute() { return Err(AcpTurnError::InvalidCwd); }
        let cwd = cwd.to_str().ok_or(AcpTurnError::InvalidCwd)?;
        if owner_token.is_empty() { return Err(AcpTurnError::Protocol("owner credential is required for permission decisions".into())); }
        let key = idempotency_key.map(str::to_string);
        {
            let mut gate = self.turn.lock().unwrap();
            if gate.used {
                if let (Some(requested), Some(stored)) = (&key, &gate.idempotency_key) {
                    if requested == stored { return Err(AcpTurnError::DuplicateSubmit { idempotency_key: requested.clone() }); }
                }
                return Err(AcpTurnError::SessionAlreadyUsed);
            }
            gate.used = true;
            gate.idempotency_key = key;
        }
        if self.poll_exit().is_some() { return Err(AcpTurnError::Protocol("ACP session child is not alive".into())); }
        let request = json!({"jsonrpc": "2.0", "id": SESSION_NEW_ID, "method": "session/new", "params": {"cwd": cwd, "mcpServers": []}});
        self.write_json(&request).map_err(AcpTurnError::Io)?;
        let response = self.wait_response(SESSION_NEW_ID, "session/new", timeout)?;
        if let Some((code, message)) = rpc_error_detail(&response) {
            if is_authentication_required(code, &message) { return Err(AcpTurnError::AuthenticationRequired); }
        }
        if let Some(message) = rpc_error_message(&response) { return Err(AcpTurnError::Protocol(format!("session/new failed: {message}"))); }
        let session_id = response.get("result").and_then(Value::as_object).and_then(|r| r.get("sessionId")).and_then(Value::as_str)
            .filter(|v| !v.is_empty()).ok_or_else(|| AcpTurnError::Protocol("session/new reply has no sessionId".into()))?.to_string();
        let workspace = std::fs::canonicalize(cwd).ok().and_then(|p| p.to_str().map(str::to_string)).unwrap_or_else(|| cwd.to_string());
        let turn_id = format!("{session_id}/turn/1");
        {
            let mut inbox = self.shared.inbox.lock().unwrap();
            inbox.session_id = Some(session_id.clone());
            inbox.binding = Some(TurnBinding { owner_digest: owner_digest(owner_token), workspace, agent: agent.to_string(), turn_id: turn_id.clone() });
        }
        let request = json!({"jsonrpc": "2.0", "id": PROMPT_ID, "method": "session/prompt", "params": {"sessionId": session_id, "prompt": [{"type": "text", "text": text}]}});
        self.write_json(&request).map_err(AcpTurnError::Io)?;
        Ok(AcpPromptTurn { session: self, session_id, turn_id, cancel_requested: false, cancel_sent: false, outcome: None })
    }

    /// Return the session's permission decision records to the bound owner.
    /// Records carry the harness request id, offered choices and status, and
    /// never the owner credential or its digest.
    pub fn permission_decisions(&self, owner_token: &str) -> Result<Vec<Value>, AcpPermissionError> {
        if owner_token.is_empty() { return Err(AcpPermissionError::Unauthorized); }
        let digest = owner_digest(owner_token);
        let inbox = self.shared.inbox.lock().unwrap();
        match &inbox.binding {
            Some(binding) if digests_equal(&binding.owner_digest, &digest) =>
                Ok(inbox.permissions.iter().map(PermissionDecisionRecord::view).collect()),
            _ => Err(AcpPermissionError::Unauthorized),
        }
    }

    /// Answer one pending permission decision as the bound owner. Only an
    /// offered option id is accepted and exactly one selected outcome is
    /// written to the same harness request id.
    pub fn answer_permission(&self, owner_token: &str, decision_id: &str, option_id: &str) -> Result<Value, AcpPermissionError> {
        if owner_token.is_empty() { return Err(AcpPermissionError::Unauthorized); }
        let digest = owner_digest(owner_token);
        let mut inbox = self.shared.inbox.lock().unwrap();
        let Some(binding) = inbox.binding.clone() else { return Err(AcpPermissionError::Unauthorized); };
        if !digests_equal(&binding.owner_digest, &digest) { return Err(AcpPermissionError::Unauthorized); }
        if inbox.eof || inbox.turn_finished { inbox.mark_pending(PermissionStatus::Stale); }
        let Some(index) = inbox.permissions.iter().position(|d| d.decision_id == decision_id) else {
            return Err(AcpPermissionError::UnknownDecision);
        };
        let decision = &inbox.permissions[index];
        match decision.status {
            PermissionStatus::Pending => {}
            PermissionStatus::Answered => return Err(AcpPermissionError::AlreadyAnswered),
            PermissionStatus::Cancelled => return Err(AcpPermissionError::Cancelled),
            PermissionStatus::Stale => return Err(AcpPermissionError::Stale),
        }
        if !digests_equal(&decision.owner_digest, &digest)
            || decision.session_id != inbox.session_id.as_deref().unwrap_or("")
            || decision.workspace != binding.workspace || decision.agent != binding.agent
            || decision.turn_id != binding.turn_id { return Err(AcpPermissionError::Unauthorized); }
        if !decision.options.iter().any(|o| o.get("optionId").and_then(Value::as_str) == Some(option_id)) {
            return Err(AcpPermissionError::UnknownOption);
        }
        let reply = json!({"jsonrpc": "2.0", "id": decision.request_id.clone(), "result": {"outcome": {"outcome": "selected", "optionId": option_id}}});
        let view = {
            let decision = &mut inbox.permissions[index];
            decision.status = PermissionStatus::Answered; decision.selected_option_id = Some(option_id.to_string());
            decision.view()
        };
        if self.shared.write_to_child(&reply).is_err() {
            let decision = &mut inbox.permissions[index];
            decision.status = PermissionStatus::Stale;
            decision.selected_option_id = None;
            return Err(AcpPermissionError::Stale);
        }
        Ok(view)
    }

    fn finish_reader(&self) {
        if let Some(reader) = self.reader.lock().unwrap().take() {
            let _ = reader.join();
        }
    }

    /// Close stdin, terminate the child if it stays alive, reap it, and join
    /// the stdout reader. Repeated calls return the first recorded exit code.
    pub fn terminate_and_reap(&self) -> i32 {
        self.shared.mark_pending_stale();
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
        let code = {
            let mut child = self.child.lock().unwrap();
            let _ = child.kill();
            child.wait().ok().map_or(-1, exit_code)
        };
        *self.exit.lock().unwrap() = Some(code);
        self.finish_reader();
        code
    }
}

#[derive(Debug)]
pub struct AcpPromptTurn<'a> {
    session: &'a AcpSession,
    session_id: String,
    turn_id: String,
    cancel_requested: bool,
    cancel_sent: bool,
    outcome: Option<AcpTurnOutcome>,
}

fn rpc_error_detail(response: &Value) -> Option<(i64, String)> {
    let error = response.get("error")?;
    let code = error.get("code").and_then(Value::as_i64)?;
    let message = error.get("message").and_then(Value::as_str).unwrap_or("no message");
    Some((code, bounded_string(message, MAX_ERROR_BYTES)))
}

fn is_authentication_required(code: i64, message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    code == AUTHENTICATION_REQUIRED_CODE
        || lower.contains("auth_required")
        || lower.contains("authentication required")
        || lower.contains("auth required")
}

fn rpc_error_message(response: &Value) -> Option<String> {
    let error = response.get("error")?;
    let code = error.get("code").and_then(Value::as_i64).map_or_else(|| "unknown".to_string(), |c| c.to_string());
    let message = error.get("message").and_then(Value::as_str).unwrap_or("no message");
    Some(bounded_string(&format!("JSON-RPC error {code}: {message}"), MAX_ERROR_BYTES))
}

fn outcome_from_response(response: &Value, cancel_requested: bool, stats: AcpStreamStats) -> AcpTurnOutcome {
    if let Some((code, message)) = rpc_error_detail(response) {
        if is_authentication_required(code, &message) { return AcpTurnOutcome::AuthenticationRequired { reason: message, stats }; }
    }
    if let Some(reason) = rpc_error_message(response) { return AcpTurnOutcome::Failed { reason, stats }; }
    let Some(result) = response.get("result").and_then(Value::as_object) else {
        return AcpTurnOutcome::Failed { reason: "prompt response has no result object".into(), stats };
    };
    let Some(stop_reason) = result.get("stopReason").and_then(Value::as_str) else {
        return AcpTurnOutcome::Failed { reason: "prompt response has no stopReason".into(), stats };
    };
    let stop_reason = bounded_string(stop_reason, MAX_TOOL_FIELD_BYTES);
    let lower = stop_reason.to_ascii_lowercase();
    if matches!(lower.as_str(), "auth_required" | "authentication_required") {
        return AcpTurnOutcome::AuthenticationRequired { reason: format!("stopReason: {stop_reason}"), stats };
    }
    if cancel_requested || stop_reason == "cancelled" {
        AcpTurnOutcome::Cancelled { stop_reason: Some(stop_reason), stats }
    } else {
        AcpTurnOutcome::Completed { stop_reason, stats }
    }
}

impl<'a> AcpPromptTurn<'a> {
    pub fn session_id(&self) -> &str { &self.session_id }
    pub fn turn_id(&self) -> &str { &self.turn_id }

    /// Wait for the next streamed event or final outcome, events always first.
    pub fn next(&mut self, timeout: Duration) -> Result<AcpTurnPoll, AcpTurnError> {
        let deadline = Instant::now() + timeout;
        let mut inbox = self.session.shared.inbox.lock().unwrap();
        loop {
            if let Some(event) = inbox.events.pop_front() { return Ok(AcpTurnPoll::Event(event)); }
            if self.outcome.is_none() {
                if let Some(response) = inbox.responses.remove(&PROMPT_ID) {
                    let outcome = outcome_from_response(&response, self.cancel_requested, inbox.stats);
                    let status = if matches!(outcome, AcpTurnOutcome::Cancelled { .. }) {
                        PermissionStatus::Cancelled
                    } else {
                        PermissionStatus::Stale
                    };
                    inbox.mark_pending(status);
                    self.outcome = Some(outcome);
                } else if inbox.eof {
                    inbox.mark_pending(PermissionStatus::Stale);
                    self.outcome = Some(AcpTurnOutcome::Failed {
                        reason: "ACP child disconnected before prompt response; outcome uncertain".into(),
                        stats: inbox.stats,
                    });
                }
            }
            if let Some(outcome) = &self.outcome { return Ok(AcpTurnPoll::Finished(outcome.clone())); }
            let now = Instant::now();
            if now >= deadline { return Err(AcpTurnError::TimedOut { phase: "prompt", timeout }); }
            inbox = self.session.shared.ready.wait_timeout(inbox, deadline - now).unwrap().0;
        }
    }

    /// Drain events until the final outcome arrives or the timeout expires.
    pub fn finish(mut self, timeout: Duration) -> Result<AcpTurnOutcome, AcpTurnError> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.next(remaining)? {
                AcpTurnPoll::Event(_) => {}
                AcpTurnPoll::Finished(outcome) => return Ok(outcome),
            }
        }
    }

    /// Send at most one `session/cancel` for the active session. Returns true
    /// when written; false is a safe no-op after cancel, response or EOF.
    pub fn cancel(&mut self) -> Result<bool, AcpTurnError> {
        if self.cancel_sent || self.outcome.is_some() { return Ok(false); }
        {
            let inbox = self.session.shared.inbox.lock().unwrap();
            if inbox.responses.contains_key(&PROMPT_ID) || inbox.eof { return Ok(false); }
        }
        self.session.shared.cancel_pending_permissions();
        let notification = json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": self.session_id}});
        self.session.write_json(&notification).map_err(AcpTurnError::Io)?;
        self.cancel_sent = true;
        self.cancel_requested = true;
        Ok(true)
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
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn finish(&mut self) {
        let deadline = Instant::now() + CHILD_EXIT_GRACE;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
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
    let reader = std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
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
    let _ = reader.join();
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

    const T5: Duration = Duration::from_secs(5);
    const OWNER: &str = "owner-token-992";
    fn request_lines(pidfile: &Path) -> Vec<String> {
        fs::read_to_string(pidfile.with_extension("pid.requests")).unwrap_or_default().lines().map(str::to_string).collect()
    }
    fn count_method(lines: &[String], method: &str) -> usize {
        let needle = format!("\"method\":\"{method}\"");
        lines.iter().filter(|line| line.contains(&needle)).count()
    }
    fn start_mode(label: &str, mode: &str) -> (TempDir, AcpSession, PathBuf) {
        let dir = TempDir::new(label);
        let (mut command, pidfile) = fixture_command(&dir.0, mode);
        (dir, AcpSession::start(&mut command, T5).unwrap(), pidfile)
    }
    fn close(session: &AcpSession, pidfile: &Path) { session.terminate_and_reap(); assert_child_gone(pidfile); }
    fn text_event(text: String) -> AcpTurnEvent { AcpTurnEvent::Text { text, truncated: false } }
    fn tool_event(id: &str, status: &str) -> AcpTurnEvent {
        AcpTurnEvent::ToolStatus { tool_call_id: id.into(), title: Some("read_file".into()), status: Some(status.into()) }
    }
    fn drive_turn(turn: &mut AcpPromptTurn<'_>, secs: u64) -> (Vec<AcpTurnEvent>, AcpTurnOutcome) {
        let deadline = Instant::now() + Duration::from_secs(secs);
        let mut events = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match turn.next(remaining).unwrap() {
                AcpTurnPoll::Event(event) => events.push(event),
                AcpTurnPoll::Finished(outcome) => return (events, outcome),
            }
        }
    }

    #[test]
    fn turn_streams_in_order_refuses_duplicate_and_advertises_no_client_fs() {
        let (dir, session, pidfile) = start_mode("turn_valid", "valid");
        let pid = session.pid();
        let mut turn = session.start_turn(&dir.0, "hello prompt", Some("ui-1"), T5, OWNER, "fixture").unwrap();
        let (events, outcome) = drive_turn(&mut turn, 5);
        assert_eq!(events, vec![
            text_event(format!("chunk-{pid}-a ")), tool_event(&format!("tool-{pid}"), "pending"),
            text_event(format!("chunk-{pid}-b")), tool_event(&format!("tool-{pid}"), "completed"),
        ]);
        let AcpTurnOutcome::Completed { stop_reason, stats } = outcome else { panic!("{outcome:?}") };
        assert_eq!(stop_reason, "end_turn");
        assert_eq!((stats.retained_events, stats.retained_text_bytes), (4, format!("chunk-{pid}-a ").len() + format!("chunk-{pid}-b").len()));
        assert_eq!((stats.dropped_text_bytes, stats.dropped_events, stats.permission_requests_denied), (0, 0, 0));
        assert_eq!(turn.session_id(), format!("sess-{pid}"));
        assert_eq!(
            session.start_turn(&dir.0, "again", Some("ui-1"), Duration::from_secs(1), OWNER, "fixture").err(),
            Some(AcpTurnError::DuplicateSubmit { idempotency_key: "ui-1".into() })
        );
        assert_eq!(session.start_turn(&dir.0, "again", Some("other"), Duration::from_secs(1), OWNER, "fixture").err(), Some(AcpTurnError::SessionAlreadyUsed));
        assert_eq!(session.start_turn(&dir.0, "again", None, Duration::from_secs(1), OWNER, "fixture").err(), Some(AcpTurnError::SessionAlreadyUsed));
        let lines = request_lines(&pidfile);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert_eq!((count_method(&lines, "initialize"), count_method(&lines, "session/new"), count_method(&lines, "session/prompt")), (1, 1, 1));
        let cwd = dir.0.to_str().unwrap();
        assert!(lines[0].contains("\"clientCapabilities\":{}") && lines[1].contains(&format!("\"cwd\":\"{cwd}\"")) && lines[1].contains("\"mcpServers\":[]"));
        assert!(lines[2].contains(&format!("\"sessionId\":\"sess-{pid}\"")) && lines[2].contains("\"text\":\"hello prompt\""));
        for line in &lines {
            for bad in ["\"fs\":", "\"terminal\":", "readTextFile", "writeTextFile", "createTerminal", "request_permission"] {
                assert!(!line.contains(bad), "forbidden client capability {bad} in {line}");
            }
        }
        close(&session, &pidfile);
    }

    #[test]
    fn concurrent_sessions_keep_events_and_ids_isolated() {
        let (dir_a, session_a, pidfile_a) = start_mode("conc_a", "concurrent");
        let (dir_b, session_b, pidfile_b) = start_mode("conc_b", "concurrent");
        let (pid_a, pid_b) = (session_a.pid(), session_b.pid());
        let mut turn_a = session_a.start_turn(&dir_a.0, "prompt-a", Some("a"), T5, OWNER, "fixture").unwrap();
        let mut turn_b = session_b.start_turn(&dir_b.0, "prompt-b", Some("b"), T5, OWNER, "fixture").unwrap();
        let ((events_a, outcome_a), (events_b, outcome_b)) = std::thread::scope(|scope| {
            let a = scope.spawn(|| drive_turn(&mut turn_a, 5));
            let b = scope.spawn(|| drive_turn(&mut turn_b, 5));
            (a.join().unwrap(), b.join().unwrap())
        });
        let text_of = |events: &[AcpTurnEvent]| events.iter().filter_map(|e| match e { AcpTurnEvent::Text { text, .. } => Some(text.clone()), _ => None }).collect::<Vec<_>>();
        assert_eq!(text_of(&events_a), vec![format!("chunk-{pid_a}-a "), format!("chunk-{pid_a}-b")]);
        assert_eq!(text_of(&events_b), vec![format!("chunk-{pid_b}-a "), format!("chunk-{pid_b}-b")]);
        for outcome in [&outcome_a, &outcome_b] {
            let AcpTurnOutcome::Completed { stop_reason, .. } = outcome else { panic!("{outcome:?}") };
            assert_eq!(stop_reason, "end_turn");
        }
        assert_ne!(turn_a.session_id(), turn_b.session_id());
        close(&session_a, &pidfile_a);
        close(&session_b, &pidfile_b);
    }

    #[test]
    fn cancel_sends_one_session_cancel_and_returns_cancelled_outcome() {
        let (dir, session, pidfile) = start_mode("turn_cancel", "cancel_wait");
        let mut turn = session.start_turn(&dir.0, "long prompt", Some("cancel-1"), T5, OWNER, "fixture").unwrap();
        assert_eq!(turn.next(T5).unwrap(), AcpTurnPoll::Event(text_event("partial".into())));
        assert_eq!((turn.cancel().unwrap(), turn.cancel().unwrap()), (true, false));
        let (events, outcome) = drive_turn(&mut turn, 5);
        assert!(events.is_empty());
        let AcpTurnOutcome::Cancelled { stop_reason, .. } = outcome else { panic!("{outcome:?}") };
        assert_eq!(stop_reason.as_deref(), Some("cancelled"));
        assert_eq!(turn.cancel().unwrap(), false);
        assert!(process_exists(session.pid()), "cancelled turn killed its live child");
        let lines = request_lines(&pidfile);
        assert_eq!((count_method(&lines, "session/cancel"), count_method(&lines, "session/prompt")), (1, 1), "{lines:?}");
        assert_eq!(session.start_turn(&dir.0, "second", Some("cancel-2"), T5, OWNER, "fixture").err(), Some(AcpTurnError::SessionAlreadyUsed));
        assert_eq!(count_method(&request_lines(&pidfile), "session/prompt"), 1);
        close(&session, &pidfile);
        assert_eq!(fs::read_to_string(pidfile.with_extension("pid.initializes")).unwrap_or_default().lines().count(), 1);
    }

    #[test]
    fn large_output_is_bounded_with_exact_dropped_accounting() {
        let (dir, session, pidfile) = start_mode("turn_large", "large");
        let mut turn = session.start_turn(&dir.0, "large prompt", Some("large-1"), T5, OWNER, "fixture").unwrap();
        let (events, outcome) = drive_turn(&mut turn, 10);
        let retained: usize = events.iter().map(|e| if let AcpTurnEvent::Text { text, .. } = e { text.len() } else { 0 }).sum();
        let truncated = events.iter().filter(|e| matches!(e, AcpTurnEvent::Text { truncated: true, .. })).count();
        assert_eq!((events.len(), retained, truncated), (MAX_RETAINED_EVENTS, MAX_RETAINED_TEXT_BYTES, 1));
        let AcpTurnOutcome::Completed { stop_reason, stats } = outcome else { panic!("{outcome:?}") };
        assert_eq!(stop_reason, "end_turn");
        assert_eq!((stats.retained_events, stats.retained_text_bytes), (MAX_RETAINED_EVENTS, MAX_RETAINED_TEXT_BYTES));
        assert_eq!(stats.dropped_text_bytes, 200 * 129 - MAX_RETAINED_TEXT_BYTES as u64);
        assert_eq!(stats.dropped_events, (200 - MAX_RETAINED_EVENTS) as u64);
        assert_eq!(count_method(&request_lines(&pidfile), "session/prompt"), 1);
        close(&session, &pidfile);
    }

    fn fixture_options() -> Value {
        json!([
            {"optionId":"allow-once","name":"Allow once","kind":"allow_once"},
            {"optionId":"allow-always","name":"Allow always","kind":"allow_always"},
            {"optionId":"reject-once","name":"Reject once","kind":"reject_once"}
        ])
    }
    fn permission_replies(pidfile: &Path) -> Vec<Value> {
        fs::read_to_string(pidfile.with_extension("pid.permission.replies"))
            .unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }
    fn tool_runs(pidfile: &Path) -> usize {
        fs::read_to_string(pidfile.with_extension("pid.tool_executions")).unwrap_or_default().lines().count()
    }
    fn wait_for_decisions(session: &AcpSession, owner: &str, count: usize) -> Vec<Value> {
        let deadline = Instant::now() + T5;
        loop {
            let decisions = session.permission_decisions(owner).unwrap();
            if decisions.len() >= count { return decisions; }
            assert!(Instant::now() < deadline, "expected {count} permission decisions, got {decisions:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    fn perm_lines(pidfile: &Path, id: &str) -> usize {
        let needle = format!("\"id\":\"{id}\"");
        request_lines(pidfile).iter().filter(|line| line.contains(&needle)).count()
    }

    #[test]
    fn permission_allow_returns_selected_option_for_same_request_and_runs_tool_once() {
        let (dir, session, pidfile) = start_mode("perm_allow", "permission");
        let mut turn = session.start_turn(&dir.0, "needs permission", Some("allow-1"), T5, OWNER, "fixture").unwrap();
        let decisions = wait_for_decisions(&session, OWNER, 1);
        let d = &decisions[0];
        assert_eq!((d["status"].as_str(), d["requestId"].as_str(), d["sessionId"].as_str()),
            (Some("pending"), Some("perm-1"), Some(turn.session_id())));
        assert_eq!(d["options"], fixture_options(), "offered choices changed: {d}");
        assert_eq!((d["agent"].as_str(), d["workspace"].as_str(), d["turnId"].as_str()),
            (Some("fixture"), dir.0.canonicalize().unwrap().to_str(), Some(turn.turn_id())));
        assert_eq!((d["toolCall"]["toolCallId"].as_str(), d["toolCall"]["title"].as_str()),
            (Some("tool-perm-1"), Some("write_file")));
        assert!(!decisions[0].to_string().contains(OWNER), "decision exposed the owner credential");
        let id = d["decisionId"].as_str().unwrap().to_owned();
        for bad in ["not-offered", "", "ALLOW-ONCE"] {
            assert_eq!(session.answer_permission(OWNER, &id, bad), Err(AcpPermissionError::UnknownOption));
        }
        assert_eq!((session.permission_decisions(OWNER).unwrap()[0]["status"].as_str(), permission_replies(&pidfile).len()), (Some("pending"), 0));
        let answered = session.answer_permission(OWNER, &id, "allow-once").unwrap();
        assert_eq!((answered["status"].as_str(), answered["selectedOptionId"].as_str()),
            (Some("answered"), Some("allow-once")));
        let (events, outcome) = drive_turn(&mut turn, 5);
        assert_eq!(events, vec![text_event("allow".into())]);
        let AcpTurnOutcome::Completed { stop_reason, stats } = outcome else { panic!("{outcome:?}") };
        assert_eq!((stop_reason.as_str(), stats.permission_requests_pending, stats.permission_requests_denied),
            ("end_turn", 1, 0));
        assert_eq!(permission_replies(&pidfile), vec![json!({"jsonrpc":"2.0","id":"perm-1","result":{"outcome":{"outcome":"selected","optionId":"allow-once"}}})]);
        assert_eq!((tool_runs(&pidfile), perm_lines(&pidfile, "perm-1")), (1, 1));
        close(&session, &pidfile);
    }

    #[test]
    fn permission_deny_returns_reject_option_and_executes_no_tool() {
        let (dir, session, pidfile) = start_mode("perm_deny", "permission");
        let mut turn = session.start_turn(&dir.0, "needs permission", Some("deny-1"), T5, OWNER, "fixture").unwrap();
        let decisions = wait_for_decisions(&session, OWNER, 1);
        let id = decisions[0]["decisionId"].as_str().unwrap().to_owned();
        session.answer_permission(OWNER, &id, "reject-once").unwrap();
        let (events, outcome) = drive_turn(&mut turn, 5);
        assert_eq!(events, vec![text_event("reject".into())]);
        assert!(matches!(outcome, AcpTurnOutcome::Completed { .. }), "{outcome:?}");
        let replies = permission_replies(&pidfile);
        assert_eq!(replies.len(), 1);
        assert_eq!((replies[0]["id"].clone(), replies[0]["result"]["outcome"]["outcome"].clone(), replies[0]["result"]["outcome"]["optionId"].clone()), (json!("perm-1"), json!("selected"), json!("reject-once")));
        assert_eq!((tool_runs(&pidfile), perm_lines(&pidfile, "perm-1")), (0, 1));
        close(&session, &pidfile);
    }

    #[test]
    fn permission_repeated_answer_is_refused_and_writes_one_response() {
        let (dir, session, pidfile) = start_mode("perm_repeat", "permission");
        let mut turn = session.start_turn(&dir.0, "needs permission", Some("repeat-1"), T5, OWNER, "fixture").unwrap();
        let decisions = wait_for_decisions(&session, OWNER, 1);
        let id = decisions[0]["decisionId"].as_str().unwrap().to_owned();
        session.answer_permission(OWNER, &id, "allow-once").unwrap();
        for option in ["allow-once", "reject-once"] { assert_eq!(session.answer_permission(OWNER, &id, option), Err(AcpPermissionError::AlreadyAnswered)); }
        let (events, _) = drive_turn(&mut turn, 5);
        assert_eq!((events, permission_replies(&pidfile).len(), tool_runs(&pidfile), perm_lines(&pidfile, "perm-1")), (vec![text_event("allow".into())], 1, 1, 1));
        close(&session, &pidfile);
    }

    #[test]
    fn permission_wrong_owner_or_missing_credential_is_refused_and_remains_pending() {
        let (dir, session, pidfile) = start_mode("perm_owner", "permission");
        let mut turn = session.start_turn(&dir.0, "needs permission", Some("owner-1"), T5, OWNER, "fixture").unwrap();
        let decisions = wait_for_decisions(&session, OWNER, 1);
        let id = decisions[0]["decisionId"].as_str().unwrap().to_owned();
        for bad in ["wrong-owner", ""] {
            assert_eq!(session.permission_decisions(bad), Err(AcpPermissionError::Unauthorized));
            assert_eq!(session.answer_permission(bad, &id, "allow-once"), Err(AcpPermissionError::Unauthorized));
        }
        assert_eq!(session.answer_permission(OWNER, "other-decision", "allow-once"), Err(AcpPermissionError::UnknownDecision));
        assert_eq!((session.permission_decisions(OWNER).unwrap()[0]["status"].as_str(),
            permission_replies(&pidfile).len(), tool_runs(&pidfile)), (Some("pending"), 0, 0));
        session.answer_permission(OWNER, &id, "reject-once").unwrap();
        let (events, _) = drive_turn(&mut turn, 5);
        assert_eq!((events, permission_replies(&pidfile).len(), tool_runs(&pidfile)), (vec![text_event("reject".into())], 1, 0));
        close(&session, &pidfile);
    }

    #[test]
    fn permission_cancel_closes_decision_and_refuses_late_answer_without_tool() {
        let (dir, session, pidfile) = start_mode("perm_cancel", "permission_cancel");
        let mut turn = session.start_turn(&dir.0, "needs permission", Some("cancel-perm-1"), T5, OWNER, "fixture").unwrap();
        let decisions = wait_for_decisions(&session, OWNER, 1);
        let id = decisions[0]["decisionId"].as_str().unwrap().to_owned();
        assert_eq!(turn.cancel().unwrap(), true);
        assert_eq!(session.answer_permission(OWNER, &id, "allow-once"), Err(AcpPermissionError::Cancelled));
        let (events, outcome) = drive_turn(&mut turn, 5);
        assert!(events.is_empty());
        let AcpTurnOutcome::Cancelled { stop_reason, .. } = outcome else { panic!("{outcome:?}") };
        assert_eq!(stop_reason.as_deref(), Some("cancelled"));
        assert_eq!(session.permission_decisions(OWNER).unwrap()[0]["status"], "cancelled");
        let replies = permission_replies(&pidfile);
        assert_eq!(replies.len(), 1);
        assert_eq!((replies[0]["id"].clone(), replies[0]["result"]["outcome"]["outcome"].clone()),
            (json!("perm-1"), json!("cancelled")));
        assert!(!replies[0].to_string().contains("optionId"), "cancel approved: {:?}", replies[0]);
        assert_eq!((tool_runs(&pidfile), perm_lines(&pidfile, "perm-1")), (0, 1));
        close(&session, &pidfile);
    }

    #[test]
    fn permission_disconnect_marks_decision_stale_and_refuses_late_answer() {
        let (dir, session, pidfile) = start_mode("perm_disconnect", "permission_disconnect");
        let pid = session.pid();
        let mut turn = session.start_turn(&dir.0, "needs permission", Some("disc-perm-1"), T5, OWNER, "fixture").unwrap();
        let decisions = wait_for_decisions(&session, OWNER, 1);
        let id = decisions[0]["decisionId"].as_str().unwrap().to_owned();
        let (events, outcome) = drive_turn(&mut turn, 5);
        assert!(events.is_empty());
        let AcpTurnOutcome::Failed { reason, .. } = outcome else { panic!("{outcome:?}") };
        assert!(reason.contains("disconnected") && reason.contains("uncertain"), "{reason}");
        let decisions = session.permission_decisions(OWNER).unwrap();
        assert_eq!((decisions.len(), decisions[0]["status"].as_str()), (1, Some("stale")));
        assert_eq!((session.answer_permission(OWNER, &id, "allow-once"), tool_runs(&pidfile), permission_replies(&pidfile).len()), (Err(AcpPermissionError::Stale), 0, 0));
        assert_eq!(session.start_turn(&dir.0, "replay", Some("disc-perm-2"), T5, OWNER, "fixture").err(),
            Some(AcpTurnError::SessionAlreadyUsed));
        assert_eq!((count_method(&request_lines(&pidfile), "session/prompt"), session.pid()), (1, pid));
        close(&session, &pidfile);
    }

    #[test]
    fn permission_allow_always_is_one_time_and_next_request_waits_for_owner() {
        let (dir, session, pidfile) = start_mode("perm_twice", "permission_twice");
        let mut turn = session.start_turn(&dir.0, "twice", Some("twice-1"), T5, OWNER, "fixture").unwrap();
        let decisions = wait_for_decisions(&session, OWNER, 1);
        let first = decisions[0]["decisionId"].as_str().unwrap().to_owned();
        session.answer_permission(OWNER, &first, "allow-always").unwrap();
        let decisions = wait_for_decisions(&session, OWNER, 2);
        let second = decisions[1]["decisionId"].as_str().unwrap().to_owned();
        assert_eq!((decisions[0]["status"].as_str(), decisions[1]["requestId"].as_str(), decisions[1]["status"].as_str()), (Some("answered"), Some("perm-2"), Some("pending")));
        assert_eq!((tool_runs(&pidfile), permission_replies(&pidfile).len()), (1, 1));
        assert_eq!(session.answer_permission("wrong-owner", &second, "allow-once"), Err(AcpPermissionError::Unauthorized));
        session.answer_permission(OWNER, &second, "reject-once").unwrap();
        let (events, outcome) = drive_turn(&mut turn, 5);
        assert_eq!(events, vec![text_event("perm-1-allow".into()), text_event("perm-2-reject".into())]);
        assert!(matches!(outcome, AcpTurnOutcome::Completed { .. }), "{outcome:?}");
        assert_eq!((permission_replies(&pidfile).len(), tool_runs(&pidfile)), (2, 1));
        let (dir2, session2, pidfile2) = start_mode("perm_twice_later", "permission");
        let mut turn2 = session2.start_turn(&dir2.0, "later", Some("later-1"), T5, OWNER, "fixture").unwrap();
        let later = wait_for_decisions(&session2, OWNER, 1);
        let later_id = later[0]["decisionId"].as_str().unwrap();
        assert_eq!((later[0]["status"].as_str(), permission_replies(&pidfile2).len()), (Some("pending"), 0));
        assert_eq!(session.answer_permission(OWNER, later_id, "allow-once"), Err(AcpPermissionError::UnknownDecision));
        assert_eq!(session2.answer_permission(OWNER, &first, "allow-once"), Err(AcpPermissionError::UnknownDecision));
        assert_eq!(session2.answer_permission("wrong-owner", later_id, "allow-once"), Err(AcpPermissionError::Unauthorized));
        assert_eq!(session2.permission_decisions(OWNER).unwrap()[0]["status"], "pending");
        assert_eq!(turn2.cancel().unwrap(), true);
        let _ = drive_turn(&mut turn2, 5);
        close(&session2, &pidfile2);
        close(&session, &pidfile);
    }

    #[test]
    fn disconnect_mid_turn_is_uncertain_and_never_replays() {
        let (dir, session, pidfile) = start_mode("turn_disconnect", "disconnect");
        let pid = session.pid();
        let mut turn = session.start_turn(&dir.0, "drop mid-turn", Some("drop-1"), T5, OWNER, "fixture").unwrap();
        let (events, outcome) = drive_turn(&mut turn, 5);
        assert_eq!(events, vec![text_event("partial".into())]);
        let AcpTurnOutcome::Failed { reason, .. } = outcome else { panic!("{outcome:?}") };
        assert!(reason.contains("disconnected") && reason.contains("uncertain"), "{reason}");
        assert_eq!(session.start_turn(&dir.0, "replay", Some("drop-2"), T5, OWNER, "fixture").err(), Some(AcpTurnError::SessionAlreadyUsed));
        let lines = request_lines(&pidfile);
        assert_eq!((count_method(&lines, "session/new"), count_method(&lines, "session/prompt")), (1, 1), "{lines:?}");
        assert_eq!(session.pid(), pid);
        assert_eq!(fs::read_to_string(pidfile.with_extension("pid.initializes")).unwrap_or_default().lines().count(), 1);
        close(&session, &pidfile);
        assert_eq!(count_method(&request_lines(&pidfile), "session/prompt"), 1);
    }
}
