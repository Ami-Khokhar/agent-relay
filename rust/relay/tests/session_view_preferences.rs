#[path = "../src/session_view_preferences.rs"]
mod session_view_preferences;

use serde_json::{json, Value};
use session_view_preferences::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicUsize = AtomicUsize::new(0);
struct Temp(PathBuf);
impl Drop for Temp { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
fn temp(tag: &str) -> Temp {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("relay-session-view-{tag}-{}-{nanos}-{n}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    Temp(fs::canonicalize(dir).unwrap())
}
fn caps(chat: ChatCapability, terminal: bool) -> ViewCapabilities { ViewCapabilities { chat, terminal } }

#[test]
fn new_session_defaults_to_verified_chat_else_supported_terminal() {
    let prefs = ViewPreferences::default();
    let d = decide("pi-a", caps(ChatCapability::Verified, true), None, &prefs);
    assert_eq!((d.view, d.reason), (Some(View::Chat), Reason::DefaultVerifiedChat));
    assert!(d.why.contains("verified chat"));
    let d = decide("pi-a", caps(ChatCapability::Verified, false), None, &prefs);
    assert_eq!((d.view, d.reason), (Some(View::Chat), Reason::DefaultVerifiedChat));
    let d = decide("pi-a", caps(ChatCapability::Unsupported, true), None, &prefs);
    assert_eq!((d.view, d.reason), (Some(View::Terminal), Reason::DefaultTerminalChatUnsupported));
    assert!(d.why.contains("chat capability is unsupported"));
    let d = decide("pi-a", caps(ChatCapability::Unknown, true), None, &prefs);
    assert_eq!((d.view, d.reason), (Some(View::Terminal), Reason::DefaultTerminalChatUnknown));
    assert!(d.why.contains("unknown and not verified"));
}

#[test]
fn unsupported_terminal_uses_verified_chat_else_no_view() {
    let prefs = ViewPreferences::default();
    let d = decide("pi-a", caps(ChatCapability::Verified, false), None, &prefs);
    assert_eq!((d.view, d.reason), (Some(View::Chat), Reason::DefaultVerifiedChat));
    for (chat, word) in [(ChatCapability::Unsupported, "unsupported"), (ChatCapability::Unknown, "unknown")] {
        let d = decide("pi-a", caps(chat, false), None, &prefs);
        assert_eq!(d.view, None);
        assert_eq!(d.reason, Reason::NoViewAvailable);
        assert!(d.why.contains("no view is available") && d.why.contains("terminal is unsupported"));
        assert!(d.why.contains(word));
        assert_eq!(d.to_json(), json!({"view": null, "reason": "no_view_available", "why": d.why}));
    }
    for (remembered, view) in [("chat", View::Chat), ("terminal", View::Terminal)] {
        let mut prefs = ViewPreferences::default();
        prefs.set("pi-a", view);
        for chat in [ChatCapability::Unsupported, ChatCapability::Unknown] {
            let d = decide("pi-a", caps(chat, false), None, &prefs);
            assert_eq!((d.view, d.reason), (None, Reason::NoViewAvailable));
            assert!(d.why.contains(&format!("remembered {remembered} view is also unavailable")), "{}", d.why);
        }
    }
}

#[test]
fn two_configurations_of_same_harness_keep_independent_preferences() {
    let tmp = temp("two-agents");
    // Two configured agents can share the same harness command; only their agent IDs key the store.
    remember_view(&tmp.0, "pi-reviewer", View::Terminal).unwrap();
    remember_view(&tmp.0, "pi-builder", View::Chat).unwrap();
    let verified = caps(ChatCapability::Verified, true);
    let reviewer = resolve_for(&tmp.0, "pi-reviewer", verified, None).unwrap();
    let builder = resolve_for(&tmp.0, "pi-builder", verified, None).unwrap();
    assert_eq!((reviewer.view, reviewer.reason), (Some(View::Terminal), Reason::StoredPreference));
    assert_eq!((builder.view, builder.reason), (Some(View::Chat), Reason::StoredPreference));
    // A different configured agent ID never inherits another ID's preference.
    let other = resolve_for(&tmp.0, "pi-reviewer-2", verified, None).unwrap();
    assert_eq!((other.view, other.reason), (Some(View::Chat), Reason::DefaultVerifiedChat));
    let unknown = resolve_for(&tmp.0, "pi-other", caps(ChatCapability::Unknown, true), None).unwrap();
    assert_eq!((unknown.view, unknown.reason), (Some(View::Terminal), Reason::DefaultTerminalChatUnknown));
}

#[test]
fn preferences_survive_restart_and_missing_file_is_empty() {
    let tmp = temp("restart");
    let store = preferences_path(&tmp.0);
    assert_eq!(store, tmp.0.join("session_view_preferences.json"));
    remember_view(&tmp.0, "pi-builder", View::Terminal).unwrap();
    remember_view(&tmp.0, "pi-reviewer", View::Chat).unwrap();
    assert_eq!(fs::metadata(&store).unwrap().permissions().mode() & 0o777, 0o600);
    // Reload from disk as a fresh process would.
    let reloaded = load_preferences(&tmp.0).unwrap();
    assert_eq!(reloaded.get("pi-builder"), Some(View::Terminal));
    assert_eq!(reloaded.get("pi-reviewer"), Some(View::Chat));
    let decision = resolve_for(&tmp.0, "pi-builder", caps(ChatCapability::Verified, true), None).unwrap();
    assert_eq!((decision.view, decision.reason), (Some(View::Terminal), Reason::StoredPreference));

    let empty = temp("missing");
    assert_eq!(load_preferences(&empty.0).unwrap(), ViewPreferences::default());
    let decision = resolve_for(&empty.0, "pi-builder", caps(ChatCapability::Unknown, true), None).unwrap();
    assert_eq!((decision.view, decision.reason), (Some(View::Terminal), Reason::DefaultTerminalChatUnknown));
    assert!(!preferences_path(&empty.0).exists());
}

#[test]
fn live_session_takes_precedence_over_stored_preference() {
    let tmp = temp("live");
    remember_view(&tmp.0, "pi-builder", View::Chat).unwrap();
    let d = resolve_for(&tmp.0, "pi-builder", caps(ChatCapability::Verified, true),
        Some(LiveSession { view: View::Terminal })).unwrap();
    assert_eq!((d.view, d.reason), (Some(View::Terminal), Reason::LiveSession));
    assert!(d.why.contains("live session") && d.why.contains("stored preferences are not applied"));
    // Existing live sessions are never overridden or migrated in storage.
    assert_eq!(load_preferences(&tmp.0).unwrap().get("pi-builder"), Some(View::Chat));

    remember_view(&tmp.0, "pi-builder", View::Terminal).unwrap();
    let d = resolve_for(&tmp.0, "pi-builder", caps(ChatCapability::Unknown, true),
        Some(LiveSession { view: View::Chat })).unwrap();
    assert_eq!((d.view, d.reason), (Some(View::Chat), Reason::LiveSession));
    assert_eq!(load_preferences(&tmp.0).unwrap().get("pi-builder"), Some(View::Terminal));
}

#[test]
fn remembered_view_becoming_unavailable_falls_back_with_explicit_why() {
    let tmp = temp("fallback");
    remember_view(&tmp.0, "pi-builder", View::Chat).unwrap();
    for (chat, word) in [(ChatCapability::Unknown, "unknown"), (ChatCapability::Unsupported, "unsupported")] {
        let d = resolve_for(&tmp.0, "pi-builder", caps(chat, true), None).unwrap();
        assert_eq!((d.view, d.reason), (Some(View::Terminal), Reason::PreferenceUnavailableFallback));
        assert!(d.why.contains("remembered chat view") && d.why.contains("is unavailable"));
        assert!(d.why.contains(&format!("chat capability is {word}")));
        assert!(d.why.contains("falling back to terminal view"));
    }
    remember_view(&tmp.0, "pi-builder", View::Terminal).unwrap();
    let d = resolve_for(&tmp.0, "pi-builder", caps(ChatCapability::Verified, false), None).unwrap();
    assert_eq!((d.view, d.reason), (Some(View::Chat), Reason::PreferenceUnavailableFallback));
    assert!(d.why.contains("remembered terminal view") && d.why.contains("terminal view is unsupported"));
    assert!(d.why.contains("falling back to chat view"));
}

#[test]
fn corrupt_state_fails_closed_and_is_never_silently_reset() {
    let tmp = temp("corrupt");
    remember_view(&tmp.0, "pi-builder", View::Chat).unwrap();
    let path = preferences_path(&tmp.0);
    for bad in [
        b"not json".to_vec(),
        br#"{"version":1,"views":{"pi-builder":"bogus"}}"#.to_vec(),
        br#"{"version":1,"views":{"pi-builder":"chat"},"transcript":"secret"}"#.to_vec(),
        br#"{"version":2,"views":{}}"#.to_vec(),
        br#"{"version":1,"views":{"../bad":"chat"}}"#.to_vec(),
        br#"{"version":1,"views":[]}"#.to_vec(),
    ] {
        fs::write(&path, &bad).unwrap();
        for result in [
            load_preferences(&tmp.0).map(|_| ()),
            resolve_for(&tmp.0, "pi-builder", caps(ChatCapability::Verified, true), None).map(|_| ()),
            remember_view(&tmp.0, "pi-builder", View::Terminal),
        ] {
            let err = result.unwrap_err();
            assert!(err.contains("corrupt or invalid"), "unexpected error: {err}");
        }
        // A failed write leaves the corrupt file untouched for the owner to repair.
        assert_eq!(fs::read(&path).unwrap(), bad);
    }
}

#[test]
fn store_contains_only_view_choices_per_agent_id() {
    let tmp = temp("only-views");
    remember_view(&tmp.0, "pi-builder", View::Terminal).unwrap();
    let text = fs::read_to_string(preferences_path(&tmp.0)).unwrap();
    let parsed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed, json!({"version":1,"views":{"pi-builder":"terminal"}}));
    for forbidden in ["transcript", "conversation", "sessionId", "token", "secret", "command", "args"] {
        assert!(!text.contains(forbidden), "store leaked field {forbidden}: {text}");
    }
    // The write API accepts only an agent ID and a view, never extra payloads.
    assert!(remember_view(&tmp.0, "../escape", View::Chat).is_err());
    assert!(resolve_for(&tmp.0, "../escape", caps(ChatCapability::Verified, true), None).is_err());
    let reloaded = load_preferences(&tmp.0).unwrap();
    assert_eq!(reloaded.get("pi-builder"), Some(View::Terminal));
    assert_eq!(reloaded.get("../escape"), None);
    let entries: Vec<_> = fs::read_dir(&tmp.0).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(entries, vec![std::ffi::OsString::from("session_view_preferences.json")]);
}
