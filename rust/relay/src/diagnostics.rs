//! One concise diagnostics view shared by the CLI and MCP `get_relay_status`:
//! caller connectivity, daemon health and worker readiness, kept separate.
//! Probes are bounded loopback requests made directly with ureq. Diagnostics
//! never starts a relay (client owner-request helpers autostart, so they are
//! not used), never creates a task or retries a submission, and never copies
//! a token or registry secret into the report.
use serde_json::{json, Value};
use crate::install::service_definition::RELAY_LOG;
use std::{io::{Read, Seek, SeekFrom}, path::PathBuf, time::Duration};

const TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const REQUIREMENTS: [&str; 4] = ["readOnly", "resume", "steer", "teamMessaging"];

#[derive(Clone, Copy)]
struct Diag { reason: &'static str, next: &'static str, owner: bool, retry: bool }
fn diag(reason: &'static str, next: &'static str, owner: bool, retry: bool) -> Diag { Diag { reason, next, owner, retry } }

enum Probe { Answered(u16, Option<Value>), Refused, TimedOut, Transport }

fn probe(base: &url::Url, method: &str, path: &str, token: Option<&str>, body: Option<&Value>) -> Probe {
    let agent = ureq::AgentBuilder::new().redirects(0).try_proxy_from_env(false).timeout(TIMEOUT).build();
    let url = format!("{}{path}", base.origin().ascii_serialization());
    let mut req = agent.request(method, &url);
    if let Some(token) = token { req = req.set("Authorization", &format!("Bearer {token}")); }
    let sent = match body { Some(v) => req.send_json(v), None => req.call() };
    let read = |reply: ureq::Response| {
        let mut data = Vec::new();
        if reply.into_reader().take(1_048_577).read_to_end(&mut data).is_err() || data.len() > 1_048_576 { return None; }
        serde_json::from_slice(&data).ok()
    };
    match sent {
        Ok(reply) => Probe::Answered(reply.status(), read(reply)),
        Err(ureq::Error::Status(code, reply)) => Probe::Answered(code, read(reply)),
        Err(e) => match transport_reason(&e) {
            "connection_refused" => Probe::Refused,
            "connection_timeout" => Probe::TimedOut,
            _ => Probe::Transport,
        },
    }
}

fn transport_reason(error: &ureq::Error) -> &'static str {
    let mut kinds = Vec::new();
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(e) = cur {
        if let Some(io) = e.downcast_ref::<std::io::Error>() { kinds.push(io.kind()); }
        cur = e.source();
    }
    match classify_kinds(&kinds) {
        "transport_error" if error.to_string().contains("timed out") => "connection_timeout",
        reason => reason,
    }
}

fn classify_kinds(kinds: &[std::io::ErrorKind]) -> &'static str {
    if kinds.contains(&std::io::ErrorKind::ConnectionRefused) { "connection_refused" }
    else if kinds.contains(&std::io::ErrorKind::TimedOut) { "connection_timeout" }
    else { "transport_error" }
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Caps { read_only: bool, resume: bool, steer: bool, team: bool }

fn caps_of(effective: &Value) -> Caps {
    Caps {
        read_only: effective["policy"]["readOnly"] == "supported",
        resume: effective["sessions"]["resume"] == true,
        steer: effective["sessions"]["steer"] == true,
        team: effective["communication"]["teamMessaging"] == true,
    }
}
fn cap(caps: Caps, require: &str) -> bool {
    match require { "readOnly" => caps.read_only, "resume" => caps.resume, "steer" => caps.steer, _ => caps.team }
}

