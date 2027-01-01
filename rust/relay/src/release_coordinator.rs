//! Internal activation and recovery sequencing. The caller holds the transaction
//! lock, including while invoking the injected operations.
//!
//! Operations must validate their inputs and persist journal transitions before
//! returning success. In particular, `preflight` proves the prepared package,
//! release, owned quiescent drain, running revision, and service boundary.
use serde_json::{json, Value};

pub(crate) trait Operations {
    fn read(&mut self) -> Result<Option<Value>, String>;
    fn preflight(&mut self, record: &Value) -> Result<Value, String>;
    fn transition(&mut self, id: &str, from: &str, to: &str, evidence: Value)
        -> Result<(), String>;
    fn note(&mut self, id: &str, evidence: Value) -> Result<(), String>;
    fn activate_source(&mut self, record: &Value) -> Result<(), String>;
    fn restart(&mut self, service: &Value) -> Result<(), String>;
    /// Prove the exact target revision and this transaction's closed barrier.
    fn prove_activated(&mut self, id: &str, target: &str) -> Result<(), String>;
    /// Refresh the barrier and prove admission is open.
    fn refresh_open(&mut self) -> Result<(), String>;
    fn prove_references(&mut self, record: &Value) -> Result<(), String>;
    /// Prove a quiescent owned drain, or that no hold exists after restart.
    fn prove_recovery_drain(&mut self, record: &Value) -> Result<(), String>;
    /// Restore the journaled revision, refusing unsafe package changes.
    fn restore_source(&mut self, record: &Value) -> Result<bool, String>;
    /// Authenticated probe. An unreachable service returns false.
    fn running_revision(&mut self, revision: &str) -> Result<bool, String>;
    fn await_revision(&mut self, revision: &str) -> Result<(), String>;
    /// Release the recorded drain; an independently proven absent hold succeeds.
    fn release_drain(&mut self, record: &Value) -> Result<(), String>;
    fn clear(&mut self, id: &str) -> Result<(), String>;
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Activated,
    RolledBack(String),
}

fn field<'a>(record: &'a Value, name: &str) -> Result<&'a str, String> {
    record[name]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("missing {name}; recovery required"))
}

fn record_for<O: Operations>(ops: &mut O, id: &str, phase: &str) -> Result<Value, String> {
    let record = ops.read()?.ok_or("no transaction recorded")?;
    if record["transactionId"] != id || record["phase"] != phase {
        return Err(format!(
            "transaction is not exactly {id} in {phase}; recovery required"
        ));
    }
    Ok(record)
}

/// Recover a failed activation. Terminal cleanup failures leave rolled_back
/// durable for a later recovery attempt; this function never clears the record.
pub(crate) fn rollback<O: Operations>(
    ops: &mut O,
    id: &str,
    service: &Value,
) -> Result<(), String> {
    let record = record_for(ops, id, "recovery_required")?;
    let revision = field(&record, "revision")?;
    ops.prove_references(&record)?;
    ops.prove_recovery_drain(&record)?;
    ops.note(id, json!({"recovery":"started"}))?;
    let restored = ops.restore_source(&record)?;
    ops.note(
        id,
        json!({"recovery":"source-restored", "restored":restored}),
    )?;
    let restarted = !ops.running_revision(revision)?;
    if restarted {
        ops.restart(service)?;
        ops.note(id, json!({"recovery":"service-restarted"}))?;
        ops.await_revision(revision)?;
    }
    ops.transition(id, "recovery_required", "rolled_back", json!({"reason":"failed activation rolled back", "restoredRevision":revision, "serviceRestarted":restarted}))?;
    ops.release_drain(&record)?;
    ops.refresh_open()?;
    Ok(())
}

