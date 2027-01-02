//! Storage for agent-artifacts: state directory, JSON records, HTML versions.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};
pub const OWNER: &str = "@owner";
fn env_first(names: &[&str]) -> Option<String> {
    names.iter().find_map(|n| std::env::var(n).ok().filter(|v| !v.is_empty()))
}
fn int_env(default: i64, names: &[&str]) -> i64 {
    match env_first(names) {
        None => default,
        Some(raw) => raw.trim().parse::<i64>().ok().filter(|v| *v > 0).unwrap_or_else(|| {
            eprintln!("{} must be a positive integer", names[0]);
            std::process::exit(2);
        }),
    }
}
pub fn host() -> String { env_first(&["AGENT_ARTIFACTS_HOST"]).unwrap_or_else(|| "127.0.0.1".into()) }
fn port_env(default: i64, names: &[&str]) -> u16 {
    let value = int_env(default, names);
    match u16::try_from(value) {
        Ok(port) if port > 0 => port,
        _ => {
            eprintln!("{} must be a port between 1 and 65535", names[0]);
            std::process::exit(2);
        }
    }
}
// Configuration that bounds a request is read once: a malformed value should
// fail at startup, not kill an already-running server on its first request.
pub fn port() -> u16 {
    static VALUE: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| port_env(crate::development_build::port(43126).into(), &["AGENT_ARTIFACTS_PORT"]))
}
pub fn content_port() -> u16 {
    static VALUE: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| {
        let base = port();
        let default = match base.checked_add(1) {
            Some(next) => next as i64,
            None => {
                eprintln!("AGENT_ARTIFACTS_CONTENT_PORT must be set when AGENT_ARTIFACTS_PORT is 65535");
                std::process::exit(2);
            }
        };
        port_env(default, &["AGENT_ARTIFACTS_CONTENT_PORT"])
    })
}
pub fn max_html() -> usize {
    static VALUE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| int_env(8 * 1024 * 1024, &["AGENT_ARTIFACTS_MAX_BYTES"]) as usize)
}
pub fn max_body() -> usize {
    static VALUE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| int_env(16 * 1024 * 1024, &["AGENT_ARTIFACTS_MAX_BODY_BYTES"]) as usize)
}
pub fn max_artifacts() -> usize {
    static VALUE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| int_env(500, &["AGENT_ARTIFACTS_MAX_COUNT"]) as usize)
}
pub fn lease_seconds() -> u64 {
    static VALUE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| (int_env(30, &["AGENT_ARTIFACTS_LEASE_SECONDS"]) as u64).clamp(2, 300))
}
pub fn max_wait() -> u64 {
    static VALUE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| int_env(600, &["AGENT_ARTIFACTS_MAX_WAIT_SECONDS"]) as u64)
}
pub fn max_comment() -> usize {
    static VALUE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| int_env(20_000, &["AGENT_ARTIFACTS_MAX_COMMENT_CHARS"]) as usize)
}
fn home() -> String { env_first(&["HOME"]).unwrap_or_else(|| ".".into()) }
fn expand_tilde(raw: String) -> PathBuf {
    if raw == "~" { return PathBuf::from(home()); }
    match raw.strip_prefix("~/") { Some(rest) => PathBuf::from(home()).join(rest), None => PathBuf::from(raw) }
}
pub fn state_dir() -> PathBuf {
    if let Some(raw) = env_first(&["AGENT_ARTIFACTS_DIR", "A2A_ARTIFACTS_DIR"]) { return expand_tilde(raw); }
    let base = env_first(&["XDG_STATE_HOME"]).unwrap_or_else(|| format!("{}/.local/state", home()));
    PathBuf::from(base).join("agent-relay").join("artifacts")
}
fn bind_host() -> String { match host().as_str() { "0.0.0.0" | "::" => "127.0.0.1".into(), v => v.to_string() } }
pub fn public_base() -> String { env_first(&["AGENT_ARTIFACTS_PUBLIC_URL"]).unwrap_or_else(|| format!("http://{}:{}", bind_host(), port())) }
pub fn content_base() -> String {
    env_first(&["AGENT_ARTIFACTS_CONTENT_URL"]).unwrap_or_else(|| format!("http://{}:{}", bind_host(), content_port()))
}
/// Inline styles make a self-contained artifact look like itself; scripts stay
/// same-origin. Network access is off: `connect-src 'none'` blocks
/// fetch/XHR/WebSocket/EventSource, and `default-src` permits no remote
/// subresources, so an untrusted artifact cannot beacon out to the network.
pub fn artifact_csp() -> String {
    format!("default-src 'self' data: blob:; script-src 'self'; style-src 'self' 'unsafe-inline'; \
             connect-src 'none'; form-action 'none'; frame-ancestors {}", public_base())
}
fn now_secs() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) }
pub fn now_iso() -> String {
    let secs = now_secs();
    let (year, month, day) = civil_from_days((secs / 86_400) as i64);
    let rem = secs % 86_400;
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", year, month, day, rem / 3600, (rem % 3600) / 60, rem % 60)
}
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { y + 1 } else { y }, month, day)
}
pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    if let Ok(mut file) = fs::File::open("/dev/urandom") {
        if file.read_exact(&mut buf).is_ok() { return buf.iter().map(|b| format!("{:02x}", b)).collect(); }
    }
    let seed = now_secs().wrapping_mul(1_000_000_007).wrapping_add(std::process::id() as u64);
    (0..bytes).map(|i| format!("{:02x}", (seed >> ((i % 8) * 8)) as u8)).collect()
}
pub fn norm_handle(value: &str) -> Result<String, String> {
    let text = value.trim().to_lowercase();
    if text.is_empty() { return Ok("@owner".into()); }
    let handle = if text.starts_with('@') { text } else { format!("@{}", text) };
    let body = &handle[1..];
    let ok = !body.is_empty() && body.len() <= 40
        && body.starts_with(|c: char| c.is_ascii_alphanumeric())
        && body.ends_with(|c: char| c.is_ascii_alphanumeric())
        && body.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));
    if ok { Ok(handle) } else { Err(format!("invalid handle: {:?} (use @name with a-z, 0-9, dot, dash)", value)) }
}
/// Handles named with @ in free text, in first-seen order. A handle must start
/// and end alphanumeric, so sentence punctuation and possessives stop it.
pub fn mentions(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] != '@' {
            index += 1;
            continue;
        }
        let previous_is_word = index > 0
            && (chars[index - 1].is_alphanumeric() || matches!(chars[index - 1], '_' | '@'));
        let mut scan_end = index + 1;
        while scan_end < chars.len() {
            let c = chars[scan_end];
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                scan_end += 1;
            } else {
                break;
            }
        }
        if !previous_is_word && scan_end > index + 1 {
            let mut end = scan_end.min(index + 41);
            while end > index + 2 && !chars[end - 1].is_ascii_alphanumeric() {
                end -= 1;
            }
            let starts_ok = chars[index + 1].is_ascii_alphanumeric();
            if starts_ok && chars[end - 1].is_ascii_alphanumeric() {
                let body: String = chars[index + 1..end].iter().collect::<String>().to_lowercase();
                let candidate = format!("@{}", body);
                if candidate != OWNER && norm_handle(&candidate).is_ok() && !found.contains(&candidate) {
                    found.push(candidate);
                }
            }
        }
        index = scan_end.max(index + 1);
    }
    found
}
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Version {
    pub n: u64, pub created: String, pub bytes: u64, pub sha256: String,
    #[serde(default)] pub note: Option<String>, #[serde(default)] pub by: Option<String>,
    #[serde(default)] pub session: Option<String>,
}
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Session {
    pub id: String, pub handle: String, #[serde(default)] pub cwd: Option<String>, pub role: String,
    #[serde(rename = "attachedAt")] pub attached_at: String, #[serde(rename = "lastSeen")] pub last_seen: String,
}
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Presence {
    pub session: String, #[serde(rename = "leaseUntil")] pub lease_until: f64,
    #[serde(rename = "lastSeen")] pub last_seen: String, pub seconds: u64,
}
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Claim {
    #[serde(default)] pub session: Option<String>, #[serde(default)] pub at: String,
    #[serde(default)] pub until: f64,
}
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Anchor {
    #[serde(default)] pub selector: String, #[serde(default)] pub quote: String,
    #[serde(default)] pub x: f64, #[serde(default)] pub y: f64,
}
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Reply {
    pub id: String, pub author: String, pub body: String, pub created: String,
}
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Comment {
    pub id: String, pub seq: u64, pub version: u64, pub author: String, pub body: String,
    #[serde(default)] pub anchor: Option<Anchor>, pub status: String, pub created: String,
    #[serde(default)] pub to: Vec<String>, #[serde(default)] pub claims: BTreeMap<String, Claim>,
    #[serde(default, rename = "deliveryClaims", skip_serializing_if = "BTreeMap::is_empty")] pub delivery_claims: BTreeMap<String, Value>,
    #[serde(default, rename = "deliveryAcks", skip_serializing_if = "BTreeMap::is_empty")] pub delivery_acks: BTreeMap<String, Value>,
    #[serde(default)] pub replies: Vec<Reply>,
    #[serde(default, rename = "resolvedBy")] pub resolved_by: Option<String>,
    #[serde(default, rename = "resolvedAt")] pub resolved_at: Option<String>,
}
fn default_next_seq() -> u64 { 1 }
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Artifact {
    pub slug: String, pub title: String, pub created: String, #[serde(default)] pub updated: String,
    #[serde(default)] pub versions: Vec<Version>, #[serde(default)] pub origin: Option<Value>,
    #[serde(default)] pub sessions: Vec<Session>, #[serde(default)] pub presence: BTreeMap<String, Presence>,
    #[serde(default)] pub comments: Vec<Comment>,
    #[serde(default = "default_next_seq", rename = "nextSeq")] pub next_seq: u64,
}
impl Artifact {
    pub fn current_version(&self) -> u64 { self.versions.iter().map(|v| v.n).max().unwrap_or(0) }
    pub fn handles(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for session in &self.sessions {
            if !out.contains(&session.handle) { out.push(session.handle.clone()); }
        }
        out
    }
}
static LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
pub(crate) struct ProcessLock(fs::File);
impl Drop for ProcessLock {
    fn drop(&mut self) {
        // SAFETY: the fd is owned by `self.0` and stays open for this call; an
        // unlock failure leaves nothing to recover, so the result is ignored.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN); }
    }
}
fn process_lock() -> Result<ProcessLock, String> {
    let dir = state_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create state directory {}: {}", dir.display(), e))?;
    let path = dir.join(".lock");
    let file = fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path)
        .map_err(|e| format!("cannot open state lock {}: {}", path.display(), e))?;
    // SAFETY: `file` owns a valid fd for the duration of the call; LOCK_EX does
    // not retain any pointer to the file descriptor after returning.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(format!("cannot lock state directory {}: {}", dir.display(), std::io::Error::last_os_error()));
    }
    Ok(ProcessLock(file))
}
/// In-process mutex plus the cross-process advisory lock, held together.
pub(crate) fn guard() -> Result<(MutexGuard<'static, ()>, ProcessLock), String> {
    let local = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    Ok((local, process_lock()?))
}

