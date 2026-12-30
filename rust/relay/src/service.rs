use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{Read, Write},
    os::fd::IntoRawFd,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicI32, AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tiny_http::{Response, Server, StatusCode};

fn env(a: &str, b: &str) -> Option<String> {
    crate::client::env_first(&[a, b])
}
fn home() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("HOME is required".into())
}
fn positive_env(name: &str, legacy: &str, default: u64) -> u64 {
    env(name, legacy)
        .and_then(|v| v.parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or(default)
}
fn max_role_prompt() -> u64 {
    positive_env(
        "AGENT_RELAY_MAX_ROLE_PROMPT_BYTES",
        "A2A_RELAY_MAX_ROLE_PROMPT_BYTES",
        32768,
    )
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-.~".contains(&c))
}
fn non_blank(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}
/// The registry's `roles`, checked and resolved as `_load_roles` in src/server.py does it.
fn load_roles(config: &Value, base: &Path) -> Result<serde_json::Map<String, Value>, String> {
    let mut roles = serde_json::Map::new();
    let raw = match config.get("roles") {
        None | Some(Value::Null) => return Ok(roles),
        Some(Value::Object(raw)) => raw,
        _ => return Err("Invalid roles: config.roles must be an object".into()),
    };
    let max = max_role_prompt();
    for (id, spec) in raw {
        if !valid_id(id) {
            return Err(format!("Invalid role id: '{id}'"));
        }
        let bad = |problem: String| format!("Invalid role {id}: {problem}");
        let spec = spec.as_object().ok_or_else(|| bad("must be an object".into()))?;
        let allowed = ["delivery", "description", "inputHeader", "prompt", "promptFile"];
        if let Some(key) = spec.keys().find(|k| !allowed.contains(&k.as_str())) {
            return Err(bad(format!(
                "unknown field {key} (allowed: {})",
                allowed.join(", ")
            )));
        }
        let field = |key: &str| spec.get(key).filter(|v| !v.is_null());
        let description = field("description")
            .and_then(non_blank)
            .ok_or_else(|| bad("description must be a non-empty string".into()))?;
        let instructions = match (field("prompt"), field("promptFile")) {
            (Some(prompt), None) => prompt
                .as_str()
                .ok_or_else(|| bad("prompt must be a string".into()))?
                .to_owned(),
            (None, Some(file)) => {
                let file = file
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| bad("promptFile must be a non-empty string".into()))?;
                let path = base.join(file);
                let text = fs::read_to_string(&path).map_err(|e| {
                    bad(format!("cannot read promptFile {}: {e}", path.display()))
                })?;
                // Python reads with universal newlines, and the role hash and pin cover the text.
                text.replace("\r\n", "\n").replace('\r', "\n")
            }
            _ => return Err(bad("set exactly one of prompt or promptFile".into())),
        };
        let instructions = instructions.trim();
        if instructions.is_empty() {
            return Err(bad("the instructions are empty".into()));
        }
        if instructions.len() as u64 > max {
            return Err(bad(format!(
                "the instructions are {} bytes, over AGENT_RELAY_MAX_ROLE_PROMPT_BYTES ({max})",
                instructions.len()
            )));
        }
        let delivery = match spec.get("delivery") {
            None => "prepend",
            Some(v) => v
                .as_str()
                .filter(|v| ["prepend", "adapter"].contains(v))
                .ok_or_else(|| bad("delivery must be prepend or adapter".into()))?,
        };
        let header = match field("inputHeader") {
            None => None,
            Some(v) => Some(
                non_blank(v)
                    .ok_or_else(|| bad("inputHeader must be a non-empty string".into()))?,
            ),
        };
        if header.is_some() && delivery == "adapter" {
            return Err(bad("inputHeader needs \"delivery\": \"prepend\", because adapter delivery sends the instructions without touching the input".into()));
        }
        roles.insert(id.clone(), json!({"id":id,"description":description,"instructions":instructions,"delivery":delivery,"inputHeader":header}));
    }
    Ok(roles)
}
/// The fields src/server.py validates beyond how to start a worker. Normalizes them in place.
fn validate_agent_metadata(
    obj: &mut serde_json::Map<String, Value>,
    id: &str,
    kind: &str,
    roles: &serde_json::Map<String, Value>,
) -> Result<(), String> {
    if let Some(timeout) = obj.get("timeoutMs") {
        let timeout = timeout
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("Invalid agent timeout: {id}"))?;
        let cap = positive_env("AGENT_RELAY_MAX_TIMEOUT_MS", "A2A_RELAY_MAX_TIMEOUT_MS", 0);
        if cap > 0 && timeout > cap {
            return Err(format!(
                "agent {id} timeoutMs exceeds A2A_RELAY_MAX_TIMEOUT_MS ({cap})"
            ));
        }
    }
    let env_name = |v: &Value| {
        v.as_str().is_some_and(|s| {
            s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                && s.bytes().next().is_some_and(|c| !c.is_ascii_digit())
        })
    };
    if obj
        .get("inheritEnv")
        .is_some_and(|v| !v.as_array().is_some_and(|a| a.iter().all(env_name)))
    {
        return Err(format!("Invalid inherited environment: {id}"));
    }
    if kind == "http" {
        let url = obj
            .get("url")
            .and_then(Value::as_str)
            .and_then(|u| url::Url::parse(u).ok())
            .filter(|u| matches!(u.scheme(), "http" | "https"))
            .ok_or_else(|| format!("Invalid HTTP agent: {id}"))?;
        let host = url.host_str().unwrap_or("").trim_matches(&['[', ']'][..]);
        let loopback = host == "localhost"
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.to_canonical().is_loopback());
        if url.scheme() == "http" && !loopback {
            return Err(format!(
                "HTTP agent {id} would send prompts in cleartext to a non-loopback host; use https or set \"allowInsecureHttp\": true"
            ));
        }
    }
    if let Some(options) = obj.get("options") {
        if kind == "http" {
            return Err(format!(
                "Invalid options: agent {id}: options need a command or stdio agent"
            ));
        }
        crate::agent_options::check(id, options)?;
    }
    if obj.get("allowInsecureHttp") == Some(&json!(true)) {
        return Err(format!(
            "agent {id}: allowInsecureHttp is not supported by the native relay, which calls only loopback HTTP adapters"
        ));
    }
    for field in ["harness", "provider", "model"] {
        if let Some(value) = obj.get(field) {
            let value = non_blank(value)
                .ok_or_else(|| format!("Invalid {field}: agent {id}: {field} must be a non-blank string"))?
                .to_owned();
            obj.insert(field.into(), json!(value));
        }
    }
    if let Some(tags) = obj.get("tags") {
        let tags = tags.as_array().ok_or_else(|| {
            format!("Invalid tags: agent {id}: tags must be an array of non-blank strings")
        })?;
        let tags = tags
            .iter()
            .enumerate()
            .map(|(i, tag)| {
                non_blank(tag).map(str::to_owned).ok_or_else(|| {
                    format!("Invalid tags: agent {id}: tags[{i}] must be a non-blank string")
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        obj.insert("tags".into(), json!(tags));
    }
    let bad = |problem: String| format!("Invalid roles: agent {id}: {problem}");
    let role = obj.remove("role");
    if role.is_some() && obj.contains_key("roles") {
        return Err(bad("set roles or role, not both".into()));
    }
    let declared = match (role, obj.remove("roles")) {
        (Some(Value::String(role)), _) => vec![role],
        (Some(_), _) => return Err(bad("role must be a string".into())),
        (None, None) => Vec::new(),
        (None, Some(list)) => serde_json::from_value::<Vec<String>>(list)
            .ok()
            .filter(|l| !l.is_empty())
            .ok_or_else(|| bad("roles must be a non-empty array of role ids".into()))?,
    };
    for (i, role) in declared.iter().enumerate() {
        if declared[..i].contains(role) {
            return Err(bad(format!("duplicate role {role}")));
        }
        let Some(spec) = roles.get(role) else {
            let defined: Vec<&str> = roles.keys().map(String::as_str).collect();
            let defined = if defined.is_empty() {
                "none".to_owned()
            } else {
                defined.join(", ")
            };
            return Err(bad(format!(
                "the registry defines no role {role} (defined: {defined})"
            )));
        };
        if spec["delivery"] == "adapter" && kind == "command" {
            return Err(bad(format!("role {role} asks for \"delivery\": \"adapter\", and a command agent receives its input on the command line")));
        }
    }
    // A team participant takes any role its agent declares, or any registry role if it declares none.
    let team_roles: serde_json::Map<String, Value> = roles
        .iter()
        .filter(|(role, _)| declared.is_empty() || declared.contains(role))
        .map(|(role, spec)| (role.clone(), spec.clone()))
        .collect();
    if !team_roles.is_empty() {
        obj.insert("_roles".into(), Value::Object(team_roles));
    }
    if let Some(first) = declared.first() {
        obj.insert("_role".into(), roles[first].clone());
        obj.insert("roles".into(), json!(declared));
    }
    let mut merged = json!({"newTasks":true,"nativeSessions":false,"streaming":false});
    if let Some(caps) = obj.get("capabilities") {
        let caps = caps
            .as_object()
            .filter(|c| c.values().all(Value::is_boolean))
            .ok_or_else(|| format!("Invalid agent capabilities: {id}"))?;
        for (key, value) in caps {
            merged[key] = value.clone();
        }
        if merged["newTasks"] == false
            || merged["nativeSessions"] == true
            || merged["streaming"] == true
        {
            return Err(format!("Unsupported agent capabilities: {id}"));
        }
    }
    obj.insert("capabilities".into(), merged);
    Ok(())
}
fn validate_registry(config: &Value, base: &Path) -> Result<Vec<Value>, String> {
    let mut agents = config
        .get("agents")
        .and_then(Value::as_array)
        .ok_or("config.agents must be an array")?
        .clone();
    if let Some(key) = config
        .as_object()
        .and_then(|o| o.keys().find(|k| !["agents", "roles"].contains(&k.as_str())))
    {
        return Err(format!("unsupported registry field: {key}"));
    }
    let roles = load_roles(config, base)?;
    let mut ids = std::collections::HashSet::new();
    for agent in &mut agents {
        let raw = agent.clone();
        let obj = agent.as_object_mut().ok_or("invalid agent")?;
        // Python reads a null field as an absent one, except for communication, which it refuses.
        obj.retain(|k, v| !v.is_null() || k == "communication");
        if let Some(key) = obj.keys().find(|k| {
            ![
                "id",
                "type",
                "command",
                "args",
                "cwd",
                "allowedRoots",
                "env",
                "inheritEnv",
                "url",
                "delegateTo",
                "inputSeparator",
                "readOnly",
                "sessionResume",
                "communication",
                "name",
                "description",
                "harness",
                "provider",
                "model",
                "tags",
                "role",
                "roles",
                "capabilities",
                "timeoutMs",
                "allowInsecureHttp",
                "options",
            ]
            .contains(&k.as_str())
        }) {
            return Err(format!("unsupported agent field: {key}"));
        }
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| valid_id(s))
            .filter(|id| ids.insert((*id).to_owned()))
            .ok_or_else(|| {
                let id = obj.get("id").and_then(Value::as_str).unwrap_or("None");
                format!("Invalid or duplicate agent: {id}")
            })?
            .to_owned();
        let kind =
            obj.get("type")
                .and_then(Value::as_str)
                .unwrap_or(if obj.contains_key("command") {
                    "command"
                } else {
                    "http"
                });
        if !["command", "stdio", "http"].contains(&kind) {
            return Err("unsupported agent type".into());
        }
        let kind = kind.to_owned();
        let required = if kind == "http" { "url" } else { "command" };
        if obj
            .get(required)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .is_none()
        {
            return Err(match kind.as_str() {
                "http" => format!("Invalid HTTP agent: {id}"),
                _ => format!("Invalid {kind} agent: {id}"),
            });
        }
        if obj.get("allowedRoots").is_some_and(|v| {
            !v.as_array().is_some_and(|a| {
                a.iter().all(|v| {
                    v.as_str().is_some_and(|s| !s.is_empty())
                })
            })
        }) {
            return Err(format!("Invalid allowedRoots: {id}"));
        }
        if let Some(profile) = obj.get("readOnly") {
            let valid = profile.as_object().is_some_and(|p| {
                p.keys()
                    .all(|k| matches!(k.as_str(), "args" | "sandbox" | "inputSeparator"))
                    && p.get("args").is_none_or(|v| {
                        v.as_array().is_some_and(|a| a.iter().all(Value::is_string))
                    })
                    && p.get("sandbox").is_none_or(Value::is_boolean)
                    && p.get("inputSeparator").is_none_or(|v| {
                        kind == "command" && v.as_str().is_some_and(|s| !s.is_empty())
                    })
                    && (p
                        .get("args")
                        .and_then(Value::as_array)
                        .is_some_and(|a| !a.is_empty())
                        || p.get("sandbox") == Some(&json!(true)))
            });
            if kind == "http" || !valid {
                return Err("invalid readOnly profile".into());
            }
        }
        if let Some(profile) = obj.get("sessionResume") {
            let valid = profile.as_object().is_some_and(|p| {
                p.keys()
                    .all(|k| matches!(k.as_str(), "enabled" | "canSteer"))
                    && p.get("enabled").is_some_and(Value::is_boolean)
                    && p.get("canSteer").is_none_or(Value::is_boolean)
                    && !(p.get("enabled") == Some(&json!(false))
                        && p.get("canSteer") == Some(&json!(true)))
            });
            if !valid {
                return Err("invalid sessionResume profile".into());
            }
        }
        for (key, error) in [
            ("args", format!("Invalid {kind} agent: {id}")),
            ("delegateTo", format!("Invalid delegateTo: {id}")),
        ] {
            if obj
                .get(key)
                .is_some_and(|v| !v.as_array().is_some_and(|a| a.iter().all(Value::is_string)))
            {
                return Err(error);
            }
        }
        if obj.get("cwd").is_some_and(|v| !v.is_string()) {
            return Err(format!("Invalid agent cwd: {id}"));
        }
        if obj.get("env").is_some_and(|v| {
            !v.as_object()
                .is_some_and(|o| o.values().all(Value::is_string))
        }) {
            return Err(format!("Invalid agent env: {id}"));
        }
        validate_agent_metadata(obj, &id, &kind, &roles)?;
        obj.insert("type".into(), json!(kind.clone()));
        let communication = match obj.get("communication") {
            None => if kind == "http" { "none" } else { "poll" }.to_string(),
            Some(Value::String(value)) if ["push", "poll", "none"].contains(&value.as_str()) => {
                value.clone()
            }
            _ => return Err("invalid communication".into()),
        };
        if kind == "http" && communication != "none" {
            return Err("http agent communication must be none".into());
        }
        obj.insert("communication".into(), json!(communication));
        if obj.get("inputSeparator").is_some_and(|v| !v.is_string()) {
            return Err(format!("Invalid inputSeparator: {id}"));
        }
        if kind != "http" {
            let entry = crate::doorway_pin::python_entry(&raw, obj, &roles);
            obj.insert("_pinEntry".into(), entry);
        }
    }
    Ok(agents)
}
type RouteResult = (u16, Value);

struct TeamContext<'a> {
    engine: &'a Arc<crate::engine::Engine>,
    team_registry: &'a Arc<Vec<Value>>,
    team_state: &'a Arc<PathBuf>,
    team_auth: &'a Arc<std::sync::Mutex<crate::team_auth::TeamAuth>>,
}

const ORDINARY_HTTP_WORKERS: usize = 8;
// Bounded hand-off between the dispatcher and the ordinary pool. When it
// is full the dispatcher stops accepting classification work and the
// listen backlog applies backpressure; the queue can never grow past
// this. Watch requests never enter it.
const ORDINARY_QUEUE_CAPACITY: usize = 64;
const SSE_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
// POST /v1/tasks bodies are read by a small fixed pool of
// submission-reader threads fed by a bounded queue, never by the sole
// dispatcher. The dispatcher hands off with try_send: beyond
// SUBMISSION_READERS readers + SUBMISSION_QUEUE_CAPACITY queued jobs
// a submission gets a prompt 503 instead of queueing unboundedly or
// blocking unrelated requests behind a slow-drip client.
const SUBMISSION_READERS: usize = 4;
const SUBMISSION_QUEUE_CAPACITY: usize = 12;
const DEFAULT_BODY_READ_TIMEOUT_MS: u64 = 5000;
// When a submission is rejected or times out with body bytes unread,
// dropping its tiny_http Request drains the remaining Content-Length
// from the socket (EqualReader::drop). That drain must not block:
// `abandon_unread_body` shuts the read side down first so the drain
// sees EOF at once (an idle read timeout alone would still let a
// one-byte-at-a-time drip feed the drain indefinitely). The short
// timeout is a backstop for the drain read during the drop.
const BODY_DRAIN_TIMEOUT: Duration = Duration::from_millis(10);

#[derive(Clone, Copy)]
struct StreamConfig {
    global: usize,
    per_recipient: usize,
    heartbeat: Duration,
    max_age: Duration,
    poll: Duration,
    // Test seam only: when set, cancellation establishment always fails
    // so the rejection path runs end to end. Fail-closed (503 stream),
    // never a weaker production path.
    force_cancel_missing: bool,
}

fn stream_config() -> StreamConfig {
    let number = |name: &str, default: u64, min: u64, max: u64| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(default)
            .clamp(min, max)
    };
    let global = number("AGENT_RELAY_STREAM_MAX_GLOBAL", 16, 1, 256) as usize;
    let per = number("AGENT_RELAY_STREAM_MAX_PER_RECIPIENT", 4, 1, 64) as usize;
    StreamConfig {
        global,
        per_recipient: per.min(global),
        heartbeat: Duration::from_millis(number(
            "AGENT_RELAY_STREAM_HEARTBEAT_MS",
            5000,
            100,
            60000,
        )),
        max_age: Duration::from_millis(number(
            "AGENT_RELAY_STREAM_MAX_AGE_MS",
            300000,
            100,
            3600000,
        )),
        poll: Duration::from_millis(number("AGENT_RELAY_STREAM_POLL_MS", 100, 10, 1000)),
        force_cancel_missing: std::env::var("AGENT_RELAY_STREAM_FORCE_CANCEL_MISSING").as_deref()
            == Ok("1"),
    }
}