/// Pure worker mapping. Missing executable and invalid cwd outrank auth
/// evidence; execution-failure evidence is worker_unavailable, never an auth
/// claim. Auth stays unknown (not sign-in) unless a check proved it.
fn worker_diag(readiness: &Value, identity: &Value, caps: Caps, require: Option<&str>) -> Option<Diag> {
    let text = |key: &str| readiness[key].as_str().unwrap_or("");
    let (status, reason, auth) = (text("status"), text("reason"), text("authentication"));
    let declared = !identity["harness"].is_null() || !identity["provider"].is_null();
    match reason {
        "worker_command_unavailable" | "invalid_worker_command" =>
            return Some(diag("worker_missing_executable", "Fix the worker command in the registry so it names an executable file.", true, true)),
        "worker_cwd_unavailable" | "invalid_worker_cwd" =>
            return Some(diag("worker_invalid_cwd", "Fix the worker cwd in the registry so it names an existing directory.", true, true)),
        _ => {}
    }
    if auth == "sign_in_required" || matches!(reason, "credentials_not_configured" | "provider_not_found") {
        return Some(diag("worker_sign_in_required", "Sign in inside the harness itself (for example `pi auth login <provider>`); Relay never stores provider credentials.", true, true));
    }
    if require.is_some_and(|r| !cap(caps, r)) {
        return Some(diag("worker_capability_unsupported", "Choose an agent that supports the required capability, or change the request; never substitute another harness.", false, false));
    }
    if status == "busy" { return Some(diag("worker_busy", "Wait for capacity or reduce concurrency, then retry.", false, true)); }
    if matches!(reason, "last_execution_failed" | "last_execution_timed_out" | "last_execution_interrupted") {
        return Some(diag("worker_unavailable", "The last execution did not complete; fix the worker or its task, then retry.", true, true));
    }
    if status == "unknown" {
        return Some(diag("worker_unknown", "Readiness is unknown; submit a small task to gather evidence, or check the adapter. Authentication is not claimed.", false, true));
    }
    if status == "unavailable" {
        return Some(diag("worker_unavailable", "The worker is unavailable for the reason in its readiness; fix that, then retry.", true, true));
    }
    if auth == "unknown" && declared {
        return Some(diag("worker_auth_unknown", "Authentication is unproven for this provider-backed agent: submit a small task, or run diagnose --agent <id> --check. Executable presence never proves sign-in.", false, true));
    }
    None
}

/// Priority: caller problems first, then daemon health, then worker problems
/// (which override a stale MCP), then stale MCP, then ok.
fn decide(caller_reason: &str, daemon_healthy: Option<bool>, stale: bool, worker: Option<Diag>) -> Diag {
    match caller_reason {
        "invalid_url" => return diag("caller_invalid_url", "Set AGENT_RELAY_URL (or A2A_RELAY_URL) to a loopback HTTP origin such as http://127.0.0.1:<port>.", true, false),
        "token_unavailable" => return diag("caller_token_unavailable", "Set AGENT_RELAY_TOKEN or restore the token file; never print or share the token value.", true, true),
        "auth_invalid" => return diag("caller_auth_invalid", "Check AGENT_RELAY_TOKEN or the token file; the relay refused this token. Never print or share it.", true, true),
        "connection_refused" | "connection_timeout" | "transport_error" =>
            return diag("caller_cannot_reach_relay", "Start the relay yourself (`agent-relay serve`) or fix AGENT_RELAY_URL to its loopback port; diagnose never starts it.", false, true),
        _ => {}
    }
    if caller_reason == "http_error" || daemon_healthy != Some(true) {
        return diag("relay_unhealthy", "The relay daemon did not report healthy on /healthz. Inspect or restart the daemon yourself; diagnose never restarts it.", true, true);
    }
    if let Some(worker) = worker { return worker; }
    if stale { return diag("mcp_stale", "Reconnect the MCP server or start a new agent session so it loads the installed version; diagnose never restarts it automatically.", false, true); }
    diag("ok", "No action needed.", false, true)
}