fn read_json(path: &Path) -> Option<Value> {
    fs::read_to_string(path).ok().and_then(|text| serde_json::from_str(&text).ok())
}
pub(crate) fn write_json(path: &Path, value: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!("{}.{}.tmp", name, std::process::id()));
    let text = serde_json::to_string_pretty(value).map_err(std::io::Error::other)?;
    fs::write(&tmp, format!("{}\n", text))?;
    fs::rename(tmp, path)
}
fn artifact_path(slug: &str) -> PathBuf { state_dir().join(slug).join("artifact.json") }
pub fn valid_slug(slug: &str) -> bool {
    !slug.is_empty() && slug.len() <= 64
        && slug.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && slug.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}
pub fn slugify(text: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in text.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() { out.push(c); dash = false; }
        else if !dash { out.push('-'); dash = true; }
    }
    let trimmed: String = out.trim_matches('-').chars().take(48).collect();
    if trimmed.is_empty() { "artifact".into() } else { trimmed }
}
pub fn load_artifact(slug: &str) -> Option<Artifact> {
    if !valid_slug(slug) { return None; }
    let path = artifact_path(slug);
    let value = match read_json(&path) {
        Some(value) => value,
        None => {
            if path.exists() { eprintln!("artifactd: cannot read {}", path.display()); }
            return None;
        }
    };
    let before_sessions = value.get("sessions").is_none();
    let mut artifact: Artifact = serde_json::from_value(value).ok()?;
    if before_sessions { artifact.sessions.extend(origin_session(&artifact)); }
    (artifact.slug == slug).then_some(artifact)
}
fn origin_session(artifact: &Artifact) -> Option<Session> {
    let text = |key: &str| artifact.origin.as_ref()?.get(key)?.as_str().map(str::to_string);
    let at = text("at").unwrap_or_else(|| artifact.created.clone());
    Some(Session { id: text("session")?, handle: text("handle")?, cwd: text("cwd"), role: "origin".into(), attached_at: at.clone(), last_seen: at })
}
pub(crate) fn save_artifact(artifact: &mut Artifact) -> std::io::Result<()> {
    artifact.updated = now_iso();
    save_presence(artifact)
}
pub(crate) fn save_presence(artifact: &Artifact) -> std::io::Result<()> {
    let value = serde_json::to_value(artifact).map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    write_json(&artifact_path(&artifact.slug), &value)
}
pub fn all_artifacts() -> Vec<Artifact> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(state_dir()) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                if let Some(artifact) = load_artifact(&entry.file_name().to_string_lossy()) { out.push(artifact); }
            }
        }
    }
    out.sort_by(|a, b| b.updated.cmp(&a.updated));
    out
}
fn unique_slug(base: &str) -> String {
    let taken: Vec<String> = all_artifacts().into_iter().map(|a| a.slug).collect();
    let mut slug = base.to_string();
    let mut n = 2;
    while taken.contains(&slug) { slug = format!("{}-{}", base, n); n += 1; }
    slug
}
pub fn version_file(slug: &str, number: u64) -> PathBuf {
    state_dir().join(slug).join("versions").join(format!("{}.html", number))
}
pub fn read_version(slug: &str, number: u64) -> Option<String> {
    let artifact = load_artifact(slug)?;
    if !artifact.versions.iter().any(|v| v.n == number) { return None; }
    fs::read_to_string(version_file(slug, number)).ok()
}

/// The session a handle owns on this artifact: an explicit id wins, then the
/// origin session, then any session for the handle.
pub fn find_session<'a>(artifact: &'a Artifact, handle: &str, session: Option<&str>) -> Option<&'a Session> {
    if let Some(id) = session.filter(|id| !id.trim().is_empty()) {
        return artifact.sessions.iter().find(|record| record.id == id && record.handle == handle);
    }
    artifact.sessions.iter().find(|r| r.handle == handle && r.role == "origin")
        .or_else(|| artifact.sessions.iter().find(|r| r.handle == handle))
}

/// Attach a session to an artifact. Idempotent for a handle without a session.
pub fn attach(artifact: &mut Artifact, handle: &str, session: Option<&str>, cwd: Option<&str>, role: &str) -> Result<Session, String> {
    let handle = norm_handle(handle)?;
    if let Some(id) = session.map(str::trim).filter(|id| !id.is_empty()) {
        if let Some(record) = artifact.sessions.iter_mut().find(|r| r.id == id) {
            if record.handle != handle { return Err(format!("session {} is already attached as {}", id, record.handle)); }
            record.last_seen = now_iso();
            if let Some(cwd) = cwd { record.cwd = Some(cwd.to_string()); }
            return Ok(record.clone());
        }
        let record = Session { id: id.to_string(), handle, cwd: cwd.map(str::to_string), role: role.into(), attached_at: now_iso(), last_seen: now_iso() };
        artifact.sessions.push(record.clone());
        return Ok(record);
    }
    for wanted in ["origin", "attached"] {
        if let Some(record) = artifact.sessions.iter_mut().find(|r| r.handle == handle && r.role == wanted) {
            record.last_seen = now_iso();
            if let Some(cwd) = cwd { record.cwd = Some(cwd.to_string()); }
            return Ok(record.clone());
        }
    }
    let record = Session { id: format!("s-{}", random_hex(4)), handle, cwd: cwd.map(str::to_string), role: role.into(), attached_at: now_iso(), last_seen: now_iso() };
    artifact.sessions.push(record.clone());
    Ok(record)
}

#[derive(Debug)]
pub enum SessionError { NotFound, Invalid(String) }