type StreamCounts = Arc<Mutex<HashMap<String, usize>>>;

struct StreamPermit {
    counts: StreamCounts,
    delegator: String,
}

impl Drop for StreamPermit {
    fn drop(&mut self) {
        if let Ok(mut counts) = self.counts.lock() {
            match counts.get_mut(&self.delegator) {
                Some(n) if *n > 1 => *n -= 1,
                _ => {
                    counts.remove(&self.delegator);
                }
            }
        }
    }
}

fn acquire_stream(
    counts: &StreamCounts,
    delegator: &str,
    config: StreamConfig,
) -> Option<StreamPermit> {
    let mut guard = counts.lock().ok()?;
    if guard.values().sum::<usize>() >= config.global
        || guard.get(delegator).copied().unwrap_or(0) >= config.per_recipient
    {
        return None;
    }
    *guard.entry(delegator.to_owned()).or_insert(0) += 1;
    Some(StreamPermit {
        counts: counts.clone(),
        delegator: delegator.to_owned(),
    })
}

struct OutcomeStream {
    engine: Arc<crate::engine::Engine>,
    token: String,
    owner: String,
    delegator: String,
    after: Option<i64>,
    started: Instant,
    last_send: Instant,
    config: StreamConfig,
    _permit: StreamPermit,
}

impl OutcomeStream {
    fn authorized(&self) -> bool {
        if self.token == self.owner {
            self.delegator == "owner"
        } else {
            self.engine.delegator_for_token(&self.token).as_deref() == Some(self.delegator.as_str())
        }
    }
}

fn write_frame(writer: &mut dyn Write, chunked: bool, frame: &[u8]) -> std::io::Result<()> {
    if frame.len() > 8192 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    if chunked {
        write!(writer, "{:x}\r\n", frame.len())?;
        writer.write_all(frame)?;
        writer.write_all(b"\r\n")?;
    } else {
        writer.write_all(frame)?;
    }
    writer.flush()
}

type FrameSender = mpsc::Sender<(Vec<u8>, mpsc::Sender<bool>)>;

// tiny_http 0.12 gives no handle to the underlying socket (`into_writer`
// returns an opaque `Box<dyn Write>`), so a writer thread blocked in a
// socket write to a client that has stopped reading cannot be timed out
// or interrupted through that API. Locate the live socket instead: scan
// this process's fds and match getpeername() against the request's
// remote address (unique per connection), then dup the fd. The dup
// shares the socket, so setting SO_SNDTIMEO on it bounds every actual
// write at the I/O boundary, and shutdown() on it wakes a blocked
// writer immediately. Returns None off Unix or when no fd matches; the
// caller must reject the stream in that case (see prepare_stream_cancel)
// rather than accept a writer that cannot be woken or timed out.
#[cfg(unix)]
fn socket_peer_addr(fd: libc::c_int) -> Option<std::net::SocketAddr> {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    let rc = unsafe {
        libc::getpeername(
            fd,
            &mut storage as *mut libc::sockaddr_storage as *mut libc::sockaddr,
            &mut len,
        )
    };
    if rc != 0 {
        return None;
    }
    match storage.ss_family as libc::c_int {
        libc::AF_INET => {
            let addr = unsafe { &*(&storage as *const _ as *const libc::sockaddr_in) };
            Some(SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::from(u32::from_be(addr.sin_addr.s_addr)),
                u16::from_be(addr.sin_port),
            )))
        }
        libc::AF_INET6 => {
            let addr = unsafe { &*(&storage as *const _ as *const libc::sockaddr_in6) };
            Some(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(addr.sin6_addr.s6_addr),
                u16::from_be(addr.sin6_port),
                addr.sin6_flowinfo,
                addr.sin6_scope_id,
            )))
        }
        _ => None,
    }
}

#[cfg(unix)]
fn stream_socket_dup(remote: &std::net::SocketAddr) -> Option<std::net::TcpStream> {
    use std::os::unix::io::FromRawFd;
    for dir in ["/proc/self/fd", "/dev/fd"] {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(fd) = entry.file_name().to_string_lossy().parse::<libc::c_int>() else {
                continue;
            };
            if socket_peer_addr(fd).as_ref() == Some(remote) {
                let dup_fd = unsafe { libc::dup(fd) };
                if dup_fd >= 0 {
                    return Some(unsafe { std::net::TcpStream::from_raw_fd(dup_fd) });
                }
                return None;
            }
        }
        return None;
    }
    None
}

#[cfg(not(unix))]
fn stream_socket_dup(_remote: &std::net::SocketAddr) -> Option<std::net::TcpStream> {
    None
}

// Establish the cancellation handle every accepted stream must carry:
// a dup of the client socket with SO_SNDTIMEO set on the shared socket.
// Without it a writer blocked on a stalled client can be neither woken
// (shutdown) nor timed out at the write boundary, so FrameWriter's join
// would be unbounded and the stream permit held forever. Callers reject
// the stream on Err before taking a permit or spawning a writer.
fn prepare_stream_cancel(
    remote: Option<&std::net::SocketAddr>,
    force_cancel_missing: bool,
) -> Result<std::net::TcpStream, String> {
    if force_cancel_missing {
        return Err("stream cancellation socket unavailable (forced)".to_owned());
    }
    let socket = remote
        .and_then(stream_socket_dup)
        .ok_or_else(|| "stream cancellation socket unavailable".to_owned())?;
    socket
        .set_write_timeout(Some(SSE_WRITE_TIMEOUT))
        .map_err(|e| format!("stream write timeout setup failed: {e}"))?;
    Ok(socket)
}

struct FrameWriter {
    tx: Option<FrameSender>,
    // Non-optional by construction (prepare_stream_cancel): every writer
    // can be shut down and its writes are SO_SNDTIMEO-bounded, so the
    // join in close() cannot block indefinitely on a stalled client.
    cancel: std::net::TcpStream,
    join: Option<std::thread::JoinHandle<()>>,
}

impl FrameWriter {
    fn send(&self, started: Instant, max_age: Duration, frame: &[u8]) -> bool {
        let Some(tx) = &self.tx else {
            return false;
        };
        let Some(remaining) = max_age.checked_sub(started.elapsed()) else {
            return false;
        };
        if remaining.is_zero() {
            return false;
        }
        let (ack_tx, ack_rx) = mpsc::channel();
        if tx.send((frame.to_owned(), ack_tx)).is_err() {
            return false;
        }
        matches!(
            ack_rx.recv_timeout(remaining.min(SSE_WRITE_TIMEOUT)),
            Ok(true)
        )
    }

