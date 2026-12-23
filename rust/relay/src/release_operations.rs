//! Locked, owner-authenticated operations for the internal update coordinator.
use crate::release_coordinator::Operations;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
    },
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const JOURNAL: &str = "agent-relay.update-transaction/v1";
const BARRIER: &str = "agent-relay.update-barrier/v1";
const DRAIN: &str = "/v1/admin/update/drain";
const TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) struct ReleaseOperations {
    state: PathBuf,
    installation: PathBuf,
    deadline: Duration,
    _lock: File,
}

impl ReleaseOperations {
    /// The lock is held until this value is dropped, across all coordinator operations.
    pub(crate) fn new(
        state: &Path,
        installation: &Path,
        deadline: Duration,
    ) -> Result<Self, String> {
        let state = crate::release_checkout::private_dir(state)?;
        let update = crate::release_checkout::private_dir(&state.join("update"))?;
        for path in [&state, &update] {
            if fs::metadata(path)
                .map_err(|_| "cannot inspect update directory")?
                .mode()
                & 0o077
                != 0
            {
                return Err("update directory must be private".into());
            }
        }
        let installation = crate::release_checkout::private_dir(installation)?;
        if deadline.is_zero() {
            return Err("revision deadline must be positive".into());
        }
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
            return Err("transaction lock must be user-owned regular file".into());
        }
        lock.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| "cannot secure transaction lock")?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("another updater owns the transaction lock".into());
        }
        Ok(Self {
            state,
            installation,
            deadline,
            _lock: lock,
        })
    }
    fn read_checked(&self) -> Result<Option<Value>, String> {
        let update = self.state.join("update");
        let record = crate::release_status::record(&update.join("transaction.json"), JOURNAL)?;
        let barrier =
            crate::release_status::record(&update.join("admission-barrier.json"), BARRIER)?;
        if record.is_none() && barrier.is_none() {
            return Ok(None);
        }
        let device = crate::release_status::read(&self.state.join("device-id"), 128)?
            .ok_or("missing device id")?;
        let device = std::str::from_utf8(&device)
            .map_err(|_| "invalid device id")?
            .trim();
        let binding = json!({"device":device, "root":format!("{:x}", Sha256::digest(self.state.to_str().ok_or("invalid state path")?.as_bytes()))});
        for item in [&record, &barrier].into_iter().flatten() {
            if item["binding"] != binding {
                return Err("update state binding differs; recovery required".into());
            }
        }
        let record = record.ok_or("barrier without transaction; recovery required")?;
        if record["phase"] == "recovery_required" && barrier.is_none() {
            return Err("missing recovery barrier; recovery required".into());
        }
        if let Some(barrier) = barrier {
            if ["transactionId", "revision", "binding"]
                .iter()
                .any(|k| record[*k] != barrier[*k])
                || (!(["activated", "rolled_back"]
                    .contains(&record["phase"].as_str().unwrap_or("")))
                    && record["phase"] != barrier["phase"])
            {
                return Err("journal and barrier disagree; recovery required".into());
            }
        }
        Ok(Some(record))
    }
    fn request(
        method: &str,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Value, crate::client::RequestError> {
        crate::client::owner_request(method, path, body, timeout)
    }
    fn drain(record: &Value, allow_absent: bool) -> Result<(), String> {
        let id = record["transactionId"]
            .as_str()
            .ok_or("missing transaction")?;
        let revision = record["revision"].as_str().ok_or("missing revision")?;
        let drain = &record["drain"];
        let cap = drain["capability"]
            .as_str()
            .filter(|v| !v.is_empty())
            .ok_or("missing drain capability")?;
        if drain["revision"] != revision
            || (!drain["transactionId"].is_null() && drain["transactionId"] != id)
        {
            return Err("drain ownership differs; recovery required".into());
        }
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("transactionId", id)
            .append_pair("revision", revision)
            .append_pair("capability", cap)
            .finish();
        match Self::request("GET", &format!("{DRAIN}?{query}"), None, TIMEOUT) {
            Ok(v) if crate::release_drain::state(&v, id, revision)? => Ok(()),
            Ok(_) => Err("drain is not quiescent; recovery required".into()),
            Err(e) if allow_absent && e.code.as_deref() == Some("drain_not_held") => Ok(()),
            Err(_) => Err("cannot prove owned drain; recovery required".into()),
        }
    }
    fn probe(revision: &str) -> Result<bool, String> {
        match Self::request("GET", "/v1/agents", None, TIMEOUT) {
            Ok(v) => Ok(v["revision"]["commit"].as_str() == Some(revision)),
            Err(e) if e.transport => Ok(false),
            Err(_) => Err("authenticated revision probe failed; recovery required".into()),
        }
    }
}

