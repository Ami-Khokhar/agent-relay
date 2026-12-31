//! Scoped Relay MCP configuration for one ACP session (#990).
//!
//! Builds the `session/new` `mcpServers` payload in memory from only the
//! session's authorized worker or team participant credential. It never reads
//! process environment, credential files or owner tokens, and writes no config.
use crate::acp_client::NegotiatedCapabilities;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fmt, path::Path};
use url::Url;

const ALLOWED_INPUTS: [&str; 5] = ["AGENT_RELAY_URL", "AGENT_RELAY_TEAM_TOKEN", "AGENT_RELAY_TEAM_ID", "AGENT_RELAY_TEAM_PARTICIPANT_ID", "AGENT_RELAY_WORKER_TOKEN"];
const OWNER_INPUTS: [&str; 4] = ["AGENT_RELAY_TOKEN", "A2A_RELAY_TOKEN", "AGENT_RELAY_TOKEN_FILE", "A2A_RELAY_TOKEN_FILE"];

/// Explicit reason when ACP setup cannot supply Relay MCP tools.
pub const MCP_UNSUPPORTED_REASON: &str = "agent did not advertise MCP support (mcpCapabilities.http or mcpCapabilities.sse); keep the #982 team CLI fallback";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopedMcpError {
    MissingRelayUrl, InvalidRelayUrl, EmptyCredential, MissingCredential, PartialTeamCredential,
    ConflictingCredentials, OwnerCredentialRefused, UnsupportedInput, ExecutableUnavailable,
}
impl fmt::Display for ScopedMcpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MissingRelayUrl => "Relay MCP credential is missing AGENT_RELAY_URL",
            Self::InvalidRelayUrl => "Relay MCP URL must be an http(s) origin without credentials",
            Self::EmptyCredential => "Relay MCP credential value is empty",
            Self::MissingCredential => "Relay MCP needs a worker token or team token, team id and participant id",
            Self::PartialTeamCredential => "Team Relay MCP credential is incomplete",
            Self::ConflictingCredentials => "Relay MCP credential cannot combine team and worker tokens",
            Self::OwnerCredentialRefused => "Owner Relay credentials are not allowed in ACP session MCP configuration",
            Self::UnsupportedInput => "Relay MCP configuration accepts only scoped Relay credential inputs",
            Self::ExecutableUnavailable => "Cannot resolve the agent-relay executable for MCP",
        })
    }
}
impl std::error::Error for ScopedMcpError {}

#[derive(Clone, PartialEq, Eq)]
enum CredentialScope {
    Team { token: String, team_id: String, participant_id: String },
    Worker { token: String },
}

/// Relay URL plus exactly one scoped credential, never an owner token.
#[derive(Clone, PartialEq, Eq)]
pub struct ScopedRelayCredentials { relay_url: String, scope: CredentialScope }

