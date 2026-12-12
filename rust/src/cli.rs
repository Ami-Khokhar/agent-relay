//! HTTP client helpers, environment guessing and output formatting for the CLI.

use crate::store;
use serde_json::{json, Map, Value};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::time::Duration;

fn env_first(names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
}

fn clean(text: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in text.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() { out.push(c); dash = false; }
        else if !dash { out.push('-'); dash = true; }
    }
    out.trim_matches('-').to_string()
}

pub fn guess_agent() -> String {
    if let Some(value) = env_first(&["AI_AGENT", "AGENT_NAME"]) { return value.to_lowercase(); }
    if env_first(&["CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT"]).is_some() { return "claude".into(); }
    if env_first(&["CODEX_SANDBOX", "CODEX_HOME"]).is_some() { return "codex".into(); }
    if env_first(&["OPENCODE"]).is_some() { return "opencode".into(); }
    if env_first(&["PI_SESSION_ID", "PI_CODING_AGENT"]).is_some() { return "pi".into(); }
    "agent".into()
}

pub fn guess_model() -> String {
    env_first(&[
        "AGENT_ARTIFACTS_MODEL", "PI_MODEL", "CLAUDE_MODEL", "ANTHROPIC_MODEL",
        "OPENAI_MODEL", "CODEX_MODEL", "GEMINI_MODEL",
    ])
    .unwrap_or_default()
}

pub fn guess_handle() -> String {
    if let Some(value) = env_first(&["AGENT_ARTIFACTS_AS"]) {
        // An explicit identity is authoritative: a bad value must not silently
        // route this agent's comments to some other handle.
        return store::norm_handle(&value).unwrap_or_else(|message| fatal(message));
    }
    let agent = {
        let name = clean(&guess_agent());
        if name.is_empty() { "agent".to_string() } else { name }
    };
    let family = guess_model().split('-').next().map(clean).unwrap_or_default();
    let handle = if !family.is_empty() && family != agent { format!("{}-{}", agent, family) } else { agent };
    // `norm_handle("")` means @owner; an unnamed agent must never publish as
    // the human owner.
    store::norm_handle(&handle).unwrap_or_else(|_| "@agent".into())
}

pub fn guess_session() -> Option<String> {
    env_first(&[
        "AGENT_ARTIFACTS_SESSION", "PI_SESSION_ID", "CLAUDE_SESSION_ID",
        "CODEX_SESSION_ID", "OPENCODE_SESSION_ID",
    ])
}

/// Reuse one CLI session per artifact and handle so repeated calls do not pile up.
pub fn session_for(slug: &str, handle: &str, new: bool) -> String {
    if !new {
        if let Some(session) = guess_session() {
            if handle == guess_handle() { return session; }
        }
    }
    let path = store::state_dir().join(slug).join("cli-sessions.json");
    let _guard = store::guard().unwrap_or_else(|message| fatal(message));
    let mut cache: Map<String, Value> = std::fs::read_to_string(&path).ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned()).unwrap_or_default();
    if !new {
        if let Some(existing) = cache.get(handle).and_then(Value::as_str).filter(|value| !value.is_empty()) {
            return existing.into();
        }
    }
    let session = format!("s-{}", store::random_hex(4));
    cache.insert(handle.into(), json!(session));
    if let Err(error) = store::write_json(&path, &Value::Object(cache)) {
        eprintln!("artifact: cannot save the session cache {}: {}", path.display(), error);
    }
    session
}

pub fn base_url() -> String {
    env_first(&["AGENT_ARTIFACTS_URL"])
        .unwrap_or_else(|| format!("http://127.0.0.1:{}", store::port()))
        .trim_end_matches('/')
        .to_string()
}

pub struct ClientResponse {
    pub status: u16,
    pub body: String,
}

fn parse_response(raw: &[u8]) -> ClientResponse {
    let text = String::from_utf8_lossy(raw).to_string();
    let (head, body) = match text.split_once("\r\n\r\n") {
        Some((head, body)) => (head.to_string(), body.to_string()),
        None => (text, String::new()),
    };
    let status = head.lines().next().unwrap_or("").split_whitespace().nth(1)
        .and_then(|value| value.parse::<u16>().ok()).unwrap_or(0);
    ClientResponse { status, body }
}

