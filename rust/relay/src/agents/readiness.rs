//! Recent-evidence readiness. Readiness is never probed in the background and
//! never grants permission; it only reports what was last observed, and only
//! until that observation expires. No command, args, env, url or credential
//! ever appears in a readiness object.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, io::Read, process::{Command, Stdio}, sync::Mutex, time::{Duration, Instant}};

pub(crate) const HTTP_IN_FLIGHT_LIMIT: usize = 32;
const AUTH_OUTPUT_LIMIT: usize = 8192;
const AUTH_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn fmt_ms(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)).unwrap_or_else(|| "1970-01-01T00:00:00.000Z".into())
}
fn parse_ms(value: &Value) -> Option<i64> {
    value.as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.timestamp_millis())
}
pub(crate) fn ttl_from_env() -> i64 {
    match std::env::var("AGENT_RELAY_READINESS_TTL_MS").ok().and_then(|s| s.trim().parse::<i64>().ok()) {
        Some(n) if n >= 0 => n.min(300_000),
        _ => 30_000,
    }
}
fn object(status: &str, reason: &str, source: &str, observed: Option<i64>, expires: Option<i64>, auth: &str, message: &str) -> Value {
    json!({"status":status,"reason":reason,"source":source,"observedAt":observed.map(fmt_ms),"expiresAt":expires.map(fmt_ms),"authentication":auth,"message":message})
}
fn observed_object(status: &str, reason: &str, source: &str, observed: i64, ttl_ms: i64, auth: &str, message: &str) -> Value {
    object(status, reason, source, Some(observed), Some(observed.saturating_add(ttl_ms)), auth, message)
}
fn safe_code(s: &str, hyphen: bool) -> bool {
    !s.is_empty() && s.len() <= 64 && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || (hyphen && b == b'-'))
}

/// Local launchability translated to readiness. Presence of an executable
/// says nothing about authentication, so it stays `unknown`.
pub(crate) fn local_check(agent: &Value, now_ms: i64, ttl_ms: i64) -> Value {
    let launch = crate::tasks::engine::launchability(agent);
    match launch["status"].as_str() {
        Some("launchable") => observed_object("ready", "command_available", "local_check", now_ms, ttl_ms, "unknown", "Command is executable in its effective cwd."),
        Some("unverified") => object("unknown", "http_not_probed", "configuration", None, None, "unknown", "HTTP agent has not been probed."),
        _ => {
            let reason = launch["reason"].as_str().filter(|r| safe_code(r, false)).unwrap_or("worker_command_unavailable");
            let message = launch["message"].as_str().unwrap_or("Worker command is unavailable.");
            observed_object("unavailable", reason, "local_check", now_ms, ttl_ms, "unknown", message)
        }
    }
}

/// Pure capacity mapping: relay-wide saturation first, then HTTP in-flight.
pub(crate) fn capacity_readiness(agent: &Value, active: usize, max_active: usize, http_in_flight: usize, now_ms: i64, ttl_ms: i64) -> Option<Value> {
    if max_active > 0 && active >= max_active {
        Some(observed_object("busy", "relay_at_capacity", "engine", now_ms, ttl_ms, "unknown", "Relay is at capacity."))
    } else if agent["type"] == "http" && http_in_flight >= HTTP_IN_FLIGHT_LIMIT {
        Some(observed_object("busy", "http_capacity_reached", "engine", now_ms, ttl_ms, "unknown", "HTTP adapter is at capacity."))
    } else {
        None
    }
}

