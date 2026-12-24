//! Exact-revision source swap and rollback. The caller holds the install lock.
//!
//! The caller must journal the transition and verify the stage receipt, manifest,
//! and inventory immediately before activation. These functions do not change
//! transaction state, services, or admission.
use crate::release_checkout as checkout;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn commit(value: &Value, label: &str) -> Result<String, String> {
    value
        .as_str()
        .filter(|v| {
            v.len() == 40
                && v.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        .map(str::to_owned)
        .ok_or_else(|| format!("transaction has no exact {label} commit"))
}

fn root(record: &Value) -> Result<PathBuf, String> {
    let path = record["inventory"]["sourceRoot"]
        .as_str()
        .ok_or("transaction has no source root")?;
    checkout::private_dir(Path::new(path))
}

fn is_commit(root: &Path, revision: &str) -> Result<(), String> {
    let kind = checkout::text(checkout::git(root, &["cat-file", "-t", revision])?)?;
    if kind.trim() != "commit" {
        return Err("journaled revision is not a commit object".into());
    }
    Ok(())
}

fn verify_head(root: &Path, revision: &str) -> Result<(), String> {
    let inspected = checkout::inspect(root)?;
    if inspected["commit"] != revision {
        return Err("checkout HEAD differs from expected revision".into());
    }
    Ok(())
}

pub(crate) fn activate(record: &Value) -> Result<Value, String> {
    let root = root(record)?;
    let previous = commit(&record["revision"], "prior")?;
    let target = commit(&record["target"]["identity"]["commit"], "target")?;
    let id = record["transactionId"]
        .as_str()
        .filter(|v| {
            !v.is_empty()
                && v.len() <= 128
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.~-".contains(&b))
        })
        .ok_or("invalid transaction ID")?;
    verify_head(&root, &previous)?;
    let stage = checkout::private_dir(Path::new(
        record["stage"]["path"]
            .as_str()
            .ok_or("transaction has no stage")?,
    ))?;
    let dotgit =
        fs::symlink_metadata(stage.join(".git")).map_err(|_| "stage has no git directory")?;
    if !dotgit.is_dir() || dotgit.file_type().is_symlink() {
        return Err("stage has no private git directory".into());
    }
    checkout::config_guard(&stage)?;
    let reference = format!("refs/agent-relay/update-rollback/{id}");
    checkout::git(&root, &["check-ref-format", &reference])
        .map_err(|_| "invalid rollback reference")?;
    checkout::git(&root, &["update-ref", &reference, &previous])?;
    checkout::fetch_local(&root, &stage, &target)?;
    checkout::config_guard(&root)?;
    checkout::git(&root, &["checkout", "--detach", &target])?;
    verify_head(&root, &target)?;
    is_commit(&root, &previous)?;
    Ok(json!({"target":target,"previousObject":previous}))
}

pub(crate) fn rollback(record: &Value) -> Result<Value, String> {
    let root = root(record)?;
    let previous = commit(&record["revision"], "prior")?;
    let inspected = checkout::inspect(&root)?;
    is_commit(&root, &previous)?;
    let restored = inspected["commit"] != previous;
    if restored {
        checkout::git(&root, &["checkout", "--detach", &previous])?;
        verify_head(&root, &previous)?;
    }
    let replaced = record["target"]["identity"]
        .get("commit")
        .filter(|v| !v.is_null() && *v != "")
        .cloned()
        .unwrap_or(Value::Null);
    Ok(
        json!({"previous":previous,"root":root.to_str().ok_or("invalid source path")?,"restored":restored,"replacedCommit":replaced}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        fs,
        path::{Path, PathBuf},
        process::Command,
    };

    fn git(root: &Path, args: &[&str]) -> String {
        let result = Command::new("/usr/bin/git")
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    }
    struct Fixture {
        root: PathBuf,
        source: PathBuf,
        stage: PathBuf,
        old: String,
        target: String,
    }
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("relay-swap-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&root).unwrap();
            let source = root.join("source");
            fs::create_dir(&source).unwrap();
            git(&source, &["init", "-q"]);
            git(&source, &["config", "user.name", "Test"]);
            git(&source, &["config", "user.email", "test@example.invalid"]);
            git(
                &source,
                &[
                    "remote",
                    "add",
                    "origin",
                    "https://github.com/Ami-Khokhar/agent-relay.git",
                ],
            );
            fs::write(source.join("file"), "before\n").unwrap();
            git(&source, &["add", "file"]);
            git(&source, &["commit", "-qm", "before"]);
            let old = git(&source, &["rev-parse", "HEAD"]);
            let stage = root.join("stage");
            git(
                &root,
                &[
                    "clone",
                    "-q",
                    "--no-hardlinks",
                    source.to_str().unwrap(),
                    stage.to_str().unwrap(),
                ],
            );
            git(
                &stage,
                &[
                    "remote",
                    "set-url",
                    "origin",
                    "https://github.com/Ami-Khokhar/agent-relay.git",
                ],
            );
            git(&stage, &["config", "user.name", "Test"]);
            git(&stage, &["config", "user.email", "test@example.invalid"]);
            fs::write(stage.join("file"), "after\n").unwrap();
            git(&stage, &["add", "file"]);
            git(&stage, &["commit", "-qm", "after"]);
            let target = git(&stage, &["rev-parse", "HEAD"]);
            git(&stage, &["checkout", "-q", "--detach", &target]);
            Self {
                root,
                source,
                stage,
                old,
                target,
            }
        }
        fn record(&self) -> Value {
            json!({"transactionId":"txn-test", "inventory":{"sourceRoot":self.source}, "revision":self.old, "target":{"identity":{"commit":self.target}}, "stage":{"path":self.stage}})
        }
        fn head(&self) -> String {
            git(&self.source, &["rev-parse", "HEAD"])
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.root).unwrap();
        }
    }

    #[test]
    fn swaps_exact_commit_and_rolls_back_idempotently() {
        let f = Fixture::new();
        let record = f.record();
        let prior = rollback(&record).unwrap();
        assert_eq!(prior["restored"], false);
        assert_eq!(f.head(), f.old);
        let activated = activate(&record).unwrap();
        assert_eq!(
            activated,
            json!({"target":f.target, "previousObject":f.old})
        );
        assert_eq!(f.head(), f.target);
        assert_eq!(fs::read(f.source.join("file")).unwrap(), b"after\n");
        assert_eq!(
            git(
                &f.source,
                &["rev-parse", "refs/agent-relay/update-rollback/txn-test"]
            ),
            f.old
        );
        assert_eq!(git(&f.source, &["branch", "--show-current"]), "");
        let restored = rollback(&record).unwrap();
        assert_eq!(restored["previous"], f.old);
        assert_eq!(restored["replacedCommit"], f.target);
        assert_eq!(restored["restored"], true);
        assert_eq!(fs::read(f.source.join("file")).unwrap(), b"before\n");
        assert_eq!(f.head(), f.old);
        assert_eq!(rollback(&record).unwrap()["restored"], false);
    }

    #[test]
    fn refuses_unclean_checkout_and_invalid_transactions_without_overwriting_edits() {
        let f = Fixture::new();
        let record = f.record();
        let mut bad = record.clone();
        bad["target"]["identity"]["commit"] = json!("invalid");
        assert!(activate(&bad).is_err());
        bad = record.clone();
        bad["transactionId"] = json!("../../outside");
        assert!(activate(&bad).is_err());
        bad = record.clone();
        bad["revision"] = json!("f".repeat(40));
        assert!(activate(&bad).is_err());
        assert!(rollback(&bad).is_err());
        fs::write(f.source.join("file"), "local edits\n").unwrap();
        assert!(activate(&record).is_err());
        assert!(rollback(&record).is_err());
        assert_eq!(fs::read(f.source.join("file")).unwrap(), b"local edits\n");
        assert_eq!(f.head(), f.old);
        git(&f.source, &["checkout", "--", "file"]);
        activate(&record).unwrap();
        fs::write(f.source.join("file"), "target edits\n").unwrap();
        assert!(rollback(&record).is_err());
        assert_eq!(f.head(), f.target);
        assert_eq!(fs::read(f.source.join("file")).unwrap(), b"target edits\n");
        git(&f.source, &["checkout", "--", "file"]);
        assert_eq!(rollback(&record).unwrap()["restored"], true);
        assert_eq!(f.head(), f.old);
    }
    #[test]
    fn retries_failed_fetch_and_refuses_unsafe_stage_or_foreign_checkout() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        let record = f.record();
        let link = f.root.join("stage-link");
        symlink(&f.stage, &link).unwrap();
        let mut bad = record.clone();
        bad["stage"]["path"] = json!(link);
        assert!(activate(&bad).is_err());
        assert_eq!(f.head(), f.old);
        git(&f.stage, &["config", "filter.malicious.clean", "false"]);
        assert!(activate(&record).is_err());
        git(&f.stage, &["config", "--unset", "filter.malicious.clean"]);
        git(
            &f.source,
            &[
                "remote",
                "set-url",
                "origin",
                "https://example.invalid/foreign",
            ],
        );
        assert!(activate(&record).is_err());
        assert!(rollback(&record).is_err());
        git(
            &f.source,
            &[
                "remote",
                "set-url",
                "origin",
                "https://github.com/Ami-Khokhar/agent-relay.git",
            ],
        );
        bad = record.clone();
        bad["target"]["identity"]["commit"] = json!("a".repeat(40));
        assert!(activate(&bad).is_err());
        assert_eq!(f.head(), f.old);
        assert_eq!(
            git(
                &f.source,
                &["rev-parse", "refs/agent-relay/update-rollback/txn-test"]
            ),
            f.old
        );
        assert_eq!(git(&f.source, &["status", "--porcelain"]), "");
        activate(&record).unwrap();
        assert_eq!(f.head(), f.target);
        assert_eq!(rollback(&record).unwrap()["restored"], true);
    }
}