    // Close the channel so the writer writes its terminating chunk (only on
    // a graceful end), optionally shut the socket down to wake a writer
    // blocked on a stalled client, then join it. Bounded: dropping tx ends
    // the writer's recv, shutdown wakes a blocked write, and SO_SNDTIMEO
    // (set by prepare_stream_cancel on the shared socket) bounds any
    // remaining write, including the terminating chunk on a graceful end.
    // Nothing that owns the socket or a thread outlives this call.
    fn close(&mut self, graceful: bool) {
        if let Some(tx) = self.tx.take() {
            drop(tx);
        }
        if !graceful {
            let _ = self.cancel.shutdown(std::net::Shutdown::Both);
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for FrameWriter {
    fn drop(&mut self) {
        self.close(false);
    }
}

fn spawn_frame_writer(
    writer: Box<dyn Write + Send>,
    chunked: bool,
    cancel: std::net::TcpStream,
) -> FrameWriter {
    let (frame_tx, frame_rx) = mpsc::channel::<(Vec<u8>, mpsc::Sender<bool>)>();
    let join = std::thread::spawn(move || {
        let mut writer = writer;
        while let Ok((frame, ack)) = frame_rx.recv() {
            let ok = write_frame(&mut writer, chunked, &frame).is_ok();
            let _ = ack.send(ok);
            if !ok {
                break;
            }
        }
        if chunked {
            let _ = writer.write_all(b"0\r\n\r\n");
            let _ = writer.flush();
        }
    });
    FrameWriter {
        tx: Some(frame_tx),
        cancel,
        join: Some(join),
    }
}

fn run_outcome_stream(
    writer: Box<dyn Write + Send>,
    chunked: bool,
    cancel: std::net::TcpStream,
    mut stream: OutcomeStream,
) {
    let mut frames = spawn_frame_writer(writer, chunked, cancel);
    // A failed send means the writer is blocked or gone; close ungracefully
    // so its socket is shut down and the thread joined before the permit
    // (held by `stream`) drops on return.
    let mut failed = false;
    while stream.started.elapsed() < stream.config.max_age {
        match stream
            .engine
            .stream_outcomes(&stream.delegator, 1, stream.after)
        {
            Ok(mut rows) if !rows.is_empty() => {
                if !stream.authorized() {
                    break;
                }
                let (seq, cursor, value) = rows.remove(0);
                let frame = format!("id: {cursor}\nevent: outcome\ndata: {value}\n\n");
                stream.after = Some(seq);
                stream.last_send = Instant::now();
                if !frames.send(stream.started, stream.config.max_age, frame.as_bytes()) {
                    failed = true;
                    break;
                }
            }
            Ok(_) => {
                if stream.last_send.elapsed() >= stream.config.heartbeat {
                    if !stream.authorized() {
                        break;
                    }
                    stream.last_send = Instant::now();
                    if !frames.send(stream.started, stream.config.max_age, b": heartbeat\n\n") {
                        failed = true;
                        break;
                    }
                } else {
                    std::thread::sleep(stream.config.poll);
                }
            }
            Err(e) => {
                eprintln!("relay: outcome stream unavailable: {e}");
                break;
            }
        }
    }
    // Join the writer (shutting its socket down first on failure) before
    // `stream` and its permit drop, so admission accounting never runs
    // ahead of the threads and sockets actually in use.
    frames.close(!failed);
}

fn respond_stream_json(req: tiny_http::Request, status: u16, body: Value) {
    let response = Response::from_string(body.to_string())
        .with_status_code(StatusCode(status))
        .with_header(tiny_http::Header::from_bytes("Content-Type", "application/json").unwrap());
    let _ = req.respond(response);
}

#[allow(clippy::too_many_arguments)]
fn handle_outcome_stream(
    req: tiny_http::Request,
    method: &str,
    query_empty: bool,
    last_event_id: Option<String>,
    last_event_id_count: usize,
    body_length: Option<usize>,
    auth: String,
    engine: Arc<crate::engine::Engine>,
    owner: Arc<String>,
    counts: StreamCounts,
    config: StreamConfig,
) {
    let delegator = if auth == owner.as_str() {
        Some("owner".to_owned())
    } else {
        engine.delegator_for_token(&auth)
    };
    let Some(delegator) = delegator else {
        respond_stream_json(req, 401, json!({"error":"unauthorized"}));
        return;
    };
    if method != "GET" {
        respond_stream_json(req, 405, json!({"error":"method_not_allowed"}));
        return;
    }
    if !query_empty || last_event_id_count > 1 || body_length.is_some_and(|n| n > 0) {
        respond_stream_json(req, 400, json!({"error":"invalid_request"}));
        return;
    }
    let after = match last_event_id {
        None => None,
        Some(cursor) => match engine.decode_outcome_cursor(&delegator, cursor.trim()) {
            Ok(seq) => Some(seq.saturating_sub(1)),
            Err(_) => {
                respond_stream_json(req, 400, json!({"error":"invalid_cursor"}));
                return;
            }
        },
    };
    // Establish cancellation BEFORE taking a stream permit, writing 200
    // headers, or spawning a writer. A stream whose cleanup cannot be
    // bounded (no socket dup, e.g. non-Unix, or SO_SNDTIMEO setup failed)
    // is rejected with 503 and consumes no permit: accepting it would let
    // a permanently blocked writer hang FrameWriter's join and hold the
    // permit forever.
    let remote = req.remote_addr().copied();
    let cancel = match prepare_stream_cancel(remote.as_ref(), config.force_cancel_missing) {
        Ok(socket) => socket,
        Err(e) => {
            eprintln!("relay: outcome stream rejected: {e}");
            respond_stream_json(
                req,
                503,
                json!({
                    "error": "stream_unavailable",
                    "message": "stream cancellation could not be established"
                }),
            );
            return;
        }
    };
    let Some(permit) = acquire_stream(&counts, &delegator, config) else {
        respond_stream_json(req, 429, json!({"error":"stream_limit"}));
        return;
    };
    let chunked = (req.http_version().0, req.http_version().1) >= (1, 1);
    let version = if chunked { "HTTP/1.1" } else { "HTTP/1.0" };
    let mut writer = req.into_writer();
    // SO_SNDTIMEO was set on the shared socket above, so even this header
    // write is bounded at the I/O boundary.
    let headers = format!(
        "{version} 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n{}\r\n",
        if chunked {
            "Transfer-Encoding: chunked\r\n"
        } else {
            ""
        }
    );
    if writer.write_all(headers.as_bytes()).is_err() || writer.flush().is_err() {
        return;
    }
    let now = Instant::now();
    std::thread::spawn(move || {
        run_outcome_stream(
            writer,
            chunked,
            cancel,
            OutcomeStream {
                engine,
                token: auth,
                owner: (*owner).clone(),
                delegator,
                after,
                started: now,
                last_send: now,
                config,
                _permit: permit,
            },
        );
    });
}

fn route_api(
    method: &str,
    path: &str,
    query: &BTreeMap<String, String>,
    body: Value,
    auth: Option<&str>,
    is_owner: bool,
    context: &TeamContext<'_>,
) -> RouteResult {
    let TeamContext {
        engine, team_auth, ..
    } = *context;
    if path == "/v1/admin/reload" {
        if !is_owner {
            // As Python answers: a live worker is known and refused, anyone else is not known.
            return if auth.and_then(|token| engine.delegator_for_token(token)).is_some() {
                (403, json!({"error":"forbidden"}))
            } else {
                (401, json!({"error":"unauthorized"}))
            };
        }
        if method != "POST" {
            return (405, json!({"error":"method_not_allowed"}));
        }
        return match reload_registry(engine) {
            Ok((count, registry)) => {
                (200, json!({"ok":true,"agents":count,"registry":registry}))
            }
            // Nothing was swapped, so the registry in use keeps serving.
            Err(message) => (400, json!({"error":"configuration_error","message":message})),
        };
    }
    if path == "/v1/admin/update/state" {
        if !is_owner {
            return (403, json!({"error":"forbidden"}));
        }
        let barrier = match method {
            "GET" => engine.update_gate.lock().barrier.clone(),
            "POST" => engine.update_gate.refresh(),
            _ => return (405, json!({"error":"method_not_allowed"})),
        };
        if method == "POST" && barrier.is_none() {
            let drain_engine = (*engine).clone();
            std::thread::spawn(move || { drain_engine.drain_intake(); });
        }
        return (
            200,
            json!({"admissionClosed":barrier.is_some(),"barrier":barrier}),
        );
    }
    if path == "/v1/admin/update/idle" {
        if !is_owner {
            return (403, json!({"error":"forbidden"}));
        }
        if method != "GET" {
            return (405, json!({"error":"method_not_allowed"}));
        }
        // Read-only probe: counts only, never acquires the drain hold, so
        // admission stays open while an updater waits for idle.
        let live = crate::workflows::live_guard();
        let workflows = live.len();
        let (active, queued) = engine.drain_counts();
        drop(live);
        let (durable_queued, _ambiguous) = engine.durable_counts();
        let held = engine.update_gate.lock().drain.is_held();
        return (
            200,
            crate::update_drain::idle_view(
                crate::revision::commit(),
                active,
                queued,
                workflows,
                durable_queued,
                held,
            ),
        );
    }
    if path == "/v1/admin/update/drain" {
        if !is_owner {
            return (403, json!({"error":"forbidden"}));
        }
        if !["GET", "POST", "DELETE"].contains(&method) {
            return (405, json!({"error":"method_not_allowed"}));
        }
        let mut guard = engine.update_gate.lock();
        // Keep the live-workflow guard through the task snapshot: a finishing
        // workflow cannot disappear while it may still submit a child.
        let live = crate::workflows::live_guard();
        let workflows = live.len();
        let (active, queued) = engine.drain_counts();
        drop(live);
        let result = guard.drain.route(
            method,
            query,
            &body,
            crate::revision::commit(),
            active,
            queued,
            workflows,
        );
        drop(guard);
        if method == "DELETE" {
            let drain_engine = (*engine).clone();
            std::thread::spawn(move || { drain_engine.drain_intake(); });
        }
        return result;
    }
    let creates_work = method == "POST"
        && is_owner
        && ((path == "/v1/workflows"
            || (path.starts_with("/v1/workflows/") && path.ends_with("/resume")))
            || (path == "/v1/teams"
                || (path.starts_with("/v1/teams/")
                    && (path.ends_with("/dispatch") || path.ends_with("/resume") || path.ends_with("/recovery")))));
    let _admission = if creates_work {
        let guard = engine.update_gate.lock();
        if let Some(refusal) = crate::update_gate::Gate::refusal(&guard) {
            return refusal;
        }
        Some(guard)
    } else {
        None
    };
    if let Some(action) = path
        .strip_prefix("/v1/inbox/")
        .filter(|a| ["peek", "claim", "ack", "release"].contains(a))
    {
        if !is_owner {
            (403, json!({"error":"forbidden"}))
        } else if method != "POST" {
            (405, json!({"error":"method_not_allowed"}))
        } else {
            crate::delivery::route(action, &body)
        }
    } else if path == "/v1/history/conversations" {
        if !is_owner {
            (403, json!({"error":"forbidden"}))
        } else if method != "GET" {
            (405, json!({"error":"method_not_allowed"}))
        } else {
            match crate::conversations::query(query) {
                Ok(v) => (200, v),
                Err(e) => (400, json!({"error":e})),
            }
        }
    } else if path == "/v1/delegation/proposals" || path == "/v1/delegation/history" {
        if !is_owner {
            (403, json!({"error":"forbidden"}))
        } else if (path.ends_with("proposals") && method != "POST")
            || (path.ends_with("history") && method != "GET")
        {
            (405, json!({"error":"method_not_allowed"}))
        } else if path.ends_with("proposals")
            && !body.as_object().is_some_and(|o| {
                o.keys().all(|k| {
                    ["changes", "reason", "workspace", "sessionId", "taskId"].contains(&k.as_str())
                }) && o
                    .get("changes")
                    .and_then(Value::as_object)
                    .is_some_and(|c| !c.is_empty())
                    && o.get("reason")
                        .and_then(Value::as_str)
                        .is_some_and(|r| !r.trim().is_empty())
            })
        {
            (400, json!({"error":"invalid_request"}))
        } else {
            let action = if path.ends_with("proposals") {
                "propose"
            } else {
                "history"
            };
            match crate::preferences::execute(action, &body) {
                Ok(v) => (if action == "propose" { 201 } else { 200 }, v),
                Err(e) => (400, json!({"error":"invalid_request","message":e})),
            }
        }
    } else if path == "/v1/history/tasks" || path == "/v1/history/usage" {
        if !is_owner {
            (403, json!({"error":"forbidden"}))
        } else if method != "GET" {
            (405, json!({"error":"method_not_allowed"}))
        } else {
            match crate::ledger::query(path.rsplit('/').next().unwrap(), query) {
                Ok(v) => (200, v),
                Err(e) => (400, json!({"error":e})),
            }
        }
    } else if path == "/v1/alerts" {
        if method != "GET" {
            (405, json!({"error":"method_not_allowed"}))
        } else if !query.is_empty() {
            (400, json!({"error":"invalid_request"}))
        } else {
            let delegator = if is_owner {
                Some("owner".to_owned())
            } else {
                auth.and_then(|token| engine.delegator_for_token(token))
            };
            match delegator {
                Some(delegator) => {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs_f64())
                        .unwrap_or(0.0);
                    match engine.alerts(&delegator, now) {
                        Ok(alerts) => (200, alerts),
                        Err(e) => (500, json!({"error":"alerts_unavailable","message":e})),
                    }
                }
                None => (401, json!({"error":"unauthorized"})),
            }
        }
    } else if path == "/v1/outcomes" || path == "/v1/outcomes/pending" || path == "/v1/outcomes/ack"
    {
        let delegator = if is_owner {
            Some("owner".to_owned())
        } else {
            auth.and_then(|token| engine.delegator_for_token(token))
        };
        if path == "/v1/outcomes" {
            if method != "GET" {
                (405, json!({"error":"method_not_allowed"}))
            } else if !query.is_empty() {
                (400, json!({"error":"invalid_request"}))
            } else {
                match delegator {
                    Some(delegator) => match engine.outcomes(&delegator) {
                        Ok(outcomes) => (200, json!({"outcomes": outcomes})),
                        Err(e) => (500, json!({"error":"outcomes_unavailable","message":e})),
                    },
                    None => (401, json!({"error":"unauthorized"})),
                }
            }
        } else if path == "/v1/outcomes/pending" {
            if method != "GET" {
                (405, json!({"error":"method_not_allowed"}))
            } else {
                match delegator {
                    None => (401, json!({"error":"unauthorized"})),
                    Some(delegator) => {
                        let limit: Option<usize> = match query.get("limit") {
                            None => Some(50),
                            Some(value) => value
                                .parse::<usize>()
                                .ok()
                                .filter(|n| (1..=100).contains(n)),
                        };
                        match limit {
                            Some(limit) if query.keys().all(|k| k == "limit" || k == "cursor") => {
                                let after = match query.get("cursor") {
                                    None => Ok(None),
                                    Some(cursor) => {
                                        engine.decode_outcome_cursor(&delegator, cursor).map(Some)
                                    }
                                };
                                match after {
                                    Err(_) => (400, json!({"error":"invalid_cursor"})),
                                    Ok(after) => {
                                        match engine.pending_outcomes(&delegator, limit, after) {
                                            Ok((outcomes, next_cursor)) => (
                                                200,
                                                json!({"outcomes": outcomes, "nextCursor": next_cursor}),
                                            ),
                                            Err(e) => (
                                                500,
                                                json!({"error":"outcomes_unavailable","message":e}),
                                            ),
                                        }
                                    }
                                }
                            }
                            _ => (400, json!({"error":"invalid_request"})),
                        }
                    }
                }
            }
        } else if method != "POST" {
            (405, json!({"error":"method_not_allowed"}))
        } else {
            match delegator {
                None => (401, json!({"error":"unauthorized"})),
                Some(delegator) => {
                    let event_id = body.as_object().and_then(|object| {
                        (object.len() == 1)
                            .then(|| object.get("eventId"))
                            .flatten()
                            .and_then(Value::as_str)
                            .filter(|id| !id.is_empty() && id.len() <= 512)
                    });
                    match event_id {
                        None => (400, json!({"error":"invalid_request"})),
                        Some(event_id) => match engine.acknowledge_outcome(&delegator, event_id) {
                            Ok(true) => (
                                200,
                                json!({"ok":true,"eventId":event_id,"acknowledged":true}),
                            ),
                            Ok(false) => (404, json!({"error":"not_found"})),
                            Err(e) => (500, json!({"error":"outcomes_unavailable","message":e})),
                        },
                    }
                }
            }
        }
    } else if path == "/v1/events"
        || path == "/v1/events/ack"
        || path == "/v1/subscriptions"
        || path.starts_with("/v1/subscriptions/")
    {
        crate::events::route(method, path, query, &body, auth, is_owner, engine)
    } else if path == "/v1/peers" || path.starts_with("/v1/peers/") {
        crate::peers::route_owner(method, path, &body, is_owner)
    } else if path == "/v1/remote/tasks" || path.starts_with("/v1/remote/tasks/") {
        crate::remote_tasks::route_owner(method, path, &body, is_owner)
    } else if path == "/v1/workspace" || path == "/v1/events/inbox" {
        crate::workspace::route(method, path, query, is_owner)
    } else if path == "/v1/output-references" || path.starts_with("/v1/output-references/") {
        route_output_references(method, path, query, &body, auth, is_owner, engine)
    } else if path == "/v1/teams" || path.starts_with("/v1/teams/") {
        let mut result = route_teams(method, path, query, &body, auth, is_owner, context);
        if result.0 == 200 || result.0 == 201 {
            if let Some(team) = result.1.get_mut("team") {
                crate::team_create::describe(team, context.team_registry);
            }
        }
        result
    } else if path == "/v1/sessions" || path.starts_with("/v1/sessions/") {
        if !is_owner {
            (403, json!({"error":"forbidden"}))
        } else if path == "/v1/sessions/continuations"
            || path.ends_with("/continuations/resolve")
        {
            crate::session_continuation::route(
                method,
                path,
                query,
                &body,
                &engine.task_snapshot(),
                context.team_registry.as_slice(),
                context.team_state.as_path(),
            )
        } else if path.contains("/harness-bindings")
            || path.ends_with("/capability")
            || path.contains("/resume-consent")
            || path.ends_with("/resume-once")
            || path.contains("/steering-opt-in")
            || path.ends_with("/steer")
        {
            if path.contains("/resume-consent")
                || path.ends_with("/resume-once")
                || path.contains("/steering-opt-in")
                || path.ends_with("/steer")
            {
                crate::session_resume::route(
                    engine,
                    method,
                    path,
                    query,
                    &body,
                    context.team_registry.as_slice(),
                    context.team_state.as_path(),
                )
            } else {
                crate::session_capability::route(
                    method,
                    path,
                    query,
                    &body,
                    &engine.task_snapshot(),
                    context.team_registry.as_slice(),
                    context.team_state.as_path(),
                )
            }
        } else {
            crate::sessions::route(method, path, query, &body, &engine.task_snapshot())
        }
    } else if path == "/v1/pressure" || path == "/v1/pressure/kill" {
        if !is_owner {
            (403, json!({"error":"forbidden"}))
        } else if path == "/v1/pressure" {
            if method == "GET" {
                (200, crate::pressure::snapshot())
            } else {
                (405, json!({"error":"method_not_allowed"}))
            }
        } else if method == "POST" {
            let reading = crate::pressure::snapshot();
            let detail = reading["reasons"]
                .as_array()
                .map(|reasons| {
                    reasons
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .filter(|text| !text.is_empty())
                .map(|text| format!(" ({text})"))
                .unwrap_or_default();
            let reason = format!(
                "device_pressure: stopped on request while the verdict was {}{detail}",
                reading["verdict"].as_str().unwrap_or("ok")
            );
            let killed = crate::workflows::kill_all(&reason);
            (200, json!({"killed": killed, "reason": reason, "pressure": reading}))
        } else {
            (405, json!({"error":"method_not_allowed"}))
        }
    } else if path == "/v1/workflows" || path.starts_with("/v1/workflows/") {
        if !is_owner {
            (403, json!({"error":"forbidden"}))
        } else {
            crate::workflows::route(engine, method, path, query, &body)
        }
    } else if !is_owner
        && auth.is_some_and(|token| team_auth.lock().unwrap().authenticate(token).is_some())
    {
        (403, json!({"error":"forbidden"}))
    } else {
        engine.route(
            method,
            path,
            query,
            body,
            if is_owner { None } else { auth },
        )
    }
}

fn output_error(e: String) -> RouteResult {
    let code = if e.starts_with("forbidden") {
        403
    } else if e.starts_with("not_found") {
        404
    } else if e.starts_with("conflict") {
        409
    } else if e.starts_with("expired") {
        410
    } else if e.starts_with("quota_exceeded") {
        413
    } else if e.starts_with("invalid_request") {
        400
    } else {
        500
    };
    (code, json!({"error": e.split(':').next().unwrap_or("store_error")}))
}

/// #871 reference API. Creating a reference is owner-only; reading checks the
/// authenticated principal against the reference scope server-side. An object
/// or reference ID alone never grants access. See rust/relay/README.md.
fn route_output_references(
    method: &str,
    path: &str,
    query: &BTreeMap<String, String>,
    body: &Value,
    auth: Option<&str>,
    is_owner: bool,
    engine: &Arc<crate::engine::Engine>,
) -> RouteResult {
    let store = engine.output_store();
    if path == "/v1/output-references" {
        if method != "POST" {
            return (405, json!({"error":"method_not_allowed"}));
        }
        if !is_owner {
            return (403, json!({"error":"forbidden"}));
        }
        let obj = match body.as_object() {
            Some(o) if o.keys().all(|k| ["objectId", "taskId", "attemptId", "scopeKind", "scopeId", "retention", "retentionKind", "ttlSeconds"].contains(&k.as_str())) => o,
            _ => return (400, json!({"error":"invalid_request"})),
        };
        // Optional per-reference retention (#872): {retention:{kind,ttlSeconds}}
        // or top-level retentionKind+ttlSeconds. Absent = store default
        // (persistent: ttl_seconds 86400 from completion; transient: transient).
        let retention = {
            let parsed = if let Some(ret) = obj.get("retention") {
                let kind = ret.get("kind").and_then(Value::as_str);
                let ttl = ret.get("ttlSeconds").and_then(Value::as_u64);
                match kind {
                    Some(k) => Some(crate::output_store::Retention::parse(k, ttl)),
                    None => Some(Err("invalid_request: retention.kind required".into())),
                }
            } else if let Some(k) = obj.get("retentionKind").and_then(Value::as_str) {
                Some(crate::output_store::Retention::parse(k, obj.get("ttlSeconds").and_then(Value::as_u64)))
            } else {
                None
            };
            match parsed {
                Some(Err(e)) => return output_error(e),
                Some(Ok(r)) => Some(r),
                None => None,
            }
        };
        let (Some(kind), Some(scope_id)) = (obj.get("scopeKind").and_then(Value::as_str), obj.get("scopeId").and_then(Value::as_str)) else {
            return (400, json!({"error":"invalid_request"}));
        };
        let object_id = if let Some(id) = obj.get("objectId").and_then(Value::as_str) {
            id.to_owned()
        } else if let (Some(task), Some(attempt)) = (obj.get("taskId").and_then(Value::as_str), obj.get("attemptId").and_then(Value::as_str)) {
            match store.get_by_task_attempt(task, attempt) {
                Ok(Some(m)) => m.object_id,
                Ok(None) => return (404, json!({"error":"not_found"})),
                Err(e) => return output_error(e),
            }
        } else {
            return (400, json!({"error":"invalid_request"}));
        };
        let created = match retention {
            Some(ret) => store.create_reference_for(&object_id, kind, scope_id, ret, &crate::output_store::Principal::owner()),
            None => store.create_reference(&object_id, kind, scope_id, "owner"),
        };
        return match created {
            Ok(r) => match store.resolve(&r.ref_id, &crate::output_store::Principal::owner()) {
                Ok((r, m)) => (201, r.to_json(&m)),
                Err(e) => output_error(e),
            },
            Err(e) => output_error(e),
        };
    }
    // Owner-only retention administration (#872): cleanup sweep and
    // per-reference pin/unpin/extend/remove. Workers and delegators are
    // rejected by the store itself; these routes additionally require owner
    // auth so the refusal is identical for every caller.
    if path == "/v1/output-references/cleanup" {
        if method != "POST" {
            return (405, json!({"error":"method_not_allowed"}));
        }
        if !is_owner {
            return (403, json!({"error":"forbidden"}));
        }
        return match store.cleanup() {
            Ok(rep) => (200, rep.to_json()),
            Err(e) => output_error(e),
        };
    }
    if let Some(rest) = path.strip_prefix("/v1/output-references/") {
        let mut parts = rest.split('/');
        let (head, tail) = (parts.next().unwrap_or(""), parts.next());
        if !head.is_empty() && tail.is_none() && method == "DELETE" {
            if !is_owner {
                return (403, json!({"error":"forbidden"}));
            }
            return match store.remove_reference(head, &crate::output_store::Principal::owner()) {
                Ok(()) => (200, json!({"removed":true,"refId":head})),
                Err(e) => output_error(e),
            };
        }
        if !head.is_empty() && matches!(tail, Some("pin" | "unpin" | "extend")) && method == "POST" {
            if !is_owner {
                return (403, json!({"error":"forbidden"}));
            }
            let owner = crate::output_store::Principal::owner();
            let ttl = body.get("ttlSeconds").and_then(Value::as_u64);
            let result = match tail.unwrap() {
                "pin" => store.pin_reference(head, &owner),
                "unpin" => store.unpin_reference(head, &owner, ttl),
                _ => match ttl {
                    Some(s) => store.extend_reference(head, &owner, s),
                    None => return (400, json!({"error":"invalid_request"})),
                },
            };
            return match result {
                Ok(r) => match store.resolve(&r.ref_id, &owner) {
                    Ok((r, m)) => (200, r.to_json(&m)),
                    Err(e) => output_error(e),
                },
                Err(e) => output_error(e),
            };
        }
    }
    // Principals re-derived per request: owner, delegator of the caller's
    // task, task/<own>, worker/<own>, team worker/<participant>.
    let mut principals: Vec<crate::output_store::Principal> = Vec::new();
    if is_owner {
        principals.push(crate::output_store::Principal::owner());
    } else if let Some(token) = auth {
        if let Some((_, participant)) = engine.team_scope(token) {
            if let Ok(pr) = crate::output_store::Principal::new("worker", &participant) {
                principals.push(pr);
            }
        }
        if let Some(task_id) = engine.delegator_for_token(token) {
            for kind in ["task", "worker"] {
                if let Ok(pr) = crate::output_store::Principal::new(kind, &task_id) {
                    principals.push(pr);
                }
            }
            if let Some(d) = engine.task_delegator_for_token(token) {
                if let Ok(pr) = crate::output_store::Principal::new("delegator", &d) {
                    principals.push(pr);
                }
            }
        }
    }
    serve_output_get(&store, method, path, query, &principals)
}

fn serve_output_get(
    store: &crate::output_store::OutputStore,
    method: &str,
    path: &str,
    query: &BTreeMap<String, String>,
    principals: &[crate::output_store::Principal],
) -> RouteResult {
    let rest = path.strip_prefix("/v1/output-references/").unwrap_or("");
    let (ref_id, inspect_only) = if let Some(id) = rest.strip_suffix("/metadata") {
        (id, true)
    } else if let Some(id) = rest.strip_suffix("/inspect") {
        (id, true)
    } else {
        (rest, false)
    };
    if method != "GET" || ref_id.is_empty() || ref_id.contains('/') {
        return (405, json!({"error":"method_not_allowed"}));
    }
    if principals.is_empty() {
        return (401, json!({"error":"unauthorized"}));
    }
    let parse_q = |k: &str| -> Result<Option<u64>, RouteResult> {
        match query.get(k) {
            None => Ok(None),
            Some(v) if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) => v
                .parse::<u64>()
                .map(Some)
                .map_err(|_| (400, json!({"error":"invalid_request"}))),
            Some(_) => Err((400, json!({"error":"invalid_request"}))),
        }
    };
    let (offset, limit) = match (parse_q("offset"), parse_q("limit")) {
        (Ok(o), Ok(l)) => (o.unwrap_or(0), l.unwrap_or(crate::output_store::DEFAULT_PAGE as u64)),
        (Err(e), _) | (_, Err(e)) => return e,
    };
    if inspect_only {
        let mut last_err: Option<String> = None;
        for pr in principals {
            match store.inspect(ref_id, pr) {
                Ok((r, m)) => return (200, r.to_json(&m)),
                Err(e) => { if !e.starts_with("forbidden") { return output_error(e); } last_err = Some(e); }
            }
        }
        let _ = last_err;
        return (403, json!({"error":"forbidden"}));
    }
    for pr in principals {
        match store.read_page(ref_id, pr, offset, limit as usize) {
            Ok(page) => {
                let mut v = page.to_json();
                if page.offset == 0 && page.eof {
                    v["content"] = json!(String::from_utf8_lossy(&page.bytes));
                }
                return (200, v);
            }
            Err(e) => {
                if !e.starts_with("forbidden") {
                    return output_error(e);
                }
            }
        }
    }
    (403, json!({"error":"forbidden"}))
}

fn route_teams(
    method: &str,
    path: &str,
    query: &BTreeMap<String, String>,
    body: &Value,
    auth: Option<&str>,
    is_owner: bool,
    context: &TeamContext<'_>,
) -> RouteResult {
    let TeamContext {
        engine,
        team_registry,
        team_state,
        team_auth,
    } = *context;
    if !is_owner {
        return route_team_participant(method, path, query, body, auth, context);
    }
    if let Some(id) = path.strip_prefix("/v1/teams/").and_then(|p| p.strip_suffix("/handoff/decision")).filter(|id| !id.is_empty() && !id.contains('/')) {
        if method == "POST" {
            let _guard = team_auth.lock().unwrap();
            crate::team_handoff::decide(engine, team_state, team_registry, id, body)
        } else { (405, json!({"error":"method_not_allowed"})) }
    } else if let Some(id) = path.strip_prefix("/v1/teams/").and_then(|p| p.strip_suffix("/handoff")).filter(|id| !id.is_empty() && !id.contains('/')) {
        match method {
            "POST" => {
                let _guard = team_auth.lock().unwrap();
                crate::team_handoff::request(engine, team_state, team_registry, id, body)
            }
            "GET" => crate::team_handoff::list(team_state, id),
            _ => (405, json!({"error":"method_not_allowed"})),
        }
    } else if let Some(_id) = path
        .strip_prefix("/v1/teams/")
        .and_then(|p| p.strip_suffix("/recovery"))
        .filter(|id| !id.is_empty() && !id.contains('/'))
    {
        if method == "POST" {
            let _guard = team_auth.lock().unwrap();
            crate::team_recovery::route(method, path, body, team_registry, team_state, engine)
        } else if method == "GET" {
            crate::team_recovery::route(method, path, body, team_registry, team_state, engine)
        } else {
            (405, json!({"error":"method_not_allowed"}))
        }
    } else if let Some(id) = path
        .strip_prefix("/v1/teams/")
        .and_then(|p| p.strip_suffix("/resume"))
        .filter(|id| !id.is_empty() && !id.contains('/'))
    {
        if method == "POST" {
            let _guard = team_auth.lock().unwrap();
            crate::team_resume::resume(engine, team_state, team_registry, id, body)
        } else {
            (405, json!({"error":"method_not_allowed"}))
        }
    } else if let Some(id) = path
        .strip_prefix("/v1/teams/")
        .and_then(|p| p.strip_suffix("/checkpoints"))
        .filter(|id| !id.is_empty() && !id.contains('/'))
    {
        match method {
            "GET" => crate::team_checkpoint::list_checkpoints(
                team_state,
                id,
                query.get("assignmentId").map(String::as_str),
                query.get("trigger").map(String::as_str),
                query.get("limit").and_then(|v| v.parse().ok()).unwrap_or(100),
            ).map(|v| (200, v)).unwrap_or_else(|e| e),
            "POST" => crate::team_checkpoint::capture_route(team_state, id, body),
            _ => (405, json!({"error":"method_not_allowed"})),
        }
    } else if let Some(id) = path
        .strip_prefix("/v1/teams/")
        .and_then(|p| p.strip_suffix("/checkpoint"))
        .filter(|id| !id.is_empty() && !id.contains('/'))
    {
        if method == "POST" {
            crate::team_checkpoint::inspect(team_state, team_registry, id, body)
        } else {
            (405, json!({"error":"method_not_allowed"}))
        }
    } else if let Some(id) = path
        .strip_prefix("/v1/teams/")
        .and_then(|p| p.strip_suffix("/dispatch"))
        .filter(|id| !id.is_empty() && !id.contains('/'))
    {
        if method == "POST" {
            let _guard = team_auth.lock().unwrap();
            crate::team_dispatch::dispatch(engine, team_state, team_registry, id, body)
        } else {
            (405, json!({"error":"method_not_allowed"}))
        }
    } else if let Some(id) = path
        .strip_prefix("/v1/teams/")
        .and_then(|p| p.strip_suffix("/credentials"))
        .filter(|id| !id.is_empty() && !id.contains('/'))
    {
        if method == "POST" {
            team_auth.lock().unwrap().mint(id, body, team_state)
        } else {
            (405, json!({"error":"method_not_allowed"}))
        }
    } else if let Some(id) = path
        .strip_prefix("/v1/teams/")
        .and_then(|p| p.strip_suffix("/lead/cancel"))
        .filter(|id| !id.is_empty() && !id.contains('/'))
    {
        if method != "POST" {
            return (405, json!({"error":"method_not_allowed"}));
        }
        // Serialize with team dispatch and participant authentication. Capture
        // only active attempts before the transition makes them terminal.
        let mut auth = team_auth.lock().unwrap();
        let task_ids = (|| -> Result<Vec<String>, String> {
            let db = crate::team_db::open_read(team_state.join("teams.sqlite3"))
                .map_err(|e| e.to_string())?;
            let mut stmt = db.prepare("SELECT task_id FROM attempts WHERE run_id=? AND superseded_at IS NULL AND status IN ('preparing','queued','running','submission_unknown') AND task_id IS NOT NULL")
                .map_err(|e| e.to_string())?;
            let rows = stmt.query_map([id], |r| r.get(0)).map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
        })();
        let task_ids = match task_ids {
            Ok(ids) => ids,
            Err(_) => return (500, json!({"error":"internal_error","message":"Could not identify active team tasks"})),
        };
        let mut result = crate::teams::owner_route(method, path, query, body, team_registry, team_state);
        if result.0 == 200 {
            auth.revoke(id);
            engine.revoke_team(id);
            let mut failed = 0;
            for task_id in &task_ids {
                let (code, _) = engine.route("POST", &format!("/v1/tasks/{task_id}/cancel"), &BTreeMap::new(), json!({}), None);
                if code != 200 { failed += 1; }
            }
            result.1["cancellationRequests"] = json!({"attempted":task_ids.len(),"failed":failed,"stopConfirmed":false});
        }
        result
    } else if let Some(id) = path
        .strip_prefix("/v1/teams/")
        .and_then(|p| p.strip_suffix("/lead/replace"))
        .filter(|id| !id.is_empty() && !id.contains('/'))
    {
        if method == "POST" {
            let mut auth = team_auth.lock().unwrap();
            let result =
                crate::teams::owner_route(method, path, query, body, team_registry, team_state);
            if result.0 == 200 {
                if let Some(previous) = result.1["lead"]["previousLead"].as_str() {
                    auth.revoke_participant(id, previous);
                }
            }
            result
        } else {
            (405, json!({"error":"method_not_allowed"}))
        }
    } else if let Some(id) = path
        .strip_prefix("/v1/teams/")
        .and_then(|p| p.strip_suffix("/close"))
        .filter(|id| !id.is_empty() && !id.contains('/'))
    {
        let mut auth = team_auth.lock().unwrap();
        let result =
            crate::teams::owner_route(method, path, query, body, team_registry, team_state);
        if method == "POST" && result.0 == 200 {
            auth.revoke(id);
            engine.revoke_team(id);
        }
        result
    } else {
        let result = crate::teams::owner_route(method, path, query, body, team_registry, team_state);
        if method == "POST" && path.ends_with("/messages") && result.0 == 200 {
            let run = path
                .trim_start_matches("/v1/teams/")
                .split('/')
                .next()
                .unwrap_or("");
            attach_wake(
                engine,
                team_state,
                team_registry,
                run,
                body.get("recipientId").and_then(Value::as_str),
                true,
                result,
            )
        } else {
            result
        }
    }
}

fn attach_wake(
    engine: &Arc<crate::engine::Engine>,
    state: &Path,
    registry: &[Value],
    run: &str,
    recipient: Option<&str>,
    owner: bool,
    mut result: RouteResult,
) -> RouteResult {
    let mut wake = crate::team_wake::wake(engine, state, registry, run, recipient);
    if !owner {
        for item in &mut wake {
            if let Some(map) = item.as_object_mut() {
                map.remove("attempt");
            }
        }
    }
    if let Some(map) = result.1.as_object_mut() {
        map.insert("wake".into(), json!(wake));
    }
    result
}

fn lead_handoff_response(status: u16, result: &Value) -> Value {
    let mut safe = serde_json::Map::new();
    let fields: &[&str] = if status < 300 {
        &["requestId", "state", "assignmentId", "attemptId", "agentId", "checkpointId", "successorId", "duplicate", "checkpoint", "warning"]
    } else {
        &["error"]
    };
    for field in fields {
        if let Some(value) = result.get(*field) {
            safe.insert((*field).into(), value.clone());
        }
    }
    Value::Object(safe)
}

fn route_team_participant(
    method: &str,
    path: &str,
    query: &BTreeMap<String, String>,
    body: &Value,
    auth: Option<&str>,
    context: &TeamContext<'_>,
) -> RouteResult {
    let TeamContext {
        engine,
        team_state,
        team_auth,
        ..
    } = *context;
    let guard = team_auth.lock().unwrap();
    match auth.and_then(|token| {
        guard
            .authenticate(token)
            .or_else(|| engine.team_scope(token))
    }) {
        Some((run, participant))
            if (method == "POST" && path == format!("/v1/teams/{run}/handoff"))
                || (method == "GET" && path == format!("/v1/teams/{run}/checkpoints")) =>
        {
            let is_lead = crate::team_db::open_read(team_state.join("teams.sqlite3"))
                .ok().and_then(|db| {
                    let has_state: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='e9_lead_state')", [], |r| r.get(0)).ok()?;
                    let sql = if has_state {
                        "SELECT COALESCE(s.lead,r.lead) FROM runs r LEFT JOIN e9_lead_state s ON s.run_id=r.id WHERE r.id=? AND r.closed=0 AND COALESCE(s.status,'active')='active'"
                    } else { "SELECT lead FROM runs WHERE id=? AND closed=0" };
                    db.query_row(sql, [&run], |r| r.get::<_, String>(0)).ok()
                }).is_some_and(|lead| lead == participant);
            if !is_lead { return (403, json!({"error":"forbidden"})); }
            if method == "POST" {
                let (status, result) = crate::team_handoff::request(engine, team_state, context.team_registry, &run, body);
                (status, lead_handoff_response(status, &result))
            } else {
                crate::team_checkpoint::list_checkpoints(team_state, &run,
                    query.get("assignmentId").map(String::as_str),
                    query.get("trigger").map(String::as_str),
                    query.get("limit").and_then(|v| v.parse().ok()).unwrap_or(100))
                    .map(|v| (200, json!({"restorableSnapshots":v["restorableSnapshots"], "latestRestorableSnapshot":v["latestRestorableSnapshot"]}))).unwrap_or_else(|e| e)
            }
        }
        Some((run, participant)) if method == "GET" && path == format!("/v1/teams/{run}") => {
            guard.view(&run, &participant, team_state)
        }
        Some((run, participant))
            if (method == "GET"
                && (path == format!("/v1/teams/{run}/inbox")
                    || path == format!("/v1/teams/{run}/requests")))
                || (method == "POST"
                    && (path == format!("/v1/teams/{run}/messages")
                        || path == format!("/v1/teams/{run}/ack"))) =>
        {
            let result =
                crate::team_messages::route_as(method, path, query, body, team_state, &participant);
            if method == "POST" && path.ends_with("/messages") && result.0 == 200 {
                attach_wake(
                    engine,
                    team_state,
                    context.team_registry,
                    &run,
                    body.get("recipientId").and_then(Value::as_str),
                    false,
                    result,
                )
            } else {
                result
            }
        }
        Some((run, participant))
            if method == "POST"
                && ["disconnect", "fail", "reconnect"].iter().any(|a| {
                    path == format!("/v1/teams/{run}/lead/{a}")
                }) =>
        {
            let action = path.rsplit('/').next().unwrap_or("");
            drop(guard);
            crate::team_lead_loss::transition_at(
                team_state,
                &run,
                action,
                body,
                &participant,
                false,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs_f64(),
            )
        }
        _ => (403, json!({"error":"forbidden"})),
    }
}

// One accepted request handed from the dispatcher to a worker pool.
// `pre_body` is set only for POST /v1/tasks, whose body a
// submission-reader thread read (bounded by the body limit) to
// classify a body `waitMs` before any worker was occupied.
struct HttpJob {
    req: tiny_http::Request,
    pre_body: Option<Vec<u8>>,
}

// One POST /v1/tasks request handed from the dispatcher to the
// submission-reader pool. `deadline` is absolute, set at handoff, so
// queue wait counts against the body-read deadline.
struct SubmissionJob {
    req: tiny_http::Request,
    deadline: Instant,
}

enum BodyReadError {
    Timeout,
    TooLarge,
    Io,
}

// Read a submission body to EOF, the body limit, or the absolute
// deadline, whichever comes first. The deadline is enforced at the
// socket boundary: SO_RCVTIMEO is set on a dup of the request socket
// (read-only use of `stream_socket_dup`) and re-armed to the remaining
// time before every read, so a client that drips one byte at a time
// cannot extend the deadline and a silent client cannot hold a reader
// past it. The socket timeout is cleared again before returning so
// the shared socket is left as found for the response. Off Unix (no
// dup) the deadline is still checked between reads.
fn read_submission_body(
    req: &mut tiny_http::Request,
    max: u64,
    deadline: Instant,
) -> Result<Vec<u8>, BodyReadError> {
    let socket = req.remote_addr().and_then(|addr| stream_socket_dup(addr));
    let result = (|| {
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
                .ok_or(BodyReadError::Timeout)?;
            if let Some(socket) = &socket {
                let _ = socket.set_read_timeout(Some(remaining));
            }
            match req.as_reader().read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    bytes.extend_from_slice(&chunk[..n]);
                    if bytes.len() as u64 > max {
                        return Err(BodyReadError::TooLarge);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Err(BodyReadError::Timeout);
                }
                Err(_) => return Err(BodyReadError::Io),
            }
        }
        Ok(bytes)
    })();
    if let Some(socket) = &socket {
        // A fully consumed body leaves nothing for EqualReader's drop
        // to drain, so restore the socket. Anything else keeps a
        // short drain timeout; the error paths also shut the read
        // side down via `abandon_unread_body` before responding.
        let fully_read = matches!(req.body_length(), Some(n) if result.as_ref().map(|b| b.len() == n).unwrap_or(false));
        let _ = socket.set_read_timeout(if fully_read {
            None
        } else {
            Some(BODY_DRAIN_TIMEOUT)
        });
    }
    result
}