#[derive(Clone)]
struct Evidence {
    fingerprint: String,
    expires_ms: Option<i64>,
    readiness: Value,
}
pub(crate) struct Readiness {
    pub(crate) ttl_ms: i64,
    cache: Mutex<HashMap<String, Evidence>>,
}
impl Readiness {
    pub(crate) fn from_env() -> Self {
        Self::new(ttl_from_env())
    }
    pub(crate) fn new(ttl_ms: i64) -> Self {
        Self { ttl_ms: ttl_ms.max(0), cache: Mutex::new(HashMap::new()) }
    }
    pub(crate) fn clear(&self) { self.cache.lock().unwrap_or_else(|e| e.into_inner()).clear(); }
    /// Fingerprint of the launch-relevant config. A changed config must never
    /// reuse evidence gathered for the old one.
    pub(crate) fn fingerprint(agent: &Value) -> String {
        let mut picked = serde_json::Map::new();
        for key in ["type", "command", "args", "cwd", "env", "url", "harness", "provider", "model", "allowedRoots", "readOnly", "sessionResume", "communication"] {
            if let Some(v) = agent.get(key) {
                picked.insert(key.to_owned(), v.clone());
            }
        }
        let mut hasher = Sha256::new();
        hasher.update(serde_json::to_string(&Value::Object(picked)).unwrap_or_default().as_bytes());
        hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }
    fn store(&self, agent: &Value, readiness: Value, expires_ms: Option<i64>) {
        let id = agent["id"].as_str().unwrap_or("").to_owned();
        let evidence = Evidence { fingerprint: Self::fingerprint(agent), expires_ms, readiness };
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).insert(id, evidence);
    }
    pub(crate) fn current(&self, agent: &Value, now_ms: i64, active: usize, max_active: usize, http_in_flight: usize) -> Value {
        if let Some(busy) = capacity_readiness(agent, active, max_active, http_in_flight, now_ms, self.ttl_ms) {
            return busy;
        }
        let id = agent["id"].as_str().unwrap_or("");
        let fingerprint = Self::fingerprint(agent);
        {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ev) = cache.get(id) {
                if ev.fingerprint == fingerprint && ev.expires_ms.is_none_or(|e| now_ms < e) {
                    return ev.readiness.clone();
                }
            }
            cache.remove(id);
        }
        let local = local_check(agent, now_ms, self.ttl_ms);
        let expires = local.get("expiresAt").and_then(parse_ms);
        self.store(agent, local.clone(), expires);
        local
    }
    /// Record a finished execution under the agent snapshot that ran it.
    /// `cancelled` (and non-terminal statuses) never overwrite evidence.
    pub(crate) fn record_execution(&self, agent: &Value, status: &str, finished_ms: i64) {
        let (state, reason, message) = match status {
            "completed" => ("ready", "last_execution_completed", "Last execution completed."),
            "failed" => ("unknown", "last_execution_failed", "Last execution failed."),
            "timed_out" => ("unknown", "last_execution_timed_out", "Last execution timed out."),
            "interrupted" => ("unknown", "last_execution_interrupted", "Last execution was interrupted."),
            _ => return,
        };
        let expires = finished_ms.saturating_add(self.ttl_ms);
        self.store(agent, observed_object(state, reason, "execution", finished_ms, self.ttl_ms, "unknown", message), Some(expires));
    }
    pub(crate) fn record_evidence(&self, agent: &Value, readiness: Value) {
        let expires = readiness.get("expiresAt").and_then(parse_ms);
        self.store(agent, readiness, expires);
    }
}

fn parse_auth(stdout: &[u8], exit: Option<i32>, timed_out: bool, now_ms: i64, ttl_ms: i64) -> Value {
    let unknown = |reason: &str, message: &str| observed_object("unknown", reason, "auth_check", now_ms, ttl_ms, "unknown", message);
    if timed_out {
        return unknown("auth_check_failed", "Authentication check timed out.");
    }
    let Some(code) = exit else { return unknown("auth_check_failed", "Authentication check did not run.") };
    if code == 2 {
        return unknown("auth_check_invalid", "Authentication check returned an invalid result.");
    }
    if code != 0 && code != 1 {
        return unknown("auth_check_failed", "Authentication check failed.");
    }
    if stdout.len() > AUTH_OUTPUT_LIMIT {
        return unknown("auth_check_invalid", "Authentication check returned an invalid result.");
    }
    let Ok(parsed) = serde_json::from_slice::<Value>(stdout) else {
        return unknown("auth_check_invalid", "Authentication check returned an invalid result.");
    };
    if !parsed.is_object() {
        return unknown("auth_check_invalid", "Authentication check returned an invalid result.");
    }
    match (parsed["status"].as_str(), code) {
        (Some("ready"), 0) => {
            let mut out = observed_object("ready", "auth_ready", "auth_check", now_ms, ttl_ms, "ready", "Provider authentication is ready.");
            if let Some(kind) = parsed["authType"].as_str().filter(|s| safe_code(s, true)) {
                out["authenticationType"] = json!(kind);
            }
            out
        }
        (Some("not_ready"), 1) => {
            let reason = parsed["reason"].as_str().filter(|r| safe_code(r, false)).unwrap_or("credentials_not_configured");
            observed_object("unavailable", reason, "auth_check", now_ms, ttl_ms, "sign_in_required", "Provider authentication requires sign-in.")
        }
        _ => unknown("auth_check_invalid", "Authentication check returned an invalid result."),
    }
}

fn trimmed<'a>(agent: &'a Value, key: &str) -> &'a str {
    agent.get(key).and_then(Value::as_str).map(str::trim).unwrap_or("")
}