/// Lane-B approval adapter for activation (contract B2/C1).
///
/// Lane B owns `approval_for_activation` in the notice store. Until B lands,
/// this adapter reads the same store shape B publishes
/// (`release-notices.sqlite3`, table `notices(identity_digest, state,
/// hold_reason)`) read-only, so C fails closed the moment a store exists:
/// no matching approved row refuses activation. When no notice store exists
/// the legacy #697 consent path (enforced before binding) remains the
/// authority and this returns `Ok`, which keeps `native_update.py` idle
/// scenarios working. E replaces this body with B's call at integration.
pub(crate) fn check_approval(state: &Path, identity_digest: &str) -> Result<(), String> {
    let db_path = state.join("release-notices.sqlite3");
    if fs::symlink_metadata(&db_path).is_err() {
        return Ok(());
    }
    if identity_digest.is_empty() {
        return Err("not_approved: activation has no release identity digest".into());
    }
    let conn = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|_| "not_approved: release notice store is unreadable".to_string())?;
    let row = conn.query_row(
        "SELECT state, hold_reason FROM notices WHERE identity_digest = ?1",
        [identity_digest],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
    );
    match row {
        Ok((state_value, hold_reason)) => {
            if hold_reason.as_deref() == Some("critical_security_affected") {
                return Err("hold_critical_security: activation held for a critical security release".into());
            }
            match state_value.as_str() {
                "approved" => Ok(()),
                "cancelled" => Err("cancelled: release approval was cancelled".into()),
                "superseded" => Err("superseded: release approval was superseded".into()),
                "stale" => Err("identity_changed: approved release identity changed".into()),
                other => Err(format!("not_approved: release state is {other}")),
            }
        }
        Err(rusqlite::Error::QueryReturnedNoRows) => {
            Err("not_approved: no approval for this release identity".into())
        }
        Err(_) => Err("not_approved: release notice store is unreadable".into()),
    }
}

