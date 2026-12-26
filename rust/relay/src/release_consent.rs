//! Interactive, installation-bound consent shared with the Python updater.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, IsTerminal, Read, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
    },
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) fn random_hex() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| e.to_string())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
// Python's json.dumps defaults to ensure_ascii=True, including surrogate pairs.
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
fn open_private(path: &Path, create: bool) -> Result<File, String> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .mode(0o600)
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
            let f = open_private(&path, false)?;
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
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn record(
    state: &Path,
    installation: &Path,
    identity: &Value,
    now: f64,
) -> Result<Value, String> {
    prepare_state(state)?;
    let lock = open_private(&state.join("consent.lock"), true)?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err("cannot lock consent state".into());
    }
    let consent = json!({"schema":"agent-relay.consent/v1", "repository":identity["repository"], "tag":identity["tag"], "commit":identity["commit"], "identityDigest":digest(identity), "identity":identity, "installation":installation.to_str().ok_or("installation path is not UTF-8")?, "device":device(state)?, "nonce":random_hex()?, "issuedAt":now, "expiresAt":now + 900.0, "consumed":false});
    let payload = consent.to_string();
    if payload.len() > 65536 {
        return Err("consent record exceeds size limit".into());
    }
    atomic_write(&state.join("consent.json"), payload.as_bytes())?;
    Ok(consent)
}
pub(crate) fn check_consumed(
    state: &Path,
    installation: &Path,
    identity: &Value,
) -> Result<(), String> {
    let device_file = open_private(&state.join("device-id"), false)?;
    let mut device_id = String::new();
    device_file
        .take(129)
        .read_to_string(&mut device_id)
        .map_err(|_| "invalid device id")?;
    let device_id = device_id.trim();
    if device_id.len() != 32
        || !device_id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err("invalid device id".into());
    }
    let file = open_private(&state.join("consent.json"), false)?;
    let mut bytes = Vec::new();
    file.take(65537)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read consent")?;
    if bytes.len() > 65536 {
        return Err("consent record exceeds size limit".into());
    }
    let crate::release_manifest::Strict(consent) =
        serde_json::from_slice(&bytes).map_err(|_| "invalid consent")?;
    let nonce = consent["nonce"].as_str().unwrap_or("");
    if !(32..=128).contains(&nonce.len())
        || !nonce
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        || consent["schema"] != "agent-relay.consent/v1"
        || !consent["identity"].is_object()
        || digest(&consent["identity"]) != digest(identity)
        || consent["identityDigest"] != digest(identity)
        || consent["tag"] != identity["tag"]
        || consent["commit"] != identity["commit"]
        || consent["installation"].as_str() != installation.to_str()
        || consent["device"] != device_id
        || consent["consumed"] != true
    {
        return Err("consumed consent does not match release and installation".into());
    }
    Ok(())
}
pub(crate) fn consume(
    state: &Path,
    installation: &Path,
    identity: &Value,
    now: Option<f64>,
) -> Result<(), String> {
    prepare_state(state)?;
    let lock = open_private(&state.join("consent.lock"), true)?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err("cannot lock consent state".into());
    }
    let now = match now {
        Some(value) => value,
        None => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_secs_f64(),
    };
    let file = open_private(&state.join("consent.json"), false)?;
    let mut bytes = Vec::new();
    file.take(65537)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 65536 {
        return Err("consent record exceeds size limit".into());
    }
    let crate::release_manifest::Strict(mut consent) =
        serde_json::from_slice(&bytes).map_err(|e| format!("invalid consent: {e}"))?;
    let issued = consent["issuedAt"]
        .as_f64()
        .ok_or("invalid consent timestamp")?;
    let expires = consent["expiresAt"]
        .as_f64()
        .ok_or("invalid consent timestamp")?;
    let nonce = consent["nonce"].as_str().unwrap_or("");
    if !(32..=128).contains(&nonce.len())
        || !nonce
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        || consent["schema"] != "agent-relay.consent/v1"
        || !consent["identity"].is_object()
        || digest(&consent["identity"]) != digest(identity)
        || consent["identityDigest"] != digest(identity)
        || consent["repository"] != identity["repository"]
        || consent["tag"] != identity["tag"]
        || consent["commit"] != identity["commit"]
        || consent["installation"].as_str() != installation.to_str()
        || consent["device"] != device(state)?
        || issued > now
        || expires > issued + 900.0
        || now >= expires
        || consent["consumed"] != false
    {
        return Err("consent is invalid, expired, consumed, or does not match this release and installation; approve again".into());
    }
    consent["consumed"] = json!(true);
    consent["consumedAt"] = json!(now);
    atomic_write(&state.join("consent.json"), consent.to_string().as_bytes())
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
fn prompt(message: &str) -> Result<String, String> {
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
pub fn approve(tag: &str, installation: &Path) -> Result<(), String> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(
            "approval needs an interactive terminal; refusing a non-interactive path".into(),
        );
    }
    let installation =
        fs::canonicalize(installation).map_err(|e| format!("cannot resolve installation: {e}"))?;
    if !installation.join("src/release_identity.py").is_file()
        || !installation.join("src/safe_update.py").is_file()
    {
        return Err("installation must contain the Python updater".into());
    }
    let identity = crate::release_identity::inspect(tag)?;
    println!("Release identity (does not install anything):");
    for key in [
        "repository",
        "releaseId",
        "tag",
        "commit",
        "assetId",
        "manifestDigest",
        "publishedAt",
        "assetUpdatedAt",
    ] {
        println!("  {key}: {}", ascii_json(&identity[key]));
    }
    println!(
        "  installation: {}",
        ascii_json(&json!(installation
            .to_str()
            .ok_or("installation path is not UTF-8")?))
    );
    let version = prompt("Type the exact release version to approve: ")?;
    let commit = prompt("Type the exact 40-character commit to approve: ")?;
    let confirm =
        prompt("Type the word approve (this records consent only; nothing is installed): ")?;
    check_answers(
        tag,
        identity["commit"].as_str().unwrap_or(""),
        &version,
        &commit,
        &confirm,
    )?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs_f64();
    let consent = record(&state_dir()?, &installation, &identity, now)?;
    println!(
        "Consent recorded for {} until {}. Nothing was installed.",
        identity["tag"], consent["expiresAt"]
    );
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
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn approve_verified_typed(
    state: &Path,
    installation: &str,
    cand: &crate::release_notices::Candidate,
    typed_version: &str,
    typed_commit: &str,
    typed_confirm: &str,
    now: i64,
) -> Result<crate::release_notices::Approval, String> {
    if worker_context_present() {
        return Err("approval is available only to the relay owner".into());
    }
    check_answers(&cand.version, &cand.commit, typed_version, typed_commit, typed_confirm)?;
    crate::release_notices::approve_verified(
        state, installation, cand, crate::release_notices::Surface::Cli, now,
    )
}

