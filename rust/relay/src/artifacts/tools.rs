//! Owner-only artifact tools. They call the artifact service, which authenticates nothing, so no
//! relay credential is ever sent to it.
use crate::client::env_first;
use crate::mcp::owner_tools::{invalid, non_empty, segment, tool_result};
use serde_json::{json, Map, Value};
use std::io::Read;
use std::time::Duration;

// Mirrors artifact_store.MAX_HTML/MAX_WAIT; a hostile file is not read to its end.
const MAX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_WAIT_MS: u64 = 600_000;
const TIMEOUT: Duration = Duration::from_secs(10);

pub fn tools() -> Vec<Value> {
    vec![
        json!({"name": "publish_artifact", "description": "Publish an HTML page as a reviewable artifact, or a new version of an existing slug, through the artifact service. Pass exactly one of html or file (a path on this machine, read up to the service's 8 MiB limit). Returns slug, version, url (the review page) and raw (the HTML of this version). The handle for versions and comments comes from AGENT_ARTIFACTS_AS when set. Reads, comments and replies are the other artifact tools; this one writes a new version.", "inputSchema": {"type": "object", "additionalProperties": false, "properties": {"html": {"type": "string", "description": "The complete HTML document to publish."}, "file": {"type": "string", "description": "Path to an HTML file to publish. Pass exactly one of html or file."}, "title": {"type": "string", "description": "Title shown on the review page; defaults to the slug."}, "slug": {"type": "string", "description": "Existing slug to publish a new version of, or a slug for a new artifact."}, "note": {"type": "string", "description": "Short note describing this version."}}}, "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}}),
        json!({"name": "list_artifacts", "description": "List the artifacts in the artifact service with slug, title, versions, updated time, handles, open and total comment counts, and review URLs.", "inputSchema": {"type": "object", "additionalProperties": false, "properties": {}}, "annotations": {"readOnlyHint": true, "openWorldHint": false}}),
        json!({"name": "get_artifact", "description": "Read one artifact: its metadata and versions plus the comments left on it. view \"summary\" keeps comment ids, status, targets and delivery but omits comment and reply bodies, for scanning a long review without pulling the prose.", "inputSchema": {"type": "object", "additionalProperties": false, "required": ["slug"], "properties": {"slug": {"type": "string", "minLength": 1, "description": "Artifact slug."}, "view": {"type": "string", "enum": ["summary"], "description": "Pass summary to omit comment and reply bodies."}}}, "annotations": {"readOnlyHint": true, "openWorldHint": false}}),
        json!({"name": "artifact_inbox", "description": "Claim and read unresolved comments addressed to a handle on one artifact, long-polling while empty. waitMs is milliseconds; a value above 600000 is clamped to 600000 and the result carries waitMs (the wait used) and waitClamped: true. The result also names the handle. Omit waitMs for an immediate read. Polling renews this handle's presence.", "inputSchema": {"type": "object", "additionalProperties": false, "required": ["slug"], "properties": {"slug": {"type": "string", "minLength": 1, "description": "Artifact slug."}, "waitMs": {"type": "integer", "minimum": 1, "description": "Maximum time, in milliseconds, to wait for addressed comments. A value above 600000 is clamped to 600000 and the result then carries waitMs (the wait used) and waitClamped: true. Use about 110000 or less where a tool call longer than 120 s moves to the background."}, "since": {"type": "integer", "minimum": 0, "description": "Only return comments with a seq greater than this value, to continue from an earlier read."}, "all": {"type": "boolean", "description": "Include resolved comments and comments not addressed to this handle."}, "handle": {"type": "string", "description": "Handle to read for, such as @codex. Defaults to AGENT_ARTIFACTS_AS, else @agent."}}}, "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}}),
        json!({"name": "reply_to_comment", "description": "Reply to a comment on an artifact as this session's handle (AGENT_ARTIFACTS_AS, else @agent). The reply is recorded on the comment and shown in the review page.", "inputSchema": {"type": "object", "additionalProperties": false, "required": ["commentId", "body"], "properties": {"commentId": {"type": "string", "minLength": 1, "description": "Comment id returned by get_artifact or artifact_inbox."}, "body": {"type": "string", "minLength": 1, "description": "Reply text."}}}, "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}}),
        json!({"name": "resolve_comment", "description": "Mark a comment on an artifact as resolved, removing it from open comment counts and inboxes.", "inputSchema": {"type": "object", "additionalProperties": false, "required": ["commentId"], "properties": {"commentId": {"type": "string", "minLength": 1, "description": "Comment id returned by get_artifact or artifact_inbox."}}}, "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}}),
    ]
}

fn transport(error: &(dyn std::error::Error + 'static), timeout: Duration, base: &str) -> Value {
    use std::io::ErrorKind::{ConnectionRefused, TimedOut, WouldBlock};
    let cause = std::iter::successors(Some(error), |e| e.source())
        .find_map(|e| e.downcast_ref::<std::io::Error>());
    let (code, message) = match cause.map(|e| e.kind()) {
        Some(TimedOut | WouldBlock) => (
            "relay_timeout",
            format!(
                "no response from the artifact service within {} s; the request was not re-issued",
                timeout.as_secs_f64()
            ),
        ),
        Some(ConnectionRefused) => (
            "relay_unreachable",
            format!("The artifact service does not run at {}. Relay itself is not the cause. Start the service with `agent-relay install` or `artifactd serve`.", url::Url::parse(base).map_or("its address".into(), |url| url.origin().ascii_serialization())),
        ),
        _ => ("relay_request_failed", error.to_string()),
    };
    json!({"error": code, "message": message})
}

/// One call to the artifact service: its JSON object, or the error payload for the caller.
fn request(
    method: &str,
    path: &str,
    body: Option<Value>,
    timeout: Duration,
) -> Result<Value, Value> {
    let base = env_first(&["AGENT_ARTIFACTS_URL"]).unwrap_or_else(|| format!("http://127.0.0.1:{}", crate::development_build::port(43126)));
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .try_proxy_from_env(false)
        .timeout(timeout)
        .build();
    let mut req = agent.request(method, &format!("{}{path}", base.trim_end_matches('/')));
    // The service requires this to prove a write did not come from an artifact page.
    if method == "POST" {
        req = req.set("x-artifacts-client", "1");
    }
    let sent = match body {
        Some(body) => req.send_json(body),
        None => req.call(),
    };
    let response = match sent {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(e) => return Err(transport(&e, timeout, &base)),
    };
    let status = response.status();
    let mut raw = Vec::new();
    response
        .into_reader()
        .read_to_end(&mut raw)
        .map_err(|e| transport(&e, timeout, &base))?;
    let value = if raw.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&raw).unwrap_or(json!({"error": "invalid_relay_response"}))
    };
    if !(200..300).contains(&status) {
        let value = if value.is_object() {
            value
        } else {
            json!({"error": "invalid_relay_response"})
        };
        let text = |key: &str| value[key].as_str().filter(|s| !s.is_empty());
        let message = text("message")
            .or(text("error"))
            .map_or_else(|| format!("Relay returned {status}"), str::to_owned);
        let error = text("error").unwrap_or("relay_request_failed");
        return Err(json!({"error": error, "message": message, "status": status}));
    }
    if !value.is_object() {
        return Err(
            json!({"error": "relay_request_failed", "message": "Relay returned a non-object response"}),
        );
    }
    Ok(value)
}

/// A request about one artifact or comment. A URL drops dot segments, which would reach another
/// route, so those ids are answered here.
fn on(
    collection: &str,
    id: &str,
    suffix: &str,
    body: Option<Value>,
    timeout: Duration,
) -> Result<Value, Value> {
    if id == "." || id == ".." {
        return Err(json!({"error": "not_found", "message": "not_found", "status": 404}));
    }
    let method = if body.is_some() { "POST" } else { "GET" };
    let path = format!("/v1/{collection}/{}{suffix}", segment(id));
    request(method, &path, body, timeout)
}

fn handle(argument: Option<&Value>) -> Result<String, (i32, String)> {
    let value = match argument.filter(|v| !v.is_null()) {
        Some(value) => value.as_str().map(str::to_owned),
        None => Some(env_first(&["AGENT_ARTIFACTS_AS"]).unwrap_or("@agent".into())),
    };
    value
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| invalid("handle must be a non-empty string"))
}

/// Read an HTML file, bounded so a huge file is never read whole.
fn file_html(path: &Value) -> Result<String, (i32, String)> {
    let path = path
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("file must be a non-empty string"))?;
    let expanded = match path.strip_prefix('~') {
        None => path.into(),
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            let home = std::env::var("HOME").map_err(|_| invalid("HOME is not set"))?;
            format!("{home}{rest}")
        }
        // Another user's home would need a password-database lookup; refuse instead.
        Some(_) => {
            return Err(invalid(format!(
                "file cannot be read: {path} (only ~ and ~/ are expanded)"
            )))
        }
    };
    let mut data = Vec::new();
    std::fs::File::open(&expanded)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut data))
        .map_err(|e| {
            let reason = match e.raw_os_error() {
                Some(code) => {
                    let text = e.to_string();
                    let text = text.split(" (os error").next().unwrap_or_default();
                    format!("[Errno {code}] {text}: '{expanded}'")
                }
                None => e.to_string(),
            };
            invalid(format!("file cannot be read: {path} ({reason})"))
        })?;
    if data.len() as u64 > MAX_BYTES {
        return Err(invalid(format!(
            "file is larger than {MAX_BYTES} bytes: {path}"
        )));
    }
    Ok(String::from_utf8_lossy(&data).into_owned())
}

fn publish(args: &Map<String, Value>) -> Result<Result<Value, Value>, (i32, String)> {
    if args.contains_key("file") == args.contains_key("html") {
        return Err(invalid("pass exactly one of file or html"));
    }
    let mut payload = Map::new();
    for key in ["title", "slug", "note"] {
        if let Some(value) = args.get(key) {
            if !value.is_string() {
                return Err(invalid(format!("{key} must be a string")));
            }
            payload.insert(key.into(), value.clone());
        }
    }
    let html = match args.get("html") {
        Some(html) => html
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| invalid("html must be a non-empty string"))?
            .to_owned(),
        None => file_html(&args["file"])?,
    };
    payload.insert("html".into(), html.into());
    if let Some(name) = env_first(&["AGENT_ARTIFACTS_AS"]) {
        payload.insert("as".into(), name.into());
    }
    let timeout = Duration::from_secs(90);
    Ok(request(
        "POST",
        "/v1/publish",
        Some(payload.into()),
        timeout,
    ))
}

/// Comments with bodies omitted: ids, status and delivery stay, prose does not.
fn summary(comments: &[Value]) -> Vec<Value> {
    let without_body = |value: &Value| {
        let mut view = value.as_object()?.clone();
        view.remove("body");
        Some(view)
    };
    comments
        .iter()
        .filter_map(|comment| {
            let mut view = without_body(comment)?;
            let replies = comment["replies"].as_array();
            let replies: Vec<_> = replies
                .into_iter()
                .flatten()
                .filter_map(without_body)
                .collect();
            view.insert("replies".into(), json!(replies));
            Some(view.into())
        })
        .collect()
}

fn get(args: &Map<String, Value>) -> Result<Result<Value, Value>, (i32, String)> {
    let slug = non_empty(args, "slug", Some(128))?;
    let view = args.get("view");
    if view.is_some_and(|v| v != "summary") {
        return Err(invalid("view must be \"summary\" when given"));
    }
    let read = |suffix| on("artifacts", slug, suffix, None, TIMEOUT);
    Ok(read("").and_then(|mut artifact| {
        let comments = read("/comments")?;
        let items = comments["comments"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        artifact["comments"] = match view {
            Some(_) => json!(summary(items)),
            None => json!(items),
        };
        artifact["commentCount"] = json!(items.len());
        Ok(artifact)
    }))
}

fn inbox(args: &Map<String, Value>) -> Result<Result<Value, Value>, (i32, String)> {
    let slug = non_empty(args, "slug", Some(128))?;
    let mut payload = json!({"as": handle(args.get("handle"))?});
    let asked = match args.get("waitMs").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(
            v.as_u64()
                .filter(|ms| *ms > 0)
                .ok_or_else(|| invalid("waitMs must be a positive integer"))?,
        ),
    };
    let wait = asked.map_or(0, |ms| ms.min(MAX_WAIT_MS));
    if asked.is_some() {
        payload["wait"] = json!(wait.div_ceil(1000));
    }
    if let Some(since) = args.get("since") {
        payload["since"] = since
            .as_u64()
            .ok_or_else(|| invalid("since must be a non-negative integer"))?
            .into();
    }
    if let Some(all) = args.get("all") {
        if all
            .as_bool()
            .ok_or_else(|| invalid("all must be true or false"))?
        {
            payload["all"] = json!(true);
        }
    }
    let timeout = TIMEOUT.max(Duration::from_millis(wait + 5000));
    Ok(
        on("artifacts", slug, "/wait", Some(payload), timeout).map(|mut value| {
            if asked.is_some_and(|ms| ms > MAX_WAIT_MS) {
                value["waitMs"] = json!(wait);
                value["waitClamped"] = json!(true);
            }
            value
        }),
    )
}

pub fn call(name: &str, args: &Map<String, Value>) -> Result<Value, (i32, String)> {
    let schema = tools()
        .into_iter()
        .find(|t| t["name"] == name)
        .ok_or_else(|| invalid("Unknown tool"))?;
    if let Some(key) = args.keys().find(|key| {
        schema["inputSchema"]["properties"]
            .get(key.as_str())
            .is_none()
    }) {
        return Err(invalid(format!("Unknown argument: {key}")));
    }
    let reply = match name {
        "publish_artifact" => publish(args)?,
        "list_artifacts" => request("GET", "/v1/artifacts", None, TIMEOUT),
        "get_artifact" => get(args)?,
        "artifact_inbox" => inbox(args)?,
        "reply_to_comment" => {
            let id = non_empty(args, "commentId", Some(128))?;
            let body = non_empty(args, "body", None)?;
            let payload = json!({"body": body, "author": handle(None)?});
            on("comments", id, "/reply", Some(payload), TIMEOUT)
        }
        _ => {
            let id = non_empty(args, "commentId", Some(128))?;
            let payload = json!({"status": "resolved"});
            on("comments", id, "/status", Some(payload), TIMEOUT)
        }
    };
    Ok(tool_result(reply))
}