#[cfg(test)]
mod approval_adapter_tests {
    use super::*;
    fn store(state: &Path, rows: &[(&str, &str, Option<&str>)]) {
        let conn = rusqlite::Connection::open(state.join("release-notices.sqlite3")).unwrap();
        conn.execute_batch("CREATE TABLE notices(identity_digest TEXT PRIMARY KEY, state TEXT NOT NULL, hold_reason TEXT)").unwrap();
        for (digest, state_value, hold) in rows {
            conn.execute("INSERT INTO notices VALUES (?1, ?2, ?3)", rusqlite::params![digest, state_value, hold]).unwrap();
        }
    }
    #[test]
    fn legacy_without_notice_store_is_allowed() {
        let dir = std::env::temp_dir().join(format!("approval-legacy-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        assert!(check_approval(&dir, "digest-1").is_ok());
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn notice_store_gates_activation_on_exact_identity() {
        let dir = std::env::temp_dir().join(format!("approval-store-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        store(&dir, &[("digest-1", "approved", None), ("digest-2", "cancelled", None), ("digest-3", "approved", Some("critical_security_affected"))]);
        assert!(check_approval(&dir, "digest-1").is_ok());
        assert!(check_approval(&dir, "digest-2").unwrap_err().contains("cancelled"));
        assert!(check_approval(&dir, "digest-3").unwrap_err().contains("hold_critical_security"));
        assert!(check_approval(&dir, "digest-9").unwrap_err().contains("not_approved"));
        assert!(check_approval(&dir, "").unwrap_err().contains("not_approved"));
        let _ = fs::remove_dir_all(&dir);
    }
}