fn caller_layer(reachable: bool, endpoint: Value, reason: &str, message: &str) -> Value {
    json!({"reachable":reachable,"endpoint":endpoint,"check":"loopback_health","reason":reason,"message":message})
}
fn daemon_layer(reachable: bool, healthy: Option<bool>, answer: Value, versions: &Value, reason: &str) -> Value {
    json!({"reachable":reachable,"healthy":healthy,"revision":answer["revision"],"startedAt":answer["startedAt"],"installedVersion":versions["installedVersion"],"runningMcpVersion":versions["runningMcpVersion"],"mcpRestartRequired":versions["mcpRestartRequired"],"reason":reason})
}
/// Probe the health route, which needs no token.
fn daemon_probe(base: &url::Url, versions: &Value, stale: bool) -> (Value, Option<bool>) {
    match probe(base, "GET", "/healthz", None, None) {
        Probe::Answered(200, Some(body)) if body["ok"] == true =>
            (daemon_layer(true, Some(true), body, versions, if stale { "stale_mcp" } else { "ok" }), Some(true)),
        Probe::Answered(_, body) =>
            (daemon_layer(true, Some(false), body.unwrap_or_default(), versions, "unhealthy"), Some(false)),
        _ => (daemon_layer(false, None, Value::Null, versions, "unreachable"), None),
    }
}
fn service_layer() -> Value {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let Some(job) = crate::install::service_definition::defined_relay(&home) else {
        return match crate::stores::folder() {
            Ok(state) => json!({"definition":null,"state":state,"log":Some(state.join(RELAY_LOG)).filter(|log| log.exists())}),
            Err(problem) => json!({"definition":null,"problem":problem}),
        };
    };
    let installed = crate::install::service_definition::installed_relay(&home, &job.kind)
        .and_then(|relay| relay.ok_or_else(|| "the Python relay is installed; `agent-relay install` says how to replace it".into()))
        .and_then(|relay| Ok((crate::install::kept(&relay)?, relay)));
    match installed {
        Ok((kept, relay)) => json!({"definition":job.path,"port":relay.port,"state":relay.state,"log":relay.log(),"rollback":kept.map(|version| json!({"revision":version.revision,"replacedAt":version.replaced_at}))}),
        Err(problem) => json!({"definition":job.path,"problem":problem}),
    }
}

fn last_line(log: &str) -> Option<String> {
    let mut file = std::fs::File::open(log).ok()?;
    let end = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(end.saturating_sub(4096))).ok()?;
    let mut tail = Vec::new();
    file.take(4096).read_to_end(&mut tail).ok()?;
    let text = String::from_utf8_lossy(&tail);
    text.lines().rev().find(|line| !line.trim().is_empty()).map(|line| line.trim().chars().take(300).collect())
}

fn another_port(service: &Value, base: &url::Url) -> Option<String> {
    let (port, asked) = (service["port"].as_u64()?, base.port_or_known_default()?);
    (port != u64::from(asked)).then(|| format!("The relay service listens on port {port}, and this asks port {asked}: fix or remove AGENT_RELAY_URL and AGENT_RELAY_PORT."))
}

pub(crate) fn service_on_another_port(base: &url::Url) -> Option<String> {
    another_port(&service_layer(), base)
}

fn service_that_does_not_answer(service: &Value, base: Option<&url::Url>) -> Option<String> {
    let definition = service["definition"].as_str()?;
    if let Some(problem) = service["problem"].as_str() {
        return Some(format!("The relay service {definition} cannot be used: {problem}."));
    }
    if let Some(step) = another_port(service, base?) {
        return Some(step);
    }
    let log = service["log"].as_str()?;
    let last = last_line(log).map_or("Its log is empty.".into(), |line| format!("The last line of its log is: {line}"));
    let back = if service["rollback"].is_object() { ", and `agent-relay rollback` returns to the version before" } else { "" };
    Some(format!("The relay service is installed and does not answer. {last} `agent-relay install` starts it again{back}."))
}

