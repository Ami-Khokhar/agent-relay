//! Durable journal phase transitions. Callers hold transaction.lock throughout.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const PHASES: &[&str] = &[
    "prepared",
    "draining",
    "quiescent",
    "activating",
    "restarted",
    "activated",
    "recovery_required",
    "rolled_back",
];
const BARRIER_FREE: &[&str] = &["activated", "rolled_back"];
const TRANSACTION_SCHEMA: &str = "agent-relay.update-transaction/v1";
const BARRIER_SCHEMA: &str = "agent-relay.update-barrier/v1";
#[cfg(test)]
thread_local! {
    static FAIL_BOUNDARY: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
pub(crate) fn inject_failure_at(boundary: u8) {
    FAIL_BOUNDARY.with(|f| f.set(boundary));
}
#[cfg(test)]
fn fail_at(boundary: u8) -> Result<(), String> {
    FAIL_BOUNDARY.with(|f| {
        if f.get() == boundary {
            f.set(0);
            Err(format!("injected failure at transition boundary {boundary}"))
        } else {
            Ok(())
        }
    })
}

pub(crate) fn transition(
    state: &Path,
    transaction: &str,
    expected: &str,
    next: &str,
    evidence: Value,
) -> Result<Value, String> {
    if !valid_id(transaction) {
        return Err("transactionId must name a well-formed transaction".into());
    }
    let index = PHASES
        .iter()
        .position(|p| *p == expected)
        .ok_or("expected phase is not live")?;
    let next_index = PHASES
        .iter()
        .position(|p| *p == next)
        .ok_or("next phase has no consumer")?;
    if next_index <= index {
        return Err(
            "a transaction moves forward through phases; refusing a repeat or backward transition"
                .into(),
        );
    }
    if !evidence.is_object() {
        return Err("transition evidence must be an object".into());
    }
    if evidence.get("phase").is_some() || evidence.get("at").is_some() {
        return Err("transition evidence cannot replace phase or timestamp".into());
    }

    let update = state.join("update");
    let journal_path = update.join("transaction.json");
    let barrier_path = update.join("admission-barrier.json");
    let mut journal = crate::releases::status::record(&journal_path, TRANSACTION_SCHEMA)?
        .ok_or("no transaction is recorded; nothing to transition")?;
    validate_binding(state, &journal)?;
    if journal["transactionId"] != transaction {
        return Err(
            "the transaction journal names another transaction; refusing transition".into(),
        );
    }
    if journal["phase"] != expected {
        return Err(
            "transaction is not in the expected phase; refusing out-of-order transition".into(),
        );
    }
    let barrier = crate::releases::status::record(&barrier_path, BARRIER_SCHEMA)?;
    if let Some(existing) = barrier.as_ref() {
        validate_binding(state, existing)?;
        if ["transactionId", "phase", "revision", "binding"]
            .iter()
            .any(|k| journal[*k] != existing[*k])
        {
            return Err("transaction and admission barrier disagree; refusing transition".into());
        }
    }
    if expected == "recovery_required" && barrier.is_none() {
        return Err(
            "recovery-required transaction has no admission barrier; refusing transition".into(),
        );
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "invalid clock")?
        .as_secs_f64();
    let record = journal
        .as_object_mut()
        .ok_or("invalid transaction journal")?;
    record.insert("phase".into(), json!(next));
    record.insert("updatedAt".into(), json!(now));
    let entries = record
        .get_mut("evidence")
        .and_then(Value::as_array_mut)
        .ok_or("invalid transaction evidence")?;
    let mut entry = json!({"phase":next, "at":now});
    for (key, value) in evidence.as_object().unwrap() {
        entry[key] = value.clone();
    }
    entries.push(entry);

    let barrier_free = BARRIER_FREE.contains(&next);
    let was_live = !["activated", "recovery_required", "rolled_back"].contains(&expected);
    // A live journal itself closes admission, so unlink its barrier first.
    // recovery_required is closed only by its barrier, so persist the terminal
    // journal before unlinking that barrier.
    if barrier_free && was_live {
        remove_barrier(&barrier_path, &update)?;
        #[cfg(test)]
        fail_at(2)?;
    }
    crate::releases::consent::atomic_write(&journal_path, journal.to_string().as_bytes())?;
    #[cfg(test)]
    fail_at(1)?;
    if !barrier_free {
        let barrier_value = json!({
            "schema": BARRIER_SCHEMA,
            "transactionId": journal["transactionId"],
            "phase": journal["phase"],
            "revision": journal["revision"],
            "binding": journal["binding"],
        });
        crate::releases::consent::atomic_write(&barrier_path, barrier_value.to_string().as_bytes())?;
    } else if !was_live {
        remove_barrier(&barrier_path, &update)?;
    }
    Ok(journal)
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.~-".contains(&c))
}

fn validate_binding(state: &Path, record: &Value) -> Result<(), String> {
    let device = crate::releases::status::read(&state.join("device-id"), 128)?
        .ok_or("missing device id; inspect update state manually")?;
    let device = std::str::from_utf8(&device)
        .map_err(|_| "invalid device id")?
        .trim();
    if device.len() != 32
        || !device
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err("invalid device id; inspect update state manually".into());
    }
    let root = format!(
        "{:x}",
        Sha256::digest(state.to_str().ok_or("invalid state path")?.as_bytes())
    );
    if record["binding"] != json!({"device":device,"root":root}) {
        return Err(
            "update state belongs to another device or installation; refusing transition".into(),
        );
    }
    Ok(())
}

