use base64::Engine as _;
use std::io::Read;
use std::time::Duration;
use url::Url;

const REFUSAL_LIMIT: usize = 64 * 1024;

pub(crate) fn env_first(names: &[&str]) -> Option<String> {
    names
        .iter()
        .filter_map(|n| std::env::var(n).ok())
        .find(|v| !v.is_empty())
}

pub(crate) fn token_path() -> Option<std::path::PathBuf> {
    env_first(&["AGENT_RELAY_TOKEN_FILE", "A2A_RELAY_TOKEN_FILE"])
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|h| std::path::PathBuf::from(h).join(".config/agent-relay/token"))
        })
}

/// The source tree this executable was built in, if it is still inside one.
pub(crate) fn checkout(executable: &std::path::Path) -> Option<std::path::PathBuf> {
    executable
        .ancestors()
        .find(|dir| dir.join("rust/relay/Cargo.toml").is_file())
        .map(std::path::Path::to_owned)
}

/// Write a new token file where `token` will read it.
/// An existing file is never touched: `token` decides whether it is safe to use.
pub(crate) fn create_token_file() -> Result<(), String> {
    if token_from_environment().is_some() {
        return Ok(());
    }
    create_token_at(&token_path().ok_or("relay token unavailable")?)
}

pub(crate) fn create_token_at(path: &std::path::Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    let failed = |e: std::io::Error| format!("cannot create the token file {}: {e}", path.display());
    let folder = path.parent().ok_or("relay token unavailable")?;
    // Only the token's own folder is private; folders above it get the usual mode.
    std::fs::create_dir_all(folder.parent().unwrap_or(folder)).map_err(failed)?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)
        .map_err(failed)?;
    let value = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(crate::doorway::lifecycle::random::<32>()?);
    write_new(path, &format!("{value}\n")).map_err(failed)
}

/// Creates a private file with all of its text, or leaves the one that is there. A reader, such as
/// another MCP call during the first start, never sees it empty.
fn write_new(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let partial = path.with_file_name(format!(".token-{}", uuid::Uuid::new_v4()));
    let linked = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&partial)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .and_then(|()| std::fs::hard_link(&partial, path));
    let _ = std::fs::remove_file(&partial);
    match linked {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        linked => linked,
    }
}

/// The address the environment names, before any check on it.
fn relay_address() -> String {
    env_first(&["AGENT_RELAY_URL", "A2A_RELAY_URL"]).unwrap_or_else(local_address)
}

pub(crate) fn relay_port() -> String {
    env_first(&["AGENT_RELAY_PORT", "A2A_RELAY_PORT"]).unwrap_or_else(|| crate::development_build::port(43124).to_string())
}

/// How this host reaches a relay that serves with this environment.
pub(crate) fn local_address() -> String {
    let host = env_first(&["AGENT_RELAY_HOST", "A2A_RELAY_HOST"]);
    let host = match host.as_deref() {
        None | Some("0.0.0.0" | "::") => "127.0.0.1".into(),
        Some(host) if host.contains(':') && !host.starts_with('[') => format!("[{host}]"),
        Some(host) => host.to_owned(),
    };
    format!("http://{host}:{}", relay_port())
}

/// What `agent-relay info` prints. It reads no token and no registry.
pub(crate) fn info(executable: &std::path::Path) -> String {
    let executable = std::fs::canonicalize(executable).unwrap_or_else(|_| executable.to_owned());
    // Only a build still inside its source tree has a checkout to name.
    let checkout = checkout(&executable)
        .map_or_else(
            || format!("none (this binary is {})", executable.display()),
            |dir| dir.display().to_string(),
        );
    let token = token_path().map_or_else(|| "unavailable".into(), |p| p.display().to_string());
    format!(
        "relay: {}\nartifact: {}\ntoken: {token}\ncheckout: {checkout}\n",
        relay_address().trim_end_matches('/'),
        crate::releases::discovery::RELEASES_PAGE_URL,
    )
}