/// Activate a prepared transaction, or automatically restore its prior revision.
/// Errors after a durable terminal transition leave that terminal record intact.
pub(crate) fn activate<O: Operations>(ops: &mut O, id: &str) -> Result<Outcome, String> {
    let record = record_for(ops, id, "prepared")?;
    let revision = field(&record, "revision")?.to_owned();
    let target = record["target"]["identity"]["commit"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or("missing target commit")?
        .to_owned();
    let service = ops.preflight(&record)?;
    // Re-read after preflight before the first effect, even though the caller
    // holds the lock, so adapters can reject an independently changed journal.
    record_for(ops, id, "prepared")?;
    let attempt = (|| {
        ops.transition(id, "prepared", "draining", json!({"quiesced":true}))?;
        ops.transition(id, "draining", "quiescent", json!({"service":service}))?;
        ops.transition(id, "quiescent", "activating", json!({"oldRevision":revision, "targetCommit":target, "servicePath":service["path"], "serviceDigest":service["digest"].as_str().unwrap_or("")}))?;
        ops.activate_source(&record)?;
        ops.transition(id, "activating", "restarted", json!({"commit":target}))?;
        ops.restart(&service)?;
        ops.prove_activated(id, &target)?;
        ops.transition(id, "restarted", "activated", json!({}))?;
        ops.refresh_open()?;
        Ok::<(), String>(())
    })();
    if let Err(failure) = attempt {
        let current = ops.read().map_err(|e| format!("activation failed ({failure}); cannot read recovery record ({e}); recovery required; retry recovery after update state access is restored"))?.ok_or_else(|| format!("activation failed ({failure}); transaction missing; recovery required; retry recovery after inspecting update state"))?;
        if current["transactionId"] != id {
            return Err(format!(
                "activation failed ({failure}); transaction changed; recovery required"
            ));
        }
        let phase = field(&current, "phase")?;
        if phase == "activated" || phase == "rolled_back" {
            return Err(format!("activation is durable as {phase}, but cleanup failed ({failure}); recovery required; retry recovery to finish cleanup without undoing the durable update"));
        }
        let evidence = json!({"reason":&failure});
        if phase != "recovery_required" {
            ops.prove_recovery_drain(&current).map_err(|e| format!("activation failed ({failure}); automatic rollback failed ({e})"))?;
        }
        let marking = if phase == "recovery_required" {
            ops.note(id, evidence)
        } else {
            ops.transition(id, phase, "recovery_required", evidence)
        };
        marking.map_err(|e| format!("activation failed ({failure}); cannot write recovery record ({e}); recovery required; retry recovery after update state access is restored"))?;
        rollback(ops, id, &service).map_err(|e| {
            format!(
                "activation failed ({failure}); automatic rollback failed ({e}); recovery required; retry recovery after exclusive ownership is proven"
            )
        })?;
        ops.clear(id)?;
        return Ok(Outcome::RolledBack(failure));
    }
    ops.clear(id)?;
    Ok(Outcome::Activated)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        record: Value,
        calls: Vec<String>,
        fail: Option<&'static str>,
        running: bool,
    }
    impl Fake {
        fn new(fail: Option<&'static str>) -> Self {
            Self {
                record: json!({"transactionId":"tx", "phase":"prepared", "revision":"old", "target":{"identity":{"commit":"new"}}}),
                calls: vec![],
                fail,
                running: false,
            }
        }
        fn call(&mut self, name: &str) -> Result<(), String> {
            self.calls.push(name.into());
            if self.fail == Some(name) {
                self.fail = None;
                Err(format!("failed {name}"))
            } else {
                Ok(())
            }
        }
    }
    impl Operations for Fake {
        fn read(&mut self) -> Result<Option<Value>, String> {
            self.call("read")?;
            Ok(Some(self.record.clone()))
        }
        fn preflight(&mut self, _: &Value) -> Result<Value, String> {
            self.call("preflight")?;
            Ok(json!({"path":"service", "digest":"hash"}))
        }
        fn transition(&mut self, _: &str, from: &str, to: &str, _: Value) -> Result<(), String> {
            self.call(to)?;
            assert_eq!(self.record["phase"], from);
            self.record["phase"] = json!(to);
            Ok(())
        }
        fn note(&mut self, _: &str, _: Value) -> Result<(), String> {
            self.call("note")
        }
        fn activate_source(&mut self, _: &Value) -> Result<(), String> {
            self.call("swap")
        }
        fn restart(&mut self, _: &Value) -> Result<(), String> {
            self.call("restart")
        }
        fn prove_activated(&mut self, _: &str, _: &str) -> Result<(), String> {
            self.call("prove-target")
        }
        fn refresh_open(&mut self) -> Result<(), String> {
            self.call("refresh")
        }
        fn prove_references(&mut self, _: &Value) -> Result<(), String> {
            self.call("references")
        }
        fn prove_recovery_drain(&mut self, _: &Value) -> Result<(), String> {
            self.call("drain")
        }
        fn restore_source(&mut self, _: &Value) -> Result<bool, String> {
            self.call("restore")?;
            Ok(true)
        }
        fn running_revision(&mut self, _: &str) -> Result<bool, String> {
            self.call("probe")?;
            Ok(self.running)
        }
        fn await_revision(&mut self, _: &str) -> Result<(), String> {
            self.call("await")
        }
        fn release_drain(&mut self, _: &Value) -> Result<(), String> {
            self.call("release")
        }
        fn clear(&mut self, _: &str) -> Result<(), String> {
            self.call("clear")
        }
    }
    #[test]
    fn activation_order_and_preflight_refusal() {
        let mut f = Fake::new(None);
        assert_eq!(activate(&mut f, "tx"), Ok(Outcome::Activated));
        assert_eq!(
            f.calls,
            [
                "read",
                "preflight",
                "read",
                "draining",
                "quiescent",
                "activating",
                "swap",
                "restarted",
                "restart",
                "prove-target",
                "activated",
                "refresh",
                "clear"
            ]
        );
        let mut f = Fake::new(Some("preflight"));
        assert!(activate(&mut f, "tx").is_err());
        assert_eq!(f.record["phase"], "prepared");
        assert_eq!(f.calls, ["read", "preflight"]);
    }
    #[test]
    fn failures_before_commit_restore_and_verify_prior_revision() {
        for fail in [
            "draining",
            "quiescent",
            "activating",
            "swap",
            "restarted",
            "restart",
            "prove-target",
            "activated",
        ] {
            let mut f = Fake::new(Some(fail));
            assert_eq!(activate(&mut f, "tx"), Ok(Outcome::RolledBack(format!("failed {fail}"))));
            let recovery = f
                .calls
                .iter()
                .position(|s| s == "recovery_required")
                .unwrap();
            assert_eq!(
                &f.calls[recovery..],
                [
                    "recovery_required",
                    "read",
                    "references",
                    "drain",
                    "note",
                    "restore",
                    "note",
                    "probe",
                    "restart",
                    "note",
                    "await",
                    "rolled_back",
                    "release",
                    "refresh",
                    "clear"
                ]
            );
        }
    }
    #[test]
    fn committed_activation_is_not_reverted_on_refresh_failure() {
        let mut f = Fake::new(Some("refresh"));
        assert!(activate(&mut f, "tx")
            .unwrap_err()
            .contains("durable as activated"));
        assert_eq!(f.record["phase"], "activated");
        assert!(!f.calls.iter().any(|s| s == "restore" || s == "clear"));
    }
    #[test]
    fn recovery_stops_on_failure_and_can_retry_without_restart() {
        let mut f = Fake::new(Some("restore"));
        f.record["phase"] = json!("recovery_required");
        assert!(rollback(&mut f, "tx", &json!({})).is_err());
        assert_eq!(f.record["phase"], "recovery_required");
        assert!(!f.calls.iter().any(|s| s == "release"));
        f.running = true;
        f.calls.clear();
        rollback(&mut f, "tx", &json!({})).unwrap();
        assert!(!f.calls.iter().any(|s| s == "restart" || s == "await"));
        assert_eq!(f.record["phase"], "rolled_back");
    }
    #[test]
    fn rollback_terminal_cleanup_failure_preserves_record() {
        let mut f = Fake::new(Some("release"));
        f.record["phase"] = json!("recovery_required");
        assert!(rollback(&mut f, "tx", &json!({})).is_err());
        assert_eq!(f.record["phase"], "rolled_back");
        assert!(!f.calls.iter().any(|s| s == "refresh" || s == "clear"));
    }
}