/// Human CLI wrapper: interactive TTY only, prints the exact release
/// identity, reads the three typed answers, records consent. Nothing is
/// downloaded or installed here.
pub(crate) fn approve_release(state: &Path, installation: &str, cand: &crate::release_notices::Candidate, now: i64) -> Result<crate::release_notices::Approval, String> {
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
    check_answers(&cand.version, &cand.commit, &typed_version, &typed_commit, &typed_confirm)?;
    crate::release_notices::approve_verified(state, installation, cand, crate::release_notices::Surface::Cli, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn python_consumes_record_once() {
        let state = std::env::temp_dir().join(format!("relay-consent-{}", random_hex().unwrap()));
        let installation =
            fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap();
        let identity = json!({"repository":"Ami-Khokhar/agent-relay", "releaseId":1, "tag":"1.2.3", "commit":"a".repeat(40), "assetId":2, "manifestDigest":"b".repeat(64), "publishedAt":"é", "assetUpdatedAt":"now"});
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        record(&state, &installation, &identity, now).unwrap();
        let script = "import json,sys,time\nsys.path.insert(0,sys.argv[1]+'/src')\nimport release_identity as r\ni=json.loads(sys.argv[3])\nr.consume_consent(i,state_dir=sys.argv[2],now=time.time())\ntry: r.consume_consent(i,state_dir=sys.argv[2],now=time.time())\nexcept r.UpdateError: pass\nelse: raise AssertionError('replay accepted')";
        let output = std::process::Command::new("python3")
            .arg("-c")
            .arg(script)
            .arg(&installation)
            .arg(&state)
            .arg(identity.to_string())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        fs::remove_dir_all(state).unwrap();
    }
    #[test]
    fn oversized_record_does_not_replace_existing_consent() {
        let state = std::env::temp_dir().join(format!("relay-consent-{}", random_hex().unwrap()));
        let identity = json!({"repository":"x", "tag":"1.2.3", "commit":"a".repeat(40), "publishedAt":"x".repeat(70000)});
        prepare_state(&state).unwrap();
        fs::write(state.join("consent.json"), "existing").unwrap();
        assert!(record(&state, Path::new("/tmp"), &identity, 0.0).is_err());
        assert_eq!(
            fs::read_to_string(state.join("consent.json")).unwrap(),
            "existing"
        );
        fs::remove_dir_all(state).unwrap();
    }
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
        use crate::release_notices::{store_candidate, Candidate};
        assert!(approval_context_allowed(false, false, false));
        assert!(!approval_context_allowed(true, false, false));
        assert!(!approval_context_allowed(false, true, false));
        assert!(!approval_context_allowed(false, false, true));
        let state = std::env::temp_dir().join(format!("relay-notices-consent-{}", random_hex().unwrap()));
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
        assert_eq!(crate::release_notices::approval_for_activation(&state, "/inst", &cand.identity_digest, now).unwrap_err(), "not_approved");
        let approval = approve_verified_typed(&state, "/inst", &cand, "1.2.0", &"a".repeat(40), "approve", now).unwrap();
        assert_eq!(approval.surface, "cli");
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn rejects_unsafe_device_and_state_symlink() {
        use std::os::unix::fs::symlink;
        let state = std::env::temp_dir().join(format!("relay-consent-{}", random_hex().unwrap()));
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