fn token_from_environment() -> Option<String> {
    let value = env_first(&["AGENT_RELAY_TOKEN", "A2A_RELAY_TOKEN"])?;
    Some(value.trim().to_owned()).filter(|v| !v.is_empty())
}

pub(crate) fn token() -> Result<String, String> {
    if let Some(value) = token_from_environment() {
        return Ok(value);
    }
    let path = token_path().ok_or("relay token unavailable")?;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&path)
        .map_err(|_| {
            format!(
                "relay token unavailable: no readable token file at {}",
                path.display()
            )
        })?;
    let m = f.metadata().map_err(|_| "relay token unavailable")?;
    if !m.is_file() || !private_token(m.uid(), unsafe { libc::geteuid() }, m.mode(), m.len()) {
        let cure = if m.is_file() && m.uid() == unsafe { libc::geteuid() } && m.len() <= 8192 {
            format!("others can read it. Run `chmod 600 {}`", crate::releases::download::quote(&path.to_string_lossy()))
        } else {
            "it must be a file of yours, of at most 8 KiB".into()
        };
        return Err(format!("unsafe relay token file {}: {cure}", path.display()));
    }
    let mut s = String::new();
    f.read_to_string(&mut s)
        .map_err(|_| "relay token unavailable")?;
    let s = s.trim();
    if s.is_empty() {
        return Err(format!(
            "token file {} is empty; delete it to generate a new token, or set AGENT_RELAY_TOKEN",
            path.display()
        ));
    }
    Ok(s.to_owned())
}

// Apart from the read so a foreign owner can be tested without root.
fn private_token(uid: u32, euid: u32, mode: u32, len: u64) -> bool {
    uid == euid && mode & 0o077 == 0 && len <= 8192
}

pub(crate) fn base_url() -> Result<Url, String> {
    validate_base_url(&relay_address())
}

pub(crate) fn loopback_url(raw: &str) -> Option<Url> {
    let mut u = Url::parse(raw).ok()?;
    // `localhost` is never resolved, so no resolver or hosts file picks where a token or a prompt goes.
    let address = match u.host() {
        Some(url::Host::Domain("localhost")) => Some(std::net::Ipv4Addr::LOCALHOST),
        Some(url::Host::Ipv6(ip)) => ip.to_ipv4_mapped(),
        _ => None,
    };
    if let Some(ip) = address {
        u.set_ip_host(ip.into()).ok()?;
    }
    let loopback = match u.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    (loopback && u.scheme() == "http" && u.username().is_empty() && u.password().is_none()).then_some(u)
}

pub(crate) fn validate_base_url(raw: &str) -> Result<Url, String> {
    loopback_url(raw)
        .filter(|u| u.path() == "/" && u.query().is_none() && u.fragment().is_none())
        .ok_or_else(|| "relay URL must be a loopback HTTP origin".into())
}

const TEAM_TOKEN: &str = "AGENT_RELAY_TEAM_TOKEN";
const WORKER_TOKEN: &str = "AGENT_RELAY_WORKER_TOKEN";
pub(crate) const PARENT_TASK: &str = "AGENT_RELAY_PARENT_TASK_ID";
pub(crate) const PROJECT_TOKEN: &str = "AGENT_RELAY_PROJECT_TOKEN";

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Role {
    Owner,
    Worker,
    TeamMember,
    ProjectMember,
}

pub(crate) const LIMITED: [&str; 4] = [TEAM_TOKEN, WORKER_TOKEN, PARENT_TASK, PROJECT_TOKEN];

fn limited_by() -> Option<&'static str> {
    LIMITED.into_iter().find(|name| std::env::var_os(name).is_some())
}

pub(crate) fn is_owner() -> bool {
    limited_by().is_none()
}

pub(crate) fn owner_only() -> Result<(), String> {
    limited_by().map_or(Ok(()), |name| Err(format!("command is available only to the relay owner, and {name} is set here")))
}