fn valid_relay_url(raw: &str) -> Result<String, ScopedMcpError> {
    let raw = raw.trim();
    if raw.is_empty() { return Err(ScopedMcpError::MissingRelayUrl); }
    let parsed = Url::parse(raw).map_err(|_| ScopedMcpError::InvalidRelayUrl)?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none()
        || !parsed.username().is_empty() || parsed.password().is_some()
        || parsed.query().is_some() || parsed.fragment().is_some()
    {
        return Err(ScopedMcpError::InvalidRelayUrl);
    }
    Ok(raw.to_owned())
}
fn non_empty(value: String) -> Result<String, ScopedMcpError> {
    if value.trim().is_empty() { Err(ScopedMcpError::EmptyCredential) } else { Ok(value) }
}
impl ScopedRelayCredentials {
    pub fn team(relay_url: impl Into<String>, team_id: impl Into<String>, participant_id: impl Into<String>, token: impl Into<String>) -> Result<Self, ScopedMcpError> {
        Ok(Self {
            relay_url: valid_relay_url(&relay_url.into())?,
            scope: CredentialScope::Team { token: non_empty(token.into())?, team_id: non_empty(team_id.into())?, participant_id: non_empty(participant_id.into())? },
        })
    }
    pub fn worker(relay_url: impl Into<String>, token: impl Into<String>) -> Result<Self, ScopedMcpError> {
        Ok(Self { relay_url: valid_relay_url(&relay_url.into())?, scope: CredentialScope::Worker { token: non_empty(token.into())? } })
    }
    /// Read only explicit scoped inputs. Owner token input names are refused
    /// without reading their values, and unknown inputs fail closed.
    pub fn from_vars(vars: &BTreeMap<String, String>) -> Result<Self, ScopedMcpError> {
        for key in vars.keys() {
            if OWNER_INPUTS.contains(&key.as_str()) { return Err(ScopedMcpError::OwnerCredentialRefused); }
            if !ALLOWED_INPUTS.contains(&key.as_str()) { return Err(ScopedMcpError::UnsupportedInput); }
        }
        if vars.values().any(|value| value.trim().is_empty()) { return Err(ScopedMcpError::EmptyCredential); }
        let get = |name: &str| vars.get(name).map(String::as_str);
        let relay_url = get("AGENT_RELAY_URL").ok_or(ScopedMcpError::MissingRelayUrl)?;
        let team = (get("AGENT_RELAY_TEAM_TOKEN"), get("AGENT_RELAY_TEAM_ID"), get("AGENT_RELAY_TEAM_PARTICIPANT_ID"));
        match (get("AGENT_RELAY_WORKER_TOKEN"), team.0.is_some() || team.1.is_some() || team.2.is_some()) {
            (Some(_), true) => Err(ScopedMcpError::ConflictingCredentials),
            (Some(token), false) => Self::worker(relay_url, token),
            (None, true) => match team {
                (Some(token), Some(team_id), Some(participant)) => Self::team(relay_url, team_id, participant, token),
                _ => Err(ScopedMcpError::PartialTeamCredential),
            },
            (None, false) => Err(ScopedMcpError::MissingCredential),
        }
    }
    /// Safe description for diagnostics; never includes a token.
    pub fn summary(&self) -> String {
        match &self.scope {
            CredentialScope::Team { team_id, participant_id, .. } => format!("team participant {participant_id} in {team_id}"),
            CredentialScope::Worker { .. } => "task worker".to_owned(),
        }
    }
    fn scoped_env(&self) -> Vec<Value> {
        let mut env = vec![json!({"name": "AGENT_RELAY_URL", "value": self.relay_url})];
        match &self.scope {
            CredentialScope::Team { token, team_id, participant_id } => {
                env.push(json!({"name": "AGENT_RELAY_TEAM_TOKEN", "value": token}));
                env.push(json!({"name": "AGENT_RELAY_TEAM_ID", "value": team_id}));
                env.push(json!({"name": "AGENT_RELAY_TEAM_PARTICIPANT_ID", "value": participant_id}));
            }
            CredentialScope::Worker { token } => env.push(json!({"name": "AGENT_RELAY_WORKER_TOKEN", "value": token})),
        }
        env
    }
    fn server_entry(&self) -> Result<Value, ScopedMcpError> {
        let exe = std::env::current_exe().and_then(std::fs::canonicalize).map_err(|_| ScopedMcpError::ExecutableUnavailable)?;
        let command = exe.to_str().filter(|text| Path::new(text).is_absolute()).ok_or(ScopedMcpError::ExecutableUnavailable)?;
        Ok(json!({"name": "agent-relay", "command": command, "args": ["mcp"], "env": self.scoped_env()}))
    }
}
impl fmt::Debug for ScopedRelayCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopedRelayCredentials").field("relay_url", &self.relay_url).field("scope", &self.summary()).finish()
    }
}