fn identity_of(detail: &Value) -> Value {
    json!({"harness":detail["identity"]["harness"].clone(),"provider":detail["identity"]["provider"].clone(),"model":detail["identity"]["model"].clone()})
}
fn worker_layer(id: &str, readiness: Value, identity: Value, caps: Caps, require: Option<&str>) -> Value {
    json!({"agentId":id,"readiness":readiness,"identity":identity,"capabilities":{"readOnly":caps.read_only,"resume":caps.resume,"steer":caps.steer,"teamMessaging":caps.team},"required":require.map_or(Value::Null, |r| json!(r))})
}
fn null_worker(id: &str, require: Option<&str>) -> Value {
    worker_layer(id, Value::Null, json!({"harness":null,"provider":null,"model":null}), Caps::default(), require)
}
fn fetch_worker(base: &url::Url, token: &str, id: &str, require: Option<&str>, check: bool) -> (Value, Option<Diag>) {
    let path = format!("/v1/agents/{}", crate::mcp::owner_tools::segment(id));
    match probe(base, "GET", &path, Some(token), None) {
        Probe::Answered(404, reply) => {
            let mut layer = null_worker(id, require);
            layer["message"] = json!(reply.as_ref().and_then(|r| r["message"].as_str()).filter(|m| !m.contains(token)));
            (layer, Some(diag("worker_unknown_agent", "No agent with this id; list agents and use an exact id.", true, false)))
        }
        Probe::Answered(200, Some(body)) => {
            let detail = &body["agent"];
            let mut readiness = detail["readiness"].clone();
            if check {
                if let Probe::Answered(200, Some(checked)) = probe(base, "POST", &format!("{path}/check"), Some(token), Some(&json!({}))) {
                    readiness = checked["readiness"].clone();
                }
            }
            let identity = identity_of(detail);
            let caps = caps_of(&detail["effective"]);
            let found = worker_diag(&readiness, &identity, caps, require);
            (worker_layer(id, readiness, identity, caps, require), found)
        }
        _ => (null_worker(id, require), Some(diag("worker_unavailable", "The agent detail could not be read; check the relay and retry.", true, true))),
    }
}

/// The shared report. `agent`/`require`/`check` mirror the CLI flags and the
/// MCP `get_relay_status` diagnostic arguments.
pub(crate) fn diagnose(agent: Option<&str>, require: Option<&str>, check: bool) -> Value {
    let versions = crate::mcp::owner_tools::version_evidence();
    let stale = versions["mcpRestartRequired"] == true;
    let agent = agent.filter(|s| !s.is_empty());
    let require = require.filter(|r| REQUIREMENTS.contains(r));
    let mut caller = caller_layer(false, Value::Null, "invalid_url", "Configured relay URL is not a loopback HTTP origin.");
    let mut caller_reason = "invalid_url";
    let mut daemon = daemon_layer(false, None, Value::Null, &versions, "unknown");
    let mut daemon_healthy: Option<bool> = None;
    let mut worker = Value::Null;
    let mut found: Option<Diag> = None;

    if let Ok(base) = crate::client::base_url() {
        let endpoint = json!(base.origin().ascii_serialization());
        match crate::client::token() {
            Err(problem) => {
                caller_reason = "token_unavailable";
                (daemon, daemon_healthy) = daemon_probe(&base, &versions, stale);
                caller = caller_layer(daemon["reachable"] == true, endpoint, "token_unavailable", &problem);
            }
            Ok(token) => {
                let (reason, reachable, message) = match probe(&base, "GET", "/v1/agents", Some(&token), None) {
                    Probe::Answered(200, _) => ("ok", true, "Authenticated GET /v1/agents answered."),
                    Probe::Answered(401 | 403, _) => ("auth_invalid", true, "Relay answered but refused the owner token (HTTP 401/403)."),
                    Probe::Answered(..) => ("http_error", true, "Relay answered with an HTTP error for /v1/agents."),
                    Probe::Refused => ("connection_refused", false, "Connection refused at the loopback endpoint."),
                    Probe::TimedOut => ("connection_timeout", false, "Timed out connecting to the loopback endpoint."),
                    Probe::Transport => ("transport_error", false, "Transport error reaching the loopback endpoint."),
                };
                caller_reason = reason;
                caller = caller_layer(reachable, endpoint, reason, message);
                if reachable {
                    let (layer, healthy) = daemon_probe(&base, &versions, stale);
                    daemon = layer;
                    daemon_healthy = healthy;
                    if reason == "ok" && healthy == Some(true) {
                        if let Some(id) = agent {
                            let (layer, diag) = fetch_worker(&base, &token, id, require, check);
                            worker = layer;
                            found = diag;
                        }
                    }
                }
            }
        }
    }

    let verdict = decide(caller_reason, daemon_healthy, stale, found);
    let service = service_layer();
    let base = crate::client::base_url().ok();
    let no_token_yet = crate::client::token_path().is_some_and(|path| std::fs::symlink_metadata(path).is_err());
    let next = match verdict.reason {
        "caller_cannot_reach_relay" => service_that_does_not_answer(&service, base.as_ref()),
        "caller_token_unavailable" if !no_token_yet => caller["message"].as_str().map(|problem| format!("{problem}.")),
        "caller_token_unavailable" if caller["reachable"] == false => service_that_does_not_answer(&service, base.as_ref())
            .or(Some("Start Relay with `agent-relay serve`, or as a service with `agent-relay install`. The first start creates the token file.".into())),
        "worker_unknown_agent" => worker["message"].as_str().map(str::to_owned),
        _ => None,
    };
    let next = next.unwrap_or(verdict.next.into());
    let ok = verdict.reason == "ok";
    json!({"ok":ok,"diagnosis":{"ok":ok,"reason":verdict.reason,"nextAction":next,"ownerInputRequired":verdict.owner,"retrySafe":verdict.retry},"layers":{"caller":caller,"daemon":daemon,"worker":worker,"service":service}})
}

