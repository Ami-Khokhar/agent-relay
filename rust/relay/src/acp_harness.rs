//! Explicit registered ACP harness profiles for new chat sessions (#996).
//!
//! Antigravity runs `agy acp --process-per-session` over stdio because that is
//! the process mode verified in `docs/acp/antigravity.md`. Login stays with
//! Antigravity: Relay never authenticates, stores or copies account credentials,
//! and one launch is one session with no automatic replacement process.
use crate::acp_client::{
    AcpInitializeError, AcpInitialization, AcpPermissionError, AcpPromptTurn, AcpSession,
    AcpStreamStats, AcpTurnError, AcpTurnEvent, AcpTurnOutcome, AcpTurnPoll,
};
use serde_json::Value;
use std::{
    ffi::{OsStr, OsString},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub const ANTIGRAVITY_SIGN_IN_GUIDANCE: &str = "sign in through Antigravity's own flow (for example `agy acp --login`); Relay stores no credentials and does not authenticate for you";

/// One code-registered launch mode. Callers select an id; requests never supply
/// commands, arguments or a shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessProfile {
    pub id: &'static str,
    pub harness: &'static str,
    pub command: &'static str,
    pub args: &'static [&'static str],
    pub auth_guidance: &'static str,
}

pub const ANTIGRAVITY: HarnessProfile = HarnessProfile {
    id: "antigravity", harness: "antigravity", command: "agy",
    args: &["acp", "--process-per-session"], auth_guidance: ANTIGRAVITY_SIGN_IN_GUIDANCE,
};

pub const PROFILES: &[HarnessProfile] = &[ANTIGRAVITY];

pub fn profile(id: &str) -> Option<&'static HarnessProfile> { PROFILES.iter().find(|p| p.id == id || p.harness == id) }

fn is_relay_var(key: &OsStr) -> bool { let key = key.to_string_lossy(); key.starts_with("AGENT_RELAY_") || key.starts_with("A2A_RELAY_") }

/// Child environment for one launch. Relay credential variables are always
/// stripped; production starts from the process environment and tests can
/// supply an isolated set of pairs instead of mutating the process.
#[derive(Debug, Clone, Default)]
pub struct LaunchEnv {
    pairs: Vec<(OsString, OsString)>,
}

impl LaunchEnv {
    pub fn from_pairs<I, K, V>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<OsString>,
        V: Into<OsString>,
    {
        let mut out: Vec<(OsString, OsString)> = Vec::new();
        for (key, value) in pairs {
            let (key, value) = (key.into(), value.into());
            if is_relay_var(&key) { continue; }
            out.retain(|(existing, _)| existing != &key);
            out.push((key, value));
        }
        Self { pairs: out }
    }

    pub fn from_process() -> Self { Self::from_pairs(std::env::vars_os()) }

    fn path(&self) -> Option<&OsStr> { self.pairs.iter().find(|(key, _)| key == OsStr::new("PATH")).map(|(_, value)| value.as_os_str()) }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatError {
    UnknownProfile(String),
    MissingExecutable { profile: &'static str, command: &'static str },
    InitializeFailed(String),
    AuthenticationRequired { guidance: &'static str },
    CapabilityUnsupported { profile: &'static str, required: &'static str },
    Turn(AcpTurnError),
}

impl ChatError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownProfile(_) => "unknown_profile",
            Self::MissingExecutable { .. } => "missing_executable",
            Self::InitializeFailed(_) => "initialize_failed",
            Self::AuthenticationRequired { .. } => "authentication_required",
            Self::CapabilityUnsupported { .. } => "capability_unsupported",
            Self::Turn(AcpTurnError::DuplicateSubmit { .. }) => "duplicate_submit",
            Self::Turn(AcpTurnError::SessionAlreadyUsed) => "session_already_used",
            Self::Turn(AcpTurnError::InvalidCwd) => "invalid_cwd",
            Self::Turn(AcpTurnError::AuthenticationRequired) => "authentication_required",
            Self::Turn(AcpTurnError::TimedOut { .. }) => "timed_out",
            Self::Turn(AcpTurnError::Io(_)) => "io_error",
            Self::Turn(AcpTurnError::Protocol(_)) => "protocol_error",
        }
    }
}
impl std::fmt::Display for ChatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownProfile(id) => write!(f, "unknown ACP harness profile: {id}"),
            Self::MissingExecutable { profile, command } => write!(f, "profile {profile} executable {command} is not available on PATH"),
            Self::InitializeFailed(reason) => write!(f, "ACP initialize failed: {reason}"),
            Self::AuthenticationRequired { guidance } => write!(f, "authentication required: {guidance}"),
            Self::CapabilityUnsupported { profile, required } => write!(f, "profile {profile} does not advertise required capability {required}"),
            Self::Turn(error) => write!(f, "ACP turn rejected: {error:?}"),
        }
    }
}

