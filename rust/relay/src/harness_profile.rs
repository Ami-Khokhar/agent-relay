//! Explicit registered harness launch profiles (#993).
//!
//! Requests name only `agentId` and an authorized `cwd`; launch command and
//! arguments come only from this table or the existing registry path. The
//! OpenCode profile is the verified `opencode acp` stdio launch from #987.
use crate::acp_client::{AcpInitialization, AcpTurnError, AcpTurnOutcome, CapabilityState};
use serde_json::{json, Value};
use std::ffi::{OsStr, OsString};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const OPENCODE_HARNESS: &str = "opencode";
pub const AUTH_REQUIRED_NEXT_ACTION: &str = "Run `opencode auth login` in a terminal; OpenCode owns provider credentials and Relay never copies them.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessProfile {
    pub harness: &'static str,
    pub command: &'static str,
    pub args: &'static [&'static str],
}

pub const OPENCODE_ACP: HarnessProfile = HarnessProfile {
    harness: OPENCODE_HARNESS,
    command: "opencode",
    args: &["acp"],
};

/// The registered harness profile for a configured local agent, if any.
pub fn for_agent(agent: &Value) -> Option<&'static HarnessProfile> {
    let harness = agent.get("harness").and_then(Value::as_str)?.trim();
    harness.eq_ignore_ascii_case(OPENCODE_HARNESS).then_some(&OPENCODE_ACP)
}

/// Find a profile executable on the child's own sanitized `PATH`. Missing or
/// non-executable entries resolve to `None` before any process is spawned.
pub fn resolve_executable(profile: &HarnessProfile, env: &[(OsString, OsString)]) -> Option<PathBuf> {
    let path = env.iter().find(|(key, _)| key == OsStr::new("PATH")).map(|(_, value)| value.clone())?;
    for directory in std::env::split_paths(&path) {
        if directory.as_os_str().is_empty() { continue; }
        let candidate = directory.join(profile.command);
        let executable = std::fs::metadata(&candidate)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
        if executable { return Some(std::fs::canonicalize(&candidate).unwrap_or(candidate)); }
    }
    None
}

