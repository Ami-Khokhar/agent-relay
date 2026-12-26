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

/// Activation approval for a native binding (contract B2/C1, wired by E).
///
/// When a Lane B notice store exists in `state`, this requires B's real
/// `approval_for_activation`, joined from the binding by manifest digest +
/// target commit (the binding's legacy `identityDigest` is a different
/// namespace from Lane A's signed-payload digest, so it is never used as
/// the approval key). Named B errors (`cancelled`, `hold_critical_security`,
/// `not_approved`, ...) fail activation closed.
///
/// When no notice store exists, the legacy #697 consent path (enforced
/// before binding) remains the authority and this returns `Ok`; that is
/// the documented legacy fallback and keeps `native_update.py` scenarios
/// working. The fallback never applies once a store exists.
pub(crate) fn check_approval_for_binding(state: &Path, binding: &Value) -> Result<(), String> {
    if fs::symlink_metadata(crate::release_notices::store_path(state)).is_err() {
        return Ok(());
    }
    let manifest_digest = binding["identity"]["manifestDigest"].as_str().unwrap_or("");
    let commit = binding["targetCommit"].as_str().unwrap_or("");
    if manifest_digest.is_empty() || commit.is_empty() {
        return Err("not_approved: activation binding carries no signed-release manifest identity".into());
    }
    let installation = crate::release_notices::default_installation()?;
    let now = crate::release_notices::release_now();
    crate::release_notices::approval_for_activation_by_manifest(state, &installation, manifest_digest, commit, now)
        .map(|_| ())
        .map_err(|e| format!("{e}: release approval does not authorize this activation"))
}

/// The approved Lane A candidate joined from a binding, when the notice
/// store exists and its approval currently authorizes activation. C uses
/// its `dataSchema`/`readsDataSchemas` for snapshot and health-proof
/// decisions instead of any binding-carried fallback.
pub(crate) fn approved_signed_candidate(state: &Path, binding: &Value) -> Option<crate::release_notices::Candidate> {
    if fs::symlink_metadata(crate::release_notices::store_path(state)).is_err() {
        return None;
    }
    let manifest_digest = binding["identity"]["manifestDigest"].as_str()?;
    let commit = binding["targetCommit"].as_str()?;
    let installation = crate::release_notices::default_installation().ok()?;
    let now = crate::release_notices::release_now();
    crate::release_notices::approved_candidate_by_manifest(state, &installation, manifest_digest, commit, now)
        .ok()
        .map(|(_, cand)| cand)
}

/// Verify staged bytes against the approved signed candidate (P1).
///
/// When a Lane B notice store exists, the candidate joined by manifest
/// digest + commit must currently be approved, manifest bytes (when
/// given) must match its signed manifest digest and pass manifest
/// validation, and artifact bytes (when given) must match its signed
/// sha256 and size via Lane A's `verify_artifact`. Changed, truncated
/// or wrong-size artifacts and changed manifests are rejected here,
/// before any transaction side effect. With no notice store the legacy
/// #697 binding checks remain the authority (documented fallback).
pub(crate) fn verify_signed_stage_bytes(
    state: &Path,
    binding: &Value,
    manifest_raw: Option<&[u8]>,
    artifact_bytes: Option<&[u8]>,
) -> Result<(), String> {
    if fs::symlink_metadata(crate::release_notices::store_path(state)).is_err() {
        return Ok(());
    }
    let cand = approved_signed_candidate(state, binding)
        .ok_or("not_approved: signed release approval does not authorize these staged bytes")?;
    if let Some(manifest) = manifest_raw {
        crate::release_verify::verify_manifest_digest(manifest, &cand.manifest_digest, &cand.tag, &cand.commit)?;
    }
    if let Some(bytes) = artifact_bytes {
        crate::release_verify::verify_artifact(bytes, &cand.artifact_sha256, Some(cand.artifact_size))?;
    }
    Ok(())
}

/// Artifact bytes for signed staging: the controlled feed file when a
/// feed is configured, else `<package-parent>/<artifact_name>` beside the
/// unpacked package directory. Returns `Ok(None)` on the legacy path (no
/// notice store) and an error on the signed path when the approved
/// artifact bytes are missing, so staging fails closed instead of
/// activating unverified bytes.
pub(crate) fn signed_artifact_bytes(state: &Path, binding: &Value, package: &Path) -> Result<Option<Vec<u8>>, String> {
    if fs::symlink_metadata(crate::release_notices::store_path(state)).is_err() {
        return Ok(None);
    }
    let cand = approved_signed_candidate(state, binding)
        .ok_or("not_approved: signed release approval does not authorize staging")?;
    if let Some(bytes) = crate::release_notices::controlled_artifact_bytes(&cand.artifact_name)? {
        return Ok(Some(bytes));
    }
    let parent = package.parent().ok_or("package path has no parent directory")?;
    let path = parent.join(&cand.artifact_name);
    let meta = fs::symlink_metadata(&path).map_err(|_| "signed artifact bytes are missing beside the staged package; refusing staging".to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("signed artifact beside the staged package is not a regular file".into());
    }
    fs::read(&path).map(Some).map_err(|e| format!("cannot read signed artifact bytes: {e}"))
}

#[cfg(test)]
mod approval_adapter_tests {
    use super::*;
    use crate::release_notices::{approve_verified, store_candidate, Candidate, Surface};