fn show(value: &Value) -> String {
    match value { Value::Null => "null".into(), Value::Bool(b) => b.to_string(), Value::String(s) => s.clone(), other => other.to_string() }
}

fn overview(caller: &Value, daemon: &Value, service: &Value) -> Vec<String> {
    use crate::install::{describe, moment};
    let endpoint = show(&caller["endpoint"]);
    let since = daemon["startedAt"].as_str().and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok());
    let mut lines = vec![match daemon["revision"].is_object() {
        true => format!("Relay {} runs on {endpoint}{}.", describe(&daemon["revision"]), since.map_or(String::new(), |at| format!(" since {}", moment(at.timestamp())))),
        false => format!("No relay answers on {endpoint}."),
    }];
    let rollback = &service["rollback"];
    lines.push(match (rollback.is_object(), service["definition"].is_null()) {
        (true, _) => format!("`agent-relay rollback` brings back {}, replaced on {}.", describe(&rollback["revision"]), moment(rollback["replacedAt"].as_i64().unwrap_or_default())),
        (false, true) => "No relay service is installed, so there is no version to go back to.".into(),
        (false, false) => "No earlier version is kept, so `agent-relay rollback` has nothing to go back to.".into(),
    });
    lines.extend(service["problem"].as_str().map(|problem| format!("Problem: {problem}")));
    lines.extend(service["state"].as_str().map(|state| format!("State: {state}")));
    lines.extend(service["log"].as_str().map(|log| format!("Log: {log}")));
    lines
}