/// Build the profile child command. Environment stays the caller's sanitized
/// inherited account environment; only the profile's own args are added.
pub fn command(profile: &HarnessProfile, executable: &Path, cwd: &Path, env: &[(OsString, OsString)]) -> Command {
    let mut command = Command::new(executable);
    command.args(profile.args).current_dir(cwd).env_clear();
    for (key, value) in env { command.env(key, value); }
    command
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatUnavailable {
    pub reason: &'static str,
    pub capability: &'static str,
}

/// Chat is offered only after initialization and only when the harness
/// advertises the required session capability. Unknown never counts as true.
pub fn chat_availability(initialization: &AcpInitialization) -> Result<(), ChatUnavailable> {
    if initialization.capabilities.load_session == CapabilityState::Advertised { return Ok(()); }
    Err(ChatUnavailable { reason: "missing_capability", capability: "loadSession" })
}

pub fn chat_available(profile: &HarnessProfile) -> Value {
    json!({"available": true, "harness": profile.harness})
}

pub fn authentication_required(profile: &HarnessProfile) -> Value {
    json!({
        "ok": false, "error": "authentication_required", "nextAction": AUTH_REQUIRED_NEXT_ACTION,
        "chat": {"available": false, "reason": "authentication_required", "harness": profile.harness, "nextAction": AUTH_REQUIRED_NEXT_ACTION},
    })
}

pub fn turn_error_status(profile: &HarnessProfile, error: &AcpTurnError) -> Option<Value> {
    matches!(error, AcpTurnError::AuthenticationRequired).then(|| authentication_required(profile))
}

pub fn turn_outcome_status(profile: &HarnessProfile, outcome: &AcpTurnOutcome) -> Option<Value> {
    matches!(outcome, AcpTurnOutcome::AuthenticationRequired { .. }).then(|| authentication_required(profile))
}

fn status(error: &str, chat: Value) -> Value {
    json!({"ok": false, "error": error, "chat": chat})
}

pub fn missing_executable(profile: &HarnessProfile) -> Value {
    status("missing_executable", json!({
        "available": false, "reason": "missing_executable", "harness": profile.harness,
        "nextAction": "Install opencode or add its executable to PATH.",
    }))
}

pub fn initialize_unavailable(profile: &HarnessProfile, error: &crate::acp_client::AcpInitializeError) -> Value {
    use crate::acp_client::AcpInitializeError;
    let (error_code, reason) = match error {
        AcpInitializeError::UnsupportedProtocolVersion { .. } => ("unsupported", "unsupported_protocol_version"),
        AcpInitializeError::Timeout { .. } => ("capability_unavailable", "initialize_timeout"),
        AcpInitializeError::Protocol(_) => ("capability_unavailable", "initialize_failed"),
    };
    status(error_code, json!({"available": false, "reason": reason, "harness": profile.harness}))
}

pub fn capability_unavailable(profile: &HarnessProfile, unavailable: &ChatUnavailable) -> Value {
    status("unsupported", json!({
        "available": false, "reason": unavailable.reason, "capability": unavailable.capability, "harness": profile.harness,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp_client::{AcpPromptTurn, AcpSession, AcpTurnEvent, AcpTurnOutcome, AcpTurnPoll, SUPPORTED_PROTOCOL_VERSION};
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/acp_fixture.sh");
    const OWNER: &str = "owner-token-993";
    const T5: Duration = Duration::from_secs(5);
    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            let n = NEXT.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!("relay-opencode-{}-{}-{label}", std::process::id(), n));
            fs::create_dir_all(&path).unwrap();
            Self(fs::canonicalize(&path).unwrap())
        }
        fn dir(&self) -> &Path { &self.0 }
    }
    impl Drop for TempDir {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    fn shim(dir: &Path, mode: &str) -> (PathBuf, PathBuf, PathBuf) {
        let bin = dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let pidfile = dir.join("fixture.pid");
        let args = dir.join("opencode.args");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\nexec /bin/sh '{}' '{}' '{}' \"$@\"\n",
            args.display(), FIXTURE, pidfile.display(), mode
        );
        let exe = bin.join("opencode");
        fs::write(&exe, script).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        (bin, pidfile, args)
    }

    fn env_with_path(bin: &Path) -> Vec<OsString> {
        let inherited = std::env::var_os("PATH").unwrap_or_else(|| OsString::from("/usr/bin:/bin"));
        let mut path = OsString::from(bin.as_os_str());
        path.push(":");
        path.push(inherited);
        vec![OsString::from("PATH"), path]
    }

    fn env_pairs(pairs: &[OsString]) -> Vec<(OsString, OsString)> {
        [("PATH", &pairs[1]), ("HOME", &OsString::from("/tmp/disposable-home")), ("XDG_CONFIG_HOME", &OsString::from("/tmp/disposable-xdg"))]
            .into_iter()
            .map(|(k, v)| (OsString::from(k), v.clone()))
            .collect()
    }

    fn mode_command(dir: &Path, mode: &str) -> (PathBuf, PathBuf, AcpSession) {
        let (bin, pidfile, args) = shim(dir, mode);
        let env = env_pairs(&env_with_path(&bin));
        let exe = resolve_executable(&OPENCODE_ACP, &env).expect("shim opencode");
        let mut command = command(&OPENCODE_ACP, &exe, dir, &env);
        let session = AcpSession::start(&mut command, T5).unwrap();
        (pidfile, args, session)
    }

    fn alive(pid: u32) -> bool {
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) }
    }
    fn assert_gone(pidfile: &Path) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(pid) = fs::read_to_string(pidfile).ok().and_then(|t| t.trim().parse::<u32>().ok()) {
                if !alive(pid) { return; }
                assert!(Instant::now() < deadline, "fixture child {pid} still running");
            } else {
                assert!(Instant::now() < deadline, "fixture did not write {}", pidfile.display());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    fn init_count(pidfile: &Path) -> usize {
        fs::read_to_string(pidfile.with_extension("pid.initializes")).unwrap_or_default().lines().count()
    }
    fn args_lines(path: &Path) -> Vec<String> {
        fs::read_to_string(path).unwrap_or_default().lines().map(str::to_owned).collect()
    }
    fn drive(turn: &mut AcpPromptTurn<'_>, secs: u64) -> (Vec<AcpTurnEvent>, AcpTurnOutcome) {
        let deadline = Instant::now() + Duration::from_secs(secs);
        let mut events = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match turn.next(remaining).unwrap() {
                AcpTurnPoll::Event(event) => events.push(event),
                AcpTurnPoll::Finished(outcome) => return (events, outcome),
            }
        }
    }

    #[test]
    fn opencode_profile_is_explicit_and_resolves_only_executable_opencode_acp() {
        let agent = json!({"id":"oc","harness":" opencode ","command":"opencode","args":["run","--model","x/y"]});
        let profile = for_agent(&agent).unwrap();
        assert_eq!(profile, &OPENCODE_ACP);
        assert_eq!((profile.command, profile.args), ("opencode", &["acp"][..]));
        assert!(for_agent(&json!({"harness":"pi"})).is_none());
        let dir = TempDir::new("resolve");
        let missing = env_pairs(&[OsString::from("PATH"), OsString::from(dir.dir().join("empty"))]);
        assert!(resolve_executable(profile, &missing).is_none());
        let (bin, pidfile, args) = shim(dir.dir(), "advertised");
        let env = env_pairs(&env_with_path(&bin));
        let exe = resolve_executable(profile, &env).unwrap();
        assert_eq!(exe.file_name().and_then(|n| n.to_str()), Some("opencode"));
        let cmd = command(profile, &exe, dir.dir(), &env);
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), vec![OsStr::new("acp")]);
        let mut launch = command(profile, &exe, dir.dir(), &env);
        let session = AcpSession::start(&mut launch, T5).unwrap();
        assert_eq!(session.initialization().protocol_version, SUPPORTED_PROTOCOL_VERSION);
        assert!(chat_availability(session.initialization()).is_ok());
        assert_eq!(args_lines(&args), vec!["acp"]);
        let pid = session.pid();
        assert_eq!(fs::read_to_string(&pidfile).unwrap().trim(), pid.to_string());
        assert_eq!(init_count(&pidfile), 1);
        session.terminate_and_reap();
        assert_gone(&pidfile);
    }

    #[test]
    fn capability_gate_rejects_unknown_and_false_advertisement() {
        for mode in ["minimal", "falsecaps"] {
            let dir = TempDir::new(mode);
            let (pidfile, _args, session) = mode_command(dir.dir(), mode);
            let unavailable = chat_availability(session.initialization()).unwrap_err();
            assert_eq!(unavailable, ChatUnavailable { reason: "missing_capability", capability: "loadSession" }, "{mode}");
            assert_eq!(capability_unavailable(&OPENCODE_ACP, &unavailable)["error"], "unsupported");
            session.terminate_and_reap();
            assert_gone(&pidfile);
        }
    }

    #[test]
    fn opencode_fixture_streams_and_cancels_through_shared_client() {
        let dir = TempDir::new("stream");
        let (pidfile, args, session) = mode_command(dir.dir(), "valid");
        let pid = session.pid();
        let mut turn = session.start_turn(dir.dir(), "hello opencode", Some("oc-1"), T5, OWNER, "opencode").unwrap();
        let (events, outcome) = drive(&mut turn, 5);
        assert_eq!(events, vec![
            AcpTurnEvent::Text { text: format!("chunk-{pid}-a "), truncated: false },
            AcpTurnEvent::ToolStatus { tool_call_id: format!("tool-{pid}"), title: Some("read_file".into()), status: Some("pending".into()) },
            AcpTurnEvent::Text { text: format!("chunk-{pid}-b"), truncated: false },
            AcpTurnEvent::ToolStatus { tool_call_id: format!("tool-{pid}"), title: Some("read_file".into()), status: Some("completed".into()) },
        ]);
        let AcpTurnOutcome::Completed { stop_reason, .. } = outcome else { panic!("{outcome:?}") };
        assert_eq!(stop_reason, "end_turn");
        assert_eq!(args_lines(&args), vec!["acp"]);
        assert_eq!(init_count(&pidfile), 1);
        session.terminate_and_reap();
        assert_gone(&pidfile);

        let cancel_dir = TempDir::new("cancel");
        let (cancel_pid, _args, session) = mode_command(cancel_dir.dir(), "cancel_wait");
        let mut turn = session.start_turn(cancel_dir.dir(), "long", Some("oc-cancel"), T5, OWNER, "opencode").unwrap();
        assert_eq!(turn.next(T5).unwrap(), AcpTurnPoll::Event(AcpTurnEvent::Text { text: "partial".into(), truncated: false }));
        assert_eq!(turn.cancel().unwrap(), true);
        let (events, outcome) = drive(&mut turn, 5);
        assert!(events.is_empty());
        let AcpTurnOutcome::Cancelled { stop_reason, .. } = outcome else { panic!("{outcome:?}") };
        assert_eq!(stop_reason.as_deref(), Some("cancelled"));
        assert!(alive(session.pid()), "cancel killed the live child");
        assert_eq!(init_count(&cancel_pid), 1);
        let lines = fs::read_to_string(cancel_pid.with_extension("pid.requests")).unwrap();
        assert_eq!(lines.lines().filter(|l| l.contains("\"method\":\"session/cancel\"")).count(), 1);
        session.terminate_and_reap();
        assert_gone(&cancel_pid);
    }

    #[test]
    fn opencode_auth_required_errors_become_explicit_status_without_login() {
        for mode in ["auth_required_session_new", "auth_required_prompt_error", "auth_required_stop"] {
            let dir = TempDir::new(mode);
            let (pidfile, _args, session) = mode_command(dir.dir(), mode);
            let result = session.start_turn(dir.dir(), "hi", Some(mode), T5, OWNER, "opencode");
            let status = match result {
                Err(error) => turn_error_status(&OPENCODE_ACP, &error).expect("auth-required error status"),
                Ok(mut turn) => {
                    let (_, outcome) = drive(&mut turn, 5);
                    turn_outcome_status(&OPENCODE_ACP, &outcome).expect("auth-required outcome status")
                }
            };
            assert_eq!(status["ok"], false);
            assert_eq!(status["error"], "authentication_required");
            assert_eq!(status["chat"]["available"], false);
            assert_eq!(status["chat"]["reason"], "authentication_required");
            assert!(status["nextAction"].as_str().unwrap().contains("opencode auth login"), "{status}");
            assert_eq!(init_count(&pidfile), 1);
            let requests = fs::read_to_string(pidfile.with_extension("pid.requests")).unwrap_or_default();
            assert!(!requests.contains("login") && !requests.contains("authenticate"), "{requests}");
            session.terminate_and_reap();
            assert_gone(&pidfile);
        }
    }
}