pub(crate) fn role() -> Result<Role, String> {
    if let Some(other) = limited_by().filter(|name| *name != PROJECT_TOKEN && std::env::var_os(PROJECT_TOKEN).is_some()) {
        return Err(format!("{PROJECT_TOKEN} and {other} are both set; unset the one that does not belong here"));
    }
    for (name, role, missing) in [
        (TEAM_TOKEN, Role::TeamMember, "empty team token"),
        (WORKER_TOKEN, Role::Worker, "empty worker token"),
        (PARENT_TASK, Role::Worker, "worker token unavailable"),
        (PROJECT_TOKEN, Role::ProjectMember, "empty project token"),
    ] {
        if let Some(value) = std::env::var_os(name) {
            let usable = name != PARENT_TASK && !value.to_string_lossy().trim().is_empty();
            return if usable { Ok(role) } else { Err(missing.into()) };
        }
    }
    Ok(Role::Owner)
}

fn own_credential() -> Result<String, RequestError> {
    let name = match role()? {
        Role::Owner => return owner_token(),
        Role::Worker => WORKER_TOKEN,
        Role::TeamMember => TEAM_TOKEN,
        Role::ProjectMember => PROJECT_TOKEN,
    };
    Ok(std::env::var(name).map_err(|_| format!("{name} is not a text"))?.trim().to_owned())
}

fn task_path_allowed(method: &str, path: &str) -> bool {
    if path.contains(['#', '\\']) || path.chars().any(char::is_control) {
        return false;
    }
    let (pathname, query) = path
        .split_once('?')
        .map_or((path, None), |(p, q)| (p, Some(q)));
    if pathname.contains('%') {
        return false;
    }
    let detail = pathname.strip_prefix("/v1/tasks/").is_some_and(|id| {
        !id.is_empty()
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    });
    let output_ref = |rest: &str| {
        let id = rest
            .strip_suffix("/metadata")
            .or_else(|| rest.strip_suffix("/inspect"))
            .unwrap_or(rest);
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    };
    let output_detail = pathname
        .strip_prefix("/v1/output-references/")
        .is_some_and(output_ref);
    let allowed = match (method, pathname) {
        ("GET", "/v1/agents" | "/v1/tasks" | "/v1/delegation/policy" | "/v1/delegation/usage") => {
            true
        }
        ("POST", "/v1/tasks" | "/v1/tasks/preview") => true,
        ("GET" | "DELETE", _) if detail => true,
        ("GET", _) if output_detail => true,
        _ => false,
    };
    if !allowed {
        return false;
    }
    if let Some(q) = query {
        if method != "GET" || q.is_empty() {
            return false;
        }
        let keys: &[&str] = if pathname == "/v1/tasks" {
            &["sessionId", "status", "limit", "includeOutput"]
        } else if output_detail {
            &["offset", "limit"]
        } else if detail {
            &["waitMs", "includeInput", "includeOutput"]
        } else if pathname == "/v1/delegation/policy" || pathname == "/v1/delegation/usage" {
            &["taskId", "workspace", "sessionId"]
        } else {
            &[]
        };
        let mut seen = std::collections::HashSet::new();
        for (key, value) in url::form_urlencoded::parse(q.as_bytes()) {
            if !keys.contains(&key.as_ref()) || !seen.insert(key.to_string()) {
                return false;
            }
            if key == "waitMs" && (value.is_empty() || !value.bytes().all(|c| c.is_ascii_digit())) {
                return false;
            }
            if (key == "offset" || key == "limit")
                && (value.is_empty()
                    || value.len() > 20
                    || !value.bytes().all(|c| c.is_ascii_digit()))
            {
                return false;
            }
            if (key == "includeInput" || key == "includeOutput") && value != "true" && value != "false" {
                return false;
            }
        }
    }
    true
}