/// The documented non-inference Pi check: `auth check --json --no-refresh`,
/// bounded to two seconds, minimal env like the stdio adapter, run-mode
/// agent args deliberately omitted, and raw output never returned.
pub(crate) fn run_pi_auth_check(agent: &Value, ttl_ms: i64) -> Value {
    let command = trimmed(agent, "command");
    let (provider, model) = (trimmed(agent, "provider").to_owned(), trimmed(agent, "model").to_owned());
    if command.is_empty() || provider.is_empty() || model.is_empty() {
        return parse_auth(b"", None, false, now_ms(), ttl_ms);
    }
    let mut cmd = Command::new(command);
    cmd.args(["auth", "check", "--provider", &provider, "--model", &model, "--json", "--no-refresh"]);
    cmd.env_clear();
    for name in ["PATH", "HOME", "TMPDIR"] {
        if let Some(v) = std::env::var_os(name) {
            cmd.env(name, v);
        }
    }
    if let Some(env) = agent["env"].as_object() {
        for (k, v) in env {
            if let Some(s) = v.as_str() {
                if !k.starts_with("AGENT_RELAY_") && !k.starts_with("A2A_RELAY_") {
                    cmd.env(k, s);
                }
            }
        }
    }
    if let Some(cwd) = agent["cwd"].as_str() {
        cmd.current_dir(cwd);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let run = |mut cmd: Command| -> (Option<i32>, Vec<u8>, bool, bool) {
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(_) => return (None, Vec::new(), false, true),
        };
        let mut pipe = child.stdout.take().expect("piped stdout");
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.by_ref().take((AUTH_OUTPUT_LIMIT + 1) as u64).read_to_end(&mut bytes);
            bytes
        });
        let deadline = Instant::now() + AUTH_TIMEOUT;
        let mut timed_out = false;
        let status = loop {
            if let Ok(Some(s)) = child.try_wait() {
                break Some(s);
            }
            if Instant::now() >= deadline {
                timed_out = true;
                #[cfg(unix)]
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        #[cfg(unix)]
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        let until = Instant::now() + Duration::from_millis(250);
        while !reader.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let bytes = if reader.is_finished() { reader.join().unwrap_or_default() } else { Vec::new() };
        (status.and_then(|s| s.code()), bytes, timed_out, false)
    };
    let (code, bytes, timed_out, spawn_failed) = run(cmd);
    if spawn_failed {
        return parse_auth(b"", None, false, now_ms(), ttl_ms);
    }
    parse_auth(&bytes, code, timed_out, now_ms(), ttl_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    const T: i64 = 1_700_000_000_000;
    fn command_agent(command: &str, cwd: &str) -> Value {
        json!({"id":"a","type":"command","command":command,"cwd":cwd})
    }
    #[test]
    fn local_checks_report_missing_invalid_http_and_present() {
        let missing = local_check(&command_agent("/definitely/missing-relay-bin", "/"), T, 30_000);
        assert_eq!(missing, json!({"status":"unavailable","reason":"worker_command_unavailable","source":"local_check","observedAt":"2023-11-14T22:13:20.000Z","expiresAt":"2023-11-14T22:13:50.000Z","authentication":"unknown","message":"Worker command is not executable in its effective cwd and PATH."}));
        let bad_cwd = local_check(&command_agent("/bin/echo", "/definitely/missing-relay-dir"), T, 30_000);
        assert_eq!((bad_cwd["status"].as_str().unwrap(), bad_cwd["reason"].as_str().unwrap()), ("unavailable", "worker_cwd_unavailable"));
        let empty = local_check(&command_agent("", "/"), T, 30_000);
        assert_eq!(empty["reason"], "invalid_worker_command");
        let ready = local_check(&command_agent("/bin/echo", "/"), T, 30_000);
        assert_eq!((ready["status"].as_str().unwrap(), ready["reason"].as_str().unwrap(), ready["authentication"].as_str().unwrap()), ("ready", "command_available", "unknown"));
        let http = local_check(&json!({"id":"w","type":"http","url":"http://127.0.0.1:9/"}), T, 30_000);
        assert_eq!(http, json!({"status":"unknown","reason":"http_not_probed","source":"configuration","observedAt":null,"expiresAt":null,"authentication":"unknown","message":"HTTP agent has not been probed."}));
    }
    #[test]
    fn expired_evidence_recomputes_and_execution_recovers() {
        let agent = command_agent("/bin/echo", "/");
        let cache = Readiness::new(30_000);
        cache.record_execution(&agent, "failed", T);
        let failed = cache.current(&agent, T, 0, 4, 0);
        assert_eq!((failed["reason"].as_str().unwrap(), failed["source"].as_str().unwrap(), failed["observedAt"].as_str().unwrap()), ("last_execution_failed", "execution", "2023-11-14T22:13:20.000Z"));
        cache.record_execution(&agent, "cancelled", T + 1_000);
        assert_eq!(cache.current(&agent, T + 1_000, 0, 4, 0)["reason"], "last_execution_failed");
        cache.record_execution(&agent, "completed", T + 2_000);
        assert_eq!(cache.current(&agent, T + 2_000, 0, 4, 0)["reason"], "last_execution_completed");
        let stale = cache.current(&agent, T + 2_000 + 30_000, 0, 4, 0);
        assert_eq!((stale["reason"].as_str().unwrap(), stale["source"].as_str().unwrap(), stale["observedAt"].as_str().unwrap()), ("command_available", "local_check", "2023-11-14T22:13:52.000Z"));
        cache.record_execution(&agent, "timed_out", T + 40_000);
        assert_eq!(cache.current(&agent, T + 40_000, 0, 4, 0)["reason"], "last_execution_timed_out");
        cache.record_execution(&agent, "interrupted", T + 41_000);
        assert_eq!(cache.current(&agent, T + 41_000, 0, 4, 0)["reason"], "last_execution_interrupted");
    }
    #[test]
    fn fingerprint_change_and_clear_invalidate_evidence() {
        let agent = command_agent("/bin/echo", "/");
        let mut changed = agent.clone();
        changed["command"] = json!("/bin/cat");
        assert_ne!(Readiness::fingerprint(&agent), Readiness::fingerprint(&changed));
        let mut env_changed = agent.clone();
        env_changed["env"] = json!({"K": "v"});
        assert_ne!(Readiness::fingerprint(&agent), Readiness::fingerprint(&env_changed));
        let cache = Readiness::new(30_000);
        cache.record_execution(&agent, "failed", T);
        assert_eq!(cache.current(&changed, T, 0, 4, 0)["reason"], "command_available");
        cache.record_execution(&agent, "failed", T);
        cache.clear();
        assert_eq!(cache.current(&agent, T, 0, 4, 0)["reason"], "command_available");
    }
    #[test]
    fn capacity_mapping_is_relay_first_then_http() {
        let cmd = command_agent("/bin/echo", "/");
        let http = json!({"id":"w","type":"http","url":"http://127.0.0.1:9/"});
        assert_eq!(capacity_readiness(&cmd, 4, 4, 0, T, 30_000).unwrap(), json!({"status":"busy","reason":"relay_at_capacity","source":"engine","observedAt":"2023-11-14T22:13:20.000Z","expiresAt":"2023-11-14T22:13:50.000Z","authentication":"unknown","message":"Relay is at capacity."}));
        assert_eq!(capacity_readiness(&http, 0, 4, 32, T, 30_000).unwrap()["reason"], "http_capacity_reached");
        assert!(capacity_readiness(&cmd, 0, 4, 32, T, 30_000).is_none());
        assert!(capacity_readiness(&http, 0, 4, 31, T, 30_000).is_none());
    }
    #[test]
    fn auth_parse_maps_ready_not_ready_invalid_and_garbage() {
        let ready = parse_auth(br#"{"status":"ready","provider":"p","authType":"api-key"}"#, Some(0), false, T, 30_000);
        assert_eq!(ready, json!({"status":"ready","reason":"auth_ready","source":"auth_check","observedAt":"2023-11-14T22:13:20.000Z","expiresAt":"2023-11-14T22:13:50.000Z","authentication":"ready","authenticationType":"api-key","message":"Provider authentication is ready."}));
        let not_ready = parse_auth(br#"{"status":"not_ready","provider":"p","reason":"provider_not_found"}"#, Some(1), false, T, 30_000);
        assert_eq!((not_ready["status"].as_str().unwrap(), not_ready["reason"].as_str().unwrap(), not_ready["authentication"].as_str().unwrap()), ("unavailable", "provider_not_found", "sign_in_required"));
        let defaulted = parse_auth(br#"{"status":"not_ready","provider":"p"}"#, Some(1), false, T, 30_000);
        assert_eq!(defaulted["reason"], "credentials_not_configured");
        let unsafe_reason = parse_auth(br#"{"status":"not_ready","reason":"Leaky Secret Value"}"#, Some(1), false, T, 30_000);
        assert_eq!(unsafe_reason["reason"], "credentials_not_configured");
        assert_eq!(parse_auth(br#"{"status":"invalid","provider":"p","reason":"invalid_state"}"#, Some(2), false, T, 30_000)["reason"], "auth_check_invalid");
        assert_eq!(parse_auth(b"garbage", Some(0), false, T, 30_000)["reason"], "auth_check_invalid");
        assert_eq!(parse_auth(b"", None, true, T, 30_000)["reason"], "auth_check_failed");
        assert_eq!(parse_auth(b"", Some(3), false, T, 30_000)["reason"], "auth_check_failed");
    }
}