pub fn request(base: &str, method: &str, path: &str, body: Option<&str>, timeout: Duration) -> std::io::Result<ClientResponse> {
    let address = base.trim_start_matches("http://").trim_end_matches('/');
    // The CLI's own timeout must cover connecting too, or an unreachable
    // non-loopback host hangs on the OS connect timeout. Try every resolved
    // address, as the Python client does, so localhost may be ::1 or 127.0.0.1.
    let mut last = std::io::Error::new(std::io::ErrorKind::NotFound, "no address");
    let mut connected = None;
    for socket in address.to_socket_addrs()? {
        match TcpStream::connect_timeout(&socket, timeout) {
            Ok(stream) => { connected = Some(stream); break; }
            Err(error) => last = error,
        }
    }
    let mut stream = connected.ok_or(last)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let payload = body.unwrap_or("");
    let mut head = format!(
        "{} {} HTTP/1.1\r\nhost: {}\r\nconnection: close\r\nx-artifacts-client: 1\r\n",
        method, path, address
    );
    if body.is_some() { head.push_str("content-type: application/json\r\n"); }
    head.push_str(&format!("content-length: {}\r\n\r\n", payload.len()));
    stream.write_all(head.as_bytes())?;
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    Ok(parse_response(&raw))
}

pub fn healthy(base: &str, timeout: Duration) -> bool {
    request(base, "GET", "/healthz", None, timeout).is_ok_and(|response| response.status == 200)
}

fn url_authority(base: &str) -> (String, String) {
    let authority = base.trim_start_matches("http://").trim_end_matches('/').split('/').next().unwrap_or("");
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some((host, tail)) = rest.split_once(']') {
            let port = tail.trim_start_matches(':');
            return (host.into(), if port.is_empty() { store::port().to_string() } else { port.to_string() });
        }
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() => (host.into(), port.into()),
        Some((host, _)) => (host.into(), store::port().to_string()),
        None => (authority.into(), store::port().to_string()),
    }
}

pub fn fatal(message: String) -> ! {
    eprintln!("artifact: {}", message);
    std::process::exit(1)
}

pub fn ensure_server() {
    let base = base_url();
    if healthy(&base, Duration::from_millis(800)) { return; }
    let (host, port) = url_authority(&base);
    if !matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1") {
        fatal(format!("{} is not running", base));
    }
    let log_path = store::state_dir().join("server.log");
    if let Some(parent) = log_path.parent() { let _ = std::fs::create_dir_all(parent); }
    let log = std::fs::OpenOptions::new().create(true).append(true).open(&log_path).ok();
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("artifactd"));
    let mut command = std::process::Command::new(exe);
    command.arg("serve")
        .env("AGENT_ARTIFACTS_HOST", &host)
        .env("AGENT_ARTIFACTS_PORT", &port)
        .stdin(std::process::Stdio::null());
    match log {
        Some(file) => {
            let clone = file.try_clone().ok();
            command.stdout(std::process::Stdio::from(file));
            if let Some(clone) = clone { command.stderr(std::process::Stdio::from(clone)); }
        }
        None => { command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()); }
    }
    if let Err(error) = command.spawn() { fatal(format!("could not start the server ({})", error)); }
    for _ in 0..80 {
        if healthy(&base, Duration::from_millis(400)) { return; }
        std::thread::sleep(Duration::from_millis(100));
    }
    let log = std::fs::read_to_string(&log_path).unwrap_or_default();
    let tail = log.lines().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
    let hint = if tail.contains("Address already in use") {
        format!("\nport {} is taken; set AGENT_ARTIFACTS_PORT or AGENT_ARTIFACTS_URL", port)
    } else { String::new() };
    fatal(format!("server did not start{}\n{}", hint, tail));
}

fn decode(response: &ClientResponse) -> Value {
    serde_json::from_str(&response.body).unwrap_or(json!({}))
}

fn error_message(response: &ClientResponse) -> String {
    let parsed = decode(response);
    let code = parsed.get("error").and_then(Value::as_str).unwrap_or("error");
    let message = parsed.get("message").and_then(Value::as_str).unwrap_or("");
    format!("{} {}{}", response.status, code,
            if message.is_empty() { String::new() } else { format!(": {}", message) })
}