// Make dropping `req` after an error response non-blocking: shut the
// read side of a dup of its socket down so EqualReader's drain-on-drop
// sees EOF immediately instead of reading (and waiting on) whatever
// body bytes a slow client has not sent yet. Writes are unaffected,
// so the error response is still delivered. Read-only use of
// `stream_socket_dup`; the helper itself is unchanged.
fn abandon_unread_body(req: &tiny_http::Request) {
    if let Some(socket) = req.remote_addr().and_then(|addr| stream_socket_dup(addr)) {
        let _ = socket.set_read_timeout(Some(BODY_DRAIN_TIMEOUT));
        let _ = socket.shutdown(std::net::Shutdown::Read);
    }
}

// Server-side cap on simultaneously admitted blocking waits. The permit
// is held for the whole handler run and released on drop, including
// when the client disconnects and the response write fails.
struct WatchPermit {
    active: Arc<AtomicUsize>,
}

impl Drop for WatchPermit {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
}

fn try_acquire_watch(active: &Arc<AtomicUsize>) -> Option<WatchPermit> {
    let mut current = active.load(Ordering::SeqCst);
    loop {
        if current >= crate::task_resources::MAX_WATCHES {
            return None;
        }
        match active.compare_exchange_weak(
            current,
            current + 1,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => return Some(WatchPermit { active: active.clone() }),
            Err(observed) => current = observed,
        }
    }
}