pub fn detach(artifact: &mut Artifact, handle: Option<&str>, session: Option<&str>) -> Result<Vec<Session>, SessionError> {
    let wanted_handle = match handle.filter(|value| !value.trim().is_empty()) {
        Some(value) => Some(norm_handle(value).map_err(SessionError::Invalid)?),
        None => None,
    };
    let wanted_session = session.filter(|value| !value.trim().is_empty());
    let mut removed = Vec::new();
    let mut kept = Vec::new();
    for record in std::mem::take(&mut artifact.sessions) {
        let matches = wanted_session.is_some_and(|id| record.id == id)
            || wanted_handle.as_ref().is_some_and(|h| &record.handle == h);
        if matches {
            // Presence belongs to one session; dropping another session of the
            // same handle must not make a live sibling look idle.
            let owned = artifact.presence.get(&record.handle).is_some_and(|entry| entry.session == record.id);
            if wanted_handle.is_some() || owned {
                artifact.presence.remove(&record.handle);
            }
            removed.push(record);
        } else {
            kept.push(record);
        }
    }
    artifact.sessions = kept;
    if removed.is_empty() { return Err(SessionError::NotFound); }
    Ok(removed)
}

pub fn heartbeat(artifact: &mut Artifact, handle: &str, session: Option<&str>, lease: Option<u64>) -> Result<Presence, String> {
    let handle = norm_handle(handle)?;
    let found = find_session(artifact, &handle, session).map(|record| record.id.clone());
    let record = match found {
        Some(id) => match artifact.sessions.iter_mut().find(|record| record.id == id) {
            Some(record) => { record.last_seen = now_iso(); record.clone() }
            None => attach(artifact, &handle, session, None, "attached")?,
        },
        None => attach(artifact, &handle, session, None, "attached")?,
    };
    let seconds = lease.unwrap_or_else(lease_seconds).clamp(2, 300);
    let presence = Presence { session: record.id, lease_until: now_secs() as f64 + seconds as f64, last_seen: now_iso(), seconds };
    artifact.presence.insert(record.handle, presence.clone());
    Ok(presence)
}

pub fn is_live(artifact: &Artifact, handle: &str) -> bool {
    artifact.presence.get(handle).is_some_and(|entry| entry.lease_until > now_secs() as f64)
}

pub fn artifact_handles(artifact: &Artifact) -> Vec<String> { artifact.handles() }

/// Keep only the parts of an element anchor the review page understands.
pub fn sanitize_anchor(value: Option<&Value>) -> Option<Anchor> {
    let value = value?.as_object()?;
    let text = |key: &str, limit: usize| {
        value.get(key).and_then(Value::as_str).unwrap_or("").chars().take(limit).collect::<String>()
    };
    let fraction = |key: &str| value.get(key).and_then(Value::as_f64).filter(|n| n.is_finite()).unwrap_or(0.5);
    Some(Anchor { selector: text("selector", 600), quote: text("quote", 300), x: fraction("x"), y: fraction("y") })
}

pub fn add_comment(
    slug: &str, body: &str, author: &str, version: Option<u64>, anchor: Option<Anchor>, to: Option<Vec<String>>,
) -> Result<Value, String> {
    let body = body.trim();
    if body.is_empty() { return Err("body is required".into()); }
    if body.chars().count() > max_comment() { return Err(format!("comment is longer than {} characters", max_comment())); }
    let _guard = guard()?;
    let mut artifact = load_artifact(slug).ok_or("not_found")?;
    let number = match version {
        Some(value) if artifact.versions.iter().any(|v| v.n == value) => value,
        _ => artifact.current_version(),
    };
    let mut targets: Vec<String> = Vec::new();
    for value in to.unwrap_or_default() {
        let handle = norm_handle(&value)?;
        if handle != OWNER && !targets.contains(&handle) { targets.push(handle); }
    }
    for handle in mentions(body) {
        if !targets.contains(&handle) { targets.push(handle); }
    }
    if targets.is_empty() {
        // Unaddressed feedback belongs to the agent that published it.
        let origin = artifact.origin.as_ref().and_then(|origin| origin.get("handle")).and_then(Value::as_str);
        targets = match origin {
            Some(handle) => vec![handle.to_string()],
            None => artifact.handles(),
        };
    }
    let comment = Comment {
        id: format!("c{}", random_hex(8)),
        seq: artifact.next_seq.max(1).max(artifact.comments.iter().map(|c| c.seq).max().unwrap_or(0) + 1),
        version: number,
        author: norm_handle(author)?,
        body: body.to_string(),
        anchor,
        status: "open".into(),
        created: now_iso(),
        to: targets,
        claims: BTreeMap::new(),
        delivery_claims: BTreeMap::new(),
        delivery_acks: BTreeMap::new(),
        replies: Vec::new(),
        resolved_by: None,
        resolved_at: None,
    };
    artifact.next_seq = comment.seq + 1;
    artifact.comments.push(comment.clone());
    save_artifact(&mut artifact).map_err(|e| e.to_string())?;
    Ok(delivery_view(&artifact, &comment))
}

/// Whether a claim's lease still holds; an expired claim can be redelivered.
fn claim_live(claim: &Claim, moment: f64) -> bool { claim.until > moment }

/// The comment with where it stands for each addressed agent. Expired claims
/// are left out of `claims` and `delivery`, so the next read offers the
/// comment again instead of losing it.
pub fn delivery_view(artifact: &Artifact, comment: &Comment) -> Value {
    let now = now_secs() as f64;
    let live: BTreeMap<&str, &Claim> = comment.claims.iter()
        .filter(|(_, claim)| claim_live(claim, now))
        .map(|(handle, claim)| (handle.as_str(), claim))
        .collect();
    let mut delivery = Vec::new();
    if comment.to.is_empty() {
        for (handle, claim) in &live {
            delivery.push(json!({
                "handle": handle, "state": "claimed", "live": is_live(artifact, handle),
                "session": claim.session, "at": claim.at,
            }));
        }
    } else {
        for handle in &comment.to {
            let claim = live.get(handle.as_str());
            let unified_claim = comment.delivery_claims.get(handle).filter(|c| c.get("until").and_then(Value::as_f64).is_some_and(|until| until > now));
            let state = if comment.status == "resolved" || comment.delivery_acks.contains_key(handle) {
                "resolved"
            } else if claim.is_some() || unified_claim.is_some() {
                "claimed"
            } else if is_live(artifact, handle) {
                "queued"
            } else {
                "waiting"
            };
            delivery.push(json!({
                "handle": handle, "state": state, "live": is_live(artifact, handle),
                "session": claim.and_then(|c| c.session.clone()), "at": claim.map(|c| c.at.clone()),
            }));
        }
    }
    let mut value = serde_json::to_value(comment).unwrap_or_else(|_| json!({}));
    if let Some(map) = value.as_object_mut() {
        map.remove("deliveryClaims");
        map.remove("deliveryAcks");
        map.insert("claims".into(), serde_json::to_value(&live).unwrap_or_else(|_| json!({})));
        map.insert("delivery".into(), Value::Array(delivery));
    }
    value
}

pub fn list_comments(slug: &str, since: Option<u64>, open_only: bool) -> Result<Vec<Value>, String> {
    let artifact = load_artifact(slug).ok_or("not_found")?;
    Ok(artifact.comments.iter()
        .filter(|c| since.map(|value| c.seq > value).unwrap_or(true))
        .filter(|c| !open_only || c.status != "resolved")
        .map(|c| delivery_view(&artifact, c))
        .collect())
}