/// Human-readable lines for the CLI, built only from report values.
pub(crate) fn render(report: &Value) -> String {
    let layers = &report["layers"];
    let (caller, daemon, worker) = (&layers["caller"], &layers["daemon"], &layers["worker"]);
    let mut lines = overview(caller, daemon, &layers["service"]);
    lines.extend([
        format!("caller: reachable={} endpoint={} reason={} ({})", show(&caller["reachable"]), show(&caller["endpoint"]), show(&caller["reason"]), show(&caller["message"])),
        format!("daemon: reachable={} healthy={} revision={} installedVersion={} runningMcpVersion={} mcpRestartRequired={} reason={}", show(&daemon["reachable"]), show(&daemon["healthy"]), show(&daemon["revision"]), show(&daemon["installedVersion"]), show(&daemon["runningMcpVersion"]), show(&daemon["mcpRestartRequired"]), show(&daemon["reason"])),
    ]);
    if worker.is_object() {
        let (r, c) = (&worker["readiness"], &worker["capabilities"]);
        lines.push(format!("worker: agentId={} readiness={}/{} authentication={} readOnly={} resume={} steer={} teamMessaging={} required={}", show(&worker["agentId"]), show(&r["status"]), show(&r["reason"]), show(&r["authentication"]), show(&c["readOnly"]), show(&c["resume"]), show(&c["steer"]), show(&c["teamMessaging"]), show(&worker["required"])));
    } else {
        lines.push("worker: not checked".into());
    }
    let d = &report["diagnosis"];
    lines.push(format!("diagnosis: reason={} ownerInputRequired={} retrySafe={}", show(&d["reason"]), show(&d["ownerInputRequired"]), show(&d["retrySafe"])));
    lines.push(format!("next: {}", show(&d["nextAction"])));
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    fn readiness(status: &str, reason: &str, auth: &str) -> Value { json!({"status":status,"reason":reason,"authentication":auth}) }
    fn flags(found: &Option<Diag>) -> Option<(&'static str, bool, bool)> { found.map(|d| (d.reason, d.owner, d.retry)) }

    #[test]
    fn worker_mapping_covers_each_reason_priority_and_flags() {
        use std::io::ErrorKind::*;
        assert_eq!(classify_kinds(&[ConnectionRefused]), "connection_refused");
        assert_eq!(classify_kinds(&[Other, TimedOut]), "connection_timeout");
        assert_eq!(classify_kinds(&[InvalidData]), "transport_error");
        let pi = json!({"harness":"pi","provider":"fake-provider","model":null});
        let legacy = json!({"harness":null,"provider":null,"model":null});
        let caps = Caps { read_only: true, resume: false, steer: false, team: true };
        for (reason, want) in [("worker_command_unavailable", "worker_missing_executable"), ("invalid_worker_command", "worker_missing_executable"), ("worker_cwd_unavailable", "worker_invalid_cwd"), ("invalid_worker_cwd", "worker_invalid_cwd")] {
            assert_eq!(flags(&worker_diag(&readiness("unavailable", reason, "unknown"), &pi, caps, None)), Some((want, true, true)), "{reason}");
        }
        for (ready, want) in [
            (readiness("unavailable", "credentials_not_configured", "sign_in_required"), Some(("worker_sign_in_required", true, true))),
            (readiness("unavailable", "provider_not_found", "unknown"), Some(("worker_sign_in_required", true, true))),
            (readiness("busy", "relay_at_capacity", "unknown"), Some(("worker_busy", false, true))),
            (readiness("unknown", "last_execution_failed", "unknown"), Some(("worker_unavailable", true, true))),
            (readiness("unknown", "last_execution_timed_out", "unknown"), Some(("worker_unavailable", true, true))),
            (readiness("unknown", "last_execution_interrupted", "unknown"), Some(("worker_unavailable", true, true))),
            (readiness("unknown", "http_not_probed", "unknown"), Some(("worker_unknown", false, true))),
            (readiness("unknown", "auth_check_failed", "unknown"), Some(("worker_unknown", false, true))),
            (readiness("ready", "command_available", "unknown"), Some(("worker_auth_unknown", false, true))),
            (readiness("unavailable", "some_other_outage", "unknown"), Some(("worker_unavailable", true, true))),
        ] { assert_eq!(flags(&worker_diag(&ready, &pi, caps, None)), want, "{ready}"); }
        // Capability beats http_not_probed-unknown; a legacy echo ready is ok.
        let web = json!({"harness":"web","provider":"remote","model":null});
        assert_eq!(flags(&worker_diag(&readiness("unknown", "http_not_probed", "unknown"), &web, Caps::default(), Some("resume"))), Some(("worker_capability_unsupported", false, false)));
        assert_eq!(flags(&worker_diag(&readiness("ready", "command_available", "unknown"), &legacy, caps, None)), None);
        assert_eq!(flags(&worker_diag(&readiness("ready", "auth_ready", "ready"), &pi, caps, Some("readOnly"))), None);
        let sign_in = worker_diag(&readiness("unavailable", "credentials_not_configured", "sign_in_required"), &pi, caps, None).unwrap();
        assert!(sign_in.next.contains("pi auth login"), "{}", sign_in.next);
        let unknown_auth = worker_diag(&readiness("ready", "command_available", "unknown"), &pi, caps, None).unwrap();
        assert!(unknown_auth.next.contains("--check"), "{}", unknown_auth.next);
    }

    #[test]
    fn decide_orders_caller_daemon_worker_then_stale() {
        let worker = diag("worker_busy", "wait", false, true);
        assert_eq!(decide("invalid_url", None, false, None).reason, "caller_invalid_url");
        assert!(!decide("invalid_url", None, false, None).retry);
        assert_eq!(decide("token_unavailable", None, false, None).reason, "caller_token_unavailable");
        let auth = decide("auth_invalid", Some(true), false, None);
        assert_eq!((auth.reason, auth.owner, auth.retry), ("caller_auth_invalid", true, true));
        assert_eq!(decide("connection_refused", None, true, Some(worker)).reason, "caller_cannot_reach_relay");
        assert_eq!(decide("http_error", Some(true), false, None).reason, "relay_unhealthy");
        assert_eq!(decide("ok", Some(false), false, None).reason, "relay_unhealthy");
        assert_eq!(decide("ok", Some(true), true, Some(worker)).reason, "worker_busy");
        assert_eq!(decide("ok", Some(true), true, None).reason, "mcp_stale");
        assert_eq!(decide("ok", Some(true), false, None).reason, "ok");
    }

    #[test]
    fn a_silent_service_names_rollback_only_when_a_version_is_kept() {
        let base = url::Url::parse("http://127.0.0.1:43999").unwrap();
        let mut service = json!({"definition":"relay.plist","port":43999,"log":"/nonexistent/relay.log","rollback":null});
        let without = service_that_does_not_answer(&service, Some(&base)).unwrap();
        assert!(without.contains("`agent-relay install`") && !without.contains("rollback"), "{without}");
        service["rollback"] = json!({"revision":{"version":"0.4.0"},"replacedAt":1});
        assert!(service_that_does_not_answer(&service, Some(&base)).unwrap().contains("`agent-relay rollback`"));
    }

    #[test]
    fn layers_take_capabilities_from_effective_and_never_copy_secrets() {
        let effective = json!({"policy":{"readOnly":"supported"},"sessions":{"resume":true,"steer":false},"communication":{"teamMessaging":true}});
        assert_eq!(caps_of(&effective), Caps { read_only: true, resume: true, steer: false, team: true });
        assert_eq!(caps_of(&json!({})), Caps::default());
        let detail = json!({"identity":{"harness":"pi","provider":"fake","model":"m"},"command":"planted-command-secret","args":["planted-arg-secret"],"env":{"TOKEN":"planted-env-secret"},"url":"http://127.0.0.1/?key=planted-url-secret","effective":effective});
        let layer = worker_layer("pi", readiness("ready", "command_available", "unknown"), identity_of(&detail), caps_of(&detail["effective"]), Some("resume"));
        for secret in ["planted-command-secret", "planted-arg-secret", "planted-env-secret", "planted-url-secret"] {
            assert!(!layer.to_string().contains(secret), "{secret}");
        }
        assert_eq!(layer["identity"], json!({"harness":"pi","provider":"fake","model":"m"}));
        assert_eq!(layer["required"], "resume");
        assert_eq!(null_worker("nope", None)["readiness"], Value::Null);
    }
}
