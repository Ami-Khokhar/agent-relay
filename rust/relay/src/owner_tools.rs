//! Owner-only MCP tools mirrored from `src/mcp_server.py`: same definitions, results and errors.
use serde_json::{json, Map, Value};
use std::time::Duration;

pub fn tools() -> Vec<Value> {
    vec![
        json!({"name": "create_session", "description": "Create a named relay session for grouping tasks and workflows.", "inputSchema": {"type": "object", "required": ["name"], "additionalProperties": false, "properties": {"name": {"type": "string", "minLength": 1}}}, "annotations": {"readOnlyHint": false, "openWorldHint": true}}),
        json!({"name": "list_sessions", "description": "List relay sessions, optionally filtered by name.", "inputSchema": {"type": "object", "additionalProperties": false, "properties": {"name": {"type": "string", "minLength": 1}}}, "annotations": {"readOnlyHint": true, "openWorldHint": true}}),
        json!({"name": "rename_session", "description": "Rename a relay session by its ID.", "inputSchema": {"type": "object", "required": ["sessionId", "name"], "additionalProperties": false, "properties": {"sessionId": {"type": "string", "minLength": 1, "maxLength": 128}, "name": {"type": "string", "minLength": 1}}}, "annotations": {"readOnlyHint": false, "openWorldHint": true}}),
        json!({"name": "get_pressure", "description": "Report how hard this machine is working: the kernel's memory pressure level and free percentage, swap in use, and any CPU thermal throttle. Call it before starting a long or multi-agent workflow: the relay refuses a new workflow while the verdict is at or above `admitBelow` (`AGENT_RELAY_ADMIT_BELOW`, default `critical`), and its guard stops running workflows only after the verdict has stayed `critical` for `guard.holdMs` milliseconds (default 30000, read at least twice; `guard.holdMs` 0 stops on the first critical reading), so one spike does not cost a run its work. The verdict is `ok`, `warn` or `critical`, `reasons` names the reading that decided it, and `admitBelow` is the level at or above which a new run is refused. A guard stop says `device_pressure: critical for <seconds>s across <n> reading(s); decided by ...` at the start of `error`; the kill button's says only what it saw (`device_pressure: stopped on request while the verdict was ...`). Either can be continued with resume_workflow once the machine recovers. `temperatureC` is null unless the owner allowlists an unprivileged reader such as `macmon` in `AGENT_RELAY_TEMP_READER`.", "inputSchema": {"type": "object", "additionalProperties": false, "properties": {}}, "annotations": {"readOnlyHint": true, "openWorldHint": false}}),
    ]
}

fn invalid(message: impl Into<String>) -> (i32, String) {
    (-32602, message.into())
}

fn non_empty<'a>(
    args: &'a Map<String, Value>,
    key: &str,
    max: Option<usize>,
) -> Result<&'a str, (i32, String)> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && max.is_none_or(|max| s.chars().count() <= max))
        .ok_or_else(|| {
            let suffix = max.map(|m| format!(" of at most {m} characters"));
            invalid(format!(
                "{key} must be a non-empty string{}",
                suffix.unwrap_or_default()
            ))
        })
}

/// Percent-encode one path segment, as Python's `quote(value, safe="")` does.
fn segment(value: &str) -> String {
    value
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn query(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

fn relay(method: &str, path: &str, body: Option<Value>) -> Result<Value, Value> {
    crate::client::owner_request(method, path, body.as_ref(), Duration::from_secs(10)).map_err(
        |e| {
            e.reply
                .unwrap_or_else(|| json!({"error":"relay_request_failed","message":e.message}))
        },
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
        "create_session" => {
            let name = non_empty(args, "name", None)?;
            relay("POST", "/v1/sessions", Some(json!({"name":name})))
        }
        "list_sessions" => {
            let mut path = "/v1/sessions".to_owned();
            if args.contains_key("name") {
                let name = non_empty(args, "name", None)?;
                path = format!("{path}?{}", query(&[("name", name)]));
            }
            relay("GET", &path, None)
        }
        "rename_session" => {
            let id = non_empty(args, "sessionId", Some(128))?;
            let name = non_empty(args, "name", None)?;
            if id == "." || id == ".." {
                // A URL drops dot segments, so answer as the Python route answers these ids.
                Err(
                    json!({"error":"invalid_session_id","message":"invalid_session_id","status":400}),
                )
            } else {
                let path = format!("/v1/sessions/{}/rename", segment(id));
                relay("POST", &path, Some(json!({"name":name})))
            }
        }
        _ => relay("GET", "/v1/pressure", None),
    };
    let failed = reply.is_err();
    let value = reply.unwrap_or_else(|payload| payload);
    let mut result =
        json!({"content":[{"type":"text","text":value.to_string()}],"structuredContent":value});
    if failed {
        result["isError"] = json!(true);
    }
    Ok(result)
}
