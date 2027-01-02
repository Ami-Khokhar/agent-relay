use serde_json::Value;
use std::{fs, path::Path};

/// Activation approval for a native binding (contract B2/C1, wired by E).
///
/// When a Lane B notice store exists in `state`, this requires B's real
/// `approval_for_activation`, joined from the binding by manifest digest +
/// target commit (the binding's legacy `identityDigest` is a different
/// namespace from Lane A's signed-payload digest, so it is never used as
/// the approval key). Named B errors (`cancelled`, `hold_critical_security`,
/// `not_approved`, ...) fail activation closed.
///
/// Approval is always required: without a notice store there is none.
pub(crate) fn check_approval_for_binding(state: &Path, binding: &Value) -> Result<(), String> {
    let manifest_digest = binding["identity"]["manifestDigest"].as_str().unwrap_or("");
    let commit = binding["targetCommit"].as_str().unwrap_or("");
    if manifest_digest.is_empty() || commit.is_empty() {
        return Err("not_approved: activation binding carries no signed-release manifest identity".into());
    }
    let installation = crate::releases::notices::default_installation()?;
    let now = crate::releases::notices::release_now();
    crate::releases::notices::approval_for_activation_by_manifest(state, &installation, manifest_digest, commit, now)
        .map(|_| ())
        .map_err(|e| format!("{e}: {}", crate::releases::notices::HOW_TO_APPROVE))
}

/// The approved Lane A candidate joined from a binding, when its approval
/// currently authorizes activation. C uses
/// its `dataSchema`/`readsDataSchemas` for snapshot and health-proof
/// decisions instead of any binding-carried fallback.
pub(crate) fn approved_signed_candidate(state: &Path, binding: &Value) -> Option<crate::releases::notices::Candidate> {
    let manifest_digest = binding["identity"]["manifestDigest"].as_str()?;
    let commit = binding["targetCommit"].as_str()?;
    let installation = crate::releases::notices::default_installation().ok()?;
    let now = crate::releases::notices::release_now();
    crate::releases::notices::approved_candidate_by_manifest(state, &installation, manifest_digest, commit, now)
        .ok()
        .map(|(_, cand)| cand)
}

/// Verify staged bytes against the approved signed candidate (P1).
///
/// The candidate joined by manifest digest + commit must currently be
/// approved, manifest bytes (when
/// given) must match its signed manifest digest and pass manifest
/// validation, and artifact bytes (when given) must match its signed
/// sha256 and size via Lane A's `verify_artifact`. Changed, truncated
/// or wrong-size artifacts and changed manifests are rejected here,
/// before any transaction side effect.
pub(crate) fn verify_signed_stage_bytes(
    state: &Path,
    binding: &Value,
    manifest_raw: Option<&[u8]>,
    artifact_bytes: Option<&[u8]>,
) -> Result<(), String> {
    let cand = approved_signed_candidate(state, binding)
        .ok_or_else(|| format!("not_approved: {}", crate::releases::notices::HOW_TO_APPROVE))?;
    if let Some(manifest) = manifest_raw {
        crate::releases::verify::verify_manifest_digest(manifest, &cand.manifest_digest, &cand.tag, &cand.commit)?;
    }
    if let Some(bytes) = artifact_bytes {
        crate::releases::verify::verify_artifact(bytes, &cand.artifact_sha256, Some(cand.artifact_size))?;
    }
    Ok(())
}

/// Artifact bytes for signed staging: the controlled feed file when a
/// feed is configured, else `<package-parent>/<artifact_name>` beside the
/// unpacked package directory. Missing bytes are an error, so staging fails
/// closed instead of activating unverified bytes.
pub(crate) fn signed_artifact_bytes(state: &Path, binding: &Value, package: &Path) -> Result<Vec<u8>, String> {
    let cand = approved_signed_candidate(state, binding)
        .ok_or_else(|| format!("not_approved: {}", crate::releases::notices::HOW_TO_APPROVE))?;
    if let Some(bytes) = crate::releases::notices::controlled_artifact_bytes(&cand.artifact_name)? {
        return Ok(bytes);
    }
    let parent = package.parent().ok_or("package path has no parent directory")?;
    let path = parent.join(&cand.artifact_name);
    let meta = fs::symlink_metadata(&path).map_err(|_| "signed artifact bytes are missing beside the staged package; refusing staging".to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("signed artifact beside the staged package is not a regular file".into());
    }
    fs::read(&path).map_err(|e| format!("cannot read signed artifact bytes: {e}"))
}

#[cfg(test)]
mod approval_adapter_tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;
    use crate::releases::notices::{approve_verified, store_candidate, Candidate, Surface};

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
        let base = crate::testing::temp_dir().join(format!("approval-{tag}-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&base).unwrap();
        let canon = fs::canonicalize(&base).unwrap();
        fs::remove_dir_all(&base).unwrap();
        canon
    }
    #[test]
    fn without_a_notice_store_nothing_is_approved() {
        let dir = state_dir("empty");
        assert!(check_approval_for_binding(&dir, &binding_for(&candidate())).unwrap_err().starts_with("not_approved: "));
        assert!(approved_signed_candidate(&dir, &binding_for(&candidate())).is_none());
    }
    #[test]
    fn notice_store_approval_gates_activation_by_manifest_join() {
        let dir = state_dir("store");
        let installation = crate::releases::notices::default_installation().unwrap();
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
        crate::releases::notices::cancel_release(&dir, &installation, &cand.identity_digest, now + 1, Surface::Console).unwrap();
        assert!(check_approval_for_binding(&dir, &binding_for(&cand)).unwrap_err().contains("cancelled"));
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn signed_stage_bytes_reject_tampered_manifest_and_artifact() {
        use sha2::{Digest, Sha256};
        let dir = state_dir("stagebytes");
        let installation = crate::releases::notices::default_installation().unwrap();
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
        // Without a notice store nothing is authorized.
        assert!(verify_signed_stage_bytes(&state_dir("stagebytes-empty"), &binding, None, None).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