#[derive(Debug)]
pub struct RequestError {
    pub code: Option<String>,
    pub transport: bool,
    pub message: String,
    /// The relay's refusal in the shape that an MCP tool returns to its caller.
    pub reply: Option<serde_json::Value>,
}
impl From<&str> for RequestError {
    fn from(message: &str) -> Self {
        Self {
            code: None,
            transport: false,
            message: message.into(),
            reply: None,
        }
    }
}
impl From<String> for RequestError {
    fn from(message: String) -> Self {
        Self {
            code: None,
            transport: false,
            message,
            reply: None,
        }
    }
}
impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl From<RequestError> for String {
    fn from(error: RequestError) -> Self {
        error.message
    }
}
impl RequestError {
    pub(crate) fn into_reply(self) -> serde_json::Value {
        self.reply.unwrap_or_else(
            || serde_json::json!({"error": "relay_request_failed", "message": self.message}),
        )
    }

    pub(crate) fn tool_result(self) -> serde_json::Value {
        crate::mcp::owner_tools::tool_result(Err(self.into_reply()))
    }
}

/// What `/healthz` reports. It needs no credential, so none is sent and a worker may read it.
pub(crate) fn health(base: &Url, timeout: Duration) -> Option<serde_json::Value> {
    let reply = ureq::AgentBuilder::new()
        .redirects(0)
        .try_proxy_from_env(false)
        .timeout(timeout)
        .build()
        .get(base.join("healthz").ok()?.as_str())
        .call()
        .ok()?;
    (reply.status() < 300).then(|| reply.into_json().ok())?
}

pub(crate) fn decision_request(
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
    wait_ms: u64,
) -> Result<serde_json::Value, RequestError> {
    send_request(&base_url()?, method, path, body, own_credential()?, answer_time(wait_ms))
}

fn answer_time(wait_ms: u64) -> Duration {
    Duration::from_millis(wait_ms.min(3_600_000)).saturating_add(Duration::from_secs(10))
}

pub fn task_request(
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
    wait_ms: u64,
) -> Result<serde_json::Value, RequestError> {
    if !task_path_allowed(method, path) {
        return Err("invalid task path".into());
    }
    if matches!(role()?, Role::TeamMember | Role::ProjectMember) {
        return Err("owner or worker API unavailable to a member of a team or a project".into());
    }
    send_request(&base_url()?, method, path, body, own_credential()?, answer_time(wait_ms))
}

pub fn request(
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
) -> Result<serde_json::Value, RequestError> {
    owner_request(method, path, body, Duration::from_secs(10))
}

pub(crate) fn owner_request(
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
    timeout: Duration,
) -> Result<serde_json::Value, RequestError> {
    check_owner_path(path)?;
    let credential = owner_token()?;
    send_request(&base_url()?, method, path, body, credential, timeout)
}

pub(crate) fn owner_request_to(
    base: &Url,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
    timeout: Duration,
) -> Result<serde_json::Value, RequestError> {
    check_owner_path(path)?;
    send_request(base, method, path, body, token.into(), timeout)
}

fn check_owner_path(path: &str) -> Result<(), RequestError> {
    if !is_owner() {
        return Err("owner API unavailable in worker or team context".into());
    }
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.contains('#')
        || path.contains('\\')
        || path.chars().any(char::is_control)
    {
        return Err("invalid relay path".into());
    }
    Ok(())
}

/// The owner's token. A first run has none until the relay it starts on demand creates it.
fn owner_token() -> Result<String, RequestError> {
    let missing = |path| std::fs::symlink_metadata(path).is_err();
    if token_from_environment().is_none() && token_path().is_some_and(missing) {
        let base = base_url()?;
        if !start_relay(&base)? && health(&base, Duration::from_secs(2)).is_none() {
            return Err(unreachable(not_running(&base)));
        }
    }
    Ok(token()?)
}

/// `true` once a relay answers. An error names what kept one from being started.
fn start_relay(base: &Url) -> Result<bool, RequestError> {
    crate::autostart::maybe_start(base).map_err(unreachable)
}

