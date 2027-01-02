use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

const LIMIT: u64 = 256 * 1024;

pub(crate) fn read(path: &Path, limit: u64) -> Result<Option<Vec<u8>>, String> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(
                "cannot open private update state; inspect permissions and recover manually".into(),
            )
        }
    };
    let meta = file.metadata().map_err(|_| "cannot inspect update state")?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err("update state must be a private regular file owned by this user".into());
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read update state")?;
    if bytes.len() as u64 > limit {
        return Err("update state exceeds size limit".into());
    }
    Ok(Some(bytes))
}
pub(crate) fn private_dir(path: &Path) -> Result<PathBuf, String> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(path)
    };
    // Check the supplied path before canonicalization so symlinked ancestors are refused.
    let mut current = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::ParentDir => {
                current.pop();
            }
            Component::CurDir => {}
            _ => {
                current.push(part);
                if fs::symlink_metadata(&current)
                    .map_err(|e| format!("directory path inaccessible: {e}"))?
                    .file_type()
                    .is_symlink()
                {
                    return Err("directory path has a symlink component".into());
                }
            }
        }
    }
    let root =
        fs::canonicalize(&absolute).map_err(|e| format!("directory path inaccessible: {e}"))?;
    let meta = fs::symlink_metadata(&root).map_err(|e| e.to_string())?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
        return Err("directory must be user-owned without group or world write access".into());
    }
    Ok(root)
}
fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
pub(crate) fn record(path: &Path, schema: &str) -> Result<Option<Value>, String> {
    let Some(bytes) = read(path, LIMIT)? else {
        return Ok(None);
    };
    let crate::releases::manifest::Strict(v) =
        serde_json::from_slice(&bytes).map_err(|_| "invalid update state JSON")?;
    let id = v["transactionId"].as_str().unwrap_or("");
    let phase = v["phase"].as_str().unwrap_or("");
    if !v.is_object()
        || v["schema"] != schema
        || id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.~-".contains(&c))
        || ![
            "prepared",
            "draining",
            "quiescent",
            "activating",
            "restarted",
            "activated",
            "recovery_required",
            "rolled_back",
        ]
        .contains(&phase)
        || !hex(v["revision"].as_str().unwrap_or(""), 40)
        || !v["binding"].is_object()
        || !hex(v["binding"]["device"].as_str().unwrap_or(""), 32)
        || !hex(v["binding"]["root"].as_str().unwrap_or(""), 64)
    {
        return Err("invalid update state shape; inspect and recover manually".into());
    }
    Ok(Some(v))
}

fn recoverable_barrier_phase(journal: &str, barrier: &str) -> bool {
    journal == barrier
        || match journal {
            "activated" | "rolled_back" => true,
            "draining" => barrier == "prepared",
            "quiescent" => barrier == "draining",
            "activating" => barrier == "quiescent",
            "restarted" => barrier == "activating",
            "recovery_required" => [
                "prepared",
                "draining",
                "quiescent",
                "activating",
                "restarted",
            ]
            .contains(&barrier),
            _ => false,
        }
}

pub(crate) fn recovery_command(journal: &Value, port: u16) -> String {
    let id = journal["transactionId"].as_str().unwrap_or_default();
    if journal["target"]["nativeBinding"].is_object() {
        return format!("agent-relay release recover-native -- '{id}'");
    }
    let checkout = Path::new(journal["inventory"]["sourceRoot"].as_str().unwrap_or_default());
    let quote = |path: &Path| crate::releases::download::quote(&path.to_string_lossy());
    let (updater, checkout) = (quote(&checkout.join("src/safe_update.py")), quote(checkout));
    let recover = match journal["phase"].as_str() {
        Some("prepared" | "draining") => "recover-abort",
        _ => "recover",
    };
    format!("git -C {checkout} checkout 3947264c && python3 {updater} {recover} --base-url http://127.0.0.1:{port} -- '{id}'")
}

