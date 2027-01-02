//! Minimal HTTP/1.1 server: one thread per connection, `Connection: close`,
//! bodies framed by Content-Length. Enough for two loopback origins.

use crate::store;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const MAX_REQUEST_LINE: usize = 8 * 1024;
const MAX_HEADER_LINE: usize = 8 * 1024;
const MAX_HEADERS: usize = 100;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_CONNECTIONS: usize = 64;

pub struct Request {
    pub method: String, pub path: String, pub query: BTreeMap<String, String>,
    pub raw_query: String, pub headers: BTreeMap<String, String>, pub body: Vec<u8>,
}
impl Request {
    fn json_body(&self) -> Result<Map<String, Value>, String> {
        if self.body.is_empty() { return Ok(Map::new()); }
        match serde_json::from_slice::<Value>(&self.body).map_err(|_| "body must be JSON".to_string())? {
            Value::Object(map) => Ok(map),
            _ => Err("body must be a JSON object".into()),
        }
    }
}
struct Response { status: u16, content_type: Option<&'static str>, body: Vec<u8>, headers: Vec<(&'static str, String)> }
fn json_response(status: u16, value: &Value) -> Response {
    match serde_json::to_vec(value) {
        Ok(body) => Response { status, content_type: Some("application/json"), body, headers: Vec::new() },
        Err(_) => Response {
            status: 500,
            content_type: Some("application/json"),
            body: br#"{"error":"internal_error","message":"failed to serialize response"}"#.to_vec(),
            headers: Vec::new(),
        },
    }
}
fn error(status: u16, code: &str, message: Option<&str>) -> Response {
    let mut payload = Map::new();
    payload.insert("error".into(), json!(code));
    if let Some(message) = message { payload.insert("message".into(), json!(message)); }
    json_response(status, &Value::Object(payload))
}
fn html_response(status: u16, body: String, csp: Option<String>) -> Response {
    let headers = match csp { Some(csp) => vec![("content-security-policy", csp)], None => Vec::new() };
    Response { status, content_type: Some("text/html; charset=utf-8"), body: body.into_bytes(), headers }
}
fn text_response(body: &str) -> Response {
    Response { status: 200, content_type: Some("text/plain; charset=utf-8"), body: body.as_bytes().to_vec(), headers: Vec::new() }
}
fn redirect(location: String) -> Response {
    Response { status: 302, content_type: None, body: Vec::new(), headers: vec![("location", location)] }
}

fn hex(byte: u8) -> Option<u8> {
    match byte { b'0'..=b'9' => Some(byte - b'0'), b'a'..=b'f' => Some(byte - b'a' + 10), b'A'..=b'F' => Some(byte - b'A' + 10), _ => None }
}
fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(hi * 16 + lo); i += 3; continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
fn parse_query(raw: &str) -> BTreeMap<String, String> {
    raw.split('&').filter(|pair| !pair.is_empty()).map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (percent_decode(key), percent_decode(value))
    }).collect()
}