impl Operations for ReleaseOperations {
    fn read(&mut self) -> Result<Option<Value>, String> {
        self.read_checked()
    }
    fn preflight(&mut self, record: &Value) -> Result<Value, String> {
        if unsafe { libc::geteuid() } == 0 {
            return Err("activation requires an unprivileged service owner".into());
        }
        let root = self
            .installation
            .to_str()
            .ok_or("invalid installation path")?
            .to_owned();
        if record["inventory"]["sourceRoot"] != root {
            return Err("prepared installation differs".into());
        }
        let identity = &record["target"]["identity"];
        if crate::release_consent::digest(identity) != record["target"]["identityDigest"] {
            return Err("release identity digest differs".into());
        }
        self.prove_references(record)?;
        let revision = record["revision"].as_str().ok_or("missing revision")?;
        if !Self::probe(revision)? {
            return Err("running revision differs from prepared revision".into());
        }
        Self::drain(record, false)?;
        let stage = Path::new(record["stage"]["path"].as_str().ok_or("missing stage")?);
        let stage = crate::release_checkout::private_dir(stage)?;
        let staging = crate::release_checkout::private_dir(&self.state.join("staging"))?;
        if stage.parent() != Some(staging.as_path()) {
            return Err("stage is outside staging directory".into());
        }
        let (receipt, _) =
            crate::release_receipt::verify_bound(identity.to_string().as_bytes(), &stage)?;
        if receipt["sourceRoot"] != root
            || receipt["sourceCommit"] != revision
            || receipt["identityDigest"] != record["target"]["identityDigest"]
        {
            return Err("stage receipt differs from transaction".into());
        }
        let checkout = crate::release_checkout::inspect(&self.installation)?;
        if checkout["root"] != root || checkout["commit"] != revision {
            return Err("checkout differs from prepared revision".into());
        }
        crate::release_service::inspect(&self.installation)
    }
    fn transition(
        &mut self,
        id: &str,
        from: &str,
        to: &str,
        evidence: Value,
    ) -> Result<(), String> {
        crate::release_transition::transition(&self.state, id, from, to, evidence).map(|_| ())
    }
    fn note(&mut self, id: &str, evidence: Value) -> Result<(), String> {
        let mut record = self.read_checked()?.ok_or("missing recovery journal")?;
        if record["transactionId"] != id || record["phase"] != "recovery_required" {
            return Err("recovery journal differs".into());
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "invalid clock")?
            .as_secs_f64();
        let mut entry = evidence
            .as_object()
            .ok_or("invalid recovery evidence")?
            .clone();
        entry.insert("phase".into(), json!("recovery_required"));
        entry.insert("at".into(), json!(now));
        record["evidence"]
            .as_array_mut()
            .ok_or("invalid journal evidence")?
            .push(Value::Object(entry));
        record["updatedAt"] = json!(now);
        crate::release_consent::atomic_write(
            &self.state.join("update/transaction.json"),
            record.to_string().as_bytes(),
        )
    }
    fn activate_source(&mut self, record: &Value) -> Result<(), String> {
        crate::release_activation::activate(record).map(|_| ())
    }
    fn restart(&mut self, service: &Value) -> Result<(), String> {
        #[cfg(test)]
        if std::env::var_os("RELAY_ACTIVATE_CHILD").is_some() {
            return Self::request("POST", "/fixture/restart", None, TIMEOUT)
                .map(|_| ())
                .map_err(|_| "injected restart failure".into());
        }
        crate::release_service::restart(service)
    }
    fn prove_activated(&mut self, id: &str, target: &str) -> Result<(), String> {
        crate::release_proof::prove(id, target, self.deadline).map(|_| ())
    }
    fn refresh_open(&mut self) -> Result<(), String> {
        let result = Self::request("POST", "/v1/admin/update/state", None, TIMEOUT)
            .map_err(|_| "admission refresh failed; recovery required")?;
        if result["admissionClosed"] != false {
            return Err("admission remains closed; recovery required".into());
        }
        Ok(())
    }
    fn prove_references(&mut self, record: &Value) -> Result<(), String> {
        let refs = record["state"]
            .as_array()
            .filter(|v| !v.is_empty())
            .ok_or("missing state references")?;
        for item in refs {
            let path = Path::new(item["path"].as_str().ok_or("invalid state reference")?);
            let bytes =
                crate::release_status::read(path, 1024 * 1024)?.ok_or("missing state reference")?;
            if item["digest"] != format!("{:x}", Sha256::digest(&bytes)) {
                return Err("state reference changed; recovery required".into());
            }
        }
        Ok(())
    }
    fn prove_recovery_drain(&mut self, record: &Value) -> Result<(), String> {
        Self::drain(record, true)
    }
    fn restore_source(&mut self, record: &Value) -> Result<bool, String> {
        if record["inventory"]["sourceRoot"].as_str() != self.installation.to_str() {
            return Err("rollback installation differs from transaction".into());
        }
        crate::release_activation::rollback(record)?["restored"]
            .as_bool()
            .ok_or("invalid rollback result".into())
    }
    fn running_revision(&mut self, revision: &str) -> Result<bool, String> {
        Self::probe(revision)
    }
    fn await_revision(&mut self, revision: &str) -> Result<(), String> {
        let deadline = Instant::now() + self.deadline;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(
                    "restored revision not verified before deadline; recovery required".into(),
                );
            }
            match Self::request("GET", "/v1/agents", None, remaining.min(TIMEOUT)) {
                Ok(v) if v["revision"]["commit"].as_str() == Some(revision) => return Ok(()),
                Ok(_) => (),
                Err(e) if e.transport => (),
                Err(_) => {
                    return Err("authenticated revision request failed; recovery required".into())
                }
            }
            std::thread::sleep(
                Duration::from_millis(200).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
    fn release_drain(&mut self, record: &Value) -> Result<(), String> {
        let id = record["transactionId"]
            .as_str()
            .ok_or("missing transaction")?;
        let drain = &record["drain"];
        if (!drain["transactionId"].is_null() && drain["transactionId"] != id)
            || drain["revision"] != record["revision"]
            || drain["capability"]
                .as_str()
                .filter(|v| !v.is_empty())
                .is_none()
        {
            return Err("invalid drain ownership".into());
        }
        let body = json!({"transactionId":id, "revision":drain["revision"], "capability":drain["capability"]});
        match Self::request("DELETE", DRAIN, Some(&body), TIMEOUT) {
            Ok(v) if v["released"] == true && v["transactionId"] == id => (),
            Err(e) if e.code.as_deref() == Some("drain_not_held") => (),
            _ => return Err("drain release failed; recovery required".into()),
        }
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("transactionId", id)
            .append_pair("revision", drain["revision"].as_str().unwrap())
            .append_pair("capability", drain["capability"].as_str().unwrap())
            .finish();
        match Self::request("GET", &format!("{DRAIN}?{query}"), None, TIMEOUT) {
            Err(e) if e.code.as_deref() == Some("drain_not_held") => Ok(()),
            _ => Err("cannot prove drain is released; recovery required".into()),
        }
    }
    fn clear(&mut self, id: &str) -> Result<(), String> {
        let record = self.read_checked()?.ok_or("missing terminal journal")?;
        if record["transactionId"] != id
            || !["activated", "rolled_back"].contains(&record["phase"].as_str().unwrap_or(""))
        {
            return Err("refusing to clear nonterminal journal".into());
        }
        let update = self.state.join("update");
        match fs::symlink_metadata(update.join("admission-barrier.json")) {
            Ok(_) => return Err("refusing to clear while barrier exists".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err("cannot inspect barrier; refusing to clear".into()),
        }
        fs::remove_file(update.join("transaction.json"))
            .map_err(|_| "cannot clear terminal journal")?;
        File::open(update)
            .and_then(|f| f.sync_all())
            .map_err(|_| "cannot sync update directory".into())
    }
}

/// Finish a terminal transaction or roll back an interrupted activation.
pub(crate) fn recover(id: &str) -> Result<Value, String> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.~-".contains(&c))
    {
        return Err("invalid transaction ID".into());
    }
    let state = crate::release_consent::state_dir()?;
    let state = crate::release_checkout::private_dir(&state)?;
    let initial = crate::release_status::record(&state.join("update/transaction.json"), JOURNAL)?
        .ok_or("no update transaction recorded")?;
    let phase = initial["phase"].as_str().ok_or("invalid phase")?;
    let root = if ["activated", "rolled_back", "prepared", "draining"].contains(&phase) {
        state.clone()
    } else {
        PathBuf::from(
            initial["inventory"]["sourceRoot"]
                .as_str()
                .ok_or("transaction names no checkout")?,
        )
    };
    let mut ops = ReleaseOperations::new(&state, &root, Duration::from_secs(120))?;
    let journal_path = state.join("update/transaction.json");
    let barrier_path = state.join("update/admission-barrier.json");
    let journal =
        crate::release_status::record(&journal_path, JOURNAL)?.ok_or("no transaction recorded")?;
    if journal != initial {
        return Err("transaction changed while acquiring lock; retry recovery".into());
    }
    if journal["transactionId"] != id {
        return Err("transaction ID differs; refusing recovery".into());
    }
    let device =
        crate::release_status::read(&state.join("device-id"), 128)?.ok_or("missing device ID")?;
    let device = std::str::from_utf8(&device)
        .map_err(|_| "invalid device ID")?
        .trim();
    let binding = json!({"device":device,"root":format!("{:x}",Sha256::digest(state.to_str().ok_or("invalid state path")?.as_bytes()))});
    if journal["binding"] != binding {
        return Err("transaction belongs to another installation".into());
    }
    let phase = journal["phase"].as_str().ok_or("invalid phase")?;
    if ["prepared", "draining"].contains(&phase) {
        return Err("use release recover-abort for prepared or draining transactions".into());
    }
    let barrier = crate::release_status::record(&barrier_path, BARRIER)?;
    if let Some(b) = &barrier {
        if ["transactionId", "revision", "binding"]
            .iter()
            .any(|key| b[*key] != journal[*key])
        {
            return Err("foreign admission barrier; recovery refused".into());
        }
        if !crate::release_status::recoverable_barrier_phase(
            phase,
            b["phase"].as_str().unwrap_or(""),
        ) {
            return Err("admission barrier disagrees with journal".into());
        }
    }
    if !["activated", "rolled_back"].contains(&phase) {
        if barrier.as_ref().is_none_or(|b| b["phase"] != phase) {
            let b = json!({"schema":BARRIER,"transactionId":id,"revision":journal["revision"],"phase":phase,"binding":binding});
            crate::release_consent::atomic_write(&barrier_path, b.to_string().as_bytes())?;
        }
        let result = ReleaseOperations::request("POST", "/v1/admin/update/state", None, TIMEOUT)
            .map_err(|_| "barrier refresh failed; retry recovery")?;
        if result["admissionClosed"] != true || result["barrier"]["transactionId"] != id {
            return Err("relay did not confirm this transaction's barrier".into());
        }
    }
    ops.read_checked()?.ok_or("missing transaction")?;
    if ["activated", "rolled_back"].contains(&phase) {
        if phase == "rolled_back" {
            ops.release_drain(&journal)?;
        }
        let mut result =
            ReleaseOperations::request("POST", "/v1/admin/update/state", None, TIMEOUT)
                .map_err(|_| "admission refresh failed; retry recovery")?;
        let closed = result["admissionClosed"]
            .as_bool()
            .ok_or("invalid admission refresh; retry recovery")?;
        if !result["barrier"].is_null() && (result["barrier"]["transactionId"] != id || !closed) {
            return Err("relay reports an inconsistent admission barrier".into());
        }
        if closed && barrier.is_none() {
            return Err("admission closed by other update state".into());
        }
        if barrier.is_some() {
            fs::remove_file(&barrier_path).map_err(|_| "cannot remove own stale barrier")?;
            File::open(state.join("update"))
                .and_then(|f| f.sync_all())
                .map_err(|_| "cannot sync update state")?;
        }
        if closed {
            result = ReleaseOperations::request("POST", "/v1/admin/update/state", None, TIMEOUT)
                .map_err(|_| "admission refresh failed; retry recovery")?;
        }
        if result["admissionClosed"] != false || !result["barrier"].is_null() {
            return Err("admission remains closed or inconsistent; retry recovery".into());
        }
        ops.clear(id)?;
    } else {
        if phase != "recovery_required" {
            ops.prove_recovery_drain(&journal)?;
            ops.transition(
                id,
                phase,
                "recovery_required",
                json!({"reason":"interrupted activation recovery"}),
            )?;
        }
        let service = crate::release_service::inspect(&root)?;
        crate::release_coordinator::rollback(&mut ops, id, &service)?;
        ops.clear(id)?;
    }
    Ok(json!({"transactionId":id,"recovered":true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn lock_is_exclusive_and_preflight_refuses_before_side_effects() {
        let root = std::env::temp_dir().join(format!("relay-ops-{}", uuid::Uuid::new_v4()));
        let state = root.join("state");
        let update = state.join("update");
        let installation = root.join("install");
        fs::create_dir_all(&update).unwrap();
        fs::create_dir(&installation).unwrap();
        for dir in [&state, &update, &installation] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut ops =
            ReleaseOperations::new(&state, &installation, Duration::from_secs(1)).unwrap();
        assert!(ReleaseOperations::new(&state, &installation, Duration::from_secs(1)).is_err());
        let before = fs::read_dir(&update).unwrap().count();
        assert!(ops
            .preflight(&json!({"inventory":{"sourceRoot":"/other"}}))
            .is_err());
        assert_eq!(fs::read_dir(&update).unwrap().count(), before);
        assert!(ops.clear("tx").is_err());
        assert!(ops
            .restore_source(&json!({"inventory":{"sourceRoot":"/other"}}))
            .is_err());
        drop(ops);
        assert!(ReleaseOperations::new(&state, &installation, Duration::from_secs(1)).is_ok());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn real_locked_journal_records_recovery_and_clears_only_terminal_state() {
        let root = std::env::temp_dir().join(format!("relay-ops-journal-{}", uuid::Uuid::new_v4()));
        let state = root.join("state");
        let update = state.join("update");
        let installation = root.join("install");
        fs::create_dir_all(&update).unwrap();
        fs::create_dir(&installation).unwrap();
        for dir in [&state, &update, &installation] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let device = "a".repeat(32);
        crate::release_consent::atomic_write(&state.join("device-id"), device.as_bytes()).unwrap();
        let binding = json!({"device":device,"root":format!("{:x}",Sha256::digest(state.to_str().unwrap().as_bytes()))});
        let revision = "b".repeat(40);
        let journal = json!({"schema":JOURNAL,"transactionId":"tx","phase":"prepared","revision":revision,"binding":binding,"evidence":[],"updatedAt":1});
        let barrier = json!({"schema":BARRIER,"transactionId":"tx","phase":"prepared","revision":revision,"binding":binding});
        crate::release_consent::atomic_write(
            &update.join("transaction.json"),
            journal.to_string().as_bytes(),
        )
        .unwrap();
        crate::release_consent::atomic_write(
            &update.join("admission-barrier.json"),
            barrier.to_string().as_bytes(),
        )
        .unwrap();
        let sentinel = update.join("unrelated");
        fs::write(&sentinel, b"keep").unwrap();
        let mut ops =
            ReleaseOperations::new(&state, &installation, Duration::from_secs(1)).unwrap();
        assert_eq!(ops.read().unwrap().unwrap()["phase"], "prepared");
        assert!(ops.clear("tx").is_err());
        ops.transition(
            "tx",
            "prepared",
            "recovery_required",
            json!({"reason":"test"}),
        )
        .unwrap();
        ops.note("tx", json!({"recovery":"started"})).unwrap();
        let current = ops.read().unwrap().unwrap();
        assert_eq!(current["evidence"][1]["recovery"], "started");
        assert_eq!(
            crate::release_status::record(&update.join("admission-barrier.json"), BARRIER)
                .unwrap()
                .unwrap()["phase"],
            "recovery_required"
        );
        assert!(ops.clear("tx").is_err());
        ops.transition(
            "tx",
            "recovery_required",
            "rolled_back",
            json!({"restoredRevision":revision}),
        )
        .unwrap();
        assert!(!update.join("admission-barrier.json").exists());
        assert!(ops.clear("other").is_err());
        ops.clear("tx").unwrap();
        assert!(ops.read().unwrap().is_none());
        assert_eq!(fs::read(&sentinel).unwrap(), b"keep");
        drop(ops);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn activation_cli_fixture() {
        if std::env::var_os("RELAY_ACTIVATE_CHILD").is_some() {
            use clap::Parser;
            let installation = std::env::var("RELAY_FIXTURE_INSTALLATION").unwrap();
            let cli = if std::env::var_os("RELAY_FIXTURE_RECOVER").is_some() {
                crate::Cli::parse_from(["agent-relay", "release", "recover", "txn-activate"])
            } else {
                crate::Cli::parse_from([
                    "agent-relay",
                    "release",
                    "activate",
                    "--transaction-id",
                    "txn-activate",
                    "--installation",
                    &installation,
                ])
            };
            let result = crate::run_with(cli, || panic!("unexpected release fetch"), |_, _| {});
            if std::env::var_os("RELAY_FIXTURE_FAIL").is_some() {
                assert!(result.unwrap_err().contains("prior revision was restored"));
            } else {
                result.unwrap();
            }
            return;
        }
        let script =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/activate_fixture.py");
        let result = std::process::Command::new("python3")
            .arg(script)
            .arg(std::env::current_exe().unwrap())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}
