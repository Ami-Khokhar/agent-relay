//! Prepare a Python-compatible transaction without activating it.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
    },
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn prepare(stage: &Path, installation: &Path, tag: &str) -> Result<Value, String> {
    let state = crate::release_consent::state_dir()?;
    let state = crate::release_checkout::private_dir(&state)?;
    let staging = crate::release_checkout::private_dir(&state.join("staging"))?;
    let stage = crate::release_checkout::private_dir(stage)?;
    if stage.parent() != Some(staging.as_path()) {
        return Err("stage must be directly inside state/staging".into());
    }
    let identity = crate::release_identity::inspect(tag)?;
    let (receipt, _) =
        crate::release_receipt::verify_bound(identity.to_string().as_bytes(), &stage)?;
    let checkout = crate::release_checkout::inspect(installation)?;
    if receipt["sourceRoot"] != checkout["root"] || receipt["sourceCommit"] != checkout["commit"] {
        return Err("stage does not match the current installation and revision".into());
    }
    crate::release_consent::check_consumed(
        &state,
        Path::new(checkout["root"].as_str().ok_or("invalid checkout")?),
        &identity,
    )?;
    persist(
        &state,
        &stage,
        &receipt,
        &identity,
        crate::release_drain::acquire,
        crate::release_drain::release,
        crate::release_consent::atomic_write,
    )
}