fn valid_wait_ms(value: Option<&String>) -> bool {
    value
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|n| (1..=crate::engine::max_wait_ms()).contains(&n))
}

// Blocking-wait forms, recognized from the request line alone. POST
// /v1/tasks carries its wait in the body and is classified by the
// dispatcher after reading that body. Invalid wait values return 400
// immediately in the handlers, so they stay ordinary and keep the
// existing error semantics. The outcome stream holds its worker for
// the life of the stream, so it is blocking too.
fn is_blocking_request(
    method: &str,
    path: &str,
    query: &BTreeMap<String, String>,
) -> bool {
    if path == "/v1/outcomes/stream" {
        return true;
    }
    if method != "GET" {
        return false;
    }
    if path.starts_with("/v1/tasks/") {
        return valid_wait_ms(query.get("waitMs"));
    }
    if path.starts_with("/v1/workflows/") {
        // `/wait` blocks on a default wait even without a waitMs parameter.
        return path.ends_with("/wait")
            || query
                .get("waitMs")
                .is_some_and(|v| v.parse::<u64>().is_ok_and(|n| n > 0));
    }
    false
}

fn body_wait_is_blocking(bytes: &[u8]) -> bool {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .and_then(|body| body.get("waitMs").and_then(Value::as_u64))
        .is_some_and(|n| (1..=crate::engine::max_wait_ms()).contains(&n))
}

