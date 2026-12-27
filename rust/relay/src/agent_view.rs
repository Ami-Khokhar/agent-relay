use serde_json::{json, Value};

fn trimmed(agent: &Value, key: &str) -> Value {
    agent
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or(Value::Null, |s| json!(s))
}

/// The single effective view of an agent. It carries declared identity and
/// adapter facts only: never command, args, env or url. A capability stated
/// here describes what an adapter can do and never grants permission.
pub(crate) fn effective(agent: &Value) -> Value {
    let adapter = match agent["type"].as_str() {
        Some(kind @ ("command" | "stdio" | "http")) => kind.to_owned(),
        _ => "command".to_owned(),
    };
    let http = adapter == "http";
    let cancellation = if http {
        json!({"mode":"request_only","canSignalProcess":false,"termination":"request_may_still_run","confirmationSource":"none"})
    } else {
        json!({"mode":"process_signal","canSignalProcess":true,"termination":"reaped","confirmationSource":"process_reap"})
    };
    let communication = match agent["communication"].as_str() {
        Some(mode @ ("push" | "poll" | "none")) => mode.to_owned(),
        _ if http => "none".to_owned(),
        _ => "poll".to_owned(),
    };
    let supported = crate::engine::read_only_refusal(agent).is_none();
    let mut view = json!({
        "identity": {"harness": trimmed(agent, "harness"), "provider": trimmed(agent, "provider"), "model": trimmed(agent, "model")},
        "adapter": adapter,
        "cancellation": cancellation,
        "limits": {
            "inputBytes": if adapter == "command" { json!(crate::engine::max_command_input()) } else { Value::Null },
            "outputBytes": crate::adapter::LIMIT,
            "httpConcurrency": if http { json!(32) } else { Value::Null },
        },
        "policy": {
            "readOnly": if supported { "supported" } else { "unsupported" },
            "readOnlySandboxed": supported && agent["readOnly"]["sandbox"] == true,
            "communication": communication.clone(),
            "teamMessaging": communication != "none",
        },
        "sessions": {
            "probe": crate::session_capability::flags(agent).0,
            "resume": crate::session_capability::stdio_supported(agent),
            "steer": crate::session_capability::steer_supported(agent),
        },
        "launchability": crate::engine::launchability(agent),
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
        assert_eq!(view["cancellation"], json!({"mode":"process_signal","canSignalProcess":true,"termination":"reaped","confirmationSource":"process_reap"}));
        assert_eq!(view["limits"], json!({"inputBytes":crate::engine::max_command_input(),"outputBytes":1048576,"httpConcurrency":null}));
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
        assert_eq!(view["cancellation"], json!({"mode":"request_only","canSignalProcess":false,"termination":"request_may_still_run","confirmationSource":"none"}));
        assert_eq!(view["limits"], json!({"inputBytes":null,"outputBytes":1048576,"httpConcurrency":32}));
        assert_eq!(view["policy"], json!({"readOnly":"unsupported","readOnlySandboxed":false,"communication":"none","teamMessaging":false}));
        assert_eq!(view["sessions"], json!({"probe":true,"resume":false,"steer":false}));
        assert_eq!(view["launchability"], json!({"status":"unverified","reason":"http_not_probed"}));
        let text = view.to_string();
        assert!(!text.contains("planted-url-secret"));
        assert!(!text.contains("127.0.0.1"));
        assert!(view.get("url").is_none());
    }
}