impl std::error::Error for ChatError {}
/// Required capability for the registered Antigravity chat profile. #988
/// observed `mcpCapabilities.http: true` on `agy 1.5.30`; unknown or false is
/// never trusted and does not offer chat.
pub fn capabilities_ready(profile: &HarnessProfile, initialization: &AcpInitialization) -> bool {
    match profile.id {
        "antigravity" => initialization.capabilities.mcp.http.is_advertised(),
        _ => false,
    }
}

fn resolve_executable(command: &str, path: Option<&OsStr>, cwd: &Path) -> Option<PathBuf> {
    if command.contains('/') { return None; }
    for dir in std::env::split_paths(path?) {
        if dir.as_os_str().is_empty() { continue; }
        let base = if dir.is_absolute() { dir } else { cwd.join(dir) };
        let candidate = base.join(command);
        let Ok(meta) = std::fs::metadata(&candidate) else { continue; };
        if meta.is_file() && meta.permissions().mode() & 0o111 != 0 { return Some(candidate); }
    }
    None
}

fn is_auth_required_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("-32000") && (lower.contains("authentication required") || lower.contains("auth_required"))
}
/// Launch exactly one child for a new chat session from the registered
/// profile, initialize once, and gate chat on the advertised capability. A
/// failed or insufficient initialized child is terminated before returning.
pub fn start_session(profile_id: &str, cwd: &Path, env: &LaunchEnv, timeout: Duration) -> Result<ChatSession, ChatError> {
    let profile = profile(profile_id).ok_or_else(|| ChatError::UnknownProfile(profile_id.to_owned()))?;
    let executable = resolve_executable(profile.command, env.path(), cwd).ok_or(ChatError::MissingExecutable {
        profile: profile.id, command: profile.command,
    })?;
    let mut command = Command::new(executable);
    command.args(profile.args).current_dir(cwd).env_clear();
    for (key, value) in &env.pairs { command.env(key, value); }
    let session = AcpSession::start(&mut command, timeout).map_err(|error| match error {
        AcpInitializeError::Protocol(message) if is_auth_required_message(&message) => ChatError::AuthenticationRequired { guidance: profile.auth_guidance },
        other => ChatError::InitializeFailed(other.to_string()),
    })?;
    if !capabilities_ready(profile, session.initialization()) {
        session.terminate_and_reap();
        return Err(ChatError::CapabilityUnsupported { profile: profile.id, required: "mcpCapabilities.http" });
    }
    Ok(ChatSession { profile, session })
}

#[derive(Debug)]
pub struct ChatSession {
    profile: &'static HarnessProfile,
    session: AcpSession,
}

impl ChatSession {
    pub fn profile(&self) -> &'static HarnessProfile { self.profile }
    pub fn pid(&self) -> u32 { self.session.pid() }
    pub fn initialization(&self) -> &AcpInitialization { self.session.initialization() }
    pub fn is_alive(&self) -> bool { self.session.is_alive() }
    pub fn terminate_and_reap(&self) -> i32 { self.session.terminate_and_reap() }

