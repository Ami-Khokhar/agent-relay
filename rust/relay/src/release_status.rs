//! Read-only inspection of Python's durable update transaction state.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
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
    let crate::release_manifest::Strict(v) =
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

pub(crate) fn recoverable_barrier_phase(journal: &str, barrier: &str) -> bool {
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

pub(crate) fn status() -> Result<Value, String> {
    status_at(&crate::release_consent::state_dir()?, false)
}
pub(crate) fn status_native(state: &Path) -> Result<Value, String> {
    status_at(state, true)
}
fn status_at(state: &Path, native: bool) -> Result<Value, String> {
    // Missing state is normal and must not create any directories or files.
    match fs::symlink_metadata(&state) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(json!({"transaction": null})),
        Err(_) => return Err("cannot inspect update state directory".into()),
        Ok(_) => {}
    }
    let state = crate::release_checkout::private_dir(state)?;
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
    crate::release_checkout::private_dir(&update)?;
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
        if native {
            if let Some(intent) = crate::release_package_operations::intent_for_status(&state)? {
                let id = intent["transactionId"].as_str().unwrap();
                return Ok(json!({"transaction": {
                    "transactionId": id,
                    "phase": "interrupted",
                    "revision": intent["revision"],
                    "next": format!("agent-relay release recover-native {id}")
                }}));
            }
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
    let command = if native {
        "recover-native"
    } else if ["prepared", "draining"].contains(&phase) {
        "recover-abort"
    } else {
        "recover"
    };
    let snapshot = update.join(id).join("snapshot/manifest.json");
    let mut transaction = json!({"transactionId": id, "phase": phase, "revision": journal["revision"], "next": format!("agent-relay release {command} -- '{id}'")});
    if snapshot.exists() {
        transaction["snapshot"] = json!(snapshot);
        if phase == "recovery_required" {
            transaction["next"] = json!(format!("agent-relay release {command} -- '{id}'; neither version is proven healthy: recovery verifies and restores this transaction's snapshot and prior executable, then re-verifies revision and schema"));
        }
    }
    Ok(json!({"transaction": transaction}))
}