fn remove_barrier(path: &Path, update: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => fs::File::open(update)
            .and_then(|f| f.sync_all())
            .map_err(|_| "cannot sync update directory; recover manually".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("cannot remove update barrier; recover manually".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    struct Fixture {
        root: std::path::PathBuf,
        state: std::path::PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let root =
                crate::testing::temp_dir().join(format!("relay-transition-{}", uuid::Uuid::new_v4()));
            let state = root.join("state");
            let update = state.join("update");
            fs::create_dir_all(&update).unwrap();
            fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(&update, fs::Permissions::from_mode(0o700)).unwrap();
            let device = "d".repeat(32);
            fs::write(state.join("device-id"), &device).unwrap();
            fs::set_permissions(state.join("device-id"), fs::Permissions::from_mode(0o600))
                .unwrap();
            let binding = json!({"device":device,"root":format!("{:x}", Sha256::digest(state.to_str().unwrap().as_bytes()))});
            let record = json!({"schema":TRANSACTION_SCHEMA,"transactionId":"tx","phase":"prepared","revision":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","binding":binding,"updatedAt":1,"evidence":[]});
            let barrier = json!({"schema":BARRIER_SCHEMA,"transactionId":"tx","phase":"prepared","revision":record["revision"],"binding":record["binding"]});
            fs::write(update.join("transaction.json"), record.to_string()).unwrap();
            fs::write(update.join("admission-barrier.json"), barrier.to_string()).unwrap();
            fs::set_permissions(
                update.join("transaction.json"),
                fs::Permissions::from_mode(0o600),
            )
            .unwrap();
            fs::set_permissions(
                update.join("admission-barrier.json"),
                fs::Permissions::from_mode(0o600),
            )
            .unwrap();
            Self { root, state }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn advances_journal_and_matching_barrier_with_evidence() {
        let f = Fixture::new();
        let out = transition(
            &f.state,
            "tx",
            "prepared",
            "draining",
            json!({"quiesced":true}),
        )
        .unwrap();
        assert_eq!(out["phase"], "draining");
        assert_eq!(out["evidence"][0]["quiesced"], true);
        let barrier = crate::releases::status::record(
            &f.state.join("update/admission-barrier.json"),
            BARRIER_SCHEMA,
        )
        .unwrap()
        .unwrap();
        assert_eq!(barrier["phase"], "draining");
    }

    #[test]
    fn rejects_wrong_transaction_phase_and_non_forward_transition() {
        let f = Fixture::new();
        let barrier_path = f.state.join("update/admission-barrier.json");
        let bytes = || {
            [
                fs::read(f.state.join("update/transaction.json")).unwrap(),
                fs::read(&barrier_path).unwrap(),
            ]
        };
        let refused = |transaction: &str, expected: &str, next: &str| {
            let before = bytes();
            assert!(transition(&f.state, transaction, expected, next, json!({})).is_err());
            assert_eq!(bytes(), before);
        };
        refused("other", "prepared", "draining");
        refused("tx", "draining", "quiescent");
        refused("tx", "prepared", "prepared");
        let mut foreign: Value = serde_json::from_slice(&bytes()[1]).unwrap();
        foreign["transactionId"] = json!("other");
        fs::write(&barrier_path, foreign.to_string()).unwrap();
        refused("tx", "prepared", "draining");
    }

    #[test]
    fn evidence_cannot_override_transition_phase_or_timestamp() {
        let f = Fixture::new();
        for evidence in [json!({"phase":"activated"}), json!({"at":0})] {
            assert!(transition(&f.state, "tx", "prepared", "draining", evidence).is_err());
        }
        let journal = crate::releases::status::record(
            &f.state.join("update/transaction.json"),
            TRANSACTION_SCHEMA,
        )
        .unwrap()
        .unwrap();
        assert_eq!(journal["phase"], "prepared");
        assert!(journal["evidence"].as_array().unwrap().is_empty());
    }

    #[test]
    fn rejects_malformed_device_binding_id() {
        let f = Fixture::new();
        fs::write(f.state.join("device-id"), "not-a-device-id").unwrap();
        fs::set_permissions(f.state.join("device-id"), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(validate_binding(
            &f.state,
            &crate::releases::status::record(
                &f.state.join("update/transaction.json"),
                TRANSACTION_SCHEMA,
            )
            .unwrap()
            .unwrap()
        )
        .unwrap_err()
        .contains("invalid device id"));
    }

    #[test]
    fn recovery_terminal_keeps_barrier_until_rollback_is_durable() {
        let f = Fixture::new();
        transition(
            &f.state,
            "tx",
            "prepared",
            "recovery_required",
            json!({"reason":"failed"}),
        )
        .unwrap();
        let path = f.state.join("update/admission-barrier.json");
        assert_eq!(
            crate::releases::status::record(&path, BARRIER_SCHEMA)
                .unwrap()
                .unwrap()["phase"],
            "recovery_required"
        );
        transition(
            &f.state,
            "tx",
            "recovery_required",
            "rolled_back",
            json!({"restored":true}),
        )
        .unwrap();
        assert!(!path.exists());
    }
}