/// The team board page, answered as src/server.py answers it: no credential is needed, the
/// page asks for one itself, and only these exact paths name a file.
fn respond_board(req: tiny_http::Request, method: &str, path: &str) {
    let asset = match path {
        "/board/" | "/board/index.html" => Some((
            "text/html; charset=utf-8",
            include_str!("../../../src/team_board/index.html"),
        )),
        "/board/board.css" => Some((
            "text/css; charset=utf-8",
            include_str!("../../../src/team_board/board.css"),
        )),
        "/board/board.js" => Some((
            "text/javascript; charset=utf-8",
            include_str!("../../../src/team_board/board.js"),
        )),
        _ => None,
    };
    let (status, header, body) = match asset {
        _ if method != "GET" => return respond_json(req, 405, json!({"error":"method_not_allowed"})),
        _ if path == "/board" => (301, ("Location", "/board/"), ""),
        Some((mime, body)) => (200, ("Content-Type", mime), body),
        None => return respond_json(req, 404, json!({"error":"not_found"})),
    };
    let response = Response::from_data(body.as_bytes())
        .with_status_code(StatusCode(status))
        .with_header(tiny_http::Header::from_bytes(header.0, header.1).unwrap())
        .with_header(tiny_http::Header::from_bytes("Cache-Control", "no-store").unwrap());
    let _ = req.respond(response);
}

fn respond_json(req: tiny_http::Request, status: u16, body: Value) {
    let response = Response::from_string(body.to_string())
        .with_status_code(StatusCode(status))
        .with_header(tiny_http::Header::from_bytes("Content-Type", "application/json").unwrap());
    let _ = req.respond(response);
}

/// The named registry, else the user's, else the one in the checkout, as src/server.py picks.
pub(crate) fn registry_path() -> Result<PathBuf, String> {
    if let Some(named) =
        crate::client::env_first(&["AGENT_RELAY_AGENTS_FILE", "A2A_AGENTS_FILE"])
    {
        return Ok(named.into());
    }
    let user = home()?.join(".config/agent-relay/agents.json");
    if user.exists() {
        return Ok(user);
    }
    let executable = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| format!("registry: {e}"))?;
    let repo = crate::client::checkout(&executable)
        .map(|dir| dir.join("config/agents.json"))
        .filter(|path| path.exists())
        .ok_or_else(|| {
            format!(
                "registry not found: create {} with an \"agents\" list (see config/agents.example.json), or set AGENT_RELAY_AGENTS_FILE",
                user.display()
            )
        })?;
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        eprintln!(
            "warning: user registry not found at {}; falling back to {}",
            user.display(),
            repo.display()
        )
    });
    Ok(repo)
}

/// The owner's registry, checked and resolved, and the file it came from.
pub(crate) fn load_registry() -> Result<(Vec<Value>, PathBuf), String> {
    let registry = registry_path()?;
    let text = fs::read(&registry).map_err(|e| format!("registry: {e}"))?;
    let config: Value = serde_json::from_slice(&text).map_err(|e| e.to_string())?;
    let base = registry.parent().filter(|p| !p.as_os_str().is_empty());
    let mut agents = validate_registry(&config, base.unwrap_or(Path::new(".")))?;
    crate::agent_options::order(&mut agents, &text)?;
    Ok((agents, registry))
}

/// Where the SIGHUP handler writes to wake the reload thread. A handler may not lock or allocate.
static RELOAD_PIPE: AtomicI32 = AtomicI32::new(-1);
extern "C" fn request_reload(_: libc::c_int) {
    unsafe { libc::write(RELOAD_PIPE.load(Ordering::SeqCst), [0u8].as_ptr().cast(), 1) };
}
/// Swaps in the registry file's agents; on an error nothing changes.
fn reload_registry(engine: &crate::engine::Engine) -> Result<(usize, PathBuf), String> {
    let (agents, registry) = load_registry()?;
    let count = agents.len();
    engine.set_agents(agents);
    Ok((count, registry))
}