enum Incoming { Request(Request), Reject(Response), Drop }
enum LineRead { Line(String), TooLong, Invalid, Closed }
/// Reads one CRLF/LF-terminated line without ever buffering more than `limit`
/// content bytes; a longer line is drained (bounded) so the peer can still read
/// the rejection instead of seeing a reset.
fn read_line(reader: &mut impl BufRead, limit: usize) -> LineRead {
    let mut bytes = Vec::new();
    // Two extra bytes leave room for a CRLF terminator, so a line of exactly
    // `limit` content bytes is not mistaken for an overlong one.
    let mut limited = reader.by_ref().take((limit as u64) + 2);
    match limited.read_until(b'\n', &mut bytes) {
        Ok(0) => LineRead::Closed,
        Ok(_) => {
            let ended = bytes.last() == Some(&b'\n');
            let content = {
                let mut end = bytes.len();
                if ended { end -= 1; }
                if end > 0 && bytes[end - 1] == b'\r' { end -= 1; }
                end
            };
            if content > limit || (!ended && bytes.len() > limit + 1) {
                if !ended {
                    // Drain to the end of the line, bounded overall, so closing
                    // the socket does not reset away the rejection response.
                    let mut sink = Vec::new();
                    let _ = reader.by_ref().take(64 * 1024).read_until(b'\n', &mut sink);
                }
                return LineRead::TooLong;
            }
            match String::from_utf8(bytes) {
                Ok(line) => LineRead::Line(line.trim_end_matches(['\r', '\n']).to_string()),
                Err(_) => LineRead::Invalid,
            }
        }
        Err(_) => LineRead::Closed,
    }
}
fn read_request(stream: &mut TcpStream) -> Incoming {
    // The request head must arrive promptly; a slowloris must not hold a
    // connection slot for the ten minutes allowed while waiting on a body.
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let Ok(clone) = stream.try_clone() else { return Incoming::Drop };
    let mut reader = BufReader::new(clone);
    parse_request(&mut reader)
}
fn parse_request(reader: &mut impl BufRead) -> Incoming {
    let line = match read_line(reader, MAX_REQUEST_LINE) {
        LineRead::Line(line) => line,
        LineRead::TooLong => return Incoming::Reject(error(414, "uri_too_long", Some("request line is longer than 8 KiB"))),
        LineRead::Invalid => return Incoming::Reject(error(400, "invalid_request", Some("request line is not UTF-8"))),
        LineRead::Closed => return Incoming::Drop,
    };
    let mut parts = line.split_whitespace();
    let Some(method) = parts.next() else { return Incoming::Drop };
    let Some(target) = parts.next() else { return Incoming::Reject(error(400, "invalid_request", Some("malformed request line"))) };
    let (method, target) = (method.to_string(), target.to_string());
    let mut headers = BTreeMap::new();
    let mut header_count = 0usize;
    let mut header_bytes = 0usize;
    loop {
        let line = match read_line(reader, MAX_HEADER_LINE) {
            LineRead::Line(line) => line,
            LineRead::TooLong => return Incoming::Reject(error(431, "headers_too_large", Some("a header line is longer than 8 KiB"))),
            LineRead::Invalid => return Incoming::Reject(error(400, "invalid_request", Some("a header line is not UTF-8"))),
            LineRead::Closed => return Incoming::Drop,
        };
        if line.is_empty() { break; }
        header_count += 1;
        header_bytes += line.len() + 2;
        if header_count > MAX_HEADERS || header_bytes > MAX_HEADER_BYTES {
            return Incoming::Reject(error(431, "headers_too_large", Some("too many or too large request headers")));
        }
        if let Some((key, value)) = line.split_once(':') { headers.insert(key.trim().to_lowercase(), value.trim().to_string()); }
    }
    let limit = store::max_body();
    let length = match headers.get("content-length") {
        None => 0,
        Some(raw) => match raw.parse::<usize>() {
            Ok(value) if value <= limit => value,
            Ok(_) => return Incoming::Reject(error(400, "invalid_request", Some("body too large"))),
            Err(_) => return Incoming::Reject(error(400, "invalid_request", Some("content-length is not a number"))),
        },
    };
    let mut body = Vec::new();
    if length > 0 {
        body.resize(length, 0);
        if reader.read_exact(&mut body).is_err() { return Incoming::Drop; }
    }
    let (path, raw_query) = match target.split_once('?') {
        Some((path, query)) => (path.to_string(), query.to_string()),
        None => (target, String::new()),
    };
    Incoming::Request(Request { method, path, query: parse_query(&raw_query), raw_query, headers, body })
}
fn write_response(stream: &mut TcpStream, response: Response, head_only: bool) {
    let reason = match response.status {
        200 => "OK", 201 => "Created", 302 => "Found", 400 => "Bad Request", 404 => "Not Found", 405 => "Method Not Allowed",
        413 => "Payload Too Large", 414 => "URI Too Long", 431 => "Request Header Fields Too Large", 500 => "Internal Server Error",
        501 => "Not Implemented", 503 => "Service Unavailable", _ => "Unknown",
    };
    let mut head = format!("HTTP/1.1 {} {}\r\n", response.status, reason);
    if let Some(content_type) = response.content_type { head.push_str(&format!("content-type: {}\r\n", content_type)); }
    head.push_str(&format!("content-length: {}\r\ncache-control: no-store\r\nconnection: close\r\n", response.body.len()));
    for (name, value) in &response.headers { head.push_str(&format!("{}: {}\r\n", name, value)); }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    if !head_only { let _ = stream.write_all(&response.body); }
    let _ = stream.flush();
}

