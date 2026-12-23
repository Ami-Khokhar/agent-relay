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
