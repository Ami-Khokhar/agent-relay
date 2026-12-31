use serde_json::{json, Map, Value};

pub fn tools() -> Vec<Value> {
    static SCHEMAS: std::sync::OnceLock<Vec<Value>> = std::sync::OnceLock::new();
    SCHEMAS
        .get_or_init(|| serde_json::from_str(include_str!("team_schemas.json")).unwrap())
        .clone()
}

pub fn call(
    name: &str,
    args: &Map<String, Value>,
    schema: &Value,
    participant: bool,
) -> Result<Value, (i32, String)> {
    let invalid = |s: String| (-32602, s);
    let input = &schema["inputSchema"];
    let props = input["properties"].as_object().unwrap();
    for key in input["required"].as_array().into_iter().flatten() {
        let key = key.as_str().unwrap();
        if !args.contains_key(key) {
            return Err(invalid(format!("{key} is required")));
        }
    }
    for (key, value) in args {
        let Some(rule) = props.get(key) else {
            return Err(invalid("Unknown argument".into()));
        };
        if !valid(value, rule) {
            return Err(invalid(format!("Invalid {key}")));
        }
    }
    if let Some(v) = args.get("after") {
        if !v.as_i64().is_some_and(|n| n >= 0) { return Err(invalid("Invalid after".into())); }
    }
    if let Some(v) = args.get("limit") {
        if !v.as_i64().is_some_and(|n| (1..=200).contains(&n)) { return Err(invalid("Invalid limit".into())); }
    }
    for key in ["teamId", "questionId", "threadId"] {
        if let Some(id) = args.get(key).and_then(Value::as_str) {
            if id.len() > 128
                || id == "."
                || id == ".."
                || id.contains('/')
                || id.contains('\\')
                || id.contains('%')
            {
                return Err(invalid(format!("Invalid {key}")));
            }
        }
    }
    let (suffix, method) = match name {
        "create_team" => ("", "POST"),
        "list_teams" | "get_team" => ("", "GET"),
        "assign_team_work" => ("/assignments", "POST"),
        "post_team_message" => ("/messages", "POST"),
        "conclude_team_discussion" => ("/conclusions", "POST"),
        "set_team_phase" => ("/phase", "POST"),
        "close_team" => ("/close", "POST"),
        "reopen_team" => ("/reopen", "POST"),
        "dispatch_team_assignment" => ("/dispatch", "POST"),
        "get_team_inbox" => ("/inbox", "GET"),
        "get_team_requests" => ("/requests", "GET"),
        "get_team_thread" => ("", "GET"),
        "ack_team_delivery" => ("/ack", "POST"),
        "get_team_attempts" => ("/attempts", "GET"),
        "set_team_summary" => ("/summary", "POST"),
        "get_team_summary" => ("/summary", "GET"),
        "get_team_questions" => ("/questions", "GET"),
        "ask_team_user_question" | "answer_team_user_question" => ("/questions", "POST"),
        "get_team_artifacts" => ("/artifacts", "GET"),
        "add_team_artifact" => ("/artifacts", "POST"),
        "export_team_history" => ("/history", "POST"),
        _ => return Err(invalid("Unknown tool".into())),
    };
    let encode = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
    let mut path = "/v1/teams".to_owned();
    if let Some(id) = args.get("teamId").and_then(Value::as_str) {
        path.push('/');
        path.push_str(&encode(id));
    }
    path.push_str(suffix);
    if name == "answer_team_user_question" {
        path.push('/');
        path.push_str(&encode(args["questionId"].as_str().unwrap()));
    }
    if name == "get_team_thread" {
        path.push_str("/threads/");
        path.push_str(&encode(args["threadId"].as_str().unwrap()));
        path.push_str("/messages");
        let mut query = vec![];
        for key in ["after", "limit"] {
            if let Some(v) = args.get(key) { query.push(format!("{key}={v}")); }
        }
        if !query.is_empty() { path.push('?'); path.push_str(&query.join("&").replace(' ', "%20")); }
    }
    if name == "get_team_inbox" {
        if let Some(v) = args.get("unreadOnly") {
            path.push_str(&format!("?unreadOnly={v}"));
        }
    }
    let mut body = args.clone();
    body.remove("teamId");
    body.remove("questionId");
    if name == "get_team_thread" {
        body.remove("threadId");
        body.remove("after");
        body.remove("limit");
    }
    let body = Value::Object(body);
    let result = if participant {
        crate::client::team_request(
            method,
            &path,
            if method == "POST" { Some(&body) } else { None },
        )
    } else {
        crate::client::request(
            method,
            &path,
            if method == "POST" { Some(&body) } else { None },
        )
    };
    match result {
        Ok(v) => {
            Ok(json!({"content":[{"type":"text","text":v.to_string()}],"structuredContent":v}))
        }
        Err(e) => Ok(json!({"content":[{"type":"text","text":e}],"isError":true})),
    }
}
fn valid(v: &Value, rule: &Value) -> bool {
    if let Some(options) = rule["enum"].as_array() {
        if !options.contains(v) {
            return false;
        }
    }
    match rule["type"].as_str() {
        Some("string") => v.as_str().is_some_and(|s| {
            rule["minLength"]
                .as_u64()
                .is_none_or(|n| s.chars().count() >= n as usize)
        }),
        Some("boolean") => v.is_boolean(),
        Some("array") => v.as_array().is_some_and(|a| {
            rule["minItems"]
                .as_u64()
                .is_none_or(|n| a.len() >= n as usize)
                && a.iter().all(|x| valid(x, &rule["items"]))
        }),
        Some("object") => v.as_object().is_some_and(|o| {
            let props = rule["properties"].as_object();
            rule["required"]
                .as_array()
                .into_iter()
                .flatten()
                .all(|k| o.contains_key(k.as_str().unwrap()))
                && o.iter().all(|(k, v)| match props.and_then(|p| p.get(k)) {
                    Some(r) => valid(v, r),
                    None => rule["additionalProperties"] != false,
                })
        }),
        _ => true,
    }
}