fn publish_route(request: &Request) -> Response {
    let body = match request.json_body() { Ok(body) => body, Err(message) => return error(400, "invalid_request", Some(&message)) };
    let text = |key: &str| body.get(key).and_then(Value::as_str).map(str::to_string);
    let not_text = |field: &&str| body.get(*field).is_some_and(|value| !value.is_null() && !value.is_string());
    if let Some(field) = ["title", "slug", "note", "as", "handle", "session", "cwd"].iter().find(|field| not_text(field)) {
        return error(400, "invalid_publish", Some(&format!("{field} must be text")));
    }
    let input = store::PublishInput {
        html: text("html").unwrap_or_default(), title: text("title"), slug: text("slug"), note: text("note"),
        handle: text("as").or_else(|| text("handle")), session: text("session"), cwd: text("cwd"),
    };
    match store::publish(input) { Ok(value) => json_response(201, &value), Err(message) => error(400, "invalid_publish", Some(&message)) }
}
fn attach_route(request: &Request, slug: &str) -> Response {
    let body = match request.json_body() { Ok(body) => body, Err(message) => return error(400, "invalid_request", Some(&message)) };
    let text = |key: &str| body.get(key).and_then(Value::as_str).map(str::to_string);
    let handle = text("as").filter(|value| !value.trim().is_empty())
        .or_else(|| text("handle").filter(|value| !value.trim().is_empty())).unwrap_or_default();
    let _guard = match store::guard() {
        Ok(guard) => guard,
        Err(message) => return error(500, "request_failed", Some(&message)),
    };
    let mut artifact = match store::load_artifact(slug) { Some(artifact) => artifact, None => return error(404, "not_found", None) };
    let record = match store::attach(&mut artifact, &handle, text("session").as_deref(), text("cwd").as_deref(), "attached") {
        Ok(record) => record,
        Err(message) => return error(400, "invalid_attach", Some(&message)),
    };
    if let Err(message) = store::save_artifact(&mut artifact) { return error(500, "request_failed", Some(&message.to_string())); }
    let sessions = store::session_view(&artifact);
    json_response(201, &json!({"session": record, "sessions": sessions, "url": format!("{}/a/{}", store::public_base(), slug)}))
}
fn detach_route(request: &Request, slug: &str) -> Response {
    let body = match request.json_body() { Ok(body) => body, Err(message) => return error(400, "invalid_request", Some(&message)) };
    let text = |key: &str| body.get(key).and_then(Value::as_str).map(str::to_string);
    let handle = text("as").filter(|value| !value.trim().is_empty())
        .or_else(|| text("handle").filter(|value| !value.trim().is_empty()));
    let _guard = match store::guard() {
        Ok(guard) => guard,
        Err(message) => return error(500, "request_failed", Some(&message)),
    };
    let mut artifact = match store::load_artifact(slug) { Some(artifact) => artifact, None => return error(404, "not_found", None) };
    let removed = match store::detach(&mut artifact, handle.as_deref(), text("session").as_deref()) {
        Ok(removed) => removed,
        Err(store::SessionError::NotFound) => return error(404, "not_found", None),
        Err(store::SessionError::Invalid(message)) => return error(400, "invalid_detach", Some(&message)),
    };
    if let Err(message) = store::save_artifact(&mut artifact) { return error(500, "request_failed", Some(&message.to_string())); }
    let sessions = store::session_view(&artifact);
    json_response(200, &json!({"detached": removed, "sessions": sessions}))
}
fn heartbeat_route(request: &Request, slug: &str) -> Response {
    let body = match request.json_body() { Ok(body) => body, Err(message) => return error(400, "invalid_request", Some(&message)) };
    let text = |key: &str| body.get(key).and_then(Value::as_str).map(str::to_string);
    let handle = text("as").filter(|value| !value.trim().is_empty())
        .or_else(|| text("handle").filter(|value| !value.trim().is_empty())).unwrap_or_default();
    let _guard = match store::guard() {
        Ok(guard) => guard,
        Err(message) => return error(500, "request_failed", Some(&message)),
    };
    let mut artifact = match store::load_artifact(slug) { Some(artifact) => artifact, None => return error(404, "not_found", None) };
    let lease = match body.get("lease") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let number = value.as_f64().or_else(|| value.as_str().and_then(|raw| raw.trim().parse::<f64>().ok()));
            match number {
                Some(number) if number.is_finite() => Some(number.max(0.0) as u64),
                _ => return error(400, "invalid_heartbeat", Some("lease must be a number")),
            }
        }
    };
    let presence = match store::heartbeat(&mut artifact, &handle, text("session").as_deref(), lease) {
        Ok(presence) => presence,
        Err(message) => return error(400, "invalid_heartbeat", Some(&message)),
    };
    if let Err(message) = store::save_presence(&artifact) { return error(500, "request_failed", Some(&message.to_string())); }
    let sessions = store::session_view(&artifact);
    json_response(200, &json!({"presence": presence, "sessions": sessions}))
}
fn sessions_route(slug: &str) -> Response {
    match store::load_artifact(slug) {
        Some(artifact) => json_response(200, &json!({
            "slug": slug, "sessions": store::session_view(&artifact),
            "handles": store::artifact_handles(&artifact), "origin": artifact.origin,
            "leaseSeconds": store::lease_seconds(),
        })),
        None => error(404, "not_found", None),
    }
}
fn comments_route(request: &Request, slug: &str) -> Response {
    let since = match request.query.get("since").map(String::as_str) {
        None | Some("") => None,
        Some(raw) => match raw.parse::<u64>() {
            Ok(value) => Some(value),
            Err(_) => return error(400, "invalid_since", None),
        },
    };
    let open_only = matches!(request.query.get("open").map(String::as_str), Some("1" | "true"));
    match store::list_comments(slug, since, open_only) {
        Ok(comments) => json_response(200, &json!({"slug": slug, "comments": comments, "count": comments.len()})),
        Err(_) => error(404, "not_found", None),
    }
}
fn flag(request: &Request, key: &str) -> bool {
    request.query.get(key).is_some_and(|value| value.eq_ignore_ascii_case("1") || value.eq_ignore_ascii_case("true"))
}
fn parse_count(raw: Option<&String>) -> Result<Option<u64>, ()> {
    match raw.map(|value| value.trim()).filter(|value| !value.is_empty()) {
        None => Ok(None),
        Some(text) => text.parse::<i64>().map(|value| Some(value.max(0) as u64)).map_err(|_| ()),
    }
}
fn inbox_route(request: &Request, slug: &str) -> Response {
    let handle = request.query.get("as").filter(|value| !value.trim().is_empty())
        .or_else(|| request.query.get("handle")).map(String::as_str);
    let wait = match parse_count(request.query.get("wait")) {
        Ok(value) => value.unwrap_or(0),
        Err(_) => return error(400, "invalid_inbox", None),
    };
    let since = match parse_count(request.query.get("since")) {
        Ok(value) => value,
        Err(_) => return error(400, "invalid_inbox", None),
    };
    let include_all = flag(request, "all");
    match store::read_inbox(slug, handle, since, include_all, wait) {
        Ok(value) => json_response(200, &value),
        Err(message) if message == "not_found" => error(404, "not_found", None),
        Err(message) if message.starts_with("invalid handle") => error(400, "invalid_inbox", Some(&message)),
        Err(message) => error(500, "request_failed", Some(&message)),
    }
}
fn wait_route(request: &Request, slug: &str) -> Response {
    let body = match request.json_body() { Ok(body) => body, Err(message) => return error(400, "invalid_request", Some(&message)) };
    let pick = |name: &str| -> Option<Value> {
        match body.get(name) {
            Some(value) if !value.is_null() => Some(value.clone()),
            _ => request.query.get(name).map(|value| Value::String(value.clone())),
        }
    };
    let text = |name: &str| pick(name).and_then(|value| match value { Value::String(raw) => Some(raw), _ => None });
    let handle = text("as").filter(|value| !value.trim().is_empty())
        .or_else(|| text("handle").filter(|value| !value.trim().is_empty())).unwrap_or_default();
    if handle.trim().is_empty() { return error(400, "missing_handle", None); }
    let number = |name: &str, empty_is_none: bool| -> Result<Option<u64>, ()> {
        match pick(name) {
            None => Ok(None),
            Some(Value::String(raw)) if empty_is_none && raw.trim().is_empty() => Ok(None),
            Some(Value::String(raw)) => raw.trim().parse::<i64>().map(|v| Some(v.max(0) as u64)).map_err(|_| ()),
            Some(Value::Bool(value)) => Ok(Some(if value { 1 } else { 0 })),
            Some(Value::Number(value)) => value.as_i64().or_else(|| value.as_f64().map(|f| f as i64))
                .map(|v| Some(v.max(0) as u64)).ok_or(()),
            Some(_) => Err(()),
        }
    };
    let wait = match number("wait", true) { Ok(value) => value.unwrap_or(0), Err(_) => return error(400, "invalid_wait", None) };
    let lease = match number("lease", false) { Ok(value) => value, Err(_) => return error(400, "invalid_wait", None) };
    let since = match number("since", true) { Ok(value) => value, Err(_) => return error(400, "invalid_wait", None) };
    let include_all = match pick("all") {
        Some(Value::String(raw)) => raw.eq_ignore_ascii_case("1") || raw.eq_ignore_ascii_case("true"),
        Some(Value::Bool(value)) => value,
        Some(Value::Number(value)) => value.as_i64() == Some(1),
        _ => false,
    };
    let query = store::InboxQuery {
        handle, session: text("session"), wait, lease, since, include_all,
    };
    match store::inbox(slug, query) {
        Ok(value) => json_response(200, &value),
        Err(message) if message == "not_found" => error(404, "not_found", None),
        Err(message) if message.starts_with("invalid handle") => error(400, "invalid_inbox", Some(&message)),
        Err(message) => error(500, "request_failed", Some(&message)),
    }
}
fn release_route(request: &Request, id: &str) -> Response {
    let body = match request.json_body() { Ok(body) => body, Err(message) => return error(400, "invalid_request", Some(&message)) };
    let handle = body.get("author").and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty())
        .or_else(|| body.get("as").and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty())).unwrap_or("");
    if handle.is_empty() { return error(400, "invalid_request", Some("author is required")); }
    match store::release(id, handle) {
        Ok(value) => json_response(200, &value),
        Err(message) if message == "not_found" => error(404, "not_found", None),
        Err(message) if message.starts_with("invalid handle") => error(400, "invalid_request", Some(&message)),
        Err(message) => error(500, "request_failed", Some(&message)),
    }
}
fn add_comment_route(request: &Request, slug: &str) -> Response {
    let body = match request.json_body() { Ok(body) => body, Err(message) => return error(400, "invalid_request", Some(&message)) };
    let text = match body.get("body") {
        Some(Value::String(value)) => value.clone(),
        _ => return error(400, "invalid_comment", Some("body must be a string")),
    };
    let to = match body.get("to") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                match item.as_str() {
                    Some(value) => values.push(value.to_string()),
                    None => return error(400, "invalid_comment", Some("to must be a list of handles")),
                }
            }
            Some(values)
        }
        Some(_) => return error(400, "invalid_comment", Some("to must be a list of handles")),
    };
    let anchor = store::sanitize_anchor(body.get("anchor"));
    // Only a positive JSON integer pins a version; anything else falls back to the artifact's current version.
    let version = body.get("version").and_then(Value::as_u64);
    let author = match body.get("author") {
        None | Some(Value::Null) => "owner",
        Some(Value::String(value)) if !value.trim().is_empty() => value.as_str(),
        Some(_) => return error(400, "invalid_comment", Some("author must be a non-blank string")),
    };
    match store::add_comment(slug, &text, author, version, anchor, to) {
        Ok(value) => json_response(201, &value),
        Err(message) if message == "not_found" => error(404, "not_found", None),
        Err(message) if message.starts_with("invalid handle") || message.starts_with("body is required")
            || message.starts_with("comment is longer") => error(400, "invalid_comment", Some(&message)),
        Err(message) => error(500, "request_failed", Some(&message)),
    }
}
fn reply_route(request: &Request, id: &str) -> Response {
    let body = match request.json_body() { Ok(body) => body, Err(message) => return error(400, "invalid_request", Some(&message)) };
    let text = match body.get("body") {
        Some(Value::String(value)) => value.clone(),
        _ => return error(400, "invalid_reply", Some("body must be a string")),
    };
    let author = match body.get("author") {
        None | Some(Value::Null) => "agent",
        Some(Value::String(value)) if !value.trim().is_empty() => value.as_str(),
        Some(_) => return error(400, "invalid_reply", Some("author must be a non-blank string")),
    };
    match store::reply(id, &text, author) {
        Ok(value) => json_response(200, &value),
        Err(message) if message == "not_found" => error(404, "not_found", None),
        Err(message) if message.starts_with("invalid handle") || message.starts_with("body is required")
            || message.starts_with("reply is longer") => error(400, "invalid_reply", Some(&message)),
        Err(message) => error(500, "request_failed", Some(&message)),
    }
}
fn status_route(request: &Request, id: &str) -> Response {
    let body = match request.json_body() { Ok(body) => body, Err(message) => return error(400, "invalid_request", Some(&message)) };
    let status = body.get("status").and_then(Value::as_str).unwrap_or("");
    let author = match body.get("author") {
        None | Some(Value::Null) => "owner",
        Some(Value::String(value)) if !value.trim().is_empty() => value.as_str(),
        Some(_) => return error(400, "invalid_request", Some("author must be a non-blank string")),
    };
    match store::set_status(id, status, author) {
        Ok(value) => json_response(200, &value),
        Err(message) if message == "not_found" => error(404, "not_found", None),
        Err(message) if message.starts_with("invalid handle") || message.starts_with("status must be") =>
            error(400, "invalid_request", Some(&message)),
        Err(message) => error(500, "request_failed", Some(&message)),
    }
}
fn delete_route(slug: &str) -> Response {
    match store::delete_artifact(slug) {
        Ok(()) => json_response(200, &json!({"deleted": slug})),
        Err(message) if message == "not_found" => error(404, "not_found", None),
        Err(message) => error(500, "request_failed", Some(&message)),
    }
}
fn review_response(artifact: &store::Artifact) -> Response {
    let mut response = html_response(200, store::view_page(artifact), Some(store::review_csp()));
    response.headers.push(("x-frame-options", "DENY".into()));
    response
}
fn is_loopback(host: &str) -> bool { matches!(host, "127.0.0.1" | "localhost" | "::1") }
fn allow_remote() -> bool { std::env::var("AGENT_ARTIFACTS_ALLOW_REMOTE").ok().as_deref() == Some("1") }
/// The Host header's name without its port or IPv6 brackets.
fn host_name(host: &str) -> &str {
    match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    }
}
fn api_route(request: &Request) -> Response {
    // A DNS-rebinding page resolves its own name to loopback and becomes same-origin
    // with this service, so only a loopback Host header can be trusted.
    let host = request.headers.get("host").map(|host| host.to_ascii_lowercase()).unwrap_or_default();
    if !is_loopback(host_name(&host)) && !allow_remote() { return error(400, "invalid_host", None); }
    // HEAD is answered like GET; the connection layer drops the body.
    let method = if request.method == "HEAD" { "GET" } else { request.method.as_str() };
    if !matches!(method, "GET" | "POST" | "DELETE") { return error(501, "unsupported_method", None); }
    if matches!(method, "POST" | "DELETE") && request.headers.get("x-artifacts-client").map(String::as_str) != Some("1") {
        return error(400, "missing_client_header", Some("state changing calls need the x-artifacts-client header"));
    }
    if request.path.len() > 1 && request.path.ends_with('/') { return error(404, "not_found", None); }
    match request.path.as_str() {
        "/healthz" => json_response(200, &store::health()),
        "/" => html_response(200, store::index_page(&store::all_artifacts()), None),
        "/v1/artifacts" if method == "GET" => json_response(200, &json!({
            "artifacts": store::all_artifacts().iter().map(store::summary).collect::<Vec<_>>()
        })),
        "/v1/artifacts" => error(405, "method_not_allowed", None),
        "/v1/publish" if method == "POST" => publish_route(request),
        "/v1/publish" => error(405, "method_not_allowed", None),
        path => {
            if let Some(rest) = path.strip_prefix("/v1/comments/") {
                let (id, action) = match rest.split_once('/') { Some((id, action)) => (id, action), None => (rest, "") };
                if id.is_empty() || action.contains('/') { return error(404, "not_found", None); }
                return match (method, action) {
                    ("POST", "reply") => reply_route(request, id),
                    ("POST", "status") => status_route(request, id),
                    ("POST", "release") => release_route(request, id),
                    (_, "reply" | "status" | "release") => error(405, "method_not_allowed", None),
                    _ => error(404, "not_found", None),
                };
            }
            if let Some(rest) = path.strip_prefix("/v1/artifacts/") {
                let (slug, action) = match rest.split_once('/') { Some((slug, action)) => (slug, Some(action)), None => (rest, None) };
                if slug.is_empty() || action.is_some_and(|tail| tail.contains('/')) { return error(404, "not_found", None); }
                return match action {
                    None => match method {
                        "GET" => match store::load_artifact(slug) {
                            Some(artifact) => json_response(200, &store::summary(&artifact)),
                            None => error(404, "not_found", None),
                        },
                        "DELETE" => delete_route(slug),
                        _ => error(405, "method_not_allowed", None),
                    },
                    Some("comments") => match method {
                        "GET" => comments_route(request, slug),
                        "POST" => add_comment_route(request, slug),
                        _ => error(405, "method_not_allowed", None),
                    },
                    Some("sessions") => {
                        if method != "GET" { return error(405, "method_not_allowed", None); }
                        sessions_route(slug)
                    }
                    Some("attach") if method == "POST" => attach_route(request, slug),
                    Some("detach") if method == "POST" => detach_route(request, slug),
                    Some("heartbeat") if method == "POST" => heartbeat_route(request, slug),
                    Some("inbox") => match method {
                        "GET" => inbox_route(request, slug),
                        _ => error(405, "method_not_allowed", None),
                    },
                    Some("wait") => match method {
                        "POST" => wait_route(request, slug),
                        _ => error(405, "method_not_allowed", None),
                    },
                    Some("attach" | "detach" | "heartbeat") => error(405, "method_not_allowed", None),
                    Some(_) => error(404, "not_found", None),
                };
            }
            if let Some(rest) = path.strip_prefix("/a/") {
                let (slug, raw) = match rest.split_once('/') {
                    None => (rest, false),
                    Some((slug, "raw")) => (slug, true),
                    Some(_) => return error(404, "not_found", None),
                };
                // `slug` may legitimately be "raw"; only the second segment
                // decides whether this is the raw route.
                if slug.is_empty() { return error(404, "not_found", None); }
                let artifact = match store::load_artifact(slug) {
                    Some(artifact) => artifact,
                    None => return error(404, "not_found", None),
                };
                // Raw bytes live on the content origin; this origin only frames them.
                if raw {
                    let suffix = if request.raw_query.is_empty() { String::new() } else { format!("?{}", request.raw_query) };
                    return redirect(format!("{}{}{}", store::content_base(), path, suffix));
                }
                if method != "GET" { return error(405, "method_not_allowed", None); }
                return review_response(&artifact);
            }
            error(404, "not_found", None)
        }
    }
}
fn content_route(request: &Request) -> Response {
    if matches!(request.method.as_str(), "POST" | "PUT" | "DELETE") {
        let mut response = error(405, "method_not_allowed", None);
        response.headers.push(("allow", "GET".into()));
        return response;
    }
    if request.method != "GET" && request.method != "HEAD" { return error(501, "unsupported_method", None); }
    let path = request.path.as_str();
    if path == "/healthz" { return text_response("ok"); }
    if path == "/_artifacts/overlay.js" {
        return Response {
            status: 200,
            content_type: Some("application/javascript; charset=utf-8"),
            body: store::overlay_js().as_bytes().to_vec(),
            headers: Vec::new(),
        };
    }
    let (slug, is_raw) = match path.strip_prefix("/a/") {
        Some(rest) => match rest.split_once('/') {
            None if !rest.is_empty() => (rest, false),
            Some((slug, "raw")) if !slug.is_empty() => (slug, true),
            _ => return error(404, "not_found", None),
        },
        None => return error(404, "not_found", None),
    };
    let artifact = match store::load_artifact(slug) { Some(artifact) => artifact, None => return error(404, "not_found", None) };
    let number = match request.query.get("v") {
        None => artifact.current_version(),
        Some(raw) if raw.trim().is_empty() => artifact.current_version(),
        Some(raw) => match raw.trim().parse::<i64>() {
            Ok(0) => artifact.current_version(),
            Ok(value) if value > 0 => value as u64,
            Ok(_) => return error(404, "not_found", None),
            Err(_) => return error(400, "invalid_version", None),
        },
    };
    // `raw` is the author's untouched bytes; only the framed page gets the overlay.
    let review = request.query.get("review").map(String::as_str) == Some("1") && !is_raw;
    match store::read_version(slug, number) {
        Some(html) => html_response(200, store::content_page(&html, slug, number, review), Some(store::artifact_csp())),
        None => error(404, "not_found", None),
    }
}