/// Read an inbox without claiming: `GET .../inbox`. `all` removes both the
/// open-only and the addressing filter, so it also shows resolved threads.
pub fn read_inbox(slug: &str, handle: Option<&str>, since: Option<u64>, include_all: bool, wait: u64) -> Result<Value, String> {
    let handle = match handle.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => Some(norm_handle(value)?),
        None => None,
    };
    let deadline = now_secs() + wait.min(max_wait());
    let mut cached: Option<((Option<std::time::SystemTime>, u64), Vec<Value>)> = None;
    loop {
        let path = artifact_path(slug);
        let stamp = fs::metadata(&path).map(|meta| (meta.modified().ok(), meta.len())).unwrap_or((None, 0));
        let comments = match &cached {
            Some((cached_stamp, comments)) if *cached_stamp == stamp => comments.clone(),
            _ => {
                let artifact = load_artifact(slug).ok_or("not_found")?;
                let comments: Vec<Value> = artifact.comments.iter()
                    .filter(|c| since.map(|value| c.seq > value).unwrap_or(true))
                    .filter(|c| include_all
                        || (c.status != "resolved" && handle.as_ref().map(|wanted| c.to.contains(wanted)).unwrap_or(true)))
                    .map(|c| delivery_view(&artifact, c))
                    .collect();
                cached = Some((stamp, comments.clone()));
                comments
            }
        };
        if !comments.is_empty() || now_secs() >= deadline {
            return Ok(json!({"slug": slug, "handle": handle, "comments": comments, "count": comments.len()}));
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

pub struct InboxQuery {
    pub handle: String, pub session: Option<String>, pub wait: u64, pub lease: Option<u64>,
    pub since: Option<u64>, pub include_all: bool,
}

/// Claim the comments addressed to `handle`, long-polling while there are
/// none: `POST .../wait`. Each claim is leased, and an expired claim is pruned
/// and delivered again on the next read. Waiting also renews presence.
pub fn inbox(slug: &str, query: InboxQuery) -> Result<Value, String> {
    let handle = norm_handle(&query.handle)?;
    let deadline = now_secs() + query.wait.min(max_wait());
    let mut renewed: Option<u64> = None;
    loop {
        let mut claimed: Vec<Comment> = Vec::new();
        let mut views: Vec<Value> = Vec::new();
        let session_id: Option<String>;
        let presence: Option<Presence>;
        {
            let _guard = guard()?;
            let mut artifact = load_artifact(slug).ok_or("not_found")?;
            let now = now_secs();
            let seconds = query.lease.unwrap_or_else(lease_seconds).clamp(2, 300);
            let renew_every = (seconds / 3).max(1);
            if renewed.map(|at| now.saturating_sub(at) >= renew_every).unwrap_or(true) {
                heartbeat(&mut artifact, &handle, query.session.as_deref(), query.lease)?;
                save_presence(&artifact).map_err(|e| e.to_string())?;
                renewed = Some(now);
            }
            session_id = find_session(&artifact, &handle, query.session.as_deref()).map(|s| s.id.clone());
            presence = artifact.presence.get(&handle).cloned();
            let moment = now_secs() as f64;
            for comment in artifact.comments.iter_mut() {
                if comment.status == "resolved" { continue; }
                comment.claims.retain(|_, claim| claim_live(claim, moment));
                if query.since.is_some_and(|value| comment.seq <= value) { continue; }
                let addressed = comment.to.iter().any(|h| h == &handle);
                // An unaddressed comment belongs to whoever is attached, so the
                // first agent to read its inbox claims it.
                let broadcast = comment.to.is_empty() && comment.claims.is_empty();
                let others = query.include_all && !comment.to.is_empty() && !addressed && comment.claims.is_empty() && !comment.delivery_claims.values().any(|c| c.get("until").and_then(Value::as_f64).is_some_and(|until| until > moment));
                if !(addressed || broadcast || others) { continue; }
                if comment.claims.contains_key(&handle) || comment.delivery_acks.contains_key(&handle) || comment.delivery_claims.get(&handle).and_then(|c| c.get("until")).and_then(Value::as_f64).is_some_and(|until| until > moment) { continue; }
                comment.claims.insert(handle.clone(), Claim {
                    session: session_id.clone(), at: now_iso(), until: moment + seconds as f64,
                });
                claimed.push(comment.clone());
            }
            if !claimed.is_empty() {
                save_artifact(&mut artifact).map_err(|e| e.to_string())?;
                views = claimed.iter().map(|c| delivery_view(&artifact, c)).collect();
            }
        }
        if !claimed.is_empty() {
            return Ok(json!({
                "slug": slug, "handle": handle, "comments": views, "session": session_id, "presence": presence,
            }));
        }
        if now_secs() >= deadline {
            return Ok(json!({"slug": slug, "handle": handle, "comments": [], "session": session_id, "presence": presence}));
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

pub fn find_comment<'a>(artifact: &'a Artifact, id: &str) -> Option<&'a Comment> {
    artifact.comments.iter().find(|c| c.id == id)
}

pub fn artifact_of_comment(id: &str) -> Option<Artifact> {
    all_artifacts().into_iter().find(|artifact| find_comment(artifact, id).is_some())
}

pub fn reply(comment_id: &str, body: &str, author: &str) -> Result<Value, String> {
    let body = body.trim();
    if body.is_empty() { return Err("body is required".into()); }
    if body.chars().count() > max_comment() { return Err(format!("reply is longer than {} characters", max_comment())); }
    let _guard = guard()?;
    let mut artifact = artifact_of_comment(comment_id).ok_or("not_found")?;
    let item = Reply {
        id: format!("r{}", random_hex(3)),
        author: norm_handle(author)?,
        body: body.to_string(),
        created: now_iso(),
    };
    if let Some(comment) = artifact.comments.iter_mut().find(|c| c.id == comment_id) {
        comment.replies.push(item.clone());
        // A reply is new activity on the thread, so make it available to
        // previously notified handles again. Keep the author's claim to avoid
        // echoing their own reply back into their inbox.
        comment.claims.retain(|handle, _| handle == &item.author);
        comment.delivery_claims.retain(|handle, _| handle == &item.author);
        comment.delivery_acks.retain(|handle, _| handle == &item.author);
        if comment.to.contains(&item.author) {
            comment.delivery_claims.remove(&item.author);
            comment.delivery_acks.insert(item.author.clone(), json!({"eventId": item.id}));
        }
    }
    save_artifact(&mut artifact).map_err(|e| e.to_string())?;
    Ok(serde_json::to_value(item).unwrap_or_else(|_| json!({})))
}

pub fn set_status(comment_id: &str, status: &str, author: &str) -> Result<Value, String> {
    if status != "open" && status != "resolved" { return Err("status must be open or resolved".into()); }
    let _guard = guard()?;
    let mut artifact = artifact_of_comment(comment_id).ok_or("not_found")?;
    let mut updated = None;
    if let Some(comment) = artifact.comments.iter_mut().find(|c| c.id == comment_id) {
        let reopening = status == "open" && comment.status == "resolved";
        comment.status = status.to_string();
        if status == "resolved" {
            comment.resolved_by = Some(norm_handle(author)?);
            comment.resolved_at = Some(now_iso());
        } else {
            comment.resolved_by = None;
            comment.resolved_at = None;
            if reopening {
                comment.claims.clear();
                comment.delivery_claims.clear();
                comment.delivery_acks.clear();
            }
        }
        updated = Some(comment.clone());
    }
    let comment = updated.ok_or("not_found")?;
    save_artifact(&mut artifact).map_err(|e| e.to_string())?;
    Ok(delivery_view(&artifact, &comment))
}

/// Hand a claimed comment back so it can be delivered again.
pub fn release(comment_id: &str, handle: &str) -> Result<Value, String> {
    let handle = norm_handle(handle)?;
    let _guard = guard()?;
    let mut artifact = artifact_of_comment(comment_id).ok_or("not_found")?;
    let mut updated = None;
    if let Some(comment) = artifact.comments.iter_mut().find(|c| c.id == comment_id) {
        comment.claims.remove(&handle);
        updated = Some(comment.clone());
    }
    let comment = updated.ok_or("not_found")?;
    save_artifact(&mut artifact).map_err(|e| e.to_string())?;
    Ok(delivery_view(&artifact, &comment))
}

pub fn delete_artifact(slug: &str) -> Result<(), String> {
    let _guard = guard()?;
    if load_artifact(slug).is_none() { return Err("not_found".into()); }
    fs::remove_dir_all(state_dir().join(slug)).map_err(|e| e.to_string())
}

pub struct PublishInput {
    pub html: String, pub title: Option<String>, pub slug: Option<String>, pub note: Option<String>,
    pub handle: Option<String>, pub session: Option<String>, pub cwd: Option<String>,
}
pub fn publish(input: PublishInput) -> Result<Value, String> {
    if input.html.trim().is_empty() { return Err("html is required".into()); }
    let data = input.html.as_bytes();
    if data.len() > max_html() { return Err(format!("artifact is larger than {} bytes", max_html())); }
    let handle = match input.handle.as_deref().filter(|h| !h.is_empty()) { Some(v) => Some(norm_handle(v)?), None => None };
    let _guard = guard()?;
    let existing = match input.slug.as_deref().filter(|s| !s.is_empty()) {
        Some(slug) => {
            if !valid_slug(slug) { return Err("slug must match [a-z0-9][a-z0-9-]*".into()); }
            load_artifact(slug)
        }
        None => None,
    };
    if existing.is_none() && all_artifacts().len() >= max_artifacts() {
        return Err(format!("artifact limit reached ({})", max_artifacts()));
    }
    let mut artifact = match existing {
        Some(existing) => existing,
        None => {
            let name = match input.slug.clone().filter(|s| !s.is_empty()) {
                Some(slug) => slug,
                None => unique_slug(&slugify(input.title.as_deref().filter(|t| !t.is_empty()).unwrap_or("artifact"))),
            };
            Artifact {
                title: input.title.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| name.clone()),
                slug: name, created: now_iso(), updated: now_iso(),
                next_seq: 1, ..Artifact::default()
            }
        }
    };
    let number = artifact.current_version() + 1;
    if let Some(title) = input.title.clone().filter(|t| !t.is_empty()) { artifact.title = title; }
    let sha256 = Sha256::digest(data).iter().map(|b| format!("{:02x}", b)).collect::<String>();
    let mut session_id = None;
    if let Some(handle) = handle.as_deref() {
        let record = attach(&mut artifact, handle, input.session.as_deref(), input.cwd.as_deref(), "origin")?;
        session_id = Some(record.id.clone());
        if artifact.origin.is_none() || number == 1 {
            artifact.origin = Some(json!({ "handle": record.handle, "session": record.id, "cwd": input.cwd, "at": now_iso() }));
        }
    }
    artifact.versions.push(Version {
        n: number, created: now_iso(), bytes: data.len() as u64, sha256: sha256.clone(),
        note: input.note.clone(), by: handle, session: session_id.clone(),
    });
    let path = version_file(&artifact.slug, number);
    if let Some(parent) = path.parent() { fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
    fs::write(&path, data).map_err(|e| e.to_string())?;
    save_artifact(&mut artifact).map_err(|e| e.to_string())?;
    Ok(json!({
        "slug": artifact.slug, "title": artifact.title, "version": number, "versions": artifact.versions.len(),
        "url": format!("{}/a/{}", public_base(), artifact.slug),
        "rawBase": format!("{}/a/{}", content_base(), artifact.slug),
        "raw": format!("{}/a/{}/raw?v={}", content_base(), artifact.slug, number),
        "bytes": data.len(), "sha256": sha256, "session": session_id, "origin": artifact.origin.clone(),
    }))
}

pub fn session_view(artifact: &Artifact) -> Vec<Value> {
    let now = now_secs() as f64;
    artifact.sessions.iter().map(|session| {
        let entry = artifact.presence.get(&session.handle);
        let live = entry.is_some_and(|p| p.lease_until > now && p.session == session.id);
        let left = if live { entry.map(|p| (p.lease_until - now).max(0.0) as u64).unwrap_or(0) } else { 0 };
        json!({
            "id": session.id, "handle": session.handle, "cwd": session.cwd, "role": session.role,
            "attachedAt": session.attached_at, "lastSeen": session.last_seen, "live": live,
            "leaseUntil": entry.map(|p| p.lease_until), "leaseLeft": left,
        })
    }).collect()
}
pub fn summary(artifact: &Artifact) -> Value {
    let open = artifact.comments.iter().filter(|c| c.status != "resolved").count();
    json!({
        "slug": artifact.slug, "title": artifact.title, "created": artifact.created, "updated": artifact.updated,
        "currentVersion": artifact.current_version(), "versions": artifact.versions,
        "openComments": open, "totalComments": artifact.comments.len(),
        "url": format!("{}/a/{}", public_base(), artifact.slug),
        "rawBase": format!("{}/a/{}", content_base(), artifact.slug),
        "origin": artifact.origin, "handles": artifact.handles(), "sessions": session_view(artifact),
    })
}
pub fn escape(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The review page is static markup with its own inline style and script. It
/// may talk to this origin's API and frame exactly one artifact on the content
/// origin; nothing else is reachable from it.
pub fn review_csp() -> String {
    format!(
        "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; \
         img-src 'self' data:; connect-src 'self'; frame-src {}; \
         base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        content_base()
    )
}

const VIEW: &str = include_str!("web/view.html");
const OVERLAY: &str = include_str!("web/overlay.js");
const VERSION_HINT: &str = "<!-- injected by agent-artifacts -->";

/// Serializes tests that mutate process-wide env or share the state directory.
#[cfg(test)]
pub(crate) static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn overlay_js() -> &'static str { OVERLAY }

/// Embed the artifact's title and slug in the review page. The stage frames the
/// artifact page on the content origin with `?review=1`, where the overlay is
/// injected, so artifact bytes never load from the API origin.
pub fn view_page(artifact: &Artifact) -> String {
    // Frame first: a hostile title can contain the other markers, so fill it
    // last and leave its own text out of every earlier pass.
    VIEW.replace("__FRAME__", &format!("{}/a/{}?review=1", content_base(), artifact.slug))
        .replace("__SLUG__", &escape(&artifact.slug))
        .replace("__TITLE__", &escape(&artifact.title))
}

pub fn inject_overlay(html: &str, slug: &str, version: u64) -> String {
    // Publishing a page that was fetched with ?review=1 is supported; without
    // this guard the second render would add a second overlay and its
    // duplicate ready/pick listeners.
    if html.contains(VERSION_HINT) { return html.to_string(); }
    let snippet = format!(
        "\n{}\n<script src=\"/_artifacts/overlay.js\" data-slug=\"{}\" data-version=\"{}\" \
         data-parent=\"{}\"></script>\n",
        VERSION_HINT, escape(slug), version, escape(&public_base())
    );
    match html.to_ascii_lowercase().rfind("</body") {
        Some(index) => {
            let mut out = String::with_capacity(html.len() + snippet.len());
            out.push_str(&html[..index]);
            out.push_str(&snippet);
            out.push_str(&html[index..]);
            out
        }
        None => format!("{html}{snippet}"),
    }
}

/// The raw artifact page as served on the content origin. The overlay rides
/// along only for `?review=1`; a bare fetch stays byte-for-byte the author's HTML.
pub fn content_page(html: &str, slug: &str, version: u64, review: bool) -> String {
    if review { inject_overlay(html, slug, version) } else { html.to_string() }
}

const INDEX_TEMPLATE: &str = r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Artifacts</title>
<style>
 :root{--bg:#f7f7f4;--fg:#161816;--muted:#5f655d;--line:#d8dbd5;--card:#fff;--accent:#2a5db0}
 @media (prefers-color-scheme:dark){:root{--bg:#0f1110;--fg:#e9ebe5;--muted:#98a094;--line:#2a2e28;--card:#171a16;--accent:#84aaee}}
 body{margin:0;padding:28px 16px;background:var(--bg);color:var(--fg);font:15px/1.5 ui-serif,Georgia,serif}
 .wrap{max-width:900px;margin:0 auto} h1{font-size:1.4rem;margin:0 0 4px}
 p.sub{color:var(--muted);font-size:.85rem;margin:0 0 22px}
 table{border-collapse:collapse;width:100%;background:var(--card);border:1px solid var(--line);border-radius:8px;overflow:hidden;font:.9rem/1.4 ui-sans-serif,system-ui,sans-serif}
 th,td{text-align:left;padding:9px 12px;border-bottom:1px solid var(--line)}
 th{font-size:.72rem;text-transform:uppercase;letter-spacing:.06em;color:var(--muted)}
 tr:last-child td{border-bottom:none} td.num{text-align:right;font-variant-numeric:tabular-nums}
 .muted{color:var(--muted)} td.muted{white-space:nowrap} a{color:var(--accent)}
</style></head><body><div class="wrap">
<h1>Artifacts</h1>
<p class="sub">Local pages published by coding agents. Artifacts are served from a
separate loopback origin from this index and the API.</p>
<table><thead><tr><th>Artifact</th><th>Version</th><th>Updated</th></tr></thead>
<tbody>__BODY__</tbody></table></div></body></html>"#;

pub fn index_page(artifacts: &[Artifact]) -> String {
    let mut rows = String::new();
    for artifact in artifacts {
        rows.push_str(&format!(
            "<tr><td><a href=\"/a/{slug}\">{title}</a></td><td class=\"num\">v{n}</td>\
             <td class=\"muted\"><time datetime=\"{updated}\">{updated}</time></td></tr>",
            slug = escape(&artifact.slug), title = escape(&artifact.title),
            n = artifact.current_version(), updated = escape(&artifact.updated),
        ));
    }
    if rows.is_empty() { rows.push_str("<tr><td colspan=\"3\" class=\"muted\">No artifacts yet.</td></tr>"); }
    INDEX_TEMPLATE.replace("__BODY__", &rows)
}
fn revision() -> Option<&'static str> {
    let value = env!("AGENT_RELAY_BUILD_COMMIT");
    if value.len() == 40 && value.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) { Some(value) } else { None }
}
pub fn health() -> Value {
    json!({"ok": true, "artifacts": all_artifacts().len(), "dir": state_dir().to_string_lossy(), "revision": {"commit": revision()}})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn artifact() -> Artifact {
        Artifact { slug: "demo".into(), title: "Demo".into(), created: now_iso(), ..Artifact::default() }
    }

    fn scratch_dir() -> PathBuf {
        std::env::temp_dir().join(format!("artifactd-test-{}", random_hex(6)))
    }

    fn inbox_query(handle: &str) -> InboxQuery {
        InboxQuery { handle: handle.into(), session: None, wait: 0, lease: None, since: None, include_all: false }
    }

    fn ids(value: &Value) -> Vec<String> {
        value["comments"].as_array().unwrap().iter()
            .map(|c| c["id"].as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn overlay_is_injected_only_for_review() {
        let html = "<!doctype html><html><body><p>hello</p></body></html>";
        assert_eq!(content_page(html, "demo", 3, false), html, "a bare fetch is untouched");

        let page = content_page(html, "demo", 3, true);
        assert!(page.contains("src=\"/_artifacts/overlay.js\""));
        assert!(page.contains("data-slug=\"demo\""));
        assert!(page.contains("data-version=\"3\""));
        assert!(page.contains(&format!("data-parent=\"{}\"", public_base())));
        assert!(page.contains("<p>hello</p>"), "the author's body survives");
        assert!(page.find("overlay.js").unwrap() < page.find("</body>").unwrap());
        assert!(page.ends_with("</body></html>"));

        let bodyless = inject_overlay("<p>x</p>", "demo", 1);
        assert!(bodyless.starts_with("<p>x</p>"), "no body close means append");
        assert!(bodyless.contains("overlay.js"));

        // Re-publishing a page fetched with ?review=1 must not add a second overlay.
        let once = content_page(html, "demo", 1, true);
        let twice = inject_overlay(&once, "demo", 1);
        assert_eq!(twice.matches("overlay.js").count(), 1);
    }

    #[test]
    fn review_page_embeds_title_slug_and_a_content_origin_frame() {
        let mut item = artifact();
        item.title = "A <b>bold</b> title".into();
        let page = view_page(&item);
        assert!(page.contains("<title>A &lt;b&gt;bold&lt;/b&gt; title · review</title>"));
        assert!(page.contains("<body data-slug=\"demo\">"));
        assert!(page.contains(&format!("src=\"{}/a/demo?review=1\"", content_base())));
        assert!(!page.contains("__TITLE__") && !page.contains("__SLUG__") && !page.contains("__FRAME__"));

        let csp = review_csp();
        assert!(csp.contains(&format!("frame-src {};", content_base())));
        assert!(csp.contains("frame-ancestors 'none'"));
    }

    #[test]
    fn attach_is_idempotent_per_handle() {
        let mut item = artifact();
        let first = attach(&mut item, "@ann", None, Some("/tmp"), "attached").unwrap();
        let second = attach(&mut item, "@ann", None, None, "attached").unwrap();
        assert_eq!(first.id, second.id);
        assert_eq!(item.sessions.len(), 1);
        assert_eq!(item.sessions[0].cwd.as_deref(), Some("/tmp"));
    }

    #[test]
    fn attach_rejects_a_session_owned_by_another_handle() {
        let mut item = artifact();
        attach(&mut item, "@ann", Some("s-1"), None, "attached").unwrap();
        let error = attach(&mut item, "@bob", Some("s-1"), None, "attached").unwrap_err();
        assert!(error.contains("already attached"));
        assert_eq!(item.sessions.len(), 1);
    }

    #[test]
    fn detach_removes_session_and_presence() {
        let mut item = artifact();
        attach(&mut item, "@ann", None, None, "attached").unwrap();
        heartbeat(&mut item, "@ann", None, Some(60)).unwrap();
        assert!(is_live(&item, "@ann"));
        let removed = detach(&mut item, Some("@ann"), None).unwrap();
        assert_eq!(removed.len(), 1);
        assert!(item.sessions.is_empty());
        assert!(!is_live(&item, "@ann"));
        assert!(matches!(detach(&mut item, Some("@ann"), None), Err(SessionError::NotFound)));
    }

    #[test]
    fn heartbeat_lease_expires() {
        let mut item = artifact();
        let presence = heartbeat(&mut item, "@ann", None, Some(2)).unwrap();
        assert_eq!(presence.seconds, 2);
        assert!(is_live(&item, "@ann"));
        assert_eq!(session_view(&item)[0]["live"], true);
        item.presence.get_mut("@ann").unwrap().lease_until = now_secs() as f64 - 1.0;
        assert!(!is_live(&item, "@ann"));
        assert_eq!(session_view(&item)[0]["live"], false);
    }

    #[test]
    fn sessions_keep_their_json_shape_on_disk() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = scratch_dir();
        std::env::set_var("AGENT_ARTIFACTS_DIR", &dir);
        let mut item = artifact();
        attach(&mut item, "@ann", Some("s-1"), Some("/work"), "origin").unwrap();
        heartbeat(&mut item, "@ann", Some("s-1"), Some(30)).unwrap();
        save_artifact(&mut item).unwrap();
        let raw = fs::read_to_string(artifact_path("demo")).unwrap();
        let value: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["sessions"][0]["attachedAt"], item.sessions[0].attached_at);
        assert_eq!(value["sessions"][0]["lastSeen"], item.sessions[0].last_seen);
        assert_eq!(value["presence"]["@ann"]["leaseUntil"], item.presence["@ann"].lease_until);
        assert_eq!(value["presence"]["@ann"]["seconds"], 30);
        assert_eq!(value["presence"]["@ann"]["session"], "s-1");
        let loaded = load_artifact("demo").unwrap();
        assert_eq!(artifact_handles(&loaded), vec!["@ann"]);
        assert_eq!(session_view(&loaded)[0]["id"], "s-1");
        std::env::remove_var("AGENT_ARTIFACTS_DIR");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mentions_ignore_trailing_punctuation_and_embedded_at() {
        assert_eq!(mentions("cc @Alice. Thanks"), vec!["@alice"]);
        assert_eq!(mentions("@bob, @carol's"), vec!["@bob", "@carol"]);
        assert_eq!(mentions("@bob.com!"), vec!["@bob.com"]);
        assert_eq!(mentions("@owner @OWNER"), Vec::<String>::new());
        assert!(mentions("mail a@bob and @@carol").is_empty());
    }

    #[test]
    fn a_handle_is_a_name_that_a_mention_can_reach() {
        for (given, handle) in [(" Alice ", "@alice"), ("@pi.coder-2", "@pi.coder-2"), ("", "@owner")] {
            assert_eq!(norm_handle(given).unwrap(), handle);
        }
        for unreachable in ["@codex.", "@codex-", "codex_", "@.codex", "@", "@two words"] {
            assert!(norm_handle(unreachable).unwrap_err().contains("invalid handle"), "{unreachable}");
        }
    }

    #[test]
    fn anchor_keeps_bounded_fields_and_defaults_fractions() {
        let clean = sanitize_anchor(Some(&json!({"selector": "#headline", "quote": "Review", "x": 0.25, "y": 0.8}))).unwrap();
        assert_eq!((clean.selector.as_str(), clean.quote.as_str(), clean.x, clean.y), ("#headline", "Review", 0.25, 0.8));
        let long = sanitize_anchor(Some(&json!({"selector": "x".repeat(700), "quote": "y".repeat(400)}))).unwrap();
        assert_eq!((long.selector.len(), long.quote.len()), (600, 300));
        let bare = sanitize_anchor(Some(&json!({}))).unwrap();
        assert_eq!((bare.x, bare.y), (0.5, 0.5));
        assert!(sanitize_anchor(None).is_none());
        assert!(sanitize_anchor(Some(&json!("anchor"))).is_none());
    }

    #[test]
    fn comments_route_fall_back_show_delivery_and_transition() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = scratch_dir();
        std::env::set_var("AGENT_ARTIFACTS_DIR", &dir);
        let mut item = artifact();
        attach(&mut item, "@ann", Some("s-1"), None, "origin").unwrap();
        save_artifact(&mut item).unwrap();

        // No address and no mention: the publisher who owns the artifact.
        let first = add_comment("demo", "Tighten this", "owner", None,
            sanitize_anchor(Some(&json!({"selector": "#headline", "quote": "Review", "x": 0.25, "y": 0.8}))), None).unwrap();
        assert_eq!(first["to"], json!(["@ann"]));
        assert_eq!(first["anchor"], json!({"selector": "#headline", "quote": "Review", "x": 0.25, "y": 0.8}));
        assert_eq!(first["delivery"][0]["state"], "waiting");
        assert_eq!(first["delivery"][0]["live"], false);

        // A trailing full stop is not part of the handle.
        let second = add_comment("demo", "cc @bob. Thanks", "owner", None, None, None).unwrap();
        assert_eq!(second["to"], json!(["@bob"]));
        assert_eq!(second["seq"], 2);

        // Explicit targets come first, deduplicated, then mentions fill in.
        let third = add_comment("demo", "loop in @bob", "owner", None, None,
            Some(vec!["@other".into(), "@other".into(), "@bob".into()])).unwrap();
        assert_eq!(third["to"], json!(["@other", "@bob"]));

        let mut stored = load_artifact("demo").unwrap();
        heartbeat(&mut stored, "@bob", None, Some(30)).unwrap();
        save_artifact(&mut stored).unwrap();
        let listed = list_comments("demo", None, false).unwrap();
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[2]["delivery"][1]["state"], "queued");
        assert_eq!(listed[2]["delivery"][1]["live"], true);

        let id = third["id"].as_str().unwrap().to_string();
        let item = reply(&id, "Done in v2", "@bob").unwrap();
        assert_eq!(item["author"], "@bob");
        let resolved = set_status(&id, "resolved", "owner").unwrap();
        assert_eq!(resolved["status"], "resolved");
        assert_eq!(resolved["resolvedBy"], "@owner");
        assert_eq!(resolved["delivery"][1]["state"], "resolved");
        assert_eq!(resolved["replies"][0]["body"], "Done in v2");
        assert_eq!(list_comments("demo", None, true).unwrap().len(), 2);

        let reopened = set_status(&id, "open", "owner").unwrap();
        assert_eq!(reopened.get("resolvedBy"), Some(&Value::Null));
        assert_eq!(reopened.get("resolvedAt"), Some(&Value::Null));
        assert!(set_status(&id, "closed", "owner").is_err());
        assert!(reply("missing", "hi", "@bob").is_err());

        let since = list_comments("demo", Some(2), false).unwrap();
        assert_eq!(since.len(), 1);
        assert_eq!(since[0]["id"], id.as_str());

        let raw: Value = serde_json::from_str(&fs::read_to_string(artifact_path("demo")).unwrap()).unwrap();
        let stored_comment = &raw["comments"][0];
        for key in ["id", "seq", "version", "author", "body", "anchor", "status", "created", "to", "claims", "replies"] {
            assert!(stored_comment.get(key).is_some(), "missing {key}");
        }
        assert!(stored_comment.get("delivery").is_none());
        assert_eq!(raw["nextSeq"], 4);
        assert_eq!(summary(&load_artifact("demo").unwrap())["totalComments"], 3);

        delete_artifact("demo").unwrap();
        assert!(load_artifact("demo").is_none());
        assert!(delete_artifact("demo").is_err());
        std::env::remove_var("AGENT_ARTIFACTS_DIR");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unified_delivery_state_is_preserved_hidden_and_respected() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = scratch_dir();
        std::env::set_var("AGENT_ARTIFACTS_DIR", &dir);
        let mut item = artifact();
        attach(&mut item, "@ann", Some("s-ann"), None, "origin").unwrap();
        save_artifact(&mut item).unwrap();
        let created = add_comment("demo", "@ann @bob work", "owner", None, None, None).unwrap();
        let id = created["id"].as_str().unwrap();
        let mut item = load_artifact("demo").unwrap();
        let comment = &mut item.comments[0];
        comment.delivery_acks.insert("@ann".into(), json!({"eventId":"e1","receiptHash":"secret"}));
        comment.delivery_claims.insert("@bob".into(), json!({"eventId":"e2","receiptHash":"secret2","until":now_secs() as f64 + 60.0}));
        save_artifact(&mut item).unwrap();
        let listed = list_comments("demo", None, false).unwrap();
        assert!(listed[0].get("deliveryClaims").is_none());
        assert!(listed[0].get("deliveryAcks").is_none());
        assert_eq!(inbox("demo", inbox_query("@ann")).unwrap()["comments"], json!([]));
        assert_eq!(inbox("demo", inbox_query("@bob")).unwrap()["comments"], json!([]));
        let persisted = load_artifact("demo").unwrap();
        assert_eq!(persisted.comments[0].delivery_acks["@ann"]["receiptHash"], "secret");
        assert_eq!(listed[0]["delivery"][0]["state"], "resolved");
        assert_eq!(listed[0]["delivery"][1]["state"], "claimed");
        reply(id, "new activity", "@ann").unwrap();
        let persisted = load_artifact("demo").unwrap();
        assert!(persisted.comments[0].delivery_acks.contains_key("@ann"));
        assert!(persisted.comments[0].delivery_claims.is_empty());
        assert_eq!(ids(&inbox("demo", inbox_query("@bob")).unwrap()), vec![id.to_string()]);
        let mut other = inbox_query("@eve");
        other.include_all = true;
        assert_eq!(inbox("demo", other).unwrap()["comments"], json!([]));
        std::env::remove_var("AGENT_ARTIFACTS_DIR");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn addressed_comment_waits_for_an_absent_agent_and_is_claimed_once() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = scratch_dir();
        std::env::set_var("AGENT_ARTIFACTS_DIR", &dir);
        let mut item = artifact();
        attach(&mut item, "@ann", Some("s-ann"), None, "origin").unwrap();
        save_artifact(&mut item).unwrap();
        let comment = add_comment("demo", "@bob this is yours", "owner", None, None, None).unwrap();

        // A wait for someone else returns nothing and leaves it waiting.
        let mine = inbox("demo", inbox_query("@ann")).unwrap();
        assert!(mine["comments"].as_array().unwrap().is_empty());
        let listed = list_comments("demo", None, false).unwrap();
        assert_eq!(listed[0]["delivery"][0]["state"], "waiting");
        assert_eq!(listed[0]["delivery"][0]["live"], false);

        let mut query = inbox_query("@bob");
        query.session = Some("s-bob".into());
        let theirs = inbox("demo", query).unwrap();
        assert_eq!(ids(&theirs), vec![comment["id"].as_str().unwrap().to_string()]);
        assert_eq!(theirs["session"], "s-bob");
        assert_eq!(theirs["comments"][0]["delivery"][0]["state"], "claimed");
        assert!(!theirs["presence"].is_null());
        assert_eq!(inbox("demo", inbox_query("@bob")).unwrap()["comments"], json!([]),
            "a live claim is not handed out twice");

        std::env::remove_var("AGENT_ARTIFACTS_DIR");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wait_returns_when_a_comment_arrives() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = scratch_dir();
        std::env::set_var("AGENT_ARTIFACTS_DIR", &dir);
        let mut item = artifact();
        attach(&mut item, "@ann", Some("s-ann"), None, "origin").unwrap();
        save_artifact(&mut item).unwrap();

        let waiter = std::thread::spawn(|| {
            let mut query = inbox_query("@bob");
            query.wait = 3;
            inbox("demo", query).unwrap()
        });
        std::thread::sleep(std::time::Duration::from_millis(400));
        let comment = add_comment("demo", "@bob please look", "owner", None, None, None).unwrap();
        let arrived = waiter.join().unwrap();
        assert_eq!(ids(&arrived), vec![comment["id"].as_str().unwrap().to_string()]);

        std::env::remove_var("AGENT_ARTIFACTS_DIR");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn claim_lease_expires_and_redelivers() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = scratch_dir();
        std::env::set_var("AGENT_ARTIFACTS_DIR", &dir);
        let mut item = artifact();
        attach(&mut item, "@ann", Some("s-ann"), None, "origin").unwrap();
        save_artifact(&mut item).unwrap();
        let comment = add_comment("demo", "@bob fix this", "owner", None, None, None).unwrap();

        let mut query = inbox_query("@bob");
        query.lease = Some(2);
        assert_eq!(ids(&inbox("demo", query).unwrap()), vec![comment["id"].as_str().unwrap().to_string()]);

        // On disk a claim carries its session, time and lease end.
        let raw: Value = serde_json::from_str(&fs::read_to_string(artifact_path("demo")).unwrap()).unwrap();
        let claim = &raw["comments"][0]["claims"]["@bob"];
        assert!(claim.get("session").is_some());
        assert!(claim.get("at").is_some());
        assert!(claim["until"].as_f64().unwrap() > now_secs() as f64);

        let mut expired = load_artifact("demo").unwrap();
        expired.comments[0].claims.get_mut("@bob").unwrap().until = now_secs() as f64 - 1.0;
        expired.presence.get_mut("@bob").unwrap().lease_until = now_secs() as f64 - 1.0;
        save_artifact(&mut expired).unwrap();
        let listed = list_comments("demo", None, false).unwrap();
        assert_eq!(listed[0]["delivery"][0]["state"], "waiting",
            "an expired claim is not a delivery");
        assert!(listed[0]["claims"].as_object().unwrap().is_empty());

        let mut again = inbox_query("@bob");
        again.lease = Some(30);
        assert_eq!(ids(&inbox("demo", again).unwrap()), vec![comment["id"].as_str().unwrap().to_string()],
            "the comment is redeliverable once its lease passed");

        std::env::remove_var("AGENT_ARTIFACTS_DIR");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn release_hands_a_claim_back_and_is_idempotent() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = scratch_dir();
        std::env::set_var("AGENT_ARTIFACTS_DIR", &dir);
        let mut item = artifact();
        attach(&mut item, "@ann", Some("s-ann"), None, "origin").unwrap();
        save_artifact(&mut item).unwrap();
        let comment = add_comment("demo", "@bob fix this", "owner", None, None, None).unwrap();
        let id = comment["id"].as_str().unwrap().to_string();
        let mut query = inbox_query("@bob");
        query.lease = Some(30);
        assert_eq!(ids(&inbox("demo", query).unwrap()), vec![id.clone()]);
        let released = release(&id, "@bob").unwrap();
        assert_eq!(released["delivery"][0]["state"], "queued");
        assert_eq!(release(&id, "@bob").unwrap()["id"], id);
        assert!(release("missing", "@bob").is_err());
        let mut again = inbox_query("@bob");
        again.lease = Some(30);
        assert_eq!(ids(&inbox("demo", again).unwrap()), vec![id.clone()],
            "a released claim is delivered again");
        std::env::remove_var("AGENT_ARTIFACTS_DIR");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reply_requeues_thread_for_other_handles_without_echoing_to_author() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = scratch_dir();
        std::env::set_var("AGENT_ARTIFACTS_DIR", &dir);
        let mut item = artifact();
        attach(&mut item, "@ann", Some("s-ann"), None, "origin").unwrap();
        attach(&mut item, "@bob", Some("s-bob"), None, "origin").unwrap();
        save_artifact(&mut item).unwrap();
        let comment = add_comment("demo", "please review", "owner", None, None,
            Some(vec!["@ann".into(), "@bob".into()])).unwrap();
        let id = comment["id"].as_str().unwrap().to_string();

        for handle in ["@ann", "@bob"] {
            let mut query = inbox_query(handle);
            query.lease = Some(30);
            assert_eq!(ids(&inbox("demo", query).unwrap()), vec![id.clone()]);
        }
        assert_eq!(inbox("demo", inbox_query("@ann")).unwrap()["comments"], json!([]));
        assert_eq!(inbox("demo", inbox_query("@bob")).unwrap()["comments"], json!([]));

        reply(&id, "Here is the follow-up", "@ann").unwrap();

        let mut bob_query = inbox_query("@bob");
        bob_query.lease = Some(30);
        let bob = inbox("demo", bob_query).unwrap();
        assert_eq!(ids(&bob), vec![id.clone()], "the reply requeues the thread for other handles");
        assert_eq!(bob["comments"][0]["replies"][0]["author"], "@ann");
        assert_eq!(inbox("demo", inbox_query("@ann")).unwrap()["comments"], json!([]),
            "the reply author keeps their claim and does not receive an echo");
        assert_eq!(inbox("demo", inbox_query("@bob")).unwrap()["comments"], json!([]),
            "a new claim remains protected by its existing lease");

        std::env::remove_var("AGENT_ARTIFACTS_DIR");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detaching_one_session_keeps_a_live_sibling_of_the_same_handle() {
        let mut item = artifact();
        attach(&mut item, "@ann", Some("s-1"), None, "attached").unwrap();
        attach(&mut item, "@ann", Some("s-2"), None, "attached").unwrap();
        heartbeat(&mut item, "@ann", Some("s-2"), Some(30)).unwrap();
        detach(&mut item, None, Some("s-1")).unwrap();
        assert_eq!(item.presence.get("@ann").map(|p| p.session.as_str()), Some("s-2"));
        assert!(is_live(&item, "@ann"));
    }

    #[test]
    fn all_bypasses_the_open_only_inbox_filter() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = scratch_dir();
        std::env::set_var("AGENT_ARTIFACTS_DIR", &dir);
        let mut item = artifact();
        attach(&mut item, "@ann", Some("s-ann"), None, "origin").unwrap();
        save_artifact(&mut item).unwrap();
        let mine = add_comment("demo", "Mine to keep", "owner", None, None, None).unwrap();
        let other = add_comment("demo", "@bob yours when you can", "owner", None, None, None).unwrap();
        set_status(mine["id"].as_str().unwrap(), "resolved", "owner").unwrap();

        let open = read_inbox("demo", Some("@ann"), None, false, 0).unwrap();
        assert!(open["comments"].as_array().unwrap().is_empty(),
            "resolved threads and other agents' comments are filtered");
        let everything = read_inbox("demo", Some("@ann"), None, true, 0).unwrap();
        assert_eq!(ids(&everything), vec![
            mine["id"].as_str().unwrap().to_string(), other["id"].as_str().unwrap().to_string(),
        ]);

        let mut query = inbox_query("@ann");
        query.include_all = true;
        assert_eq!(ids(&inbox("demo", query).unwrap()), vec![other["id"].as_str().unwrap().to_string()],
            "all claims other agents' open comments, never resolved ones");

        std::env::remove_var("AGENT_ARTIFACTS_DIR");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reopen_requeues_acked_and_claimed_delivery() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = scratch_dir();
        std::env::set_var("AGENT_ARTIFACTS_DIR", &dir);
        let mut item = artifact();
        attach(&mut item, "@ann", Some("s-ann"), None, "origin").unwrap();
        save_artifact(&mut item).unwrap();
        let created = add_comment("demo", "Hello", "owner", None, None,
            Some(vec!["@ann".into(), "@bob".into()])).unwrap();
        let id = created["id"].as_str().unwrap().to_string();
        let mut stored = load_artifact("demo").unwrap();
        stored.comments[0].delivery_acks.insert("@ann".into(), json!({"eventId": id, "receiptHash": "abc"}));
        stored.comments[0].delivery_claims.insert("@bob".into(), json!({"eventId": id, "receiptHash": "def", "until": now_secs() as f64 + 60.0}));
        stored.comments[0].claims.insert("@bob".into(), Claim {
            session: Some("s-bob".into()), at: now_iso(), until: now_secs() as f64 + 60.0,
        });
        save_artifact(&mut stored).unwrap();
        assert_eq!(inbox("demo", inbox_query("@ann")).unwrap()["comments"], json!([]));
        set_status(&id, "resolved", "owner").unwrap();
        let reopened = set_status(&id, "open", "owner").unwrap();
        assert_eq!(reopened["status"], "open");
        assert_eq!(reopened.get("resolvedBy"), Some(&Value::Null));
        let raw: Value = serde_json::from_str(&fs::read_to_string(artifact_path("demo")).unwrap()).unwrap();
        assert!(raw["comments"][0].get("deliveryAcks").is_none());
        assert!(raw["comments"][0].get("deliveryClaims").is_none());
        assert_eq!(raw["comments"][0]["claims"], json!({}));
        assert_eq!(ids(&inbox("demo", inbox_query("@ann")).unwrap()), vec![id.clone()]);
        assert_eq!(ids(&inbox("demo", inbox_query("@bob")).unwrap()), vec![id]);
        std::env::remove_var("AGENT_ARTIFACTS_DIR");
        let _ = fs::remove_dir_all(&dir);
    }
}
