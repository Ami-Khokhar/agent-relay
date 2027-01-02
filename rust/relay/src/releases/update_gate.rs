//! Persistent update admission gate, shared by refresh and work admission.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::{Mutex, MutexGuard},
};

pub(crate) struct Admission {
    pub(crate) barrier: Option<Value>,
    pub(crate) drain: crate::releases::update_drain::Drain,
}
pub(crate) struct Gate(Mutex<Admission>);
impl Gate {
    pub(crate) fn new() -> Self {
        Self(Mutex::new(Admission {
            barrier: None,
            drain: crate::releases::update_drain::Drain::default(),
        }))
    }
    pub(crate) fn lock(&self) -> MutexGuard<'_, Admission> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(crate) fn refresh(&self) -> Option<Value> {
        let mut guard = self.lock();
        guard.barrier = match crate::releases::consent::state_dir().and_then(|p| load(&p)) {
            Ok(value) => value,
            Err(_) => {
                Some(json!({"transactionId":null,"reason":"update state is unreadable or invalid"}))
            }
        };
        guard.barrier.clone()
    }
    pub(crate) fn refusal(guard: &Admission) -> Option<(u16, Value)> {
        if guard.drain.is_held() {
            return Some((
                503,
                json!({"error":"drain_active","message":"An update drain holds admission closed"}),
            ));
        }
        guard.barrier.as_ref().map(|b| (503, json!({"error":"update_barrier_active", "message":"Update recovery holds admission closed", "transactionId":b["transactionId"]})))
    }
}
fn load(state: &Path) -> Result<Option<Value>, String> {
    match fs::symlink_metadata(state) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("cannot inspect update state".into()),
        Ok(_) => (),
    }
    // No update/ directory means no barrier or journal to protect. Return
    // before requiring the shared state dir (also used by the artifact
    // store) to be private, so an unrelated 0755 parent never blocks
    // admission. All strict checks below still apply once update/ exists.
    let update = state.join("update");
    match fs::symlink_metadata(&update) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("cannot inspect update directory".into()),
        Ok(_) => (),
    }
    let state = crate::releases::status::private_dir(state)?;
    if fs::metadata(&state).map_err(|_| "invalid state")?.mode() & 0o077 != 0 {
        return Err("unsafe state directory".into());
    }
    let update = state.join("update");
    crate::releases::status::private_dir(&update)?;
    if fs::metadata(&update)
        .map_err(|_| "invalid update directory")?
        .mode()
        & 0o077
        != 0
    {
        return Err("unsafe update directory".into());
    }
    let journal = crate::releases::status::record(
        &update.join("transaction.json"),
        "agent-relay.update-transaction/v1",
    )?;
    let barrier = crate::releases::status::record(
        &update.join("admission-barrier.json"),
        "agent-relay.update-barrier/v1",
    )?;
    if journal.is_none() && barrier.is_none() {
        return Ok(None);
    }
    let device =
        crate::releases::status::read(&state.join("device-id"), 128)?.ok_or("missing device")?;
    let device = std::str::from_utf8(&device)
        .map_err(|_| "invalid device")?
        .trim();
    let binding = json!({"device":device,"root":format!("{:x}",Sha256::digest(state.to_str().ok_or("invalid state path")?.as_bytes()))});
    for value in [&journal, &barrier].into_iter().flatten() {
        if value["binding"] != binding {
            return Err("foreign update state".into());
        }
    }
    if let (Some(j), Some(b)) = (&journal, &barrier) {
        if ["transactionId", "revision", "binding"]
            .iter()
            .any(|k| j[*k] != b[*k])
        {
            return Err("conflicting update state".into());
        }
    }
    if let Some(j) = &journal {
        if j["phase"] == "recovery_required" && barrier.is_none() {
            return Ok(Some(
                json!({"transactionId":j["transactionId"],"reason":"recovery transaction is missing its barrier"}),
            ));
        }
        if !["activated", "rolled_back", "recovery_required"]
            .contains(&j["phase"].as_str().unwrap_or(""))
        {
            return Ok(Some(
                json!({"transactionId":j["transactionId"],"reason":"update transaction is live"}),
            ));
        }
    }
    Ok(barrier.map(
        |b| json!({"transactionId":b["transactionId"],"reason":"update admission barrier remains"}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn public_state_dir_with_only_artifacts_is_no_barrier() {
        // The artifact store shares this state dir (agent-relay/artifacts,
        // 0755). With no update/ directory there is no barrier to protect,
        // so admission must not fail closed on the parent mode alone.
        let root = crate::testing::temp_dir().join(format!("relay-gate-public-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        let artifacts = root.join("artifacts");
        fs::create_dir(&artifacts).unwrap();
        fs::set_permissions(&artifacts, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(load(&root).unwrap().is_none());
        // Once update/ exists the strict private-dir checks apply again.
        let update = root.join("update");
        fs::create_dir(&update).unwrap();
        assert!(load(&root).is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn durable_live_and_inconsistent_states_fail_closed() {
        let root = crate::testing::temp_dir().join(format!("relay-gate-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(load(&root).unwrap().is_none());
        let update = root.join("update");
        fs::create_dir(&update).unwrap();
        fs::set_permissions(&update, fs::Permissions::from_mode(0o700)).unwrap();
        let device = "a".repeat(32);
        crate::releases::consent::atomic_write(&root.join("device-id"), device.as_bytes()).unwrap();
        let binding = json!({"device":device,"root":format!("{:x}",Sha256::digest(root.to_str().unwrap().as_bytes()))});
        let journal = json!({"schema":"agent-relay.update-transaction/v1","transactionId":"test","phase":"prepared","revision":"b".repeat(40),"binding":binding});
        crate::releases::consent::atomic_write(
            &update.join("transaction.json"),
            journal.to_string().as_bytes(),
        )
        .unwrap();
        assert_eq!(load(&root).unwrap().unwrap()["transactionId"], "test");
        let mut terminal = journal.clone();
        terminal["phase"] = json!("activated");
        crate::releases::consent::atomic_write(
            &update.join("transaction.json"),
            terminal.to_string().as_bytes(),
        )
        .unwrap();
        assert!(load(&root).unwrap().is_none());
        terminal["phase"] = json!("recovery_required");
        crate::releases::consent::atomic_write(
            &update.join("transaction.json"),
            terminal.to_string().as_bytes(),
        )
        .unwrap();
        assert!(load(&root).unwrap().is_some());
        crate::releases::consent::atomic_write(&update.join("admission-barrier.json"), b"invalid")
            .unwrap();
        assert!(load(&root).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
