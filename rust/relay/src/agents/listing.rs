use serde_json::{json, Value};

fn trimmed(agent: &Value, key: &str) -> Value {
    agent
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or(Value::Null, |s| json!(s))
}

fn adapter_kind(agent: &Value) -> String {
    match agent["type"].as_str() {
        Some(kind @ ("command" | "stdio" | "http")) => kind.to_owned(),
        _ => "command".to_owned(),
    }
}

pub(crate) fn unknown_agent(wanted: &Value, usable: &[Value]) -> Value {
    let wrong = wanted.as_str().map_or("agentId names no agent.".into(), |id| format!("No agent has the ID {:?}.", id.chars().take(100).collect::<String>()));
    let ids: Vec<&str> = usable.iter().filter_map(|agent| agent["id"].as_str()).collect();
    let choice = match ids.is_empty() {
        true => "There is no agent that you can use.".into(),
        false => format!("Use one of these: {}.", ids.join(", ")),
    };
    json!({"error": "unknown_agent", "message": format!("{wrong} {choice}")})
}

/// The communication mode that actually holds for an agent. HTTP agents never
/// message teams, whatever a raw entry declares; the registry refuses a
/// non-`none` HTTP communication mode, so this only pins unnormalized rows.
pub(crate) fn communication_mode(agent: &Value) -> String {
    if adapter_kind(agent) == "http" {
        return "none".to_owned();
    }
    match agent["communication"].as_str() {
        Some(mode @ ("push" | "poll" | "none")) => mode.to_owned(),
        _ => "poll".to_owned(),
    }
}

/// The shared communication limits. `livePush` stays `unknown` because
/// configuration alone never proves a live push path, and `credentials`
/// names the kind only: local workers run with a scoped task credential,
/// HTTP adapters receive none (never a worker or owner token value).
pub(crate) fn communication_view(agent: &Value) -> Value {
    let mode = communication_mode(agent);
    let http = adapter_kind(agent) == "http";
    json!({
        "mode": mode,
        "teamMessaging": mode != "none",
        "livePush": "unknown",
        "credentials": if http { "none" } else { "scoped_task" },
    })
}

