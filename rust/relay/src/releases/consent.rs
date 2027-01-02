use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, IsTerminal, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub(crate) fn random_hex() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| e.to_string())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
// Stored approvals carry the hash of this text: ASCII only, with surrogate pairs.
fn ascii_json(identity: &Value) -> String {
    let encoded = serde_json::to_string(identity).expect("identity is JSON");
    let mut ascii = String::new();
    for c in encoded.chars() {
        if c.is_ascii() && c != '\u{7f}' {
            ascii.push(c);
        } else {
            let mut units = [0; 2];
            for unit in c.encode_utf16(&mut units) {
                ascii.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    ascii
}
pub(crate) fn digest(identity: &Value) -> String {
    format!("{:x}", Sha256::digest(ascii_json(identity).as_bytes()))
}
fn private_file(file: &File) -> Result<(), String> {
    let m = file.metadata().map_err(|e| e.to_string())?;
    if !m.is_file() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
        return Err("state file is not a private regular file owned by this user".into());
    }
    Ok(())
}
pub(crate) fn state_dir() -> Result<PathBuf, String> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state")))
        .ok_or("cannot determine state directory")?;
    if !base.is_absolute() {
        return Err("state directory must be an absolute owner path".into());
    }
    Ok(base.join("agent-relay"))
}
pub(crate) fn prepare_state(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("consent state must be absolute".into());
    }
    let mut existing = path;
    while !existing.exists() {
        existing = existing.parent().ok_or("invalid consent state path")?;
    }
    if fs::canonicalize(existing).map_err(|e| e.to_string())? != existing {
        return Err("consent state resolves elsewhere".into());
    }
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("consent state is a symlink".into());
    }
    fs::create_dir_all(path).map_err(|e| format!("cannot prepare consent state: {e}"))?;
    let m = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } {
        return Err("consent state is not a directory owned by this user".into());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    if fs::canonicalize(path).map_err(|e| e.to_string())? != path {
        return Err(
            "consent state resolves elsewhere; use an absolute, canonical state path".into(),
        );
    }
    Ok(())
}
fn open_private(path: &Path) -> Result<File, String> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| e.to_string())?;
    private_file(&f)?;
    Ok(f)
}
pub(crate) fn device(state: &Path) -> Result<String, String> {
    let path = state.join("device-id");
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
    {
        Ok(mut f) => {
            let id = random_hex()?;
            f.write_all(id.as_bytes()).map_err(|e| e.to_string())?;
            Ok(id)
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let f = open_private(&path)?;
            let mut id = String::new();
            f.take(128)
                .read_to_string(&mut id)
                .map_err(|e| e.to_string())?;
            let id = id.trim();
            if id.len() != 32
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            {
                return Err("device id is corrupt".into());
            }
            Ok(id.to_owned())
        }
        Err(e) => Err(format!("cannot create device id: {e}")),
    }
}
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temp = path.with_extension(format!("{}.tmp", random_hex()?));
    let result = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temp)
            .map_err(|e| e.to_string())?;
        f.write_all(bytes)
            .and_then(|_| f.sync_all())
            .map_err(|e| e.to_string())?;
        fs::rename(&temp, path).map_err(|e| e.to_string())?;
        File::open(path.parent().ok_or("missing parent")?)
            .and_then(|f| f.sync_all())
            .map_err(|e| e.to_string())
    })();
    let _ = fs::remove_file(temp);
    result
}
pub(crate) fn prompt(message: &str) -> Result<String, String> {
    print!("{message}");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut answer = String::new();
    io::stdin()
        .read_line(&mut answer)
        .map_err(|e| e.to_string())?;
    if answer.ends_with('\n') {
        answer.pop();
        if answer.ends_with('\r') {
            answer.pop();
        }
    }
    Ok(answer)
}
fn check_answers(
    tag: &str,
    commit: &str,
    version: &str,
    typed_commit: &str,
    confirm: &str,
) -> Result<(), String> {
    if version != tag || typed_commit != commit || confirm != "approve" {
        return Err("typed identity or confirmation did not match; nothing was recorded".into());
    }
    Ok(())
}
/// Pure worker-context gate for verified approval: any worker, team or
/// parent-task environment refuses. Pure so tests need no env mutation.
pub(crate) fn approval_context_allowed(has_worker: bool, has_team: bool, has_parent: bool) -> bool {
    !has_worker && !has_team && !has_parent
}

fn worker_context_present() -> bool {
    !approval_context_allowed(
        std::env::var_os("AGENT_RELAY_WORKER_TOKEN").is_some(),
        std::env::var_os("AGENT_RELAY_TEAM_TOKEN").is_some(),
        std::env::var_os("AGENT_RELAY_PARENT_TASK_ID").is_some(),
    )
}

/// Typed-answer core for verified-release approval (CLI surface). Reuses
/// the strict `check_answers` semantics: exact version, exact 40-hex
/// commit, exact `approve`; no extra whitespace is trimmed.
pub(crate) fn approve_verified_typed(
    state: &Path,
    installation: &str,
    cand: &crate::releases::notices::Candidate,
    typed_version: &str,
    typed_commit: &str,
    typed_confirm: &str,
    now: i64,
) -> Result<crate::releases::notices::Approval, String> {
    if worker_context_present() {
        return Err("approval is available only to the relay owner".into());
    }
    check_answers(&cand.version, &cand.commit, typed_version, typed_commit, typed_confirm)?;
    crate::releases::notices::approve_verified(
        state, installation, cand, crate::releases::notices::Surface::Cli, now,
    )
}