fn persist(
    state: &Path,
    stage: &Path,
    receipt: &Value,
    identity: &Value,
    acquire: impl FnOnce(&str, &str) -> Result<Value, String>,
    release: impl FnOnce(&str, &Value) -> Result<(), String>,
    write: impl Fn(&Path, &[u8]) -> Result<(), String>,
) -> Result<Value, String> {
    let transaction = format!("update-{}", uuid::Uuid::new_v4().simple());
    let update = state.join("update");
    crate::release_consent::prepare_state(&update)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(update.join("transaction.lock"))
        .map_err(|_| "cannot open transaction lock")?;
    let meta = lock
        .metadata()
        .map_err(|_| "cannot inspect transaction lock")?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } {
        return Err("transaction lock is not a user-owned regular file".into());
    }
    lock.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|_| "cannot secure transaction lock")?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("another updater owns the transaction lock".into());
    }
    for name in ["transaction.json", "admission-barrier.json"] {
        match fs::symlink_metadata(update.join(name)) {
            Ok(_) => {
                return Err(format!(
                    "{name} already exists; recover it before preparing"
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err(format!("cannot inspect {name}")),
        }
    }
    let device =
        crate::release_status::read(&state.join("device-id"), 128)?.ok_or("missing device id")?;
    let device = std::str::from_utf8(&device)
        .map_err(|_| "invalid device id")?
        .trim();
    if device.len() != 32
        || !device
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err("invalid device id".into());
    }
    let paths = [state.join("consent.json"), stage.join("stage-receipt.json")];
    let mut references = Vec::new();
    for path in paths {
        let bytes = crate::release_status::read(&path, 1024 * 1024)?
            .ok_or("missing update state reference")?;
        references.push(
            json!({"path":path.to_str().ok_or("invalid state path")?, "digest":hash(&bytes)}),
        );
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "invalid clock")?
        .as_secs_f64();
    let binding = json!({"device":device,"root":hash(state.to_str().ok_or("invalid state path")?.as_bytes())});
    let acquired = acquire(
        &transaction,
        receipt["sourceCommit"].as_str().ok_or("invalid checkout")?,
    )?;
    let record = json!({"schema":"agent-relay.update-transaction/v1", "transactionId":transaction, "phase":"prepared", "revision":acquired["revision"], "target":{"identity":identity,"identityDigest":receipt["identityDigest"]}, "stage":{"path":receipt["stage"]}, "inventory":{"sourceRoot":receipt["sourceRoot"],"sourceCommit":receipt["sourceCommit"]}, "state":references, "drain":acquired, "binding":binding, "createdAt":now, "updatedAt":now, "evidence":[]});
    let barrier = json!({"schema":"agent-relay.update-barrier/v1", "transactionId":transaction, "phase":"prepared", "revision":record["revision"], "binding":binding});
    let save = || -> Result<(), String> {
        write(
            &update.join("transaction.json"),
            record.to_string().as_bytes(),
        )?;
        write(
            &update.join("admission-barrier.json"),
            barrier.to_string().as_bytes(),
        )?;
        Ok(())
    };
    if save().is_err() {
        let release = match release(&transaction, &acquired) {
            Ok(()) => "hold released",
            Err(_) => "hold may remain until relay restart",
        };
        let survivor = if update.join("transaction.json").exists() {
            "; prepared journal survives; use recover-abort"
        } else {
            ""
        };
        return Err(format!(
            "could not write transaction state; {release}{survivor} (transaction {transaction})"
        ));
    }
    Ok(
        json!({"transactionId":transaction,"phase":"prepared","revision":record["revision"],"stage":receipt["stage"]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn prepared_journal_is_readable_by_python_and_refuses_a_second_transaction() {
        let state = std::env::temp_dir().join(format!("relay-prepare-{}", uuid::Uuid::new_v4()));
        crate::release_consent::prepare_state(&state).unwrap();
        let stage = state.join("stage");
        crate::release_consent::prepare_state(&stage).unwrap();
        for (path, bytes) in [
            (state.join("device-id"), "a".repeat(32)),
            (state.join("consent.json"), "consent".into()),
            (stage.join("stage-receipt.json"), "receipt".into()),
        ] {
            crate::release_consent::atomic_write(&path, bytes.as_bytes()).unwrap();
        }
        let receipt = json!({"sourceCommit":"b".repeat(40),"sourceRoot":"/source","stage":stage,"identityDigest":"c".repeat(64)});
        let identity = json!({"tag":"v1.2.3"});
        let acquire = |id: &str, rev: &str| {
            Ok(
                json!({"transactionId":id,"revision":rev,"capability":"d".repeat(64),"createdHere":true}),
            )
        };
        let out = persist(
            &state,
            &stage,
            &receipt,
            &identity,
            acquire,
            |_, _| Ok(()),
            crate::release_consent::atomic_write,
        )
        .unwrap();
        let script = r#"import sys
from pathlib import Path
sys.path.insert(0, str(Path.cwd().parents[1] / 'src'))
import update_transaction as tx
state = Path(sys.argv[1])
record = tx.read_journal(state)
assert record['transactionId'] == sys.argv[2]
assert record['phase'] == 'prepared'
assert record['binding'] == tx.install_fingerprint(state)
assert record['state'] == tx._external_references({'stage': sys.argv[3]}, state)
import json
assert json.loads((state / 'update' / tx.BARRIER_NAME).read_text()) == tx._record_barrier(record)
"#;
        let output = std::process::Command::new("python3")
            .arg("-c")
            .arg(script)
            .arg(&state)
            .arg(out["transactionId"].as_str().unwrap())
            .arg(&stage)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let called = Cell::new(false);
        assert!(persist(
            &state,
            &stage,
            &receipt,
            &identity,
            |_, _| {
                called.set(true);
                Err("unexpected acquire".into())
            },
            |_, _| Ok(()),
            crate::release_consent::atomic_write
        )
        .is_err());
        assert!(!called.get());
        fs::remove_file(state.join("update/transaction.json")).unwrap();
        fs::remove_file(state.join("update/admission-barrier.json")).unwrap();
        let released = Cell::new(false);
        let error = persist(
            &state,
            &stage,
            &receipt,
            &identity,
            acquire,
            |_, _| {
                released.set(true);
                Ok(())
            },
            |path, bytes| {
                if path.ends_with("admission-barrier.json") {
                    Err("injected failure".into())
                } else {
                    crate::release_consent::atomic_write(path, bytes)
                }
            },
        )
        .unwrap_err();
        assert!(released.get());
        assert!(error.contains("prepared journal survives"));
        assert!(state.join("update/transaction.json").exists());
        fs::remove_dir_all(state).unwrap();
    }
}