/// The single effective view of an agent. It carries declared identity and
/// adapter facts only: never command, args, env or url. A capability stated
/// here describes what an adapter can do and never grants permission.
pub(crate) fn effective(agent: &Value) -> Value {
    let adapter = adapter_kind(agent);
    let http = adapter == "http";
    let cancellation = if http {
        json!({"mode":"request_only","canSignalProcess":false,"termination":"request_may_still_run","confirmationSource":"none","note":"The remote request may still run; there is no remote cancellation endpoint and termination is never confirmed."})
    } else {
        json!({"mode":"process_signal","canSignalProcess":true,"termination":"reaped","confirmationSource":"process_reap","note":"Cancellation is confirmed only after the process group is reaped."})
    };
    let communication = communication_mode(agent);
    let supported = crate::tasks::engine::read_only_refusal(agent).is_none();
    let mut view = json!({
        "identity": {"harness": trimmed(agent, "harness"), "provider": trimmed(agent, "provider"), "model": trimmed(agent, "model")},
        "adapter": adapter,
        "cancellation": cancellation,
        "communication": communication_view(agent),
        "limits": {
            "inputBytes": if adapter == "command" { json!(crate::tasks::engine::max_command_input()) } else { Value::Null },
            "outputBytes": crate::agents::adapter::LIMIT,
            "httpConcurrency": if http { json!(32) } else { Value::Null },
        },
        "policy": {
            "readOnly": if supported { "supported" } else { "unsupported" },
            "readOnlySandboxed": supported && agent["readOnly"]["sandbox"] == true,
            "communication": communication.clone(),
            "teamMessaging": communication != "none",
        },
        "sessions": {
            "probe": crate::sessions::capability::flags(agent).0,
            "resume": crate::sessions::capability::stdio_supported(agent),
            "steer": crate::sessions::capability::steer_supported(agent),
        },
        "launchability": crate::tasks::engine::launchability(agent),
    });
    if let Some(roles) = agent.get("roles").filter(|v| v.as_array().is_some_and(|a| !a.is_empty())) {
        view["roles"] = roles.clone();
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_command_has_null_identity_and_no_secrets() {
        let agent = json!({"id":"legacy","type":"command","command":"/bin/echo","args":["planted-arg-secret"],"env":{"TOKEN":"planted-env-secret"},"cwd":"/","roles":["reviewer"]});
        let view = effective(&agent);
        assert_eq!(view["identity"], json!({"harness":null,"provider":null,"model":null}));
        assert_eq!(view["adapter"], "command");
        assert_eq!(view["cancellation"], json!({"mode":"process_signal","canSignalProcess":true,"termination":"reaped","confirmationSource":"process_reap","note":"Cancellation is confirmed only after the process group is reaped."}));
        assert_eq!(view["communication"], json!({"mode":"poll","teamMessaging":true,"livePush":"unknown","credentials":"scoped_task"}));
        assert_eq!(view["limits"], json!({"inputBytes":crate::tasks::engine::max_command_input(),"outputBytes":1048576,"httpConcurrency":null}));
        assert_eq!(view["policy"], json!({"readOnly":"unsupported","readOnlySandboxed":false,"communication":"poll","teamMessaging":true}));
        assert_eq!(view["sessions"], json!({"probe":false,"resume":false,"steer":false}));
        assert_eq!(view["roles"], json!(["reviewer"]));
        assert_eq!(view["launchability"]["status"], "launchable");
        let text = view.to_string();
        for secret in ["planted-arg-secret", "planted-env-secret"] {
            assert!(!text.contains(secret), "{secret}");
        }
        for key in ["command", "args", "env", "url"] {
            assert!(view.get(key).is_none(), "{key}");
        }
    }

    #[test]
    fn configured_stdio_trims_identity_and_reports_sessions() {
        let agent = json!({"id":"pi","type":"stdio","command":"/bin/cat","cwd":"/","harness":" pi ","provider":" local ","model":" shared-1 ","communication":"push","sessionResume":{"enabled":true,"canSteer":true},"readOnly":{"args":["-n"]}});
        let view = effective(&agent);
        assert_eq!(view["identity"], json!({"harness":"pi","provider":"local","model":"shared-1"}));
        assert_eq!(view["adapter"], "stdio");
        assert_eq!(view["limits"]["inputBytes"], Value::Null);
        assert_eq!(view["limits"]["httpConcurrency"], Value::Null);
        assert_eq!(view["communication"], json!({"mode":"push","teamMessaging":true,"livePush":"unknown","credentials":"scoped_task"}));
        assert_eq!(view["policy"], json!({"readOnly":"supported","readOnlySandboxed":false,"communication":"push","teamMessaging":true}));
        assert_eq!(view["sessions"], json!({"probe":true,"resume":true,"steer":true}));
        assert!(view.get("roles").is_none());
    }

    #[test]
    fn http_view_is_request_only_and_never_leaks_its_url() {
        let agent = json!({"id":"web","type":"http","url":"http://127.0.0.1:9/agent?key=planted-url-secret","harness":"web","provider":"remote","model":"web-1","sessionResume":{"enabled":true,"canSteer":true}});
        let view = effective(&agent);
        assert_eq!(view["identity"], json!({"harness":"web","provider":"remote","model":"web-1"}));
        assert_eq!(view["adapter"], "http");
        assert_eq!(view["cancellation"], json!({"mode":"request_only","canSignalProcess":false,"termination":"request_may_still_run","confirmationSource":"none","note":"The remote request may still run; there is no remote cancellation endpoint and termination is never confirmed."}));
        assert_eq!(view["communication"], json!({"mode":"none","teamMessaging":false,"livePush":"unknown","credentials":"none"}));
        assert_eq!(view["limits"], json!({"inputBytes":null,"outputBytes":1048576,"httpConcurrency":32}));
        assert_eq!(view["policy"], json!({"readOnly":"unsupported","readOnlySandboxed":false,"communication":"none","teamMessaging":false}));
        assert_eq!(view["sessions"], json!({"probe":true,"resume":false,"steer":false}));
        assert_eq!(view["launchability"], json!({"status":"unverified","reason":"http_not_probed"}));
        let text = view.to_string();
        assert!(!text.contains("planted-url-secret"));
        assert!(!text.contains("127.0.0.1"));
        assert!(view.get("url").is_none());
    }

    #[test]
    fn http_is_never_team_messaging_and_local_none_keeps_scoped_credentials() {
        let http = json!({"id":"web","type":"http","url":"http://127.0.0.1:9/","communication":"push"});
        assert_eq!(communication_view(&http), json!({"mode":"none","teamMessaging":false,"livePush":"unknown","credentials":"none"}));
        assert_eq!(effective(&http)["policy"]["communication"], "none");
        assert_eq!(effective(&http)["policy"]["teamMessaging"], false);
        let silent = json!({"id":"quiet","type":"command","command":"/bin/echo","communication":"none"});
        assert_eq!(communication_view(&silent), json!({"mode":"none","teamMessaging":false,"livePush":"unknown","credentials":"scoped_task"}));
    }
}
