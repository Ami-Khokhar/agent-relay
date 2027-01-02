use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, SystemTime},
};
use tiny_http::{Header, Request, Response, StatusCode};

pub(crate) const CODES_PATH: &str = "/v1/page/codes";
pub(crate) const SESSIONS_PATH: &str = "/v1/page/sessions";
pub(crate) const CONTENT_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; form-action 'none'; base-uri 'none'";
const BROWSER: &str = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };

static CODES: Mutex<Secrets> = Mutex::new(Secrets::lasting(Duration::from_secs(60)));
static SESSIONS: Mutex<Secrets> = Mutex::new(Secrets::lasting(Duration::from_secs(12 * 60 * 60)));

struct Secrets {
    life: Duration,
    ends: BTreeMap<String, SystemTime>,
}

impl Secrets {
    const fn lasting(life: Duration) -> Self {
        Self { life, ends: BTreeMap::new() }
    }

    fn issue(&mut self, now: SystemTime) -> Result<String, String> {
        self.ends.retain(|_, end| now < *end);
        let secret = URL_SAFE_NO_PAD.encode(crate::doorway::lifecycle::random::<32>()?);
        self.ends.insert(secret.clone(), now + self.life);
        Ok(secret)
    }

    fn holds(&self, secret: &str, now: SystemTime) -> bool {
        self.ends.get(secret).is_some_and(|end| now < *end)
    }

    fn spend(&mut self, secret: &str, now: SystemTime) -> bool {
        self.ends.remove(secret).is_some_and(|end| now < end)
    }
}

pub(crate) fn has_session(token: &str) -> bool {
    SESSIONS.lock().unwrap().holds(token, SystemTime::now())
}

pub(crate) fn session_may(method: &str, path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').skip(1).collect();
    matches!(
        (method, parts.as_slice()),
        ("GET", ["v1", "status"] | ["v1", "teams"] | ["v1", "teams", _]) | ("POST", ["v1", "decisions", _, "answer"])
    )
}

pub(crate) fn route(method: &str, path: &str, body: &Value, is_owner: bool) -> (u16, Value) {
    let now = SystemTime::now();
    let (field, issued) = match path {
        CODES_PATH if !is_owner => return (403, json!({"error": "forbidden"})),
        CODES_PATH | SESSIONS_PATH if method != "POST" => return (405, json!({"error": "method_not_allowed"})),
        CODES_PATH => ("code", CODES.lock().unwrap().issue(now)),
        SESSIONS_PATH if CODES.lock().unwrap().spend(body["code"].as_str().unwrap_or(""), now) => ("session", SESSIONS.lock().unwrap().issue(now)),
        SESSIONS_PATH => {
            let message = "This code was used, or it is older than a minute. Run agent-relay open again.";
            return (401, json!({"error": "invalid_code", "message": message}));
        }
        _ => return (404, json!({"error": "not_found"})),
    };
    match issued {
        Ok(secret) => (201, json!({field: secret})),
        Err(message) => (500, json!({"error": "internal_error", "message": message})),
    }
}

fn file(path: &str) -> Option<(&'static str, &'static str)> {
    let (kind, text) = match path {
        "/" => ("html", include_str!("web/page/index.html")),
        "/page.css" => ("css", include_str!("web/page/page.css")),
        "/page.js" => ("javascript", include_str!("web/page/page.js")),
        "/session.js" => ("javascript", include_str!("web/session.js")),
        "/board/" | "/board/index.html" => ("html", include_str!("web/board/index.html")),
        "/board/board.css" => ("css", include_str!("web/board/board.css")),
        "/board/board.js" => ("javascript", include_str!("web/board/board.js")),
        _ => return None,
    };
    Some((kind, text))
}

pub(crate) fn serves(path: &str) -> bool {
    path == "/board" || path.starts_with("/board/") || file(path).is_some()
}

pub(crate) fn respond(req: Request, method: &str, path: &str) {
    let (status, name, value, text) = match file(path) {
        _ if method != "GET" => return crate::service::respond_json(req, 405, json!({"error": "method_not_allowed"})),
        _ if path == "/board" => (301, "Location", "/board/".to_owned(), ""),
        Some((kind, text)) => (200, "Content-Type", format!("text/{kind}; charset=utf-8"), text),
        None => return crate::service::respond_json(req, 404, json!({"error": "not_found"})),
    };
    let mut response = Response::from_data(text).with_status_code(StatusCode(status));
    for (name, value) in [
        (name, value.as_str()),
        ("Cache-Control", "no-store"),
        ("Content-Security-Policy", CONTENT_POLICY),
        ("Cross-Origin-Resource-Policy", "same-origin"),
        ("Referrer-Policy", "no-referrer"),
        ("X-Content-Type-Options", "nosniff"),
        ("X-Frame-Options", "DENY"),
    ] {
        response.add_header(Header::from_bytes(name, value).unwrap());
    }
    let _ = req.respond(response);
}

pub(crate) fn open(code: &str) -> Result<(), String> {
    let page = crate::client::base_url()?;
    let mut with_code = page.clone();
    with_code.set_fragment(Some(code));
    let browser = Command::new(BROWSER)
        .arg(with_code.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if browser.is_ok_and(|ended| ended.success()) {
        println!("Opened {page} in your browser.");
    } else {
        println!("No browser could be opened. Open {page} yourself, and enter this code there within one minute:\n{code}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_ends_after_a_minute_and_a_session_after_twelve_hours() {
        let start = SystemTime::now();
        for (secrets, life) in [(&CODES, 60), (&SESSIONS, 12 * 60 * 60)] {
            let mut secrets = secrets.lock().unwrap();
            let (before, end) = (start + Duration::from_secs(life - 1), start + Duration::from_secs(life));
            let (first, second) = (secrets.issue(start).unwrap(), secrets.issue(start).unwrap());
            assert!(secrets.holds(&first, before) && !secrets.holds(&first, end));
            assert!(secrets.spend(&first, before) && !secrets.spend(&first, before));
            assert!(!secrets.spend(&second, end));
            let third = secrets.issue(start).unwrap();
            secrets.issue(end).unwrap();
            assert!(!secrets.ends.contains_key(&third));
        }
    }
}