/// Capability-gated MCP configuration for one ACP `session/new` request.
#[derive(Clone, PartialEq, Eq)]
pub enum SessionMcp { Supported { mcp_servers: Vec<Value> }, Unsupported { reason: String } }
impl fmt::Debug for SessionMcp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Supported { mcp_servers } => f.debug_struct("SessionMcp::Supported").field("server_count", &mcp_servers.len()).field("credentials", &"redacted").finish(),
            Self::Unsupported { reason } => f.debug_struct("SessionMcp::Unsupported").field("reason", reason).finish(),
        }
    }
}
/// Gate MCP payload creation on an explicitly advertised ACP MCP capability.
/// Missing or false capabilities return an explicit unsupported result.
pub fn session_mcp(capabilities: &NegotiatedCapabilities, credentials: &ScopedRelayCredentials) -> Result<SessionMcp, ScopedMcpError> {
    if capabilities.mcp.http.is_advertised() || capabilities.mcp.sse.is_advertised() {
        Ok(SessionMcp::Supported { mcp_servers: vec![credentials.server_entry()?] })
    } else {
        Ok(SessionMcp::Unsupported { reason: MCP_UNSUPPORTED_REASON.to_owned() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp_client::{create_session, AcpInitializeError, AcpSessionCreation, CapabilityState};
    use std::{fs, path::{Path, PathBuf}, process::Command, time::{Duration, Instant}};
    const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/acp_fixture.sh");
    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!("relay-acp-mcp-{}-{label}-{}", std::process::id(), uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(fs::canonicalize(&path).unwrap())
        }
        fn fixture(&self, mode: &str) -> (Command, PathBuf) {
            let pidfile = self.0.join("fixture.pid");
            let mut command = Command::new("/bin/sh");
            command.arg(FIXTURE).arg(pidfile.to_string_lossy().into_owned()).arg(mode);
            (command, pidfile)
        }
    }
    impl Drop for TempDir { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
    fn advertised() -> NegotiatedCapabilities {
        let mut caps = NegotiatedCapabilities::default();
        caps.mcp.http = CapabilityState::Advertised;
        caps
    }
    fn env_pairs(entry: &Value) -> Vec<(String, String)> {
        entry["env"].as_array().unwrap().iter().map(|i| (i["name"].as_str().unwrap().to_owned(), i["value"].as_str().unwrap().to_owned())).collect()
    }
    fn assert_clean(text: &str, tokens: &[&str]) {
        for token in tokens { assert!(!text.contains(token), "token leaked: {text}"); }
    }
    fn alive(pid: u32) -> bool {
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) }
    }
    fn assert_child_gone(pidfile: &Path) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(pid) = fs::read_to_string(pidfile).ok().and_then(|t| t.trim().parse::<u32>().ok()) {
                if !alive(pid) { return; }
                assert!(Instant::now() < deadline, "fixture child {pid} still running");
            } else { assert!(Instant::now() < deadline, "fixture did not write {}", pidfile.display()); }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    fn entry(creds: &ScopedRelayCredentials) -> Value {
        match session_mcp(&advertised(), creds).unwrap() { SessionMcp::Supported { mcp_servers } => mcp_servers[0].clone(), other => panic!("{other:?}") }
    }

    #[test]
    fn entries_use_only_scoped_credentials_and_never_the_owner() {
        let a = ScopedRelayCredentials::team("http://127.0.0.1:43124", "team-a", "worker", "token-a").unwrap();
        let b = ScopedRelayCredentials::team("http://127.0.0.1:43124", "team-b", "worker", "token-b").unwrap();
        let w = ScopedRelayCredentials::worker("http://127.0.0.1:43124", "token-w").unwrap();
        let exe = fs::canonicalize(std::env::current_exe().unwrap()).unwrap().to_string_lossy().into_owned();
        let url = "http://127.0.0.1:43124";
        let expected = |key: &str, token: &str, extra: &[(&str, &str)]| {
            let mut pairs = vec![("AGENT_RELAY_URL".to_owned(), url.to_owned()), (key.to_owned(), token.to_owned())];
            for (k, v) in extra { pairs.push(((*k).to_owned(), (*v).to_owned())); }
            pairs
        };
        for (creds, want, secret) in [
            (&a, expected("AGENT_RELAY_TEAM_TOKEN", "token-a", &[("AGENT_RELAY_TEAM_ID", "team-a"), ("AGENT_RELAY_TEAM_PARTICIPANT_ID", "worker")]), "token-a"),
            (&b, expected("AGENT_RELAY_TEAM_TOKEN", "token-b", &[("AGENT_RELAY_TEAM_ID", "team-b"), ("AGENT_RELAY_TEAM_PARTICIPANT_ID", "worker")]), "token-b"),
            (&w, expected("AGENT_RELAY_WORKER_TOKEN", "token-w", &[]), "token-w"),
        ] {
            let value = entry(creds);
            assert_eq!((&value["name"], &value["command"], &value["args"], value.as_object().unwrap().len()), (&json!("agent-relay"), &json!(exe), &json!(["mcp"]), 4));
            assert_eq!(env_pairs(&value), want);
            let mut scrubbed = value.clone();
            for item in scrubbed["env"].as_array_mut().unwrap() { item["value"] = json!(""); }
            assert_clean(&scrubbed.to_string(), &[secret]);
            assert_clean(&format!("{:?} {} {:?}", creds, creds.summary(), session_mcp(&advertised(), creds).unwrap()), &[secret]);
        }
        assert!(!entry(&a).to_string().contains("token-b") && !entry(&b).to_string().contains("token-a"));
    }

    #[test]
    fn missing_empty_conflicting_and_owner_credentials_fail_closed() {
        for (result, want) in [
            (ScopedRelayCredentials::team("", "t", "w", "x"), ScopedMcpError::MissingRelayUrl),
            (ScopedRelayCredentials::team("file:///x", "t", "w", "x"), ScopedMcpError::InvalidRelayUrl),
            (ScopedRelayCredentials::team("http://u:p@127.0.0.1:1", "t", "w", "x"), ScopedMcpError::InvalidRelayUrl),
            (ScopedRelayCredentials::team("http://127.0.0.1:1", "t", "w", " "), ScopedMcpError::EmptyCredential),
            (ScopedRelayCredentials::worker("http://127.0.0.1:1", ""), ScopedMcpError::EmptyCredential),
        ] { assert_eq!(result, Err(want)); }
        let map = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> { pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect() };
        for (pairs, want) in [
            (vec![("AGENT_RELAY_URL", "http://127.0.0.1:1")], ScopedMcpError::MissingCredential),
            (vec![("AGENT_RELAY_URL", "http://127.0.0.1:1"), ("AGENT_RELAY_WORKER_TOKEN", "")], ScopedMcpError::EmptyCredential),
            (vec![("AGENT_RELAY_URL", "http://127.0.0.1:1"), ("AGENT_RELAY_TEAM_TOKEN", "t")], ScopedMcpError::PartialTeamCredential),
            (vec![("AGENT_RELAY_URL", "http://127.0.0.1:1"), ("AGENT_RELAY_WORKER_TOKEN", "w"), ("AGENT_RELAY_TEAM_TOKEN", "t"), ("AGENT_RELAY_TEAM_ID", "id"), ("AGENT_RELAY_TEAM_PARTICIPANT_ID", "p")], ScopedMcpError::ConflictingCredentials),
            (vec![("AGENT_RELAY_URL", "http://127.0.0.1:1"), ("PATH", "/bin")], ScopedMcpError::UnsupportedInput),
        ] { assert_eq!(ScopedRelayCredentials::from_vars(&map(&pairs)), Err(want)); }
        for owner in OWNER_INPUTS {
            let error = ScopedRelayCredentials::from_vars(&map(&[("AGENT_RELAY_URL", "http://127.0.0.1:1"), ("AGENT_RELAY_WORKER_TOKEN", "worker-secret-990"), (owner, "owner-secret-990")])).unwrap_err();
            assert_eq!(error, ScopedMcpError::OwnerCredentialRefused, "{owner}");
            assert_clean(&format!("{error} {error:?}"), &["worker-secret-990", "owner-secret-990"]);
        }
    }

    #[test]
    fn revoked_and_reminted_team_tokens_fail_existing_authorization() {
        let dir = TempDir::new("team-auth");
        let registry = vec![json!({"id": "worker", "type": "command", "command": "/bin/true"})];
        let (status, created) = crate::team_create::create(&json!({"objective": "scoped-mcp", "participants": [{"id": "worker", "agentId": "worker"}]}), &registry, &dir.0);
        assert_eq!(status, 201, "{created}");
        let run = created["team"]["id"].as_str().unwrap().to_owned();
        let mut auth = crate::team_auth::TeamAuth::default();
        let mint = |auth: &mut crate::team_auth::TeamAuth| {
            let (status, minted) = auth.mint(&run, &json!({"participantId": "worker"}), &dir.0);
            assert_eq!(status, 201, "{minted}");
            minted["token"].as_str().unwrap().to_owned()
        };
        let old = mint(&mut auth);
        assert_eq!(auth.authenticate(&old), Some((run.clone(), "worker".to_owned())));
        let fresh = mint(&mut auth);
        assert_ne!(old, fresh);
        assert_eq!((auth.authenticate(&old), auth.authenticate(&fresh)), (None, Some((run.clone(), "worker".to_owned()))));
        assert!(session_mcp(&advertised(), &ScopedRelayCredentials::team("http://127.0.0.1:1", &run, "worker", &fresh).unwrap()).is_ok());
        auth.revoke_participant(&run, "worker");
        assert_eq!(auth.authenticate(&fresh), None);
        let latest = mint(&mut auth);
        assert_eq!(auth.authenticate(&latest), Some((run.clone(), "worker".to_owned())));
        auth.revoke(&run);
        assert_eq!((auth.authenticate(&latest), ScopedRelayCredentials::team("http://127.0.0.1:1", &run, "worker", ""), ScopedRelayCredentials::worker("http://127.0.0.1:1", "")), (None, Err(ScopedMcpError::EmptyCredential), Err(ScopedMcpError::EmptyCredential)));
    }

    #[test]
    fn capability_gate_is_explicit_and_session_new_carries_only_scoped_mcp() {
        for mode in ["minimal", "falsecaps"] {
            let dir = TempDir::new(&format!("unsupported-{mode}"));
            let (mut command, pidfile) = dir.fixture(mode);
            let creds = ScopedRelayCredentials::worker("http://127.0.0.1:1", "worker-secret-990").unwrap();
            match create_session(&mut command, &dir.0, &creds, Duration::from_secs(5)).unwrap() {
                AcpSessionCreation::McpUnsupported { reason } => assert!(reason.contains("did not advertise") && reason.contains("#982"), "{reason}"),
                other => panic!("expected unsupported MCP for {mode}, got {other:?}"),
            }
            assert!(!pidfile.with_extension("pid.session_new").exists(), "session/new sent for {mode}");
            assert_child_gone(&pidfile);
        }
        let dir = TempDir::new("supported");
        let (mut command, pidfile) = dir.fixture("advertised");
        let creds = ScopedRelayCredentials::team("http://127.0.0.1:1", "team-a", "worker", "token-a").unwrap();
        let AcpSessionCreation::Created { session_id, config_options } = create_session(&mut command, &dir.0, &creds, Duration::from_secs(5)).unwrap() else { panic!("expected created session") };
        assert_eq!(session_id, "acp-session-fixture");
        assert_eq!(config_options, [json!({"id": "model", "type": "select", "currentValue": "fixture", "options": []})]);
        assert_child_gone(&pidfile);
        let init = fs::read_to_string(pidfile.with_extension("pid.request")).unwrap();
        let request = fs::read_to_string(pidfile.with_extension("pid.session_new")).unwrap();
        assert_clean(&init, &["token-a"]);
        let parsed: Value = serde_json::from_str(&request).unwrap();
        assert_eq!((&parsed["method"], &parsed["params"]["cwd"], parsed["params"].as_object().unwrap().len()), (&json!("session/new"), &json!(dir.0.to_string_lossy()), 2));
        let server = &parsed["params"]["mcpServers"].as_array().unwrap()[0];
        assert_eq!((&server["name"], &server["args"], server["env"].as_array().unwrap().len()), (&json!("agent-relay"), &json!(["mcp"]), 4));
        assert_eq!(env_pairs(server)[1], ("AGENT_RELAY_TEAM_TOKEN".into(), "token-a".into()));
        let mut scrubbed = parsed.clone();
        for item in scrubbed["params"]["mcpServers"][0]["env"].as_array_mut().unwrap() { item["value"] = json!(""); }
        assert_clean(&scrubbed.to_string(), &["token-a"]);
    }

    #[test]
    fn create_session_times_out_and_reaps_the_child() {
        let dir = TempDir::new("session-timeout");
        let (mut command, pidfile) = dir.fixture("timeout");
        let creds = ScopedRelayCredentials::worker("http://127.0.0.1:1", "worker-secret-990").unwrap();
        let started = Instant::now();
        let error = create_session(&mut command, &dir.0, &creds, Duration::from_millis(300)).unwrap_err();
        assert_eq!(error, AcpInitializeError::Timeout { timeout: Duration::from_millis(300) });
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_clean(&format!("{error} {error:?}"), &["worker-secret-990"]);
        assert_child_gone(&pidfile);
    }

    #[test]
    fn config_building_writes_no_files_and_errors_never_expose_tokens() {
        let dir = TempDir::new("no-writes");
        let (home, state, config, xdg_state) = (dir.0.join("home"), dir.0.join("state"), dir.0.join("xdg-config"), dir.0.join("xdg-state"));
        for path in [&home, &state, &config, &xdg_state] { fs::create_dir_all(path).unwrap(); }
        struct EnvGuard(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for EnvGuard {
            fn drop(&mut self) { for (name, value) in self.0.drain(..) { match value { Some(v) => std::env::set_var(name, v), None => std::env::remove_var(name) } } }
        }
        let names = ["HOME", "AGENT_RELAY_STATE_DIR", "XDG_CONFIG_HOME", "XDG_STATE_HOME"];
        let _env = EnvGuard(names.iter().map(|name| (*name, std::env::var_os(name))).collect());
        for (name, path) in names.iter().zip([&home, &state, &config, &xdg_state]) { std::env::set_var(name, path); }
        let creds = ScopedRelayCredentials::worker("http://127.0.0.1:1", "worker-secret-990").unwrap();
        let result = session_mcp(&advertised(), &creds).unwrap();
        let vars: BTreeMap<String, String> = [("AGENT_RELAY_URL".to_owned(), "http://127.0.0.1:1".to_owned()), ("AGENT_RELAY_WORKER_TOKEN".to_owned(), "worker-secret-990".to_owned())].into_iter().collect();
        let from_vars = ScopedRelayCredentials::from_vars(&vars).unwrap();
        assert_clean(&format!("{result:?} {from_vars:?} {}", from_vars.summary()), &["worker-secret-990"]);
        let fixture = TempDir::new("error-path");
        let (mut command, pidfile) = fixture.fixture("malformed");
        let error = create_session(&mut command, &fixture.0, &creds, Duration::from_secs(5)).unwrap_err();
        assert_clean(&format!("{error} {error:?}"), &["worker-secret-990"]);
        assert_child_gone(&pidfile);
        for path in [&home, &state, &config, &xdg_state] {
            assert_eq!(fs::read_dir(path).unwrap().count(), 0, "config build wrote under {}", path.display());
        }
    }
}