pub(crate) fn not_running(base: &Url) -> String {
    let address = base.origin().ascii_serialization();
    if !is_owner() {
        return format!("Relay is not running at {address}. Only its owner can start it, so say this in your result.");
    }
    if let Some(step) = crate::diagnostics::service_on_another_port(base) {
        return format!("Relay is not running at {address}.\n{step}");
    }
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let start = match crate::install::service_definition::defined_relay(&home) {
        Some(_) => "agent-relay install",
        None => "agent-relay serve",
    };
    format!("Relay is not running at {address}.\nStart it with `{start}`, or see why with `agent-relay diagnose`.")
}

fn unreachable(message: String) -> RequestError {
    RequestError {
        code: None,
        transport: true,
        reply: Some(serde_json::json!({"error": "relay_unreachable", "message": message})),
        message,
    }
}

fn refused(error: &ureq::Error) -> bool {
    std::iter::successors(Some(error as &dyn std::error::Error), |e| e.source())
        .filter_map(|e| e.downcast_ref::<std::io::Error>())
        .any(|e| e.kind() == std::io::ErrorKind::ConnectionRefused)
}

fn unanswered(method: &str, path: &str) -> RequestError {
    let list = match (method, path) {
        ("POST", "/v1/tasks") => "list_tasks by requestId or sessionId",
        ("POST", "/v1/workflows") => "list_workflows by sessionId",
        _ => return "relay request failed".into(),
    };
    format!("relay request failed: no full answer came, but the relay may already have accepted this. Check {list} before you submit again").into()
}

fn send_request(
    base: &Url,
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
    credential: String,
    timeout: Duration,
) -> Result<serde_json::Value, RequestError> {
    let url = base.join(path).map_err(|_| "invalid relay path")?;
    if url.origin() != base.origin() {
        return Err("invalid relay path".into());
    }
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .try_proxy_from_env(false)
        .timeout(timeout)
        .build();
    let req = agent
        .request(method, url.as_str())
        .set("Authorization", &format!("Bearer {credential}"));
    let send = || match body {
        Some(v) => req.clone().send_json(v),
        None => req.clone().call(),
    };
    let mut response = send();
    // Only a refused connection is sent again: not a byte of it reached a relay.
    if matches!(&response, Err(e) if refused(e)) && start_relay(base)? {
        response = send();
    }
    let response = match response {
        Ok(r) => r,
        Err(ureq::Error::Status(code, response)) => {
            let mut data = Vec::new();
            let _ = response.into_reader().take(REFUSAL_LIMIT as u64 + 1).read_to_end(&mut data);
            let payload = if data.len() <= REFUSAL_LIMIT {
                serde_json::from_slice::<serde_json::Value>(&data).ok()
            } else {
                None
            };
            let relay_code = payload
                .as_ref()
                .and_then(|v| v.get("error"))
                .and_then(|v| v.as_str())
                .filter(|s| {
                    !s.is_empty()
                        && s.len() <= 64
                        && s.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                        && !s.contains(&credential)
                })
                .map(str::to_owned);
            let advice = match relay_code.as_deref() {
                Some("invalid_wait") => " - retry with a shorter wait and check /healthz limits.maxWaitMs where available",
                Some("agent_not_launchable") => " - the command or folder of this worker is missing, so no task was created. get_relay_status with its agentId, or `agent-relay diagnose --agent ID`, shows which",
                _ => "",
            };
            let text = |key: &str| {
                payload
                    .as_ref()
                    .and_then(|v| v.get(key))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty() && !s.contains(&credential))
            };
            let message = match (&relay_code, text("message")) {
                (Some(c), Some(said)) => format!("{}{advice} (HTTP {code}: {c})", said.replace(char::is_control, " ")),
                (Some(c), None) => format!("relay returned HTTP {code}: {c}{advice}"),
                (None, _) => format!("relay returned HTTP {code}"),
            };
            let error = text("error").unwrap_or("relay_request_failed");
            let reply = serde_json::json!({
                "error": error,
                "message": format!("{}{advice}", text("message").unwrap_or(error)),
                "status": code,
            });
            return Err(RequestError {
                code: relay_code,
                transport: false,
                message,
                reply: Some(reply),
            });
        }
        Err(e) if e.kind() == ureq::ErrorKind::ConnectionFailed => {
            return Err(unreachable(not_running(base)))
        }
        Err(_) => {
            return Err(RequestError {
                transport: true,
                ..unanswered(method, path)
            })
        }
    };
    let mut data = Vec::new();
    response
        .into_reader()
        .take(8 * 1024 * 1024 + 1)
        .read_to_end(&mut data)
        .map_err(|_| unanswered(method, path))?;
    if data.len() > 8 * 1024 * 1024 {
        return Err("relay response too large".into());
    }
    serde_json::from_slice(&data).map_err(|_| "invalid relay JSON response".into())
}