pub(crate) fn status_native(state: &Path, port: u16) -> Result<Value, String> {
    // Missing state is normal and must not create any directories or files.
    match fs::symlink_metadata(&state) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(json!({"transaction": null})),
        Err(_) => return Err("cannot inspect update state directory".into()),
        Ok(_) => {}
    }
    let state = private_dir(state)?;
    if fs::metadata(&state)
        .map_err(|_| "cannot inspect state directory")?
        .mode()
        & 0o077
        != 0
    {
        return Err("state directory is not private".into());
    }
    let update = state.join("update");
    match fs::symlink_metadata(&update) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(json!({"transaction": null})),
        Err(_) => return Err("cannot inspect update state directory".into()),
        Ok(_) => {}
    }
    private_dir(&update)?;
    if fs::metadata(&update)
        .map_err(|_| "cannot inspect update directory")?
        .mode()
        & 0o077
        != 0
    {
        return Err("update directory is not private".into());
    }
    let journal = record(
        &update.join("transaction.json"),
        "agent-relay.update-transaction/v1",
    )?;
    let barrier = record(
        &update.join("admission-barrier.json"),
        "agent-relay.update-barrier/v1",
    )?;
    if journal.is_none() && barrier.is_none() {
        if let Some(intent) = crate::releases::package_operations::intent_for_status(&state)? {
            let id = intent["transactionId"].as_str().unwrap();
            return Ok(json!({"transaction": {
                "transactionId": id,
                "phase": "interrupted",
                "revision": intent["revision"],
                "next": format!("agent-relay release recover-native {id}")
            }}));
        }
        return Ok(json!({"transaction": null}));
    }
    let device = read(&state.join("device-id"), 128)?
        .ok_or("missing device id; inspect update state manually")?;
    let device = std::str::from_utf8(&device)
        .map_err(|_| "invalid device id")?
        .trim();
    if !hex(device, 32) {
        return Err("invalid device id; inspect update state manually".into());
    }
    let root = format!(
        "{:x}",
        Sha256::digest(state.to_str().ok_or("invalid state path")?.as_bytes())
    );
    for v in [&journal, &barrier].into_iter().flatten() {
        if v["binding"] != json!({"device":device,"root":root}) {
            return Err(
                "update state belongs to another device or installation; inspect manually".into(),
            );
        }
    }
    let Some(journal) = journal else {
        return Err("stale admission barrier without a transaction; inspect manually".into());
    };
    if let Some(barrier) = barrier {
        if ["transactionId", "revision", "binding"]
            .iter()
            .any(|key| journal[*key] != barrier[*key])
            || !recoverable_barrier_phase(
                journal["phase"].as_str().unwrap_or(""),
                barrier["phase"].as_str().unwrap_or(""),
            )
        {
            return Err("transaction and admission barrier disagree; inspect manually".into());
        }
    }
    let phase = journal["phase"].as_str().unwrap();
    let id = journal["transactionId"].as_str().unwrap();
    let snapshot = update.join(id).join("snapshot/manifest.json");
    let next = recovery_command(&journal, port);
    let mut transaction = json!({"transactionId": id, "phase": phase, "revision": journal["revision"], "next": next});
    if snapshot.exists() {
        transaction["snapshot"] = json!(snapshot);
        if phase == "recovery_required" {
            transaction["next"] = json!(format!("{next}; neither version is proven healthy: recovery verifies and restores this transaction's snapshot and prior executable, then re-verifies revision and schema"));
        }
    }
    Ok(json!({"transaction": transaction}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::releases::consent::atomic_write;
    use std::os::unix::fs::{symlink, PermissionsExt};

    struct State(PathBuf);
    impl State {
        fn new() -> Self {
            let root = fs::canonicalize(crate::testing::temp_dir())
                .unwrap()
                .join(format!("relay-status-{}", uuid::Uuid::new_v4()));
            for dir in [root.clone(), root.join("update")] {
                fs::create_dir(&dir).unwrap();
                fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
            }
            atomic_write(&root.join("device-id"), "a".repeat(32).as_bytes()).unwrap();
            Self(root)
        }
        fn journal(&self) -> PathBuf {
            self.0.join("update/transaction.json")
        }
        fn barrier(&self) -> PathBuf {
            self.0.join("update/admission-barrier.json")
        }
        fn put(&self, path: &Path, schema: &str, id: &str, phase: &str) {
            let root = format!("{:x}", Sha256::digest(self.0.to_str().unwrap().as_bytes()));
            let record = json!({"schema": schema, "transactionId": id, "phase": phase,
                "revision": "b".repeat(40), "binding": {"device": "a".repeat(32), "root": root},
                "target": {"nativeBinding": {}}, "drain": {"capability": "secret-capability"}});
            atomic_write(path, record.to_string().as_bytes()).unwrap();
        }
        fn put_journal(&self, id: &str, phase: &str) {
            self.put(&self.journal(), "agent-relay.update-transaction/v1", id, phase);
        }
        fn put_barrier(&self, id: &str, phase: &str) {
            self.put(&self.barrier(), "agent-relay.update-barrier/v1", id, phase);
        }
        fn status(&self) -> Result<Value, String> {
            status_native(&self.0, 43125).map(|v| v["transaction"].clone())
        }
    }
    impl Drop for State {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn missing_state_reports_no_transaction_and_creates_nothing() {
        let path = crate::testing::temp_dir().join(format!("relay-status-{}", uuid::Uuid::new_v4()));
        assert!(status_native(&path, 43125).unwrap()["transaction"].is_null());
        assert!(!path.exists());
    }

    #[test]
    fn every_phase_names_a_runnable_recovery_without_secrets_or_writes() {
        let state = State::new();
        for (phase, barrier) in [
            ("prepared", Some("prepared")),
            ("draining", Some("draining")),
            ("quiescent", Some("quiescent")),
            ("activating", Some("activating")),
            ("restarted", Some("activating")),
            ("activated", None),
            ("recovery_required", Some("recovery_required")),
            ("rolled_back", None),
        ] {
            state.put_journal("txn-test", phase);
            match barrier {
                Some(barrier) => state.put_barrier("txn-test", barrier),
                None => fs::remove_file(state.barrier()).unwrap_or_default(),
            }
            let before = fs::read(state.journal()).unwrap();
            let status = state.status().unwrap();
            assert_eq!(status["phase"], phase);
            assert_eq!(status["next"], "agent-relay release recover-native -- 'txn-test'");
            assert!(!status.to_string().contains("secret-capability"));
            assert_eq!(fs::read(state.journal()).unwrap(), before);
            assert_eq!(state.barrier().exists(), barrier.is_some());
        }
        for id in ["~", "~root", "-option", "a~b._-"] {
            state.put_journal(id, "activated");
            assert_eq!(
                state.status().unwrap()["next"],
                format!("agent-relay release recover-native -- '{id}'")
            );
        }
    }

    #[test]
    fn a_transaction_of_the_python_updater_names_the_command_of_that_updater() {
        let state = State::new();
        for (phase, command) in [
            ("prepared", "recover-abort"),
            ("draining", "recover-abort"),
            ("quiescent", "recover"),
            ("activating", "recover"),
            ("restarted", "recover"),
            ("activated", "recover"),
            ("recovery_required", "recover"),
            ("rolled_back", "recover"),
        ] {
            state.put_journal("txn-test", phase);
            let mut record: Value =
                serde_json::from_slice(&fs::read(state.journal()).unwrap()).unwrap();
            record["target"] = json!({});
            record["inventory"] = json!({"sourceRoot": "/owner's relay"});
            atomic_write(&state.journal(), record.to_string().as_bytes()).unwrap();
            assert_eq!(
                state.status().unwrap()["next"],
                format!("git -C '/owner'\\''s relay' checkout 3947264c && python3 '/owner'\\''s relay/src/safe_update.py' {command} --base-url http://127.0.0.1:43125 -- 'txn-test'")
            );
        }
    }

    #[test]
    fn refuses_state_it_cannot_trust() {
        let state = State::new();
        let good = || {
            let _ = fs::remove_file(state.journal());
            state.put_journal("txn-test", "prepared");
            state.put_barrier("txn-test", "prepared");
            atomic_write(&state.0.join("device-id"), "a".repeat(32).as_bytes()).unwrap();
            state.status().unwrap();
        };
        let oversized = vec![b' '; LIMIT as usize + 1];
        for bytes in [&b"{\"schema\":"[..], b"{\"x\": 1, \"x\": 2}", &oversized] {
            good();
            atomic_write(&state.journal(), bytes).unwrap();
            assert!(state.status().is_err());
        }
        good();
        state.put_barrier("another", "prepared");
        assert!(state.status().unwrap_err().contains("disagree"));
        good();
        atomic_write(&state.0.join("device-id"), "c".repeat(32).as_bytes()).unwrap();
        assert!(state.status().unwrap_err().contains("another device"));
        good();
        fs::set_permissions(state.journal(), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(state.status().unwrap_err().contains("private regular file"));
        good();
        fs::remove_file(state.journal()).unwrap();
        assert!(state.status().unwrap_err().contains("without a transaction"));
        symlink(state.0.join("device-id"), state.journal()).unwrap();
        assert!(state.status().is_err());
        good();
        fs::remove_file(state.barrier()).unwrap();
        assert_eq!(state.status().unwrap()["phase"], "prepared");
    }
}
