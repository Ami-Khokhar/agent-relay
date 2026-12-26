//! Abort a prepared transaction after proving its recorded drain and state.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
    },
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const DRAIN: &str = "/v1/admin/update/drain";

fn remove(path: &Path) -> Result<(), String> {
    fs::remove_file(path).map_err(|_| "cannot remove update state; recover manually")?;
    File::open(path.parent().ok_or("invalid update state path")?)
        .and_then(|f| f.sync_all())
        .map_err(|_| "cannot sync update directory; recover manually".into())
}

pub(crate) fn abort(transaction: &str) -> Result<Value, String> {
    let state = crate::release_consent::state_dir()?;
    let state = crate::release_checkout::private_dir(&state)?;
    let update = state.join("update");
    crate::release_checkout::private_dir(&update)?;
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
        return Err("transaction lock must be a user-owned regular file".into());
    }
    lock.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|_| "cannot secure transaction lock")?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("another updater owns the transaction lock".into());
    }
    // Inspect and bind both files under the same lock used for the entire abort.
    crate::release_status::status()?;
    let journal_path = update.join("transaction.json");
    let barrier_path = update.join("admission-barrier.json");
    let mut record =
        crate::release_status::record(&journal_path, "agent-relay.update-transaction/v1")?
            .ok_or("no update transaction is recorded")?;
    if record["transactionId"] != transaction {
        return Err("recorded transaction does not match; refusing abort".into());
    }
    if !["prepared", "draining"].contains(&record["phase"].as_str().unwrap_or("")) {
        return Err("abort only accepts prepared or draining transactions; use release recover for terminal or later phases".into());
    }
    if crate::release_status::record(&barrier_path, "agent-relay.update-barrier/v1")?.is_none() {
        let barrier = json!({"schema":"agent-relay.update-barrier/v1", "transactionId":transaction, "phase":record["phase"], "revision":record["revision"], "binding":record["binding"]});
        crate::release_consent::atomic_write(&barrier_path, barrier.to_string().as_bytes())?;
    }
    // Refresh on every attempt, including after an interrupted prior refresh.
    let reply = crate::client::request("POST", "/v1/admin/update/state", None)
        .map_err(|_| "barrier refresh failed; retry abort")?;
    if reply["admissionClosed"] != true || reply["barrier"]["transactionId"] != transaction {
        return Err(
            "relay did not confirm this transaction closes admission; recover manually".into(),
        );
    }
    let refs = record["state"]
        .as_array()
        .ok_or("transaction has invalid state references; recover manually")?;
    for point in refs {
        let path = point["path"].as_str().ok_or("invalid state reference")?;
        let bytes = crate::release_status::read(Path::new(path), 1024 * 1024)?
            .ok_or("update state reference missing; recover manually")?;
        if point["digest"].as_str() != Some(&format!("{:x}", Sha256::digest(&bytes))) {
            return Err("update state reference changed; recover manually".into());
        }
    }
    let revision = record["revision"]
        .as_str()
        .ok_or("invalid revision")?
        .to_owned();
    let health = crate::client::request("GET", "/healthz", None)?;
    let running = health["revision"]
        .as_str()
        .or_else(|| health["revision"]["commit"].as_str());
    if running != Some(revision.as_str()) {
        return Err("running relay revision differs; recover manually".into());
    }
    let drain = &record["drain"];
    let cap = drain["capability"]
        .as_str()
        .filter(|v| v.len() >= 32)
        .ok_or("missing drain capability; recover manually")?;
    if drain["revision"] != revision {
        return Err("drain revision differs; recover manually".into());
    }
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("transactionId", transaction)
        .append_pair("revision", &revision)
        .append_pair("capability", cap)
        .finish();
    let held = match crate::client::owner_request(
        "GET",
        &format!("{DRAIN}?{query}"),
        None,
        Duration::from_secs(10),
    ) {
        Ok(value) => {
            if !crate::release_drain::state(&value, transaction, &revision)? {
                return Err("drain is not quiescent; retry abort when idle".into());
            }
            true
        }
        Err(e) if e.code.as_deref() == Some("drain_not_held") => false,
        Err(_) => {
            return Err("cannot prove drain ownership; hold remains; recover manually".into())
        }
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "invalid clock")?
        .as_secs_f64();
    let evidence = record["evidence"]
        .as_array_mut()
        .ok_or("invalid transaction evidence")?;
    evidence.push(json!({"phase":"rolled_back", "at":now, "reason":"operator recover-abort"}));
    record["phase"] = json!("rolled_back");
    record["updatedAt"] = json!(now);
    // The candidate was never installed, so nothing needs the snapshot.
    crate::release_snapshot::remove_snapshot(&state, transaction)?;
    // The live journal alone closes admission while the barrier is removed.
    remove(&barrier_path)?;
    crate::release_consent::atomic_write(&journal_path, record.to_string().as_bytes())?;
    if held {
        crate::release_drain::release(transaction, &record["drain"])
            .map_err(|_| "abort recorded but drain release failed; use release recover to retry")?;
    }
    let reply = crate::client::request("POST", "/v1/admin/update/state", None)
        .map_err(|_| "abort recorded but admission refresh failed; use release recover to retry")?;
    if reply["admissionClosed"] != false {
        return Err(
            "abort recorded but admission is still closed; use release recover to retry".into(),
        );
    }
    remove(&journal_path)?;
    Ok(
        json!({"transactionId":transaction, "phase":"rolled_back", "released":held, "admissionClosed":false}),
    )
}
