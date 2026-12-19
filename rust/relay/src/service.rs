use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, io::Read, path::PathBuf, sync::Arc};
use tiny_http::{Response, Server, StatusCode};

fn env(a: &str, b: &str) -> Option<String> {
    std::env::var(a)
        .ok()
        .or_else(|| std::env::var(b).ok())
        .filter(|s| !s.is_empty())
}
fn home() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("HOME is required".into())
}
fn validate_registry(config: &Value) -> Result<Vec<Value>, String> {
    let mut agents = config
        .get("agents")
        .and_then(Value::as_array)
        .ok_or("config.agents must be an array")?
        .clone();
    if config
        .as_object()
        .is_none_or(|o| o.keys().any(|k| k != "agents"))
    {
        return Err("unsupported registry field".into());
    }
    let mut ids = std::collections::HashSet::new();
    for agent in &mut agents {
        let obj = agent.as_object_mut().ok_or("invalid agent")?;
        if obj.keys().any(|k| {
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
            ]
            .contains(&k.as_str())
        }) {
            return Err("unsupported agent field".into());
        }
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| {
                !s.is_empty()
                    && s.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
            })
            .ok_or("invalid agent id")?;
        if !ids.insert(id.to_owned()) {
            return Err("duplicate agent id".into());
        }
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
            return Err("invalid agent target".into());
        }
        if kind == "http" && obj.contains_key("cwd") {
            return Err("http agent cannot have cwd".into());
        }
        if obj.get("allowedRoots").is_some_and(|v| {
            !v.as_array().is_some_and(|a| {
                a.iter().all(|v| {
                    v.as_str()
                        .is_some_and(|s| std::path::Path::new(s).is_absolute())
                })
            })
        }) {
            return Err("invalid allowedRoots".into());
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
        obj.insert("type".into(), json!(kind));
        for key in ["args", "inheritEnv", "delegateTo"] {
            if obj
                .get(key)
                .is_some_and(|v| !v.as_array().is_some_and(|a| a.iter().all(Value::is_string)))
            {
                return Err("invalid agent list".into());
            }
        }
        if obj.get("inputSeparator").is_some_and(|v| !v.is_string())
            || obj.get("cwd").is_some_and(|v| !v.is_string())
            || obj.get("env").is_some_and(|v| {
                !v.as_object()
                    .is_some_and(|o| o.values().all(Value::is_string))
            })
        {
            return Err("invalid agent settings".into());
        }
    }
    Ok(agents)
}
pub fn run() -> Result<(), String> {
    let host = env("AGENT_RELAY_HOST", "A2A_RELAY_HOST").unwrap_or("127.0.0.1".into());
    if host != "127.0.0.1" && host != "localhost" && host != "::1" {
        return Err("native server requires loopback host".into());
    }
    let port: u16 = env("AGENT_RELAY_PORT", "A2A_RELAY_PORT")
        .unwrap_or("43124".into())
        .parse()
        .map_err(|_| "invalid port")?;
    let max: u64 = env("AGENT_RELAY_MAX_BODY_BYTES", "A2A_RELAY_MAX_BODY_BYTES")
        .unwrap_or("1048576".into())
        .parse()
        .map_err(|_| "invalid body limit")?;
    if max == 0 || port == 0 {
        return Err("invalid server limit".into());
    }
    let registry = env("AGENT_RELAY_AGENTS_FILE", "A2A_AGENTS_FILE")
        .map(PathBuf::from)
        .unwrap_or(home()?.join(".config/agent-relay/agents.json"));
    let config: Value =
        serde_json::from_slice(&fs::read(&registry).map_err(|e| format!("registry: {e}"))?)
            .map_err(|e| e.to_string())?;
    let agents = validate_registry(&config)?;
    crate::preferences::resolved(None, None, None)?;
    let owner = Arc::new(crate::client::token()?);
    let state = env("AGENT_RELAY_STATE_DIR", "A2A_RELAY_STATE_DIR")
        .map(PathBuf::from)
        .unwrap_or(home()?.join(".local/state/agent-relay-native"));
    if env("AGENT_RELAY_STATE_DIR", "A2A_RELAY_STATE_DIR").is_none() {
        std::env::set_var("AGENT_RELAY_STATE_DIR", &state);
    }
    let server = Arc::new(Server::http((host.as_str(), port)).map_err(|e| e.to_string())?);
    fs::create_dir_all(&state).map_err(|e| e.to_string())?;
    let team_registry = Arc::new(agents.clone());
    let team_state = Arc::new(state.clone());
    let team_auth = Arc::new(std::sync::Mutex::new(crate::team_auth::TeamAuth::default()));
    let journal = crate::journal::Journal::open(&state)?;
    crate::team_recovery::recover(&state)?;
    let engine = crate::engine::Engine::new(agents, journal)?;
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
    let mut workers = Vec::new();
    for _ in 0..8 {
        let server = server.clone();
        let engine = engine.clone();
        let owner = owner.clone();
        let origins = origins.clone();
        let team_registry = team_registry.clone();
        let team_state = team_state.clone();
        let team_auth = team_auth.clone();
        workers.push(std::thread::spawn(move || {
            while let Ok(mut req) = server.recv() {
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
                let query: BTreeMap<String, String> = pairs.iter().cloned().collect();
                let unique_query = pairs.len() == query.len();
                let method = req.method().as_str().to_owned();
                let (status, body) = if !unique_headers
                    || !unique_query
                    || !valid_host
                    || !origin_ok
                {
                    (403, json!({"error":"forbidden"}))
                } else if path == "/healthz" && method == "GET" {
                    (200, json!({"ok":true}))
                } else if !path.starts_with("/v1/") {
                    (404, json!({"error":"not_found"}))
                } else if auth.is_none() {
                    (401, json!({"error":"unauthorized"}))
                } else if req.body_length().map(|n| n as u64 > max).unwrap_or(false) {
                    (413, json!({"error":"body_too_large"}))
                } else {
                    let mut bytes = Vec::new();
                    let read = req.as_reader().take(max + 1).read_to_end(&mut bytes);
                    if read.is_err() || bytes.len() as u64 > max {
                        (413, json!({"error":"body_too_large"}))
                    } else {
                        let body = if bytes.is_empty() {
                            Ok(json!({}))
                        } else {
                            serde_json::from_slice::<Value>(&bytes)
                        };
                        match body {
                            Err(_) => (400, json!({"error":"invalid_json"})),
                            Ok(body) => {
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
                                        match crate::conversations::query(&query) {
                                            Ok(v) => (200, v),
                                            Err(e) => (400, json!({"error":e})),
                                        }
                                    }
                                } else if path == "/v1/delegation/proposals"
                                    || path == "/v1/delegation/history"
                                {
                                    if !is_owner {
                                        (403, json!({"error":"forbidden"}))
                                    } else if (path.ends_with("proposals") && method != "POST")
                                        || (path.ends_with("history") && method != "GET")
                                    {
                                        (405, json!({"error":"method_not_allowed"}))
                                    } else if path.ends_with("proposals")
                                        && !body.as_object().is_some_and(|o| {
                                            o.keys().all(|k| {
                                                [
                                                    "changes",
                                                    "reason",
                                                    "workspace",
                                                    "sessionId",
                                                    "taskId",
                                                ]
                                                .contains(&k.as_str())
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
                                            Ok(v) => {
                                                (if action == "propose" { 201 } else { 200 }, v)
                                            }
                                            Err(e) => (
                                                400,
                                                json!({"error":"invalid_request","message":e}),
                                            ),
                                        }
                                    }
                                } else if path == "/v1/history/tasks" || path == "/v1/history/usage"
                                {
                                    if !is_owner {
                                        (403, json!({"error":"forbidden"}))
                                    } else if method != "GET" {
                                        (405, json!({"error":"method_not_allowed"}))
                                    } else {
                                        match crate::ledger::query(
                                            path.rsplit('/').next().unwrap(),
                                            &query,
                                        ) {
                                            Ok(v) => (200, v),
                                            Err(e) => (400, json!({"error":e})),
                                        }
                                    }
                                } else if path == "/v1/teams" || path.starts_with("/v1/teams/") {
                                    if !is_owner {
                                        let guard = team_auth.lock().unwrap();
                                        match auth.as_deref().and_then(|token| {
                                            guard
                                                .authenticate(token)
                                                .or_else(|| engine.team_scope(token))
                                        }) {
                                            Some((run, participant))
                                                if method == "GET"
                                                    && path == format!("/v1/teams/{run}") =>
                                            {
                                                guard.view(&run, &participant, &team_state)
                                            }
                                            Some((run, participant))
                                                if (method == "GET"
                                                    && path
                                                        == format!("/v1/teams/{run}/inbox"))
                                                    || (method == "POST"
                                                        && (path
                                                            == format!(
                                                                "/v1/teams/{run}/messages"
                                                            )
                                                            || path
                                                                == format!(
                                                                    "/v1/teams/{run}/ack"
                                                                ))) =>
                                            {
                                                crate::team_messages::route_as(
                                                    &method,
                                                    path,
                                                    &query,
                                                    &body,
                                                    &team_state,
                                                    &participant,
                                                )
                                            }
                                            _ => (403, json!({"error":"forbidden"})),
                                        }
                                    } else if let Some(id) = path
                                        .strip_prefix("/v1/teams/")
                                        .and_then(|p| p.strip_suffix("/checkpoint"))
                                        .filter(|id| !id.is_empty() && !id.contains('/'))
                                    {
                                        if method == "POST" {
                                            crate::team_checkpoint::inspect(
                                                &team_state,
                                                &team_registry,
                                                id,
                                                &body,
                                            )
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
                                            crate::team_dispatch::dispatch(
                                                &engine,
                                                &team_state,
                                                &team_registry,
                                                id,
                                                &body,
                                            )
                                        } else {
                                            (405, json!({"error":"method_not_allowed"}))
                                        }
                                    } else if let Some(id) = path
                                        .strip_prefix("/v1/teams/")
                                        .and_then(|p| p.strip_suffix("/credentials"))
                                        .filter(|id| !id.is_empty() && !id.contains('/'))
                                    {
                                        if method == "POST" {
                                            team_auth.lock().unwrap().mint(id, &body, &team_state)
                                        } else {
                                            (405, json!({"error":"method_not_allowed"}))
                                        }
                                    } else if let Some(id) = path
                                        .strip_prefix("/v1/teams/")
                                        .and_then(|p| p.strip_suffix("/close"))
                                        .filter(|id| !id.is_empty() && !id.contains('/'))
                                    {
                                        let mut auth = team_auth.lock().unwrap();
                                        let result = crate::teams::owner_route(
                                            &method,
                                            path,
                                            &query,
                                            &body,
                                            &team_registry,
                                            &team_state,
                                        );
                                        if method == "POST" && result.0 == 200 {
                                            auth.revoke(id);
                                            engine.revoke_team(id);
                                        }
                                        result
                                    } else {
                                        crate::teams::owner_route(
                                            &method,
                                            path,
                                            &query,
                                            &body,
                                            &team_registry,
                                            &team_state,
                                        )
                                    }
                                } else if path == "/v1/sessions"
                                    || path.starts_with("/v1/sessions/")
                                {
                                    if !is_owner {
                                        (403, json!({"error":"forbidden"}))
                                    } else {
                                        crate::sessions::route(
                                            &method,
                                            path,
                                            &query,
                                            &body,
                                            &engine.task_snapshot(),
                                        )
                                    }
                                } else if path == "/v1/workflows"
                                    || path.starts_with("/v1/workflows/")
                                {
                                    if !is_owner {
                                        (403, json!({"error":"forbidden"}))
                                    } else {
                                        crate::workflows::route(
                                            &engine, &method, path, &query, &body,
                                        )
                                    }
                                } else if !is_owner
                                    && auth.as_deref().is_some_and(|token| {
                                        team_auth.lock().unwrap().authenticate(token).is_some()
                                    })
                                {
                                    (403, json!({"error":"forbidden"}))
                                } else {
                                    engine.route(
                                        &method,
                                        path,
                                        &query,
                                        body,
                                        if is_owner { None } else { auth.as_deref() },
                                    )
                                }
                            }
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
    for worker in workers {
        worker.join().map_err(|_| "server worker failed")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registry_validation_and_type_defaults() {
        assert_eq!(
            validate_registry(&json!({"agents":[{"id":"web","url":"http://localhost"}]})).unwrap()
                [0]["type"],
            "http"
        );
        assert!(validate_registry(
            &json!({"agents":[{"id":"a","command":"x","readOnly":{"args":["--read-only"]}}]})
        )
        .is_ok());
        for profile in [
            json!({}),
            json!({"args":[1]}),
            json!({"args":["x"],"unknown":true}),
            json!({"sandbox":"yes"}),
        ] {
            assert!(validate_registry(
                &json!({"agents":[{"id":"a","command":"x","readOnly":profile}]})
            )
            .is_err());
        }
        assert!(validate_registry(&json!({"agents":[],"unknown":true})).is_err());
        assert!(
            validate_registry(&json!({"agents":[{"id":"a","command":"x","unknown":1}]})).is_err()
        );
        assert!(
            validate_registry(&json!({"agents":[{"id":"a","command":"x","delegateTo":[1]}]}))
                .is_err()
        );
    }
}