#[cfg(test)]
mod tests {
    use super::{private_token, validate_base_url, write_new};

    #[test]
    fn a_new_token_file_is_never_seen_empty() {
        let folder = crate::testing::temp_dir().join(format!("relay-token-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&folder).unwrap();
        for i in 0..200 {
            let path = folder.join(i.to_string());
            let watched = path.clone();
            let reader = std::thread::spawn(move || loop {
                if let Ok(text) = std::fs::read_to_string(&watched) {
                    return text;
                }
            });
            write_new(&path, "first").unwrap();
            assert_eq!(reader.join().unwrap(), "first");
            write_new(&path, "second").unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");
        }
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 200);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_token_file_owned_by_another_user_is_refused() {
        assert!(private_token(501, 501, 0o100600, 32));
        assert!(!private_token(502, 501, 0o100600, 32));
    }

    #[test]
    fn accepts_only_loopback_http_origins() {
        for value in [
            "http://127.0.0.1:43124",
            "http://127.1.2.3",
            "http://[::1]:43124",
        ] {
            assert!(validate_base_url(value).is_ok(), "{value}");
        }
        for value in ["http://localhost:43124", "http://LocalHost:43124/", "http://[::ffff:127.0.0.1]:43124"] {
            let url = validate_base_url(value).unwrap();
            assert_eq!(url.as_str(), "http://127.0.0.1:43124/", "{value}");
        }
        for value in [
            "http://localhost.",
            "http://localhost.example.com",
            "http://[::ffff:192.0.2.1]",
            "http://0.0.0.0",
            "http://example.com",
            "https://127.0.0.1",
            "http://127.0.0.1@evil.example",
            "http://127.0.0.1/path",
            "http://127.0.0.1/?x=1",
            "http://127.0.0.1/#x",
        ] {
            assert!(validate_base_url(value).is_err(), "{value}");
        }
    }
}

#[cfg(test)]
mod task_tests {
    use super::task_path_allowed;
    #[test]
    fn restricts_task_routes_and_normalization() {
        for (m, p) in [
            ("GET", "/v1/agents"),
            ("GET", "/v1/tasks"),
            ("POST", "/v1/tasks"),
            ("GET", "/v1/delegation/policy"),
            ("GET", "/v1/delegation/usage"),
            ("GET", "/v1/tasks/abc?waitMs=10"),
            ("DELETE", "/v1/tasks/abc"),
        ] {
            assert!(task_path_allowed(m, p), "{m} {p}");
        }
        for p in [
            "/v1/tasks/..",
            "/v1/tasks/%2e%2e",
            "/v1/tasks/a/../b",
            "//v1/tasks",
            "/v1/tasks/a?waitMs=1&x=2",
        ] {
            assert!(!task_path_allowed("GET", p), "{p}");
        }
        assert!(!task_path_allowed("POST", "/v1/agents"));
        assert!(task_path_allowed(
            "GET",
            "/v1/tasks?sessionId=a%2Fb&status=active&limit=2"
        ));
        assert!(task_path_allowed("GET", "/v1/tasks/abc?includeInput=true"));
        assert!(task_path_allowed("POST", "/v1/tasks/preview"));
        assert!(task_path_allowed("GET", "/v1/tasks/abc?includeOutput=false"));
        assert!(task_path_allowed("GET", "/v1/tasks?includeOutput=false"));
        assert!(!task_path_allowed("GET", "/v1/tasks/abc?includeOutput=yes"));
        assert!(task_path_allowed(
            "GET",
            "/v1/delegation/policy?workspace=a%2Fb&taskId=x"
        ));
        assert!(!task_path_allowed("GET", "/v1/tasks?limit=1&limit=2"));
        assert!(task_path_allowed(
            "GET",
            "/v1/output-references/abc-1/metadata"
        ));
        assert!(task_path_allowed(
            "GET",
            "/v1/output-references/abc-1?offset=0&limit=128"
        ));
        assert!(!task_path_allowed(
            "GET",
            "/v1/output-references/abc-1?offset=-1"
        ));
        assert!(!task_path_allowed("GET", "/v1/output-references/../x"));
        assert!(!task_path_allowed("POST", "/v1/output-references/abc-1"));
        assert!(!task_path_allowed(
            "GET",
            "/v1/output-references/abc-1?path=/etc/passwd"
        ));
        assert!(!task_path_allowed("GET", "/v1/tasks?unknown=1"));
    }
}

fn team_path_allowed(method: &str, path: &str) -> bool {
    if path.contains(['#', '\\', '%']) || path.chars().any(char::is_control) {
        return false;
    }
    let (pathname, query) = path
        .split_once('?')
        .map_or((path, None), |(p, q)| (p, Some(q)));
    let Some(rest) = pathname.strip_prefix("/v1/teams/") else {
        return false;
    };
    let parts: Vec<_> = rest.split('/').collect();
    let id_ok = |id: &str| {
        !id.is_empty()
            && id != "."
            && id != ".."
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-~.".contains(&b))
    };
    let allowed = match parts.as_slice() {
        [id] => method == "GET" && id_ok(id),
        [id, "inbox" | "requests"] => method == "GET" && id_ok(id),
        [id, "messages" | "ack"] => method == "POST" && id_ok(id),
        _ => false,
    };
    allowed
        && match query {
            None => true,
            Some(q) => {
                parts.len() == 2
                    && parts[1] == "inbox"
                    && matches!(q, "unreadOnly=true" | "unreadOnly=false")
            }
        }
}

pub fn team_request(
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
) -> Result<serde_json::Value, RequestError> {
    if !team_path_allowed(method, path) {
        return Err("invalid team path".into());
    }
    let token = std::env::var("AGENT_RELAY_TEAM_TOKEN").map_err(|_| "team token unavailable")?;
    let token = token.trim();
    if token.is_empty() {
        return Err("empty team token".into());
    }
    send_request(
        &base_url()?,
        method,
        path,
        body,
        token.to_owned(),
        Duration::from_secs(10),
    )
}

#[cfg(test)]
mod team_tests {
    use super::team_path_allowed;
    #[test]
    fn participant_routes_are_strictly_scoped() {
        for (m, p) in [
            ("GET", "/v1/teams/abc"),
            ("GET", "/v1/teams/abc/inbox?unreadOnly=true"),
            ("GET", "/v1/teams/abc/requests"),
            ("POST", "/v1/teams/abc/messages"),
            ("POST", "/v1/teams/abc/ack"),
        ] {
            assert!(team_path_allowed(m, p));
        }
        for (m, p) in [
            ("GET", "/v1/teams"),
            ("GET", "/v1/teams/../inbox"),
            ("GET", "/v1/teams/%2e%2e/inbox"),
            ("GET", "/v1/teams/a/inbox?unreadOnly=true&x=1"),
            ("POST", "/v1/teams/a/phase"),
            ("GET", "/v1/teams/a/messages"),
        ] {
            assert!(!team_path_allowed(m, p), "{m} {p}");
        }
    }
}