struct ConnGuard(Arc<AtomicUsize>);
impl Drop for ConnGuard {
    fn drop(&mut self) { self.0.fetch_sub(1, Ordering::AcqRel); }
}
fn accept_loop<F>(listener: TcpListener, handler: F)
where F: Fn(&Request) -> Response + Send + Sync + Copy + 'static {
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let mut stream = match stream {
            Ok(stream) => stream,
            Err(error) => {
                eprintln!("artifactd: accept failed: {}", error);
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
        };
        if active.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
            active.fetch_sub(1, Ordering::AcqRel);
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            write_response(&mut stream, error(503, "too_many_connections", Some("connection limit reached")), false);
            continue;
        }
        let slot = Arc::clone(&active);
        let spawned = std::thread::Builder::new().name("artifactd-conn".into()).spawn(move || {
            let _slot = ConnGuard(slot);
            // A peer that stops reading must not pin this worker forever.
            let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
            match read_request(&mut stream) {
                Incoming::Request(request) => {
                    let head_only = request.method == "HEAD";
                    write_response(&mut stream, handler(&request), head_only)
                }
                Incoming::Reject(response) => write_response(&mut stream, response, false),
                Incoming::Drop => {}
            }
        });
        if let Err(error) = spawned {
            active.fetch_sub(1, Ordering::AcqRel);
            eprintln!("artifactd: cannot spawn connection thread: {}", error);
        }
    }
}
pub fn serve() -> std::io::Result<()> {
    let host = store::host();
    if !is_loopback(&host) && !allow_remote() {
        eprintln!("agent-artifacts refuses to bind {}: it is a local-only service with no\nauthentication. \
                   Set AGENT_ARTIFACTS_ALLOW_REMOTE=1 only if you have put an\nauthenticated proxy in front of it.", host);
        std::process::exit(2);
    }
    fs::create_dir_all(store::state_dir())?;
    // Read every request bound before accepting traffic so a malformed value
    // exits at startup instead of killing a connection thread later.
    let _ = (store::max_html(), store::max_body(), store::max_artifacts(),
             store::max_comment(), store::max_wait(), store::lease_seconds());
    let api = TcpListener::bind((host.as_str(), store::port()))?;
    let content = TcpListener::bind((host.as_str(), store::content_port()))?;
    println!("agent-artifacts listening on http://{}:{} (artifacts on http://{}:{}, state {})",
        host, store::port(), host, store::content_port(), store::state_dir().to_string_lossy());
    std::thread::spawn(move || accept_loop(content, content_route));
    accept_loop(api, api_route);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn rejection_status(raw: Vec<u8>) -> Option<u16> {
        match parse_request(&mut Cursor::new(raw)) {
            Incoming::Reject(response) => Some(response.status),
            _ => None,
        }
    }

    fn request(method: &str, path: &str, query: &[(&str, &str)]) -> Request {
        Request {
            method: method.into(), path: path.into(),
            query: query.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect(),
            raw_query: String::new(), body: Vec::new(),
            headers: BTreeMap::from([("host".to_string(), "127.0.0.1:4400".to_string())]),
        }
    }

    #[test]
    fn the_api_answers_only_loopback_host_names() {
        let _env = store::ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let answer = |host: Option<&str>| {
            let mut request = request("GET", "/a/", &[]);
            request.headers.clear();
            if let Some(host) = host { request.headers.insert("host".into(), host.into()); }
            api_route(&request).status
        };
        // 404 is the route's own answer: the request got past the host check.
        for host in ["127.0.0.1:4400", "localhost", "LocalHost:4400", "[::1]:4400"] {
            assert_eq!(answer(Some(host)), 404, "{host}");
        }
        for host in ["evil.example", "evil.example:4400", "127.0.0.1.evil.example", "localhost.evil.example:1", ""] {
            assert_eq!(answer(Some(host)), 400, "{host}");
        }
        assert_eq!(answer(None), 400);
        std::env::set_var("AGENT_ARTIFACTS_ALLOW_REMOTE", "1");
        let behind_a_proxy = answer(Some("artifacts.example"));
        std::env::remove_var("AGENT_ARTIFACTS_ALLOW_REMOTE");
        assert_eq!(behind_a_proxy, 404);
    }

    #[test]
    fn rejects_oversized_request_line() {
        let mut raw = b"GET /".to_vec();
        raw.extend(std::iter::repeat(b'a').take(9 * 1024));
        raw.extend_from_slice(b" HTTP/1.1\r\nHost: x\r\n\r\n");
        assert_eq!(rejection_status(raw), Some(414));
    }

    #[test]
    fn rejects_oversized_header_line() {
        let mut raw = b"GET / HTTP/1.1\r\nX-Big: ".to_vec();
        raw.extend(std::iter::repeat(b'a').take(9 * 1024));
        raw.extend_from_slice(b"\r\n\r\n");
        assert_eq!(rejection_status(raw), Some(431));
    }

    #[test]
    fn rejects_too_many_headers() {
        let mut raw = b"GET / HTTP/1.1\r\n".to_vec();
        for i in 0..=MAX_HEADERS {
            raw.extend_from_slice(format!("X-{}: 1\r\n", i).as_bytes());
        }
        raw.extend_from_slice(b"\r\n");
        assert_eq!(rejection_status(raw), Some(431));
    }

    #[test]
    fn rejects_oversized_header_block() {
        let mut raw = b"GET / HTTP/1.1\r\n".to_vec();
        for i in 0..MAX_HEADERS {
            raw.extend_from_slice(format!("X-{}: {}\r\n", i, "v".repeat(800)).as_bytes());
        }
        raw.extend_from_slice(b"\r\n");
        assert_eq!(rejection_status(raw), Some(431));
    }

    #[test]
    fn accepts_request_within_limits() {
        let raw = b"GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n".to_vec();
        match parse_request(&mut Cursor::new(raw)) {
            Incoming::Request(request) => assert_eq!(request.path, "/healthz"),
            _ => panic!("well-formed request was not accepted"),
        }
    }

    #[test]
    fn overlay_script_is_served_from_the_content_origin() {
        let response = content_route(&request("GET", "/_artifacts/overlay.js", &[]));
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type, Some("application/javascript; charset=utf-8"));
        assert_eq!(response.body, store::overlay_js().as_bytes());
    }

    #[test]
    fn a_slug_named_raw_is_not_the_raw_route() {
        let _env = store::ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = std::env::temp_dir().join(format!("artifactd-http-raw-{}", store::random_hex(6)));
        std::env::set_var("AGENT_ARTIFACTS_DIR", &dir);
        store::publish(store::PublishInput {
            html: "<h1>raw slug</h1>".into(), title: Some("raw".into()), slug: Some("raw".into()),
            note: None, handle: None, session: None, cwd: None,
        }).unwrap();
        let review = content_route(&request("GET", "/a/raw", &[("review", "1")]));
        assert_eq!(review.status, 200);
        assert!(String::from_utf8(review.body).unwrap().contains("overlay.js"));
        let raw = content_route(&request("GET", "/a/raw/raw", &[("review", "1")]));
        assert_eq!(raw.status, 200);
        assert_eq!(String::from_utf8(raw.body).unwrap(), "<h1>raw slug</h1>");
        std::env::remove_var("AGENT_ARTIFACTS_DIR");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_non_integer_comment_version_falls_back_to_current() {
        let _env = store::ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = std::env::temp_dir().join(format!("artifactd-http-version-{}", store::random_hex(6)));
        std::env::set_var("AGENT_ARTIFACTS_DIR", &dir);
        store::publish(store::PublishInput {
            html: "<p>x</p>".into(), title: Some("Demo".into()), slug: Some("demo".into()),
            note: None, handle: None, session: None, cwd: None,
        }).unwrap();
        let mut post = request("POST", "/v1/artifacts/demo/comments", &[]);
        post.headers.insert("x-artifacts-client".into(), "1".into());
        post.body = br#"{"body":"hi","author":"owner","version":"2"}"#.to_vec();
        let response = add_comment_route(&post, "demo");
        assert_eq!(response.status, 201);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["version"], 1);
        std::env::remove_var("AGENT_ARTIFACTS_DIR");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn head_is_answered_like_get() {
        let _env = store::ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = std::env::temp_dir().join(format!("artifactd-http-head-{}", store::random_hex(6)));
        std::env::set_var("AGENT_ARTIFACTS_DIR", &dir);
        store::publish(store::PublishInput {
            html: "<p>x</p>".into(), title: Some("Demo".into()), slug: Some("demo".into()),
            note: None, handle: None, session: None, cwd: None,
        }).unwrap();
        assert_eq!(api_route(&request("HEAD", "/healthz", &[])).status, 200);
        assert_eq!(content_route(&request("HEAD", "/a/demo", &[])).status, 200);
        std::env::remove_var("AGENT_ARTIFACTS_DIR");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn content_origin_refuses_writes() {
        for method in ["POST", "DELETE", "PUT"] {
            let response = content_route(&request(method, "/a/demo", &[]));
            assert_eq!(response.status, 405, "{method} must be refused");
        }
        assert_eq!(content_route(&request("POST", "/_artifacts/overlay.js", &[])).status, 405);
        assert_eq!(content_route(&request("PATCH", "/a/demo", &[])).status, 501);
    }

    #[test]
    fn api_origin_serves_the_review_page_and_redirects_raw() {
        let _env = store::ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = std::env::temp_dir().join(format!("artifactd-http-test-{}", store::random_hex(6)));
        std::env::set_var("AGENT_ARTIFACTS_DIR", &dir);
        store::publish(store::PublishInput {
            html: "<h1>hi</h1>".into(), title: Some("Demo & Co".into()), slug: Some("demo".into()),
            note: None, handle: None, session: None, cwd: None,
        }).unwrap();

        let response = api_route(&request("GET", "/a/demo", &[]));
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type, Some("text/html; charset=utf-8"));
        let header = |name: &str| response.headers.iter().find(|(key, _)| *key == name).map(|(_, value)| value.as_str());
        assert_eq!(header("x-frame-options"), Some("DENY"));
        let csp = header("content-security-policy").unwrap();
        assert!(csp.contains(&format!("frame-src {};", store::content_base())));
        assert!(csp.contains("frame-ancestors 'none'"));
        let body = String::from_utf8(response.body).unwrap();
        assert!(body.contains("<title>Demo &amp; Co · review</title>"), "title is embedded and escaped");
        assert!(body.contains("<body data-slug=\"demo\">"), "slug is embedded");
        assert!(body.contains(&format!("src=\"{}/a/demo?review=1\"", store::content_base())),
                "the stage frames the content origin with review=1");

        let raw = api_route(&request("GET", "/a/demo/raw", &[]));
        assert_eq!(raw.status, 302);
        let location = raw.headers.iter().find(|(key, _)| *key == "location").map(|(_, value)| value.as_str());
        let expected = format!("{}/a/demo/raw", store::content_base());
        assert_eq!(location, Some(expected.as_str()));

        let mut post = request("POST", "/a/demo", &[]);
        post.headers.insert("x-artifacts-client".into(), "1".into());
        assert_eq!(api_route(&post).status, 405);
        assert_eq!(api_route(&request("GET", "/a/missing", &[])).status, 404);

        std::env::remove_var("AGENT_ARTIFACTS_DIR");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_web_page_cannot_change_an_artifact_and_the_artifact_cannot_load_or_send_anything() {
        let _env = store::ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = std::env::temp_dir().join(format!("artifactd-http-client-{}", store::random_hex(6)));
        std::env::set_var("AGENT_ARTIFACTS_DIR", &dir);
        store::publish(store::PublishInput {
            html: "<p>x</p>".into(), title: Some("Demo".into()), slug: Some("demo".into()),
            note: None, handle: None, session: None, cwd: None,
        }).unwrap();
        for (method, path) in [("DELETE", "/v1/artifacts/demo"), ("POST", "/v1/artifacts/demo/comments"), ("POST", "/v1/publish")] {
            let response = api_route(&request(method, path, &[]));
            let body: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!((response.status, &body["error"]), (400, &json!("missing_client_header")), "{method} {path}");
        }
        assert_eq!(api_route(&request("GET", "/v1/artifacts/demo", &[])).status, 200);
        let page = content_route(&request("GET", "/a/demo/raw", &[]));
        let policy = page.headers.iter().find(|(name, _)| *name == "content-security-policy").unwrap().1.clone();
        let default = policy.split(';').find(|part| part.trim().starts_with("default-src")).unwrap();
        assert!(!default.contains("http") && policy.contains("form-action 'none'"), "{policy}");
        std::env::remove_var("AGENT_ARTIFACTS_DIR");
        let _ = fs::remove_dir_all(&dir);
    }
}