    fn binding_for(cand: &Candidate) -> Value {
        json!({"targetCommit": cand.commit, "identity": {"manifestDigest": cand.manifest_digest}})
    }
    fn candidate() -> Candidate {
        Candidate {
            repository: "Ami-Khokhar/agent-relay".into(), version: "1.3.0".into(),
            tag: "v1.3.0".into(), commit: "a".repeat(40), platform: "linux-x86_64".into(),
            severity: "routine".into(), category: "feature".into(), sequence: 12,
            metadata_digest: "d".repeat(64), identity_digest: "e".repeat(64),
            artifact_sha256: "b".repeat(64), manifest_digest: "c".repeat(64),
            notes: "notes".into(), expires_at: 4_000_000_000,
            affected_versions: vec![], data_schema: 2, reads_data_schemas: vec![2],
            artifact_name: "agent-relay-native-linux-x86_64.tar.gz".into(), artifact_size: 10,
        }
    }
    fn state_dir(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("approval-{tag}-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&base).unwrap();
        let canon = fs::canonicalize(&base).unwrap();
        fs::remove_dir_all(&base).unwrap();
        canon
    }
    #[test]
    fn legacy_without_notice_store_is_allowed() {
        let dir = state_dir("legacy");
        assert!(check_approval_for_binding(&dir, &binding_for(&candidate())).is_ok());
        assert!(approved_signed_candidate(&dir, &binding_for(&candidate())).is_none());
    }
    #[test]
    fn notice_store_approval_gates_activation_by_manifest_join() {
        let dir = state_dir("store");
        let installation = crate::release_notices::default_installation().unwrap();
        let cand = candidate();
        let now = 1_700_000_000;
        store_candidate(&dir, &installation, "1.2.0", &cand, now).unwrap();
        // Stored but not approved: activation fails closed by name.
        assert!(check_approval_for_binding(&dir, &binding_for(&cand)).unwrap_err().contains("not_approved"));
        approve_verified(&dir, &installation, &cand, Surface::Cli, now).unwrap();
        assert!(check_approval_for_binding(&dir, &binding_for(&cand)).is_ok());
        let approved = approved_signed_candidate(&dir, &binding_for(&cand)).unwrap();
        assert_eq!(approved.identity_digest, cand.identity_digest);
        assert_eq!(approved.data_schema, 2);
        assert_eq!(approved.reads_data_schemas, vec![2]);
        // A binding for a different manifest is not the approved release.
        let mut other = binding_for(&cand);
        other["identity"]["manifestDigest"] = json!("f".repeat(64));
        assert!(check_approval_for_binding(&dir, &other).unwrap_err().contains("not_approved"));
        // Cancellation in B blocks C activation.
        crate::release_notices::cancel_release(&dir, &installation, &cand.identity_digest, now + 1, Surface::Console).unwrap();
        assert!(check_approval_for_binding(&dir, &binding_for(&cand)).unwrap_err().contains("cancelled"));
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn signed_stage_bytes_reject_tampered_manifest_and_artifact() {
        use sha2::{Digest, Sha256};
        let dir = state_dir("stagebytes");
        let installation = crate::release_notices::default_installation().unwrap();
        let now = 1_700_000_000;
        let mut cand = candidate();
        let manifest = json!({"schema":"agent-relay.update/v1", "repository":"Ami-Khokhar/agent-relay",
            "version": cand.tag, "tag": cand.tag, "commit": cand.commit,
            "files":[{"path":"src/main.rs", "mode":"100644", "sha256":"d".repeat(64)}]});
        let manifest_bytes = manifest.to_string().into_bytes();
        cand.manifest_digest = format!("{:x}", Sha256::digest(&manifest_bytes));
        let artifact = b"signed artifact bytes";
        cand.artifact_sha256 = format!("{:x}", Sha256::digest(artifact));
        cand.artifact_size = artifact.len() as u64;
        let binding = binding_for(&cand);
        store_candidate(&dir, &installation, "1.2.0", &cand, now).unwrap();
        // Stored but not approved: staged bytes are refused.
        assert!(verify_signed_stage_bytes(&dir, &binding, Some(&manifest_bytes), Some(artifact)).is_err());
        approve_verified(&dir, &installation, &cand, Surface::Cli, now).unwrap();
        assert!(verify_signed_stage_bytes(&dir, &binding, Some(&manifest_bytes), Some(artifact)).is_ok(), "valid signed fixture passes");
        let mut changed_manifest = manifest_bytes.clone();
        changed_manifest[0] = b' ';
        assert!(verify_signed_stage_bytes(&dir, &binding, Some(&changed_manifest), Some(artifact)).is_err(), "changed manifest bytes rejected");
        assert!(verify_signed_stage_bytes(&dir, &binding, Some(&manifest_bytes), Some(b"tampered artifact")).is_err(), "changed artifact rejected");
        assert!(verify_signed_stage_bytes(&dir, &binding, Some(&manifest_bytes), Some(&artifact[..5])).is_err(), "truncated artifact rejected");
        let mut oversized = artifact.to_vec();
        oversized.push(b'!');
        assert!(verify_signed_stage_bytes(&dir, &binding, Some(&manifest_bytes), Some(&oversized)).is_err(), "oversized artifact rejected");
        // Legacy path (no notice store) is unaffected by signed checks.
        let legacy = state_dir("stagebytes-legacy");
        assert!(verify_signed_stage_bytes(&legacy, &binding, Some(b"anything"), Some(b"anything")).is_ok());
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&legacy);
    }
}