pub fn run() -> Result<(), String> {
    // Before the port opens: unhandled, SIGHUP ends the daemon.
    let (mut reloads, wake) = std::io::pipe().map_err(|e| e.to_string())?;
    RELOAD_PIPE.store(wake.into_raw_fd(), Ordering::SeqCst);
    let handler = request_reload as extern "C" fn(libc::c_int) as libc::sighandler_t;
    unsafe { libc::signal(libc::SIGHUP, handler) };
    let host = env("AGENT_RELAY_HOST", "A2A_RELAY_HOST").unwrap_or("127.0.0.1".into());
    if host != "127.0.0.1" && host != "localhost" && host != "::1" {
        return Err("native server requires loopback host".into());
    }
    let port: u16 = crate::client::relay_port()
        .parse()
        .map_err(|_| "invalid port")?;
    let max: u64 = env("AGENT_RELAY_MAX_BODY_BYTES", "A2A_RELAY_MAX_BODY_BYTES")
        .unwrap_or("1048576".into())
        .parse()
        .map_err(|_| "invalid body limit")?;
    if max == 0 || port == 0 {
        return Err("invalid server limit".into());
    }
    let body_timeout = Duration::from_millis(
        env("AGENT_RELAY_BODY_READ_TIMEOUT_MS", "A2A_RELAY_BODY_READ_TIMEOUT_MS")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(DEFAULT_BODY_READ_TIMEOUT_MS)
            .clamp(100, 60000),
    );
    let (agents, _) = load_registry()?;
    crate::preferences::resolved(None, None, None)?;
    crate::pressure::validate_settings()?;
    crate::engine::max_wait_setting()?;
    crate::client::create_token_file()?;
    let owner = Arc::new(crate::client::token()?);
    let state = env("AGENT_RELAY_STATE_DIR", "A2A_RELAY_STATE_DIR")
        .map(PathBuf::from)
        .unwrap_or(home()?.join(".local/state/agent-relay-native"));
    if env("AGENT_RELAY_STATE_DIR", "A2A_RELAY_STATE_DIR").is_none() {
        std::env::set_var("AGENT_RELAY_STATE_DIR", &state);
    }
    // Clients take `localhost` as 127.0.0.1, as src/server.py binds it.
    let address = if host == "localhost" { "127.0.0.1" } else { &host };
    let server = Arc::new(Server::http((address, port)).map_err(|e| e.to_string())?);
    fs::create_dir_all(&state).map_err(|e| e.to_string())?;
    let team_state = Arc::new(state.clone());
    let team_auth = Arc::new(std::sync::Mutex::new(crate::team_auth::TeamAuth::default()));
    let journal = crate::journal::Journal::open(&state)?;
    drop(crate::events::store().map_err(|e| format!("event store: {e}"))?);
    crate::peers::ensure_device(&state)?;
    drop(crate::peers::store().map_err(|e| format!("peer store: {e}"))?);
    drop(crate::peer_delivery::store().map_err(|e| format!("peer delivery: {e}"))?);
    drop(crate::remote_tasks::store().map_err(|e| format!("remote tasks: {e}"))?);
    crate::peer_delivery::start();
    crate::session_resume::recover(&state).map_err(|e| format!("session resume ledger: {e}"))?;
    crate::team_recovery::recover(&state)?;
    if let Err(e) = crate::team_lead_loss::reconcile(&state) {
        eprintln!("relay: lead-loss reconciliation failed: {e}");
    }
    let engine = crate::engine::Engine::new(agents, journal, &state)?;
    let team_registry = engine.agents();
    // Periodic structured checkpoints (#880): heartbeat/wake independent,
    // no model turns. Tick uses the real clock; tests call capture_due
    // with an explicit fake `now`.
    let _checkpoint_thread =
        crate::team_checkpoint::spawn_periodic(state.clone(), (*team_registry).clone());
    let reload_engine = engine.clone();
    std::thread::spawn(move || {
        while reloads.read_exact(&mut [0]).is_ok() {
            match reload_registry(&reload_engine) {
                Ok((count, registry)) => eprintln!(
                    "Reloaded registry from {} ({count} agents)",
                    registry.display()
                ),
                Err(message) => eprintln!("Configuration error: {message}"),
            }
        }
    });
    engine.update_gate.refresh();
    let origins = Arc::new(
        env("AGENT_RELAY_ALLOWED_ORIGINS", "A2A_RELAY_ALLOWED_ORIGINS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>(),
    );
    for origin in origins.iter() {
        let parsed = url::Url::parse(origin).map_err(|_| "invalid allowed origin")?;
        if !matches!(parsed.scheme(), "http" | "https")
            || parsed.host_str().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.path() != "/"
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || origin.contains('*')
        {
            return Err("invalid allowed origin".into());
        }
    }
    {
        let guard = engine.update_gate.lock();
        if crate::update_gate::Gate::refusal(&guard).is_none() {
            if let Err(e) = crate::team_recovery::auto_resume(&engine, &team_state, &team_registry)
            {
                eprintln!("relay: automatic team recovery failed: {e}");
            }
            if let Err(e) = crate::team_lead_loss::reconcile(team_state.as_path()) {
                eprintln!("relay: lead-loss reconciliation after recovery failed: {e}");
            }
            drop(guard);
            let drain_engine = engine.clone();
            std::thread::spawn(move || { drain_engine.drain_intake(); });
        }
    }
    crate::release_notices::start_scheduled_checks();
    let stream_counts: StreamCounts = Arc::new(Mutex::new(HashMap::new()));
    let stream_cfg = stream_config();
    crate::team_wake::reconcile(engine.clone(), team_state.clone());
    crate::pressure::start_guard();
    let mut workers = Vec::new();
    // One dispatcher thread owns recv() and classification, so a blocking
    // request can never occupy an ordinary worker: ordinary requests go
    // to a reserved ordinary pool, and blocking waits (waitMs long polls
    // and the outcome stream) are admitted server-side up to
    // MAX_WATCHES on a dedicated watch pool. Above that cap the
    // dispatcher rejects promptly with 503 instead of queueing.
    let (ordinary_tx, ordinary_rx) = mpsc::sync_channel(ORDINARY_QUEUE_CAPACITY);
    let (watch_tx, watch_rx) =
        mpsc::sync_channel::<(HttpJob, Option<WatchPermit>)>(crate::task_resources::MAX_WATCHES);
    let (submission_tx, submission_rx) =
        mpsc::sync_channel::<SubmissionJob>(SUBMISSION_QUEUE_CAPACITY);
    let submission_rx = Arc::new(Mutex::new(submission_rx));
    let ordinary_rx = Arc::new(Mutex::new(ordinary_rx));
    let watch_rx = Arc::new(Mutex::new(watch_rx));
    let watch_active = Arc::new(AtomicUsize::new(0));
    for index in 0..(ORDINARY_HTTP_WORKERS + crate::task_resources::MAX_WATCHES) {
        let receiver = if index < ORDINARY_HTTP_WORKERS {
            ordinary_rx.clone()
        } else {
            watch_rx.clone()
        };
        let engine = engine.clone();
        let owner = owner.clone();
        let origins = origins.clone();
        let team_state = team_state.clone();
        let team_auth = team_auth.clone();
        let stream_counts = stream_counts.clone();
        workers.push(std::thread::spawn(move || {
            // Lock only to receive: the guard must drop before handling,
            // or one worker would serialize the whole pool.
            while let Ok((job, _permit)) = {
                let receiver = receiver.lock().unwrap();
                receiver.recv()
            } {
                let HttpJob { mut req, pre_body } = job;
                let header = |name: &'static str| {
                    req.headers()
                        .iter()
                        .find(|h| h.field.equiv(name))
                        .map(|h| h.value.as_str().to_owned())
                };
                let host = header("Host").unwrap_or_default().to_ascii_lowercase();
                let unique_headers = ["Host", "Origin", "Authorization"]
                    .iter()
                    .all(|name| req.headers().iter().filter(|h| h.field.equiv(name)).count() <= 1);
                let valid_host = [
                    format!("localhost:{port}"),
                    format!("127.0.0.1:{port}"),
                    format!("[::1]:{port}"),
                ]
                .contains(&host);
                let origin_ok = header("Origin")
                    .map(|o| origins.contains(&o))
                    .unwrap_or(true);
                let auth = header("Authorization")
                    .and_then(|a| a.strip_prefix("Bearer ").map(str::to_owned));
                let is_owner = auth.as_deref() == Some(owner.as_str());
                let url = req.url().to_owned();
                let (path, raw_query) = url.split_once('?').unwrap_or((&url, ""));
                let pairs: Vec<(String, String)> =
                    url::form_urlencoded::parse(raw_query.as_bytes())
                        .into_owned()
                        .collect();
                let mut query: BTreeMap<String, String> = pairs.iter().cloned().collect();
                // /v1/agents is the one route where a repeated name has a meaning.
                let unique_query = pairs.len() == query.len()
                    || (path == "/v1/agents" && pairs.iter().all(|p| p.0 == "tag"));
                // Every ?tag= filters, and the map keeps only one value per name.
                if let Some(tags) = query.get_mut("tag") {
                    let all = pairs.iter().filter(|p| p.0 == "tag").map(|p| p.1.as_str());
                    *tags = all.collect::<Vec<_>>().join("\n");
                }
                let method = req.method().as_str().to_owned();
                if unique_headers
                    && valid_host
                    && origin_ok
                    && (path == "/board" || path.starts_with("/board/"))
                {
                    respond_board(req, &method, path);
                    continue;
                }
                if path == "/v1/outcomes/stream"
                    && unique_headers
                    && unique_query
                    && valid_host
                    && origin_ok
                    && auth.is_some()
                {
                    let last_event_id = header("Last-Event-ID");
                    let last_event_id_count = req
                        .headers()
                        .iter()
                        .filter(|h| h.field.equiv("Last-Event-ID"))
                        .count();
                    let body_length = req.body_length();
                    handle_outcome_stream(
                        req,
                        &method,
                        pairs.is_empty(),
                        last_event_id,
                        last_event_id_count,
                        body_length,
                        auth.clone().unwrap_or_default(),
                        engine.clone(),
                        owner.clone(),
                        stream_counts.clone(),
                        stream_cfg,
                    );
                    continue;
                }
                let (status, body) =
                    if !unique_headers || !unique_query || !valid_host || !origin_ok {
                        (403, json!({"error":"forbidden"}))
                    } else if path == "/healthz" && method == "GET" {
                        (
                            200,
                            json!({"ok":true,"revision":{"commit":crate::revision::commit()},"schema":crate::release_schema::CURRENT_DATA_SCHEMA,"limits":engine.limits(max, max_role_prompt())}),
                        )
                    } else if !path.starts_with("/v1/") {
                        (404, json!({"error":"not_found"}))
                    } else if path.starts_with("/v1/peer/") {
                        let peer_auth = header("Authorization");
                        let mut bytes = Vec::new();
                        let read_ok = req.as_reader().take(max + 1).read_to_end(&mut bytes).is_ok();
                        if !read_ok || bytes.len() as u64 > max {
                            (413, json!({"error":"body_too_large"}))
                        } else {
                            let raw = String::from_utf8_lossy(&bytes);
                            let body = if bytes.is_empty() { json!({}) } else { serde_json::from_slice(&bytes).unwrap_or(json!({})) };
                            crate::peers::route_peer(&method, path, &body, peer_auth.as_deref(), &raw, &engine)
                        }
                    } else if auth.is_none() {
                        (401, json!({"error":"unauthorized"}))
                    } else if req.body_length().map(|n| n as u64 > max).unwrap_or(false) {
                        (413, json!({"error":"body_too_large"}))
                    } else {
                        let mut bytes = Vec::new();
                        let read_ok = if let Some(pre) = pre_body {
                            bytes = pre;
                            true
                        } else {
                            req.as_reader().take(max + 1).read_to_end(&mut bytes).is_ok()
                        };
                        if !read_ok || bytes.len() as u64 > max {
                            (413, json!({"error":"body_too_large"}))
                        } else {
                            let body = if bytes.is_empty() {
                                Ok(json!({}))
                            } else {
                                serde_json::from_slice::<Value>(&bytes)
                            };
                            match body {
                                Err(_) => (400, json!({"error":"invalid_json"})),
                                Ok(body) => route_api(
                                    &method,
                                    path,
                                    &query,
                                    body,
                                    auth.as_deref(),
                                    is_owner,
                                    &TeamContext {
                                        engine: &engine,
                                        team_registry: &engine.agents(),
                                        team_state: &team_state,
                                        team_auth: &team_auth,
                                    },
                                ),
                            }
                        }
                    };
                let response = Response::from_string(body.to_string())
                    .with_status_code(StatusCode(status))
                    .with_header(
                        tiny_http::Header::from_bytes("Content-Type", "application/json").unwrap(),
                    );
                let _ = req.respond(response);
            }
        }));
    }
    // Submission readers: read POST /v1/tasks bodies off the
    // dispatcher under the absolute body deadline, then route exactly
    // as the dispatcher used to: a watch permit is acquired only
    // here, when a blocking submission is actually admitted, and
    // ordinary submissions go to the ordinary pool. A full bounded
    // queue never blocks a reader pool slot on the dispatcher side;
    // the dispatcher rejects with 503 instead (see below).
    for _ in 0..SUBMISSION_READERS {
        let receiver = submission_rx.clone();
        let ordinary_tx = ordinary_tx.clone();
        let watch_tx = watch_tx.clone();
        let watch_active = watch_active.clone();
        workers.push(std::thread::spawn(move || {
            while let Ok(job) = {
                let receiver = receiver.lock().unwrap();
                receiver.recv()
            } {
                let SubmissionJob { mut req, deadline } = job;
                match read_submission_body(&mut req, max, deadline) {
                    Err(BodyReadError::Timeout) => {
                        abandon_unread_body(&req);
                        respond_json(
                            req,
                            408,
                            json!({"error":"body_read_timeout",
                                   "message":"Timed out reading the request body; send the complete body within the deadline and retry"}),
                        )
                    }
                    Err(BodyReadError::TooLarge | BodyReadError::Io) => {
                        abandon_unread_body(&req);
                        respond_json(req, 413, json!({"error":"body_too_large"}))
                    }
                    Ok(bytes) => {
                        let blocking = body_wait_is_blocking(&bytes);
                        let job = HttpJob {
                            req,
                            pre_body: Some(bytes),
                        };
                        if blocking {
                            match try_acquire_watch(&watch_active) {
                                Some(permit) => {
                                    let _ = watch_tx.send((job, Some(permit)));
                                }
                                None => respond_json(
                                    job.req,
                                    503,
                                    json!({"error":"watch_capacity_exceeded",
                                           "message":"Too many blocking watches are active; retry when one finishes"}),
                                ),
                            }
                        } else {
                            let _ = ordinary_tx.send((job, None));
                        }
                    }
                }
            }
        }));
    }
    workers.push(std::thread::spawn(move || {
        while let Ok(req) = server.recv() {
            let header = |name: &'static str| {
                req.headers()
                    .iter()
                    .find(|h| h.field.equiv(name))
                    .map(|h| h.value.as_str().to_owned())
            };
            let host = header("Host").unwrap_or_default().to_ascii_lowercase();
            let unique_headers = ["Host", "Origin", "Authorization"]
                .iter()
                .all(|name| req.headers().iter().filter(|h| h.field.equiv(name)).count() <= 1);
            let valid_host = [
                format!("localhost:{port}"),
                format!("127.0.0.1:{port}"),
                format!("[::1]:{port}"),
            ]
            .contains(&host);
            let origin_ok = header("Origin")
                .map(|o| origins.contains(&o))
                .unwrap_or(true);
            let auth_present = header("Authorization")
                .and_then(|a| a.strip_prefix("Bearer ").map(str::to_owned))
                .is_some();
            let url = req.url().to_owned();
            let (path, raw_query) = url.split_once('?').unwrap_or((&url, ""));
            let pairs: Vec<(String, String)> =
                url::form_urlencoded::parse(raw_query.as_bytes())
                    .into_owned()
                    .collect();
            let query: BTreeMap<String, String> = pairs.iter().cloned().collect();
            let unique_query = pairs.len() == query.len();
            let method = req.method().as_str().to_owned();
            // Requests that fail the cheap header checks stay ordinary so
            // workers reproduce the original 401/403 ordering. Only a
            // request that passes them may take a watch permit.
            let checks_pass = unique_headers && valid_host && origin_ok && auth_present;
            let mut blocking = false;
            if checks_pass && method == "POST" && path == "/v1/tasks" {
                // The wait for a submitted task is in the body, so the
                // body must be read before routing. Never read it here:
                // hand the request to the bounded submission-reader
                // pool with an absolute deadline and keep dispatching.
                // try_send is non-blocking; when readers and the queue
                // are full the submission gets a prompt 503 and every
                // other request kind stays responsive.
                let job = SubmissionJob {
                    req,
                    deadline: Instant::now() + body_timeout,
                };
                match submission_tx.try_send(job) {
                    Ok(()) => {}
                    Err(mpsc::TrySendError::Full(job))
                    | Err(mpsc::TrySendError::Disconnected(job)) => {
                        abandon_unread_body(&job.req);
                        respond_json(
                            job.req,
                            503,
                            json!({"error":"submission_capacity_exceeded",
                                   "message":"Too many task submissions are being received; retry shortly"}),
                        )
                    }
                }
                continue;
            } else if checks_pass {
                blocking = is_blocking_request(&method, path, &query)
                    && (path != "/v1/outcomes/stream" || unique_query);
            }
            // POST /v1/tasks never reaches here: it continues above
            // after handoff to the submission readers, which attach
            // the body they read before routing to a worker pool.
            let job = HttpJob { req, pre_body: None };
            if blocking {
                match try_acquire_watch(&watch_active) {
                    Some(permit) => {
                        let _ = watch_tx.send((job, Some(permit)));
                    }
                    None => respond_json(
                        job.req,
                        503,
                        json!({"error":"watch_capacity_exceeded",
                               "message":"Too many blocking watches are active; retry when one finishes"}),
                    ),
                }
            } else {
                let _ = ordinary_tx.send((job, None));
            }
        }
    }));
    for worker in workers {
        worker.join().map_err(|_| "server worker failed")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn lead_handoff_redacts_dispatch_and_workspace() {
        let safe = super::lead_handoff_response(202, &serde_json::json!({"requestId":"r","successorId":"s","worktree":"/private","dispatch":{"output":"secret"}}));
        assert_eq!(safe, serde_json::json!({"requestId":"r","successorId":"s"}));
        let error = super::lead_handoff_response(409, &serde_json::json!({"error":"blocked","message":"/private"}));
        assert_eq!(error, serde_json::json!({"error":"blocked"}));
    }

    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    #[cfg(unix)]
    #[test]
    fn stream_socket_dup_finds_the_connected_socket_by_peer() {
        use std::io::Read;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (accepted, _) = listener.accept().unwrap();
        let peer = accepted.peer_addr().unwrap();
        let dup = stream_socket_dup(&peer).expect("dup for the accepted socket");
        dup.set_write_timeout(Some(SSE_WRITE_TIMEOUT)).unwrap();
        // The dup shares the socket: data written through it reaches the client.
        use std::io::Write as _;
        let mut dup = dup;
        dup.write_all(b"ping").unwrap();
        let mut buf = [0u8; 4];
        client.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping");
        // Shutdown through the dup wakes the peer side, as cancellation needs.
        dup.shutdown(std::net::Shutdown::Both).unwrap();
        drop(accepted);
        let _ = client.read(&mut buf);
        // A peer with no live socket in this process finds nothing.
        let bogus: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        assert!(stream_socket_dup(&bogus).is_none());
    }

    fn check(config: &Value) -> Result<Vec<Value>, String> {
        validate_registry(config, Path::new("/"))
    }

    #[test]
    fn registry_validation_and_type_defaults() {
        assert_eq!(
            check(&json!({"agents":[{"id":"web","url":"http://localhost"}]})).unwrap()
                [0]["type"],
            "http"
        );
        assert!(check(
            &json!({"agents":[{"id":"a","command":"x","readOnly":{"args":["--read-only"]}}]})
        )
        .is_ok());
        for profile in [
            json!({}),
            json!({"args":[1]}),
            json!({"args":["x"],"unknown":true}),
            json!({"sandbox":"yes"}),
        ] {
            assert!(check(
                &json!({"agents":[{"id":"a","command":"x","readOnly":profile}]})
            )
            .is_err());
        }
        assert!(check(&json!({"agents":[{"id":"a","type":"stdio","command":"x","sessionResume":{"enabled":true}}]})).is_ok());
        for profile in [
            json!({"enabled":"yes"}),
            json!({"canSteer":true}),
            json!({"enabled":false,"canSteer":true}),
        ] {
            assert!(check(
                &json!({"agents":[{"id":"a","type":"stdio","command":"x","sessionResume":profile}]})
            )
            .is_err());
        }
        assert!(check(&json!({"agents":[],"unknown":true})).is_err());
        assert!(
            check(&json!({"agents":[{"id":"a","command":"x","unknown":1}]})).is_err()
        );
        assert!(
            check(&json!({"agents":[{"id":"a","command":"x","delegateTo":[1]}]}))
                .is_err()
        );
    }
    #[test]
    fn registry_trims_harness_provider_and_model_and_rejects_blank() {
        let agents = check(&json!({"agents":[{"id":"a","command":"x","harness":" pi ","provider":" local ","model":" m "}]})).unwrap();
        assert_eq!(agents[0]["harness"], "pi");
        assert_eq!(agents[0]["provider"], "local");
        assert_eq!(agents[0]["model"], "m");
        for agent in [
            json!({"id":"a","command":"x","harness":"  "}),
            json!({"id":"a","command":"x","provider":""}),
            json!({"id":"a","command":"x","model":1}),
        ] {
            assert!(check(&json!({"agents":[agent]})).is_err());
        }
    }
    #[test]
    fn stream_permits_enforce_global_and_recipient_caps() {
        let config = StreamConfig {
            global: 3,
            per_recipient: 2,
            heartbeat: Duration::from_millis(100),
            max_age: Duration::from_secs(1),
            poll: Duration::from_millis(10),
            force_cancel_missing: false,
        };
        let counts: StreamCounts = Arc::new(Mutex::new(HashMap::new()));
        let first = acquire_stream(&counts, "owner", config).unwrap();
        let second = acquire_stream(&counts, "owner", config).unwrap();
        assert!(acquire_stream(&counts, "owner", config).is_none());
        let third = acquire_stream(&counts, "worker", config).unwrap();
        assert!(acquire_stream(&counts, "other", config).is_none());
        drop(second);
        let replacement = acquire_stream(&counts, "owner", config).unwrap();
        drop((first, third, replacement));
        assert!(counts.lock().unwrap().is_empty());
    }

    #[test]
    fn output_reference_routes_page_inspect_and_deny() {
        let dir = std::env::temp_dir().join(format!("relay-out-route-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::output_store::OutputStore::open_with(&dir, crate::output_store::Mode::Persistent, 1 << 20).unwrap();
        let body = "héllo😀 world";
        let m = store.publish_typed("t1", "a1", "boss", body.as_bytes(), false, "text/plain; charset=utf-8", None).unwrap();
        let r = store.create_reference(&m.object_id, "task", "reader1", "owner").unwrap();
        let owner = vec![crate::output_store::Principal::owner()];
        let q = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>();
        let (code, v) = serve_output_get(&store, "GET", &format!("/v1/output-references/{}/metadata", r.ref_id), &q(&[]), &owner);
        assert_eq!(code, 200, "{v}");
        assert_eq!(v["byteLen"], json!(body.len() as u64));
        assert_eq!(v["contentType"], json!("text/plain; charset=utf-8"));
        assert_eq!(v["version"], json!(m.object_id));
        assert!(v.get("contentBase64").is_none());
        assert!(!v.to_string().contains(&dir.to_string_lossy().to_string()));
        let mut got = Vec::new();
        let mut next: Option<u64> = Some(0);
        while let Some(off) = next {
            let (code, v) = serve_output_get(&store, "GET", &format!("/v1/output-references/{}", r.ref_id), &q(&[("offset", &off.to_string()), ("limit", "2")]), &owner);
            assert_eq!(code, 200, "{v}");
            use base64::Engine as _;
            got.extend(base64::engine::general_purpose::STANDARD.decode(v["contentBase64"].as_str().unwrap()).unwrap());
            next = v["nextOffset"].as_u64();
        }
        assert_eq!(got, body.as_bytes());
        for (pairs, want) in [(vec![("limit", "0")], 400), (vec![("offset", "-1")], 400), (vec![("offset", "abc")], 400), (vec![("offset", "9999"), ("limit", "2")], 400)] {
            let (code, _) = serve_output_get(&store, "GET", &format!("/v1/output-references/{}", r.ref_id), &q(&pairs), &owner);
            assert_eq!(code, want, "{pairs:?}");
        }
        let (code, v) = serve_output_get(&store, "GET", &format!("/v1/output-references/{}", r.ref_id), &q(&[("offset", &body.len().to_string())]), &owner);
        assert_eq!((code, v["eof"].clone(), v["bytesReturned"].clone()), (200, json!(true), json!(0)));
        let (code, _) = serve_output_get(&store, "GET", &format!("/v1/output-references/{}", r.ref_id), &q(&[]), &[]);
        assert_eq!(code, 401);
        let stranger = vec![crate::output_store::Principal::new("task", "other").unwrap()];
        let (code, _) = serve_output_get(&store, "GET", &format!("/v1/output-references/{}/metadata", r.ref_id), &q(&[]), &stranger);
        assert_eq!(code, 403);
        store.revoke_reference(&r.ref_id).unwrap();
        let (code, v) = serve_output_get(&store, "GET", &format!("/v1/output-references/{}", r.ref_id), &q(&[("offset", "0")]), &owner);
        assert_eq!(code, 403, "{v}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn blocking_classification_covers_all_wait_forms() {
        let query = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>()
        };
        assert!(is_blocking_request("GET", "/v1/tasks/a", &query(&[("waitMs", "4200")])));
        assert!(!is_blocking_request("GET", "/v1/tasks/a", &query(&[])));
        assert!(!is_blocking_request("GET", "/v1/tasks/a", &query(&[("waitMs", "0")])));
        assert!(!is_blocking_request("GET", "/v1/tasks/a", &query(&[("waitMs", "bogus")])));
        assert!(!is_blocking_request("DELETE", "/v1/tasks/a", &query(&[("waitMs", "5")])));
        assert!(is_blocking_request("GET", "/v1/workflows/w/wait", &query(&[])));
        assert!(is_blocking_request("GET", "/v1/workflows/w", &query(&[("waitMs", "10")])));
        assert!(!is_blocking_request("GET", "/v1/workflows/w", &query(&[("waitMs", "bogus")])));
        assert!(is_blocking_request("GET", "/v1/outcomes/stream", &query(&[])));
        assert!(!is_blocking_request("GET", "/v1/status", &query(&[("waitMs", "5")])));
        assert!(body_wait_is_blocking(br#"{"waitMs":4200}"#));
        assert!(!body_wait_is_blocking(br#"{"waitMs":0}"#));
        assert!(!body_wait_is_blocking(br#"{"agentId":"x"}"#));
        assert!(!body_wait_is_blocking(b"not json"));
    }
    #[test]
    fn watch_permits_cap_at_max_watches() {
        let active = Arc::new(AtomicUsize::new(0));
        let permits: Vec<_> = (0..crate::task_resources::MAX_WATCHES)
            .map(|_| try_acquire_watch(&active).expect("permit"))
            .collect();
        assert!(try_acquire_watch(&active).is_none());
        drop(permits);
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert!(try_acquire_watch(&active).is_some());
    }

    fn loopback_cancel_socket() -> std::net::TcpStream {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let _accepted = listener.accept().unwrap();
        client
    }

    #[test]
    fn prepare_stream_cancel_rejects_when_cancellation_cannot_be_established() {
        // No remote address: nothing to dup, so no bounded cleanup.
        assert!(prepare_stream_cancel(None, false).is_err());
        // A peer with no live socket in this process finds no fd.
        let bogus: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        assert!(prepare_stream_cancel(Some(&bogus), false).is_err());
        #[cfg(unix)]
        {
            // Forced missing (test seam) rejects even a live peer.
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let _client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            let (accepted, _) = listener.accept().unwrap();
            let peer = accepted.peer_addr().unwrap();
            assert!(prepare_stream_cancel(Some(&peer), true).is_err());
            // A live peer yields a handle with the write timeout set, so
            // every accepted stream carries bounded cancellation.
            let socket = prepare_stream_cancel(Some(&peer), false).expect("cancel socket");
            assert_eq!(socket.write_timeout().ok().flatten(), Some(SSE_WRITE_TIMEOUT));
        }
    }

    struct GateWriter {
        released: Arc<AtomicBool>,
        seen: Arc<Mutex<Vec<u8>>>,
    }

    impl Write for GateWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            while !self.released.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            self.seen.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn blocked_writer_times_out_instead_of_holding_the_caller() {
        let released = Arc::new(AtomicBool::new(false));
        let writer = GateWriter {
            released: released.clone(),
            seen: Arc::new(Mutex::new(Vec::new())),
        };
        let mut frames = spawn_frame_writer(Box::new(writer), true, loopback_cancel_socket());
        let begin = Instant::now();
        let sent = frames.send(begin, Duration::from_millis(200), b"hello");
        released.store(true, Ordering::SeqCst);
        assert!(!sent);
        assert!(
            begin.elapsed() < Duration::from_secs(2),
            "send blocked past its write deadline"
        );
        frames.close(false);
    }

    #[test]
    fn frame_writer_delivers_chunk_and_terminator_on_close() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let writer = GateWriter {
            released: Arc::new(AtomicBool::new(true)),
            seen: seen.clone(),
        };
        let mut frames = spawn_frame_writer(Box::new(writer), true, loopback_cancel_socket());
        assert!(frames.send(Instant::now(), Duration::from_secs(5), b"hello"));
        frames.close(true);
        let expected = b"5\r\nhello\r\n0\r\n\r\n".to_vec();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let current = { seen.lock().unwrap().clone() };
            if current == expected {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "writer did not finish: {:?}",
                seen.lock().unwrap()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
