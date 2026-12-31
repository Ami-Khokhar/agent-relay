//! Explicit terminal-launched, read-only loopback owner console.
use clap::Args;
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::MetadataExt,
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
const API: &str = "/api/console/v1";
#[derive(Args)]
pub(crate) struct Console {
    #[arg(long)]
    inbox_state: PathBuf,
    #[arg(long)]
    local_state: PathBuf,
    #[arg(long, default_value_t = 43130)]
    port: u16,
    #[arg(long)]
    team_db: Option<PathBuf>,
    #[arg(long)]
    show_conversation_text: bool,
    #[arg(long)]
    allow_key_management: bool,
    #[arg(long)]
    allow_job_denial: bool,
    #[arg(long)]
    release_installation: Option<PathBuf>,
    #[arg(long)]
    release_installed: Option<String>,
    #[arg(skip)]
    owner_token: Option<String>,
}
/// Parse a `/terminal/sessions/{sid}/{action}` suffix into (sid, action).
fn term_route(suffix: &str) -> Option<(String, String)> {
    let rest = suffix.strip_prefix("/terminal/sessions/")?;
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() != 2 || !crate::doorway_read::name(parts[0]) {
        return None;
    }
    Some((parts[0].to_owned(), parts[1].to_owned()))
}
/// Parse `/chat/sessions/{sid}/{events|permissions}` for GET routes.
fn chat_session_get(suffix: &str) -> Option<(String, &'static str)> {
    let rest = suffix.strip_prefix("/chat/sessions/")?;
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() != 2 || !crate::doorway_read::name(parts[0]) {
        return None;
    }
    let action = match parts[1] { "events" => "events", "permissions" => "permissions", _ => return None };
    Some((parts[0].to_owned(), action))
}
/// Parse `/chat/sessions/{sid}/{turn|cancel|close|permissions/answer}` for POST routes.
fn chat_session_post(suffix: &str) -> Option<(String, &'static str)> {
    let rest = suffix.strip_prefix("/chat/sessions/")?;
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() == 2 && crate::doorway_read::name(parts[0]) {
        let action = match parts[1] { "turn" => "turn", "cancel" => "cancel", "close" => "close", _ => return None };
        return Some((parts[0].to_owned(), action));
    }
    if parts.len() == 3 && crate::doorway_read::name(parts[0]) && parts[1] == "permissions" && parts[2] == "answer" {
        return Some((parts[0].to_owned(), "answer"));
    }
    None
}
fn query_params(path: &str) -> Vec<(String, String)> {
    let Some((_, q)) = path.split_once('?') else { return Vec::new() };
    q.split('&')
        .filter_map(|p| p.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned())))
        .collect()
}
fn term_forbidden(term: &crate::console_terminal::Terminals, sid: &str, data: &Value) -> bool {
    !data["attachId"].as_str().is_some_and(|a| term.active(sid, a))
}
struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}
impl Request {
    fn values(&self, key: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect()
    }
    fn origin(&self, authority: &str, mutation: bool) -> bool {
        let origin = self.values("origin");
        let fetch = self.values("sec-fetch-site");
        self.values("host") == [authority]
            && (origin.is_empty() || origin == [format!("http://{authority}")])
            && (fetch.is_empty() || fetch == ["same-origin"] || fetch == ["none"])
            && (!mutation || origin == [format!("http://{authority}")])
    }
    fn cookie(&self) -> Option<&str> {
        let cookies = self.values("cookie");
        if cookies.len() != 1 {
            return None;
        }
        let mut found = None;
        for item in cookies[0].split(';') {
            let (k, v) = item.trim().split_once('=')?;
            if k.trim() == "relay_console" {
                if found.is_some() {
                    return None;
                }
                found = Some(v.trim());
            }
        }
        found
    }
    fn payload(&self) -> Option<Value> {
        let lengths = self.values("content-length");
        let types = self.values("content-type");
        if !self.values("transfer-encoding").is_empty()
            || lengths.len() != 1
            || lengths[0].is_empty()
            || lengths[0].len() > 4
            || lengths[0].starts_with('0')
            || !lengths[0].bytes().all(|b| b.is_ascii_digit())
            || types != ["application/json"]
            || lengths[0].parse::<usize>().ok()? != self.body.len()
            || self.body.is_empty()
            || self.body.len() > 8192
        {
            return None;
        }
        let value = serde_json::from_slice::<crate::doorway_sync::Strict>(&self.body)
            .ok()?
            .0;
        if !value.is_object() {
            return None;
        }
        Some(value)
    }
}
fn read_request(stream: &mut TcpStream) -> Result<Request, ()> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut raw = Vec::new();
    let mut byte = [0u8; 1];
    while !raw.ends_with(b"\r\n\r\n") {
        let remain = deadline.checked_duration_since(Instant::now()).ok_or(())?;
        stream.set_read_timeout(Some(remain)).map_err(|_| ())?;
        if raw.len() >= 16384 || stream.read_exact(&mut byte).is_err() {
            return Err(());
        }
        raw.push(byte[0]);
    }
    let text = std::str::from_utf8(&raw).map_err(|_| ())?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next().ok_or(())?.split(' ');
    let method = first.next().ok_or(())?.to_owned();
    let path = first.next().ok_or(())?.to_owned();
    let version = first.next().ok_or(())?;
    if first.next().is_some() || !["HTTP/1.0", "HTTP/1.1"].contains(&version) {
        return Err(());
    }
    let mut headers = Vec::new();
    for line in lines.filter(|l| !l.is_empty()) {
        let (k, v) = line.split_once(':').ok_or(())?;
        if k.is_empty()
            || !k
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            || v.bytes().any(|b| b < 32 && b != b'\t')
        {
            return Err(());
        }
        headers.push((k.to_ascii_lowercase(), v.trim().to_owned()));
    }
    let lengths: Vec<_> = headers
        .iter()
        .filter(|(k, _)| k == "content-length")
        .map(|(_, v)| v.as_str())
        .collect();
    if headers.iter().any(|(k, _)| k == "transfer-encoding") || lengths.len() > 1 {
        return Err(());
    }
    let len = if lengths.is_empty() {
        0
    } else {
        let v = lengths[0];
        if v.is_empty() || v.len() > 4 || !v.bytes().all(|b| b.is_ascii_digit()) {
            return Err(());
        }
        v.parse::<usize>().map_err(|_| ())?
    };
    if len > 8192 {
        return Err(());
    }
    let mut body = vec![0; len];
    let mut pos = 0;
    while pos < len {
        let remain = deadline.checked_duration_since(Instant::now()).ok_or(())?;
        stream.set_read_timeout(Some(remain)).map_err(|_| ())?;
        let n = stream.read(&mut body[pos..]).map_err(|_| ())?;
        if n == 0 {
            return Err(());
        }
        pos += n;
    }
    Ok(Request {
        method,
        path,
        headers,
        body,
    })
}
fn respond(stream: &mut TcpStream, code: u16, mime: &str, body: &[u8], cookie: Option<&str>) {
    let reason = match code {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        _ => "Service Unavailable",
    };
    let cookie=cookie.map(|v|format!("Set-Cookie: relay_console={v}; HttpOnly; SameSite=Strict; Path=/api/console/; Max-Age={}\r\n",if v.is_empty(){0}else{900})).unwrap_or_default();
    let head=format!("HTTP/1.1 {code} {reason}\r\nContent-Type: {mime}; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nCross-Origin-Resource-Policy: same-origin\r\nX-Frame-Options: DENY\r\nContent-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; form-action 'none'; base-uri 'none'\r\n{cookie}Connection: close\r\n\r\n",body.len());
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let _ = stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(body));
}
fn json_response(stream: &mut TcpStream, code: u16, body: Value, cookie: Option<&str>) {
    respond(
        stream,
        code,
        "application/json",
        serde_json::to_string(&body).unwrap_or_default().as_bytes(),
        cookie,
    )
}
fn fail(stream: &mut TcpStream, code: u16, error: &str) {
    json_response(stream, code, json!({"error":error}), None)
}
fn handle(
    stream: &mut TcpStream,
    cfg: &Console,
    authority: &str,
    session: &mut crate::console_session::Session,
    term: &crate::console_terminal::Terminals,
) {
    let Ok(req) = read_request(stream) else {
        fail(stream, 400, "invalid_request");
        return;
    };
    let mutation = req.method == "POST" || req.method == "DELETE";
    if !req.origin(authority, mutation) {
        fail(stream, 403, "origin_not_allowed");
        return;
    }
    if req.method == "GET" {
        let asset = match req.path.as_str() {
            "/console/" | "/console/index.html" => Some((
                "text/html",
                include_bytes!("../../../src/console/index.html").as_slice(),
            )),
            "/console/console.js" => Some((
                "text/javascript",
                include_bytes!("../../../src/console/console.js").as_slice(),
            )),
            "/console/console.css" => Some((
                "text/css",
                include_bytes!("../../../src/console/console.css").as_slice(),
            )),
            "/console/vendor/xterm.js" => Some((
                "text/javascript",
                include_bytes!("../../../src/console/vendor/xterm.js").as_slice(),
            )),
            "/console/vendor/xterm.css" => Some((
                "text/css",
                include_bytes!("../../../src/console/vendor/xterm.css").as_slice(),
            )),
            _ => None,
        };
        if let Some((mime, data)) = asset {
            respond(stream, 200, mime, data, None);
            return;
        }
        let pathname = req.path.split('?').next().unwrap_or(&req.path);
        let suffix = pathname.strip_prefix(API).unwrap_or("");
        let is_term_list = suffix == "/terminal/sessions";
        let term_get = term_route(suffix).filter(|(_, a)| a == "output");
        let chat_get = chat_session_get(suffix);
        let is_chat_get = suffix == "/chat/agents" || suffix == "/chat/sessions" || chat_get.is_some();
        if !is_term_list
            && term_get.is_none()
            && !is_chat_get
            && suffix != "/session"
            && suffix != "/summary"
            && !suffix.starts_with("/conversations/")
        {
            fail(stream, 404, "not_found");
            return;
        }
        let Some(csrf) = req.cookie().and_then(|c| session.valid(c, None)) else {
            fail(stream, 401, "session_required");
            return;
        };
        if is_term_list {
            let sessions = crate::console_terminal::list(cfg.owner_token.as_deref()).unwrap_or_default();
            let has_chat = sessions.iter().any(|s| s["availableViews"].as_array().is_some_and(|v| v.iter().any(|x| x == "chat")));
            let views = if has_chat { json!(["chat", "terminal"]) } else { json!(crate::console_terminal::AVAILABLE_VIEWS) };
            json_response(stream, 200, json!({"ok": true, "views": views, "sessions": sessions}), None);
            return;
        }
        let tok = cfg.owner_token.as_deref();
        if suffix == "/chat/agents" {
            match crate::console_chat::agents(tok) {
                Ok(value) => json_response(stream, 200, value, None),
                Err((code, error)) => fail(stream, code, &error),
            }
            return;
        }
        if suffix == "/chat/sessions" {
            match crate::console_chat::list_sessions(tok) {
                Ok(value) => json_response(stream, 200, value, None),
                Err((code, error)) => fail(stream, code, &error),
            }
            return;
        }
        if let Some((sid, action)) = chat_get {
            match action {
                "events" => {
                    let params = query_params(&req.path);
                    let cursor = match params.iter().find(|(n, _)| n == "cursor").map(|(_, v)| v.as_str()) {
                        None => 0,
                        Some(v) if !v.is_empty() && v.len() <= 20 && v.bytes().all(|b| b.is_ascii_digit()) => v.parse().unwrap_or(0),
                        _ => { fail(stream, 400, "invalid_request"); return; }
                    };
                    match crate::console_chat::events(tok, &sid, cursor) {
                        Ok(value) => json_response(stream, 200, value, None),
                        Err((code, error)) => fail(stream, code, &error),
                    }
                }
                "permissions" => match crate::console_chat::permissions(tok, &sid) {
                    Ok(value) => json_response(stream, 200, value, None),
                    Err((code, error)) => fail(stream, code, &error),
                },
                _ => fail(stream, 404, "not_found"),
            }
            return;
        }
        if let Some((sid, _)) = term_get {
            let params = query_params(&req.path);
            let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
            if !get("attachId").is_some_and(|a| term.active(&sid, a)) {
                fail(stream, 403, "forbidden");
                return;
            }
            let digits = |k: &str, dflt: u64| -> Option<u64> {
                match get(k) {
                    None => Some(dflt),
                    Some(v) if !v.is_empty() && v.len() <= 20 && v.bytes().all(|b| b.is_ascii_digit()) => v.parse().ok(),
                    _ => None,
                }
            };
            let (Some(cursor), Some(limit)) = (digits("cursor", 0), digits("limit", 4096)) else {
                fail(stream, 400, "invalid_request");
                return;
            };
            match crate::console_terminal::call(cfg.owner_token.as_deref(), json!({"op": "read", "sessionId": sid, "cursor": cursor, "limit": limit.min(8192)})) {
                Ok(r) if r["ok"] == true => json_response(stream, 200, json!({"ok": true, "data": r["data"], "cursor": r["cursor"], "oldestOffset": r["oldestOffset"], "droppedBytes": r["droppedBytes"], "alive": r["alive"], "exitCode": r["exitCode"]}), None),
                Ok(_) => fail(stream, 404, "not_found"),
                Err(_) => fail(stream, 503, "terminal_unavailable"),
            }
            return;
        }
        if suffix == "/session" {
            json_response(stream, 200, json!({"csrf":csrf}), None);
            return;
        }
        if suffix == "/summary" {
            let result = (|| {
                let advertised = crate::doorway_authority::advertised(&cfg.inbox_state)?;
                let names = advertised
                    .as_object()
                    .ok_or("invalid profiles")?
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>();
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|_| "invalid clock")?
                    .as_secs() as i64;
                crate::console_data::summary(
                    &cfg.inbox_state,
                    &cfg.local_state,
                    cfg.team_db.as_deref(),
                    &names,
                    now,
                    cfg.show_conversation_text,
                    cfg.allow_key_management,
                    cfg.allow_job_denial,
                )
            })();
            match result {
                Ok(mut value) => {
                    if let Some(obj) = value.as_object_mut() {
                        let now = crate::release_notices::release_now();
                        obj.insert("release".into(), release_section(cfg, now));
                    }
                    json_response(stream, 200, value, None)
                }
                Err(_) => fail(stream, 503, "lab_unavailable"),
            };
            return;
        }
        let parts = suffix
            .trim_start_matches("/conversations/")
            .split('/')
            .collect::<Vec<_>>();
        if parts.len() != 2 || !parts.iter().all(|s| crate::doorway_read::name(s)) {
            fail(stream, 404, "not_found");
            return;
        }
        if !cfg.show_conversation_text {
            fail(stream, 403, "conversation_text_disabled");
            return;
        }
        match cfg
            .team_db
            .as_deref()
            .and_then(|p| crate::console_data::thread_messages(p, parts[0], parts[1], true).ok())
        {
            Some(value) => json_response(stream, 200, value, None),
            None => fail(stream, 404, "not_found"),
        };
        return;
    }
    let suffix = req.path.strip_prefix(API).unwrap_or("");
    if req.method == "POST" && suffix == "/session" {
        let code = req.payload().and_then(|v| {
            v.as_object()
                .filter(|o| o.len() == 1)
                .and_then(|o| o.get("code"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
        let Some(code) = code else {
            fail(stream, 400, "invalid_request");
            return;
        };
        match session.exchange(&code) {
            Some((cookie, csrf)) => json_response(stream, 200, json!({"csrf":csrf}), Some(&cookie)),
            None => fail(stream, 401, "invalid_or_expired_code"),
        };
        return;
    }
    if req.method == "POST"
        && (suffix == "/chat/sessions" || suffix == "/chat/preference" || chat_session_post(suffix).is_some())
    {
        let csrf = req.values("x-console-csrf");
        if csrf.len() != 1
            || req.cookie().and_then(|c| session.valid(c, Some(csrf[0]))).is_none()
        {
            fail(stream, 403, "session_or_csrf_required");
            return;
        }
        let Some(data) = req.payload() else {
            fail(stream, 400, "invalid_request");
            return;
        };
        let tok = cfg.owner_token.as_deref();
        if suffix == "/chat/sessions" {
            let (code, body) = crate::console_chat::start_session(tok, &data);
            json_response(stream, code, body, None);
            return;
        }
        if suffix == "/chat/preference" {
            match crate::console_chat::preference(tok, &data) {
                Ok(value) => json_response(stream, 200, value, None),
                Err((code, error)) => fail(stream, code, &error),
            }
            return;
        }
        let (sid, action) = chat_session_post(suffix).unwrap();
        let result = match action {
            "turn" => crate::console_chat::submit_turn(tok, &sid, &data),
            "cancel" => crate::console_chat::cancel(tok, &sid, &data),
            "close" => crate::console_chat::close(tok, &sid, &data),
            "answer" => crate::console_chat::answer(tok, &sid, &data),
            _ => Err((404, "not_found".into())),
        };
        match result {
            Ok(value) => json_response(stream, 200, value, None),
            Err((code, error)) => fail(stream, code, &error),
        }
        return;
    }
    if req.method == "POST" && term_route(suffix).is_some() {
        let csrf = req.values("x-console-csrf");
        if csrf.len() != 1
            || req.cookie().and_then(|c| session.valid(c, Some(csrf[0]))).is_none()
        {
            fail(stream, 403, "session_or_csrf_required");
            return;
        }
        let (sid, action) = term_route(suffix).unwrap();
        let Some(data) = req.payload() else {
            fail(stream, 400, "invalid_request");
            return;
        };
        let tok = cfg.owner_token.as_deref();
        match action.as_str() {
            "attach" => {
                let takeover = match data.get("takeover") {
                    None => false,
                    Some(v) => match v.as_bool() { Some(b) => b, None => { fail(stream, 400, "invalid_request"); return; } },
                };
                if data.as_object().is_some_and(|o| !o.keys().all(|k| k == "takeover")) {
                    fail(stream, 400, "invalid_request");
                    return;
                }
                let (code, body) = term.attach(tok, &sid, takeover);
                json_response(stream, code, body, None);
            }
            "input" => {
                let text = data["data"].as_str();
                if term_forbidden(term, &sid, &data) {
                    fail(stream, 403, "forbidden");
                } else if text.is_none_or(|t| t.len() > 8192) {
                    fail(stream, 400, "invalid_request");
                } else {
                    match crate::console_terminal::call(tok, json!({"op": "write", "sessionId": sid, "data": text.unwrap()})) {
                        Ok(r) if r["ok"] == true => json_response(stream, 200, json!({"ok": true}), None),
                        Ok(_) => fail(stream, 404, "not_found"),
                        Err(_) => fail(stream, 503, "terminal_unavailable"),
                    }
                }
            }
            "resize" => {
                let dims = (data["rows"].as_u64(), data["cols"].as_u64());
                if term_forbidden(term, &sid, &data) {
                    fail(stream, 403, "forbidden");
                } else if !matches!(dims, (Some(1..=1000), Some(1..=1000))) {
                    fail(stream, 400, "invalid_request");
                } else {
                    match crate::console_terminal::call(tok, json!({"op": "resize", "sessionId": sid, "rows": dims.0.unwrap(), "cols": dims.1.unwrap()})) {
                        Ok(r) if r["ok"] == true => json_response(stream, 200, json!({"ok": true}), None),
                        Ok(_) => fail(stream, 404, "not_found"),
                        Err(_) => fail(stream, 503, "terminal_unavailable"),
                    }
                }
            }
            "detach" => {
                let aid = data["attachId"].as_str().unwrap_or("");
                if term.detach(&sid, aid) {
                    json_response(stream, 200, json!({"ok": true, "detached": true}), None);
                } else {
                    fail(stream, 403, "forbidden");
                }
            }
            "exit" => {
                if term_forbidden(term, &sid, &data) {
                    fail(stream, 403, "forbidden");
                } else {
                    match crate::console_terminal::call(tok, json!({"op": "stop", "sessionId": sid})) {
                        Ok(r) if r["ok"] == true => {
                            let _ = term.detach(&sid, data["attachId"].as_str().unwrap_or(""));
                            json_response(stream, 200, json!({"ok": true, "exited": true, "reaped": true}), None);
                        }
                        Ok(_) => fail(stream, 404, "not_found"),
                        Err(_) => fail(stream, 503, "terminal_unavailable"),
                    }
                }
            }
            _ => fail(stream, 404, "not_found"),
        }
        return;
    }
    if req.method == "POST"
        && (["/keys", "/keys/replace", "/keys/revoke", "/jobs/deny"].contains(&suffix) || suffix.starts_with("/release/"))
    {
        let csrf = req.values("x-console-csrf");
        if csrf.len() != 1
            || req
                .cookie()
                .and_then(|c| session.valid(c, Some(csrf[0])))
                .is_none()
        {
            fail(stream, 403, "session_or_csrf_required");
            return;
        }
        if suffix.starts_with("/release/") {
            let Some(data) = req.payload() else {
                fail(stream, 400, "invalid_request");
                return;
            };
            let action = suffix.trim_start_matches("/release/").to_string();
            let outcome = release_identity(cfg).and_then(|(state, installation, installed)| {
                let now = crate::release_notices::release_now();
                crate::release_notices::console_action(&state, &installation, &installed, &action, &data, now)
            });
            match outcome {
                Ok(value) => json_response(stream, 200, value, None),
                Err(e) if e == "invalid_request" => fail(stream, 400, "invalid_request"),
                Err(e) if e.contains("not_found") || e.contains("not_snoozable") || e.contains("not_cancellable") => fail(stream, 404, "not_found"),
                Err(_) => fail(stream, 503, "release_unavailable"),
            }
            return;
        }
        if (suffix == "/jobs/deny" && !cfg.allow_job_denial)
            || (suffix.starts_with("/keys") && !cfg.allow_key_management)
        {
            fail(stream, 403, "mutation_disabled");
            return;
        }
        let Some(data) = req.payload() else {
            fail(stream, 400, "invalid_request");
            return;
        };
        match crate::console_mutation::mutate(&cfg.inbox_state, &cfg.local_state, suffix, &data) {
            Ok(value) => json_response(stream, 200, value, None),
            Err(crate::console_mutation::Error::Invalid) => fail(stream, 400, "invalid_request"),
            Err(crate::console_mutation::Error::Conflict) => {
                fail(stream, 409, "operation_not_available")
            }
            Err(crate::console_mutation::Error::Unavailable) => {
                fail(stream, 503, "lab_unavailable")
            }
        }
        return;
    }
    if req.method == "DELETE" && suffix == "/session" {
        let csrf = req.values("x-console-csrf");
        if csrf.len() != 1
            || req
                .cookie()
                .and_then(|c| session.valid(c, Some(csrf[0])))
                .is_none()
        {
            fail(stream, 403, "session_or_csrf_required");
            return;
        }
        session.logout();
        json_response(stream, 200, json!({"ok":true}), Some(""));
        return;
    }
    fail(stream, 404, "not_found");
}

fn installed_version() -> String {
    crate::owner_tools::installed_version()
        .unwrap_or("unknown")
        .to_string()
}

fn release_section(cfg: &Console, now: i64) -> Value {
    let installed = cfg
        .release_installed
        .clone()
        .unwrap_or_else(installed_version);
    let fallback = json!({"currentVersion": installed, "installedVersion": installed, "enabled": true, "jitterSeconds": 0, "lastCheckAt": null, "nextCheckAt": null, "pending": [], "approved": null, "skippedVersions": [], "available": false});
    let Ok(state) = crate::release_notices::owner_state_dir() else { return fallback };
    let installation = match &cfg.release_installation {
        Some(path) => crate::release_notices::installation_id(path),
        None => crate::release_notices::default_installation(),
    };
    let Ok(installation) = installation else { return fallback };
    let list = crate::release_notices::list_notice(&state, &installation, &installed, now).unwrap_or(fallback);
    // Human display in the local console counts as notification.
    if let Some(pending) = list["pending"].as_array().cloned() {
        for notice in pending.iter().filter(|n| n["visible"].as_bool().unwrap_or(false)) {
            if let Some(digest) = notice["identityDigest"].as_str() {
                let _ = crate::release_notices::mark_notified(&state, &installation, digest, now);
            }
        }
    }
    list
}
fn release_identity(cfg: &Console) -> Result<(PathBuf, String, String), String> {
    let state = crate::release_notices::owner_state_dir()?;
    let installation = match &cfg.release_installation {
        Some(path) => crate::release_notices::installation_id(path)?,
        None => crate::release_notices::default_installation()?,
    };
    let installed = cfg
        .release_installed
        .clone()
        .unwrap_or_else(installed_version);
    Ok((state, installation, installed))
}

pub(crate) fn serve(mut cfg: Console) -> Result<(), String> {
    if unsafe { libc::isatty(libc::STDOUT_FILENO) } != 1 {
        return Err("start the console manually in a private terminal".into());
    }
    if cfg.port == 0 {
        return Err("invalid console port".into());
    }
    unsafe { libc::umask(0o077) };
    let inbox = crate::doorway_read::state(&cfg.inbox_state)?;
    let local = crate::doorway_read::state(&cfg.local_state)?;
    let a = std::fs::metadata(&inbox).map_err(|_| "invalid inbox")?;
    let b = std::fs::metadata(&local).map_err(|_| "invalid local state")?;
    if a.dev() == b.dev() && a.ino() == b.ino() {
        return Err("inbox and local state must be separate".into());
    }
    let _ = crate::doorway_read::database(&inbox, false)?;
    let _ = crate::doorway_read::database(&local, false)?;
    crate::doorway_authority::advertised(&inbox)?;
    if cfg.show_conversation_text && cfg.team_db.is_none() {
        return Err("conversation text requires an explicitly selected team database".into());
    }
    if let Some(path) = cfg.team_db.as_deref() {
        let _ = crate::console_data::team_reader(path)?;
    }
    // Capture the owner token for session-service calls, then clear it from
    // the environment so no child or later code path can read it back.
    cfg.owner_token = crate::client::token().ok();
    std::env::remove_var("AGENT_RELAY_TOKEN");
    std::env::remove_var("A2A_RELAY_TOKEN");
    let listener = TcpListener::bind(("127.0.0.1", cfg.port)).map_err(|_| "cannot bind console")?;
    let authority = format!("127.0.0.1:{}", cfg.port);
    let mut session = crate::console_session::Session::new()?;
    let term = crate::console_terminal::Terminals::new();
    println!(
        "http://{authority}/console/\nOne-time code: {}",
        session.bootstrap()
    );
    let _ = std::io::stdout().flush();
    for mut stream in listener.incoming().flatten() {
        handle(&mut stream, &cfg, &authority, &mut session, &term);
    }
    Ok(())
}
