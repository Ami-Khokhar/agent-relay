//! Per-agent session view decision and local preference storage (#985).
//! Pure decision: verified chat, else supported terminal, else no view.
//! Stores only the chosen view per stable configured agent ID. Never starts anything.
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const STORE_VERSION: i64 = 1;
const STORE_FILE: &str = "session_view_preferences.json";
static LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View { Chat, Terminal }

impl View {
    pub fn as_str(self) -> &'static str {
        match self { View::Chat => "chat", View::Terminal => "terminal" }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value { "chat" => Some(View::Chat), "terminal" => Some(View::Terminal), _ => None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatCapability { Verified, Unsupported, Unknown }

impl ChatCapability {
    fn as_str(self) -> &'static str {
        match self {
            ChatCapability::Verified => "verified",
            ChatCapability::Unsupported => "unsupported",
            ChatCapability::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewCapabilities { pub chat: ChatCapability, pub terminal: bool }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveSession { pub view: View }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    LiveSession,
    StoredPreference,
    DefaultVerifiedChat,
    DefaultTerminalChatUnsupported,
    DefaultTerminalChatUnknown,
    PreferenceUnavailableFallback,
    NoViewAvailable,
}

impl Reason {
    pub fn code(self) -> &'static str {
        match self {
            Reason::LiveSession => "live_session",
            Reason::StoredPreference => "stored_preference",
            Reason::DefaultVerifiedChat => "default_verified_chat",
            Reason::DefaultTerminalChatUnsupported => "default_terminal_chat_unsupported",
            Reason::DefaultTerminalChatUnknown => "default_terminal_chat_unknown",
            Reason::PreferenceUnavailableFallback => "preference_unavailable_fallback",
            Reason::NoViewAvailable => "no_view_available",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewDecision {
    pub view: Option<View>,
    pub reason: Reason,
    pub why: String,
}

impl ViewDecision {
    pub fn to_json(&self) -> Value {
        json!({"view": self.view.map(View::as_str), "reason": self.reason.code(), "why": self.why})
    }
}

fn decision(view: View, reason: Reason, why: String) -> ViewDecision {
    ViewDecision { view: Some(view), reason, why }
}

/// Pure resolution for one configured agent. It never starts a session or service.
pub fn decide(
    agent_id: &str,
    capabilities: ViewCapabilities,
    live: Option<LiveSession>,
    preferences: &ViewPreferences,
) -> ViewDecision {
    if let Some(live) = live {
        return decision(live.view, Reason::LiveSession, format!(
            "live session for agent {agent_id} already uses the {} view; stored preferences are not applied",
            live.view.as_str()
        ));
    }
    let chat_available = capabilities.chat == ChatCapability::Verified;
    let terminal_available = capabilities.terminal;
    if !chat_available && !terminal_available {
        let remembered = preferences.get(agent_id)
            .map(|view| format!("; remembered {} view is also unavailable", view.as_str()))
            .unwrap_or_default();
        return ViewDecision {
            view: None,
            reason: Reason::NoViewAvailable,
            why: format!(
                "no view is available for agent {agent_id}: chat capability is {} and terminal is unsupported{remembered}",
                capabilities.chat.as_str()
            ),
        };
    }
    if let Some(preferred) = preferences.get(agent_id) {
        let available = match preferred {
            View::Chat => chat_available,
            View::Terminal => terminal_available,
        };
        if available {
            return decision(preferred, Reason::StoredPreference, format!(
                "using remembered {} view preference for agent {agent_id}", preferred.as_str()
            ));
        }
        let fallback = if preferred == View::Chat { View::Terminal } else { View::Chat };
        let why_unavailable = match preferred {
            View::Chat => format!("chat capability is {}", capabilities.chat.as_str()),
            View::Terminal => "terminal view is unsupported".to_owned(),
        };
        return decision(fallback, Reason::PreferenceUnavailableFallback, format!(
            "remembered {} view for agent {agent_id} is unavailable because {why_unavailable}; falling back to {} view",
            preferred.as_str(), fallback.as_str()
        ));
    }
    if chat_available {
        return decision(View::Chat, Reason::DefaultVerifiedChat,
            format!("new session for agent {agent_id} defaults to verified chat view"));
    }
    match capabilities.chat {
        ChatCapability::Unsupported => decision(View::Terminal, Reason::DefaultTerminalChatUnsupported,
            format!("new session for agent {agent_id} defaults to terminal view because chat capability is unsupported")),
        ChatCapability::Unknown => decision(View::Terminal, Reason::DefaultTerminalChatUnknown,
            format!("new session for agent {agent_id} defaults to terminal view because chat capability is unknown and not verified")),
        ChatCapability::Verified => unreachable!("verified chat is handled above"),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewPreferences { choices: BTreeMap<String, View> }

impl ViewPreferences {
    pub fn get(&self, agent_id: &str) -> Option<View> { self.choices.get(agent_id).copied() }

    pub fn set(&mut self, agent_id: &str, view: View) { self.choices.insert(agent_id.to_owned(), view); }

    fn to_json(&self) -> Value {
        let views: Map<String, Value> = self.choices.iter()
            .map(|(agent_id, view)| (agent_id.clone(), json!(view.as_str())))
            .collect();
        json!({"version": STORE_VERSION, "views": views})
    }

    fn from_json(bytes: &[u8]) -> Result<Self, String> {
        let data: Value = serde_json::from_slice(bytes).map_err(|e| format!("invalid JSON: {e}"))?;
        let obj = data.as_object().ok_or("store must be a JSON object")?;
        if obj.len() != 2 || !obj.contains_key("version") || !obj.contains_key("views") {
            return Err("store must contain only version and views".into());
        }
        if obj["version"].as_i64() != Some(STORE_VERSION) { return Err("unsupported store version".into()); }
        let views = obj["views"].as_object().ok_or("views must be a JSON object")?;
        let mut choices = BTreeMap::new();
        for (agent_id, value) in views {
            if !valid_agent_id(agent_id) { return Err(format!("invalid agent ID {agent_id:?}")); }
            let view = value.as_str().and_then(View::parse)
                .ok_or_else(|| format!("invalid view for agent {agent_id}"))?;
            choices.insert(agent_id.clone(), view);
        }
        Ok(Self { choices })
    }
}

fn valid_agent_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_-.~".contains(&byte))
}

pub fn preferences_path(state_dir: &Path) -> PathBuf { state_dir.join(STORE_FILE) }

/// Missing file is an empty store. Corrupt or unreadable state is an error, never a silent reset.
pub fn load_preferences(state_dir: &Path) -> Result<ViewPreferences, String> {
    let path = preferences_path(state_dir);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ViewPreferences::default()),
        Err(e) => return Err(format!("cannot read session view preferences at {}: {e}", path.display())),
    };
    ViewPreferences::from_json(&bytes).map_err(|e| format!(
        "session view preferences at {} are corrupt or invalid: {e}; repair or remove the file",
        path.display()
    ))
}

/// Remember an explicit owner choice for one stable configured agent ID.
pub fn remember_view(state_dir: &Path, agent_id: &str, view: View) -> Result<(), String> {
    if !valid_agent_id(agent_id) { return Err(format!("invalid configured agent ID: {agent_id:?}")); }
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut preferences = load_preferences(state_dir)?;
    preferences.set(agent_id, view);
    write_preferences(state_dir, &preferences)
}

fn write_preferences(state_dir: &Path, preferences: &ViewPreferences) -> Result<(), String> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(state_dir)
        .map_err(|e| format!("cannot create state directory {}: {e}", state_dir.display()))?;
    let path = preferences_path(state_dir);
    let temp = state_dir.join(format!(".session-view-preferences-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
            .open(&temp).map_err(|e| e.to_string())?;
        serde_json::to_writer(&mut file, &preferences.to_json()).map_err(|e| e.to_string())?;
        file.write_all(b"\n").map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        std::fs::rename(&temp, &path).map_err(|e| e.to_string())?;
        Ok::<(), String>(())
    })();
    if result.is_err() { let _ = std::fs::remove_file(&temp); }
    result.map_err(|e| format!("cannot save session view preferences at {}: {e}", path.display()))
}

/// Load stored preferences and resolve a view for one configured agent.
pub fn resolve_for(
    state_dir: &Path,
    agent_id: &str,
    capabilities: ViewCapabilities,
    live: Option<LiveSession>,
) -> Result<ViewDecision, String> {
    if !valid_agent_id(agent_id) { return Err(format!("invalid configured agent ID: {agent_id:?}")); }
    let preferences = load_preferences(state_dir)?;
    Ok(decide(agent_id, capabilities, live, &preferences))
}