    pub fn permission_decisions(&self, owner_token: &str) -> Result<Vec<Value>, AcpPermissionError> {
        self.session.permission_decisions(owner_token)
    }

    pub fn answer_permission(&self, owner_token: &str, decision_id: &str, option_id: &str) -> Result<Value, AcpPermissionError> {
        self.session.answer_permission(owner_token, decision_id, option_id)
    }

    pub fn start_turn(&self, cwd: &Path, text: &str, idempotency_key: Option<&str>, timeout: Duration, owner_token: &str) -> Result<ChatTurn<'_>, ChatError> {
        let turn = self.session.start_turn(cwd, text, idempotency_key, timeout, owner_token, self.profile.id)
            .map_err(|error| match error {
                AcpTurnError::AuthenticationRequired => ChatError::AuthenticationRequired { guidance: self.profile.auth_guidance },
                other => ChatError::Turn(other),
            })?;
        Ok(ChatTurn { turn, guidance: self.profile.auth_guidance })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatOutcome {
    Completed { stop_reason: String, stats: AcpStreamStats },
    Cancelled { stop_reason: Option<String>, stats: AcpStreamStats },
    AuthenticationRequired { reason: String, guidance: &'static str, stats: AcpStreamStats },
    Failed { reason: String, stats: AcpStreamStats },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatPoll { Event(AcpTurnEvent), Finished(ChatOutcome) }

#[derive(Debug)]
pub struct ChatTurn<'a> {
    turn: AcpPromptTurn<'a>,
    guidance: &'static str,
}

fn map_outcome(outcome: AcpTurnOutcome, guidance: &'static str) -> ChatOutcome {
    match outcome {
        AcpTurnOutcome::Completed { stop_reason, stats } => ChatOutcome::Completed { stop_reason, stats },
        AcpTurnOutcome::Cancelled { stop_reason, stats } => ChatOutcome::Cancelled { stop_reason, stats },
        AcpTurnOutcome::AuthenticationRequired { reason, stats } => ChatOutcome::AuthenticationRequired { reason, guidance, stats },
        AcpTurnOutcome::Failed { reason, stats } => ChatOutcome::Failed { reason, stats },
    }
}

impl<'a> ChatTurn<'a> {
    pub fn session_id(&self) -> &str { self.turn.session_id() }
    pub fn turn_id(&self) -> &str { self.turn.turn_id() }

    pub fn next(&mut self, timeout: Duration) -> Result<ChatPoll, ChatError> {
        let guidance = self.guidance;
        self.turn.next(timeout).map(|poll| match poll {
            AcpTurnPoll::Event(event) => ChatPoll::Event(event),
            AcpTurnPoll::Finished(outcome) => ChatPoll::Finished(map_outcome(outcome, guidance)),
        }).map_err(ChatError::Turn)
    }

    pub fn finish(self, timeout: Duration) -> Result<ChatOutcome, ChatError> {
        let guidance = self.guidance;
        self.turn.finish(timeout).map(|outcome| map_outcome(outcome, guidance)).map_err(ChatError::Turn)
    }

    pub fn cancel(&mut self) -> Result<bool, ChatError> {
        self.turn.cancel().map_err(ChatError::Turn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp_client::CapabilityState;
    use std::fs;
    use std::time::{Duration, Instant};
    const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/acp_fixture.sh");
    const OWNER: &str = "owner-token-996";
    const T5: Duration = Duration::from_secs(5);
    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!("relay-acp-harness-{}-{label}-{}", std::process::id(), uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(fs::canonicalize(&path).unwrap())
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }
    struct Fixture {
        root: TempDir,
        bin: PathBuf,
        pidfile: PathBuf,
        argsfile: PathBuf,
        envfile: PathBuf,
        label: String,
        mode: String,
    }
    impl Fixture {
        fn new(label: &str, mode: &str) -> Self {
            let root = TempDir::new(label);
            let bin = root.0.join("bin");
            for dir in [&bin, &root.0.join("home"), &root.0.join("config"), &root.0.join("state")] {
                fs::create_dir_all(dir).unwrap();
            }
            let shim = bin.join("agy");
            let script = format!(
                "#!/bin/sh\nset -eu\nprintf '%s\\n' \"$*\" > \"$ACP_TEST_ARGS\"\nenv > \"$ACP_TEST_ENV\"\nexec /bin/sh '{}' \"$ACP_TEST_PIDFILE\" \"$ACP_TEST_MODE\"\n",
                FIXTURE
            );
            fs::write(&shim, script).unwrap();
            fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
            let pidfile = root.0.join(format!("{label}.pid"));
            let argsfile = root.0.join(format!("{label}.args"));
            let envfile = root.0.join(format!("{label}.env"));
            Self { root, bin, pidfile, argsfile, envfile, label: label.to_owned(), mode: mode.to_owned() }
        }
        fn path(&self, name: &str) -> PathBuf { self.root.0.join(name) }
        fn env(&self, extra: &[(&str, &str)]) -> LaunchEnv {
            let path = format!("{}:/usr/bin:/bin", self.bin.display());
            let mut pairs: Vec<(String, String)> = vec![
                ("PATH".into(), path),
                ("HOME".into(), self.path("home").display().to_string()),
                ("XDG_CONFIG_HOME".into(), self.path("config").display().to_string()),
                ("XDG_STATE_HOME".into(), self.path("state").display().to_string()),
                ("ACP_TEST_PIDFILE".into(), self.pidfile.display().to_string()),
                ("ACP_TEST_ARGS".into(), self.argsfile.display().to_string()),
                ("ACP_TEST_ENV".into(), self.envfile.display().to_string()),
                ("ACP_TEST_MODE".into(), self.mode.clone()),
                ("ACP_TEST_SESSION".into(), self.label.clone()),
                ("AGENT_RELAY_TOKEN".into(), "owner-secret-996".into()),
                ("A2A_RELAY_TOKEN_FILE".into(), "/tmp/owner-token-file-secret".into()),
                ("AGENT_RELAY_WORKER_TOKEN".into(), "worker-secret-996".into()),
            ];
            for (key, value) in extra { pairs.push(((*key).into(), (*value).into())); }
            LaunchEnv::from_pairs(pairs)
        }
        fn pid(&self) -> u32 {
            fs::read_to_string(&self.pidfile).unwrap().trim().parse().unwrap()
        }
        fn init_count(&self) -> usize {
            fs::read_to_string(self.pidfile.with_extension("pid.initializes")).unwrap_or_default().lines().count()
        }
        fn requests(&self) -> Vec<String> {
            fs::read_to_string(self.pidfile.with_extension("pid.requests")).unwrap_or_default().lines().map(str::to_string).collect()
        }
        fn process_exists(pid: u32) -> bool {
            unsafe { libc::kill(pid as libc::pid_t, 0) == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) }
        }
        fn assert_gone(&self) {
            let pid = self.pid();
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if !Self::process_exists(pid) { return; }
                assert!(Instant::now() < deadline, "fixture child {pid} still running");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    fn count_method(lines: &[String], method: &str) -> usize {
        let needle = format!("\"method\":\"{method}\"");
        lines.iter().filter(|line| line.contains(&needle)).count()
    }
    fn drive(turn: &mut ChatTurn<'_>) -> (Vec<AcpTurnEvent>, ChatOutcome) {
        let deadline = Instant::now() + T5;
        let mut events = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match turn.next(remaining).unwrap() {
                ChatPoll::Event(event) => events.push(event),
                ChatPoll::Finished(outcome) => return (events, outcome),
            }
        }
    }
    #[test]
    fn profile_launch_starts_one_child_with_tested_args_and_offers_chat() {
        let fx = Fixture::new("launch", "advertised");
        let session = start_session("antigravity", &fx.root.0, &fx.env(&[]), T5).unwrap();
        assert_eq!(session.profile(), &ANTIGRAVITY);
        assert_eq!(session.pid(), fx.pid());
        assert_eq!(fs::read_to_string(&fx.argsfile).unwrap().trim(), "acp --process-per-session");
        assert_eq!(session.initialization().protocol_version, 1);
        assert_eq!(session.initialization().capabilities.mcp.http, CapabilityState::Advertised);
        assert_eq!((fx.init_count(), Fixture::process_exists(fx.pid())), (1, true));
        assert_eq!(session.terminate_and_reap(), session.terminate_and_reap());
        fx.assert_gone();
        assert_eq!(fx.init_count(), 1);
    }
    #[test]
    fn streaming_uses_shared_turn_events_and_refuses_a_second_turn() {
        let fx = Fixture::new("stream", "chat");
        let session = start_session("antigravity", &fx.root.0, &fx.env(&[]), T5).unwrap();
        let pid = session.pid();
        let mut turn = session.start_turn(&fx.root.0, "hello", Some("ui-1"), T5, OWNER).unwrap();
        let (events, outcome) = drive(&mut turn);
        assert_eq!(events, vec![
            AcpTurnEvent::Text { text: format!("chunk-{pid}-a "), truncated: false },
            AcpTurnEvent::ToolStatus { tool_call_id: format!("tool-{pid}"), title: Some("read_file".into()), status: Some("pending".into()) },
            AcpTurnEvent::Text { text: format!("chunk-{pid}-b"), truncated: false },
            AcpTurnEvent::ToolStatus { tool_call_id: format!("tool-{pid}"), title: Some("read_file".into()), status: Some("completed".into()) },
        ]);
        let ChatOutcome::Completed { stop_reason, stats } = outcome else { panic!("{outcome:?}") };
        assert_eq!((stop_reason.as_str(), stats.retained_events), ("end_turn", 4));
        assert_eq!(session.start_turn(&fx.root.0, "again", Some("ui-1"), T5, OWNER).err().unwrap().code(), "duplicate_submit");
        assert_eq!(session.start_turn(&fx.root.0, "again", Some("ui-2"), T5, OWNER).err().unwrap().code(), "session_already_used");
        let lines = fx.requests();
        assert_eq!((lines.len(), count_method(&lines, "initialize"), count_method(&lines, "session/new"), count_method(&lines, "session/prompt")), (3, 1, 1, 1), "{lines:?}");
        assert_eq!((fx.init_count(), fx.pid(), session.pid()), (1, pid, pid));
        session.terminate_and_reap();
        fx.assert_gone();
        assert_eq!(fx.init_count(), 1);
    }
    #[test]
    fn cancel_returns_cancelled_without_a_second_process() {
        let fx = Fixture::new("cancel", "chat_cancel");
        let session = start_session("antigravity", &fx.root.0, &fx.env(&[]), T5).unwrap();
        let pid = session.pid();
        let mut turn = session.start_turn(&fx.root.0, "long", Some("c1"), T5, OWNER).unwrap();
        assert_eq!(turn.next(T5).unwrap(), ChatPoll::Event(AcpTurnEvent::Text { text: "partial".into(), truncated: false }));
        assert_eq!((turn.cancel().unwrap(), turn.cancel().unwrap()), (true, false));
        let (events, outcome) = drive(&mut turn);
        assert!(events.is_empty());
        let ChatOutcome::Cancelled { stop_reason, .. } = outcome else { panic!("{outcome:?}") };
        assert_eq!(stop_reason.as_deref(), Some("cancelled"));
        assert!(Fixture::process_exists(pid));
        let lines = fx.requests();
        assert_eq!((count_method(&lines, "session/cancel"), count_method(&lines, "session/prompt")), (1, 1), "{lines:?}");
        assert_eq!(session.start_turn(&fx.root.0, "next", Some("c2"), T5, OWNER).err().unwrap().code(), "session_already_used");
        assert_eq!((session.pid(), fx.pid(), fx.init_count()), (pid, pid, 1));
        session.terminate_and_reap();
        fx.assert_gone();
    }
    #[test]
    fn missing_cli_is_explicit_with_zero_spawns_and_no_pty_fallback() {
        let root = TempDir::new("missing");
        let empty_bin = root.0.join("bin");
        let home = root.0.join("home");
        fs::create_dir_all(&empty_bin).unwrap();
        fs::create_dir_all(&home).unwrap();
        let non_exec = empty_bin.join("agy");
        fs::write(&non_exec, "#!/bin/sh\nexit 0\n").unwrap();
        let env = LaunchEnv::from_pairs([
            ("PATH".to_owned(), empty_bin.display().to_string()),
            ("HOME".to_owned(), home.display().to_string()),
            ("AGENT_RELAY_TOKEN".to_owned(), "owner-secret-996".to_owned()),
        ]);
        let error = start_session("antigravity", &root.0, &env, T5).unwrap_err();
        assert_eq!(error.code(), "missing_executable");
        assert!(matches!(error, ChatError::MissingExecutable { profile: "antigravity", command: "agy" }));
        assert_eq!(fs::read_dir(&home).unwrap().count(), 0, "missing CLI left state behind");
        assert_eq!(start_session("unknown", &root.0, &env, T5).unwrap_err().code(), "unknown_profile");
    }
    #[test]
    fn capability_gate_rejects_unknown_and_false_and_reaps_the_only_child() {
        for mode in ["minimal", "falsecaps"] {
            let fx = Fixture::new(mode, mode);
            let error = start_session("antigravity", &fx.root.0, &fx.env(&[]), T5).unwrap_err();
            assert_eq!(error.code(), "capability_unsupported", "{mode}");
            assert!(matches!(error, ChatError::CapabilityUnsupported { profile: "antigravity", required: "mcpCapabilities.http" }));
            assert_eq!(fx.init_count(), 1, "{mode}");
            assert_eq!(count_method(&fx.requests(), "session/new"), 0, "{mode}");
            fx.assert_gone();
            assert_eq!(fx.init_count(), 1, "{mode}");
        }
    }
    #[test]
    fn authentication_required_on_new_session_and_prompt_is_explicit_without_login() {
        let new_session = Fixture::new("auth_new", "auth_required");
        let session = start_session("antigravity", &new_session.root.0, &new_session.env(&[]), T5).unwrap();
        let pid = session.pid();
        let error = session.start_turn(&new_session.root.0, "hello", Some("a1"), T5, OWNER).unwrap_err();
        assert_eq!(error.code(), "authentication_required");
        let ChatError::AuthenticationRequired { guidance } = error else { panic!("{error:?}") };
        assert!(guidance.contains("agy acp --login") && guidance.contains("Relay stores no credentials"));
        assert_eq!(session.start_turn(&new_session.root.0, "hello", Some("a2"), T5, OWNER).err().unwrap().code(), "session_already_used");
        let lines = new_session.requests();
        assert_eq!((count_method(&lines, "initialize"), count_method(&lines, "authenticate")), (1, 0), "{lines:?}");
        assert_eq!((session.pid(), pid, session.is_alive(), new_session.init_count()), (pid, pid, true, 1));
        session.terminate_and_reap();
        new_session.assert_gone();
        let on_prompt = Fixture::new("auth_prompt", "auth_required_on_prompt");
        let session = start_session("antigravity", &on_prompt.root.0, &on_prompt.env(&[]), T5).unwrap();
        let pid = session.pid();
        let turn = session.start_turn(&on_prompt.root.0, "hello", Some("p1"), T5, OWNER).unwrap();
        let outcome = turn.finish(T5).unwrap();
        let ChatOutcome::AuthenticationRequired { reason, guidance, .. } = outcome else { panic!("{outcome:?}") };
        assert!(reason.contains("Authentication required"), "{reason}");
        assert!(guidance.contains("agy acp --login"));
        let lines = on_prompt.requests();
        assert_eq!((count_method(&lines, "initialize"), count_method(&lines, "authenticate"), count_method(&lines, "session/prompt")), (1, 0, 1), "{lines:?}");
        assert_eq!((session.pid(), pid, on_prompt.init_count(), on_prompt.pid()), (pid, pid, 1, pid));
        session.terminate_and_reap();
        on_prompt.assert_gone();
    }
    #[test]
    fn two_sessions_are_isolated_and_a_dead_child_is_never_replaced() {
        let a = Fixture::new("session-a", "chat");
        let b = Fixture::new("session-b", "chat");
        let env_a = a.env(&[("ACP_TEST_MARKER", "marker-a")]);
        let env_b = b.env(&[("ACP_TEST_MARKER", "marker-b")]);
        let sa = start_session("antigravity", &a.root.0, &env_a, T5).unwrap();
        let sb = start_session("antigravity", &b.root.0, &env_b, T5).unwrap();
        let (pa, pb) = (sa.pid(), sb.pid());
        assert_ne!(pa, pb);
        assert_eq!((a.pid(), b.pid(), a.init_count(), b.init_count()), (pa, pb, 1, 1));
        let env_a_text = fs::read_to_string(&a.envfile).unwrap();
        let env_b_text = fs::read_to_string(&b.envfile).unwrap();
        assert!(env_a_text.contains("ACP_TEST_MARKER=marker-a") && !env_a_text.contains("marker-b"));
        assert!(env_b_text.contains("ACP_TEST_MARKER=marker-b") && !env_b_text.contains("marker-a"));
        for text in [&env_a_text, &env_b_text] {
            for secret in ["owner-secret-996", "worker-secret-996", "owner-token-file-secret"] {
                assert!(!text.contains(secret), "relay credential reached child env: {text}");
            }
        }
        let mut ta = sa.start_turn(&a.root.0, "prompt-a", Some("a"), T5, OWNER).unwrap();
        let mut tb = sb.start_turn(&b.root.0, "prompt-b", Some("b"), T5, OWNER).unwrap();
        let (ea, oa) = drive(&mut ta);
        let (eb, ob) = drive(&mut tb);
        assert!(matches!(oa, ChatOutcome::Completed { .. }) && matches!(ob, ChatOutcome::Completed { .. }));
        assert_eq!(ea.iter().filter_map(|e| match e { AcpTurnEvent::Text { text, .. } => Some(text.clone()), _ => None }).collect::<Vec<_>>(),
            vec![format!("chunk-{pa}-a "), format!("chunk-{pa}-b")]);
        assert_eq!(eb.iter().filter_map(|e| match e { AcpTurnEvent::Text { text, .. } => Some(text.clone()), _ => None }).collect::<Vec<_>>(),
            vec![format!("chunk-{pb}-a "), format!("chunk-{pb}-b")]);
        sb.terminate_and_reap();
        sa.terminate_and_reap();
        b.assert_gone();
        a.assert_gone();
        assert_eq!((a.init_count(), b.init_count()), (1, 1));
        let dead = Fixture::new("dead-child", "chat");
        let session = start_session("antigravity", &dead.root.0, &dead.env(&[]), T5).unwrap();
        let pid = session.pid();
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL); }
        let deadline = Instant::now() + Duration::from_secs(3);
        while session.is_alive() { assert!(Instant::now() < deadline, "child did not die"); std::thread::sleep(Duration::from_millis(10)); }
        assert_eq!(session.start_turn(&dead.root.0, "after-death", Some("dead"), T5, OWNER).err().unwrap().code(), "protocol_error");
        assert_eq!((dead.pid(), dead.init_count(), session.pid()), (pid, 1, pid));
        dead.assert_gone();
    }
}