/// Human CLI wrapper: interactive TTY only, prints the exact release
/// identity, reads the three typed answers, records consent. Nothing is
/// downloaded or installed here.
pub(crate) fn approve_release(state: &Path, installation: &str, cand: &crate::releases::notices::Candidate, now: i64) -> Result<crate::releases::notices::Approval, String> {
    if worker_context_present() {
        return Err("approval is available only to the relay owner".into());
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("approval needs an interactive terminal; refusing a non-interactive path".into());
    }
    println!("Release identity (does not install anything):");
    for (key, value) in [
        ("version", cand.version.clone()),
        ("tag", cand.tag.clone()),
        ("commit", cand.commit.clone()),
        ("platform", cand.platform.clone()),
        ("severity", cand.severity.clone()),
        ("artifactDigest", cand.artifact_sha256.clone()),
        ("manifestDigest", cand.manifest_digest.clone()),
        ("identityDigest", cand.identity_digest.clone()),
    ] {
        println!("  {key}: {value}");
    }
    if !cand.notes.is_empty() {
        println!("  notes: {}", cand.notes);
    }
    let typed_version = prompt("Type the exact release version to approve: ")?;
    let typed_commit = prompt("Type the exact 40-character commit to approve: ")?;
    let typed_confirm = prompt("Type the word approve (this records consent only; nothing is installed): ")?;
    approve_verified_typed(state, installation, cand, &typed_version, &typed_commit, &typed_confirm, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn requires_each_exact_answer() {
        assert!(check_answers("1.2.3", "abc", "1.2.3", "abc", "approve").is_ok());
        for (v, c, a) in [
            (" 1.2.3", "abc", "approve"),
            ("1.2.3", "ABC", "approve"),
            ("1.2.3", "abc", "approve "),
        ] {
            assert!(check_answers("1.2.3", "abc", v, c, a).is_err());
        }
        assert_eq!(ascii_json(&json!("\u{7f}")), "\"\\u007f\"");
    }

    #[test]
    fn typed_approval_requires_exact_answers_and_owner_context() {
        use crate::releases::notices::{store_candidate, Candidate};
        assert!(approval_context_allowed(false, false, false));
        assert!(!approval_context_allowed(true, false, false));
        assert!(!approval_context_allowed(false, true, false));
        assert!(!approval_context_allowed(false, false, true));
        let state = crate::testing::temp_dir().join(format!("relay-notices-consent-{}", random_hex().unwrap()));
        let state = fs::canonicalize(state.parent().unwrap()).unwrap().join(state.file_name().unwrap());
        let cand = Candidate {
            repository: "Ami-Khokhar/agent-relay".into(), version: "1.2.0".into(),
            tag: "v1.2.0".into(), commit: "a".repeat(40), platform: "linux-x86_64".into(),
            severity: "routine".into(), category: "feature".into(), sequence: 61,
            metadata_digest: "d".repeat(64), identity_digest: "id-typed".into(),
            artifact_sha256: "b".repeat(64), manifest_digest: "c".repeat(64),
            notes: String::new(), expires_at: 4_000_000_000, affected_versions: vec![],
            data_schema: 1, reads_data_schemas: vec![1],
            artifact_name: "agent-relay-native-linux-x86_64.tar.gz".into(), artifact_size: 10,
        };
        let now = 1_700_001_000;
        store_candidate(&state, "/inst", "1.0.0", &cand, now).unwrap();
        // Each wrong answer is refused and records nothing.
        for (v, cm, a) in [("1.2.1", "a".repeat(40).as_str(), "approve"), ("1.2.0", "b".repeat(40).as_str(), "approve"), ("1.2.0", "a".repeat(40).as_str(), "yes"), (" 1.2.0", "a".repeat(40).as_str(), "approve")] {
            assert!(approve_verified_typed(&state, "/inst", &cand, v, cm, a, now).is_err(), "{v} {cm} {a}");
        }
        assert_eq!(crate::releases::notices::approval_for_activation(&state, "/inst", &cand.identity_digest, now).unwrap_err(), "not_approved");
        let approval = approve_verified_typed(&state, "/inst", &cand, "1.2.0", &"a".repeat(40), "approve", now).unwrap();
        assert_eq!(approval.surface, "cli");
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn rejects_unsafe_device_and_state_symlink() {
        use std::os::unix::fs::symlink;
        let state = crate::testing::temp_dir().join(format!("relay-consent-{}", random_hex().unwrap()));
        prepare_state(&state).unwrap();
        symlink("/dev/null", state.join("device-id")).unwrap();
        assert!(device(&state).is_err());
        let link = state.with_extension("link");
        symlink(&state, &link).unwrap();
        assert!(prepare_state(&link).is_err());
        assert!(prepare_state(&link.join("child")).is_err());
        assert!(!state.join("child").exists());
        fs::remove_file(link).unwrap();
        fs::remove_dir_all(state).unwrap();
    }
}