pub fn call(method: &str, path: &str, body: Option<&str>, timeout: Duration) -> Value {
    match request(&base_url(), method, path, body, timeout) {
        Ok(response) if response.status == 0 =>
            fatal(format!("malformed response from {}", base_url())),
        Ok(response) if response.status < 400 => serde_json::from_str(&response.body).unwrap_or_else(|_| {
            fatal(format!("malformed JSON response from {} ({} {})", base_url(), response.status, response.body))
        }),
        Ok(response) => fatal(error_message(&response)),
        Err(error) => fatal(format!("cannot reach {} ({})", base_url(), error)),
    }
}

pub fn str_of(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

pub fn int_of(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn delivery_label(state: &str) -> &'static str {
    match state {
        "claimed" => "delivered",
        "queued" => "active, not taken yet",
        "waiting" => "awaits that agent",
        "resolved" => "closed",
        _ => "",
    }
}

pub fn fmt_comment(comment: &Value, index: Option<usize>) -> String {
    let id = str_of(comment, "id");
    let head = match index {
        Some(n) => format!("{}. [{}]", n, id),
        None => format!("[{}]", id),
    };
    let mut lines = vec![format!(
        "{} {} · v{} · {} · {}", head, str_of(comment, "author"),
        int_of(comment, "version"), str_of(comment, "created"), str_of(comment, "status")
    )];
    if let Some(delivery) = comment.get("delivery").and_then(Value::as_array) {
        let parts: Vec<String> = delivery.iter()
            .map(|item| format!("{} {}", str_of(item, "handle"), delivery_label(&str_of(item, "state"))))
            .collect();
        if !parts.is_empty() { lines.push(format!("   to: {}", parts.join(", "))); }
    }
    if let Some(anchor) = comment.get("anchor") {
        let quote = str_of(anchor, "quote");
        let selector = str_of(anchor, "selector");
        if !quote.is_empty() { lines.push(format!("   on: {}", quote.chars().take(160).collect::<String>())); }
        if !selector.is_empty() { lines.push(format!("   at: {}", selector.chars().take(160).collect::<String>())); }
    }
    lines.push(format!("   {}", str_of(comment, "body").replace('\n', "\n   ")));
    if let Some(replies) = comment.get("replies").and_then(Value::as_array) {
        for reply in replies {
            lines.push(format!("   ↳ {}: {}", str_of(reply, "author"), str_of(reply, "body")));
        }
    }
    lines.join("\n")
}

fn join_comments(comments: &[Value]) -> String {
    comments.iter().enumerate()
        .map(|(index, comment)| fmt_comment(comment, Some(index + 1)))
        .collect::<Vec<_>>().join("\n\n")
}

pub fn fmt_comments(value: &Value) -> String {
    match value.get("comments").and_then(Value::as_array) {
        Some(comments) if !comments.is_empty() => join_comments(comments),
        _ => "no comments".into(),
    }
}

pub fn fmt_inbox(value: &Value, handle: &str) -> String {
    match value.get("comments").and_then(Value::as_array) {
        Some(comments) if !comments.is_empty() => join_comments(comments),
        _ => format!("no new comments for {}", handle),
    }
}

pub fn fmt_sessions(sessions: &[Value], origin: Option<&Value>) -> String {
    if sessions.is_empty() { return "no sessions attached".into(); }
    sessions.iter().map(|record| {
        let is_origin = origin.and_then(|o| o.get("session")).and_then(Value::as_str)
            == Some(str_of(record, "id").as_str());
        format!(
            "{:<18} {:<14} {:<7}{}attached {}",
            str_of(record, "handle"), str_of(record, "id"),
            if record.get("live").and_then(Value::as_bool).unwrap_or(false) { "active" } else { "idle" },
            if is_origin { "(origin) " } else { "" }, str_of(record, "attachedAt")
        )
    }).collect::<Vec<_>>().join("\n")
}

fn joins(items: Option<&Vec<Value>>, separator: &str) -> String {
    items.map(|list| list.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(separator))
        .unwrap_or_default()
}

pub fn fmt_list(value: &Value) -> String {
    let Some(items) = value.get("artifacts").and_then(Value::as_array) else { return "no artifacts yet".into() };
    if items.is_empty() { return "no artifacts yet".into(); }
    items.iter().map(|item| {
        let handles = joins(item.get("handles").and_then(Value::as_array), " ");
        format!(
            "{:<30} v{:<3} {} open  {}  {}", str_of(item, "slug"), int_of(item, "currentVersion"),
            int_of(item, "openComments"), if handles.is_empty() { "-".to_string() } else { handles },
            str_of(item, "title")
        )
    }).collect::<Vec<_>>().join("\n")
}

pub fn fmt_map(value: &Value) -> String {
    let Some(items) = value.get("artifacts").and_then(Value::as_array) else { return "no artifacts yet".into() };
    if items.is_empty() { return "no artifacts yet".into(); }
    items.iter().map(|item| {
        let sessions = item.get("sessions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        format!(
            "{}  v{}  {} open  {}\n{}", str_of(item, "slug"), int_of(item, "currentVersion"),
            int_of(item, "openComments"), str_of(item, "title"),
            fmt_sessions(sessions, item.get("origin"))
        )
    }).collect::<Vec<_>>().join("\n\n")
}

pub fn fmt_show(value: &Value) -> String {
    let versions = value.get("versions").and_then(Value::as_array).map(|list| {
        list.iter().map(|version| format!(
            "  v{}  {}  {} bytes  {}{}", int_of(version, "n"), str_of(version, "created"),
            int_of(version, "bytes"), str_of(version, "sha256").chars().take(12).collect::<String>(),
            version.get("by").and_then(Value::as_str).map(|by| format!("  by {}", by)).unwrap_or_default()
        )).collect::<Vec<_>>().join("\n")
    }).unwrap_or_default();
    let handles = joins(value.get("handles").and_then(Value::as_array), ", ");
    format!(
        "{}  ({})  v{}\nreview: {}\nhandles: {}\nversions:\n{}\ncomments: {}",
        str_of(value, "title"), str_of(value, "slug"), int_of(value, "currentVersion"),
        str_of(value, "url"), if handles.is_empty() { "none".to_string() } else { handles },
        versions, int_of(value, "totalComments")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_status_and_body() {
        let response = parse_response(b"HTTP/1.1 404 Not Found\r\ncontent-length: 2\r\n\r\nno");
        assert_eq!((response.status, response.body.as_str()), (404, "no"));
    }

    #[test]
    fn formats_a_comment() {
        let comment = json!({
            "id": "c-abc", "author": "@owner", "version": 3,
            "created": "2026-01-02T03:04:05Z", "status": "open",
            "delivery": [{"handle": "@agent", "state": "claimed"}, {"handle": "@other", "state": "waiting"}],
            "anchor": {"quote": "the number", "selector": "#total"},
            "body": "first line\nsecond line", "replies": [{"author": "@agent", "body": "fixed"}]
        });
        let text = fmt_comment(&comment, Some(2));
        assert!(text.starts_with("2. [c-abc] @owner · v3 · 2026-01-02T03:04:05Z · open"));
        assert!(text.contains("to: @agent delivered, @other awaits that agent"));
        assert!(text.contains("on: the number"));
        assert!(text.contains("at: #total"));
        assert!(text.contains("\n   second line"));
        assert!(text.contains("↳ @agent: fixed"));
    }

    #[test]
    fn formats_sessions_lists_and_show() {
        assert_eq!(fmt_sessions(&[], None), "no sessions attached");
        let sessions = [
            json!({"id": "s-1", "handle": "@agent", "live": true, "attachedAt": "now"}),
            json!({"id": "s-2", "handle": "@owner", "live": false, "attachedAt": "then"}),
        ];
        let text = fmt_sessions(&sessions, Some(&json!({"session": "s-1"})));
        assert!(text.contains("(origin)") && text.contains("idle"));
        let listing = json!({"artifacts": [{"slug": "q4-review", "currentVersion": 2,
            "openComments": 1, "handles": ["@agent"], "title": "Q4 review"}]});
        assert!(fmt_list(&listing).contains("q4-review"));
        assert_eq!(fmt_list(&json!({"artifacts": []})), "no artifacts yet");
        let detail = json!({"slug": "q4-review", "title": "Q4 review", "currentVersion": 2,
            "url": "http://127.0.0.1:43126/a/q4-review", "handles": [], "totalComments": 3,
            "versions": [{"n": 1, "created": "now", "bytes": 42, "sha256": "abcdef0123456789"}]});
        let text = fmt_show(&detail);
        assert!(text.contains("handles: none") && text.contains("abcdef012345") && text.contains("comments: 3"));
    }
}
