//! Verification of signed release metadata (lane A2). B stores notices and
//! approvals against `identity_digest`; C re-verifies artifact/manifest bytes
//! against a `VerifiedRelease` before activation.
use crate::release_metadata::{
    decode_hex, parse_envelope, parse_payload, parse_rfc3339_utc, payload_digest,
    verify_signature, ReleasePayload, TrustStore,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_CLOCK_SKEW_SECS: i64 = 300;
const MAX_VALIDITY_SECS: i64 = 30 * 24 * 60 * 60;
const EXPIRED: &str = "release metadata has expired";
pub(crate) const NOT_NEWER: &str = "release version is not newer than installed version";
const STALE_SEQUENCE: &str = "stale release sequence";
const OLDER_THAN_KNOWN: &str = "release version older than highest known version";

/// Rejections, all made after the signature check, that only mean an authentic
/// release is no longer on offer. A feed keeps old releases, so one of these
/// must not fail the check for the others.
pub(crate) fn no_longer_offered(error: &str) -> bool {
    [EXPIRED, STALE_SEQUENCE, OLDER_THAN_KNOWN].contains(&error)
}

/// Anti-rollback state persisted by B in the notice store.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Freshness {
    pub highest_sequence: Option<u64>,
    pub highest_metadata_digest: Option<String>,
    pub highest_version: Option<String>,
}
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct VerifiedRelease {
    pub payload: ReleasePayload,
    /// SHA-256 hex of the canonical signed payload bytes.
    pub identity_digest: String,
    /// Same canonical payload digest; the signed payload is the metadata.
    pub metadata_digest: String,
    pub payload_json: Value,
}
impl VerifiedRelease {
    /// Major-only comparison. Never maps a major upgrade to a severity.
    pub(crate) fn is_major_upgrade(&self, installed_version: &str) -> bool {
        match (
            crate::release_discovery::major_version(&self.payload.version),
            crate::release_discovery::major_version(installed_version),
        ) {
            (Ok(candidate), Ok(installed)) => candidate.len()
                .cmp(&installed.len())
                .then_with(|| candidate.cmp(&installed))
                == Ordering::Greater,
            _ => false,
        }
    }
    pub(crate) fn to_json(&self) -> Value {
        let mut out = self.payload_json.clone();
        if let Some(obj) = out.as_object_mut() {
            obj.insert("identityDigest".into(), json!(self.identity_digest));
            obj.insert("metadataDigest".into(), json!(self.metadata_digest));
        }
        out
    }
}

pub(crate) fn verify_envelope(
    raw: &[u8],
    trust: &TrustStore,
    now: SystemTime,
    freshness: &Freshness,
    installed_version: &str,
) -> Result<VerifiedRelease, String> {
    let envelope = parse_envelope(raw)?;
    let payload = parse_payload(&envelope.payload)?;
    let digest = payload_digest(&envelope.payload);
    if trust.is_empty() {
        return Err("no trusted release keys configured".into());
    }
    for sig in &envelope.signatures {
        if sig.algorithm != "ed25519" {
            return Err("unsupported signature algorithm".into());
        }
        decode_hex(&sig.signature_hex, 128)
            .map_err(|_| "signature must be 128 lowercase hex characters".to_string())?;
        let key = trust
            .get(&sig.key_id)
            .ok_or_else(|| format!("unknown release signing key: {}", sig.key_id))?;
        if !verify_signature(&envelope.payload, key, &sig.signature_hex) {
            return Err("release metadata signature verification failed".into());
        }
    }
    let now_secs = now
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "current time is before the Unix epoch".to_string())?
        .as_secs() as i64;
    let issued = parse_rfc3339_utc(&payload.issued_at)?;
    let expires = parse_rfc3339_utc(&payload.expires_at)?;
    if issued > now_secs + MAX_CLOCK_SKEW_SECS {
        return Err("release metadata issued in the future".into());
    }
    if expires <= now_secs {
        return Err(EXPIRED.into());
    }
    if expires <= issued || expires > issued + MAX_VALIDITY_SECS {
        return Err("release metadata validity window exceeds 30 days".into());
    }
    // Semver ordering is release_discovery's, so 1.10.0 > 1.9.0 by construction.
    match crate::release_discovery::compare_versions(&payload.version, installed_version)? {
        Ordering::Greater => {}
        _ => return Err(NOT_NEWER.into()),
    }
    if let Some(highest) = freshness.highest_sequence {
        if payload.sequence < highest {
            return Err(STALE_SEQUENCE.into());
        }
        if payload.sequence == highest {
            if let Some(seen) = &freshness.highest_metadata_digest {
                if seen != &digest {
                    return Err("release sequence reused with different metadata".into());
                }
            }
        }
    }
    if let Some(highest_version) = &freshness.highest_version {
        if crate::release_discovery::compare_versions(&payload.version, highest_version)?
            == Ordering::Less
        {
            return Err(OLDER_THAN_KNOWN.into());
        }
    }
    Ok(VerifiedRelease {
        payload_json: envelope.payload.clone(),
        metadata_digest: digest.clone(),
        identity_digest: digest,
        payload,
    })
}

pub(crate) fn verify_artifact(
    bytes: &[u8],
    expected_sha256: &str,
    expected_size: Option<u64>,
) -> Result<(), String> {
    if let Some(size) = expected_size {
        if bytes.len() as u64 != size {
            return Err("artifact size does not match signed metadata".into());
        }
    }
    let actual = crate::release_metadata::encode_hex(&Sha256::digest(bytes));
    if actual != expected_sha256 {
        return Err("artifact sha256 does not match signed metadata".into());
    }
    Ok(())
}

pub(crate) fn verify_manifest_bytes(
    bytes: &[u8],
    metadata: &VerifiedRelease,
) -> Result<(), String> {
    verify_manifest_digest(
        bytes,
        &metadata.payload.manifest.sha256,
        &metadata.payload.tag,
        &metadata.payload.commit,
    )
}

/// Digest+shape check used by Lane C staging, where the approved signed
/// candidate is joined from the notice store rather than carried as a
/// `VerifiedRelease`. Same rules as `verify_manifest_bytes`.
pub(crate) fn verify_manifest_digest(
    bytes: &[u8],
    expected_sha256: &str,
    tag: &str,
    commit: &str,
) -> Result<(), String> {
    let actual = crate::release_metadata::encode_hex(&Sha256::digest(bytes));
    if actual != expected_sha256 {
        return Err("manifest sha256 does not match signed metadata".into());
    }
    crate::release_manifest::validate(bytes, tag, commit)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release_metadata::{
        encode_hex, sign_payload, ArtifactRef, ManifestRef, ReleasePayload, ENVELOPE_SCHEMA,
    };
    use ed25519_dalek::SigningKey;
    use std::time::Duration;

    fn payload() -> ReleasePayload {
        ReleasePayload {
            sequence: 12,
            issued_at: "2026-12-24T00:00:00Z".into(),
            expires_at: "2026-12-31T00:00:00Z".into(),
            version: "1.3.0".into(),
            tag: "v1.3.0".into(),
            commit: "a".repeat(40),
            platform: "macos-aarch64".into(),
            artifact: ArtifactRef {
                name: "agent-relay-native-macos-arm64.tar.gz".into(),
                sha256: "b".repeat(64),
                size: 5,
            },
            manifest: ManifestRef {
                name: "agent-relay-manifest.json".into(),
                sha256: "c".repeat(64),
            },
            severity: "routine".into(),
            category: "feature".into(),
            affected_versions: vec!["1.2.0".into()],
            notes: "hi".into(),
            data_schema: 2,
            reads_data_schemas: vec![1, 2],
        }
    }
    fn trust_for(key: &SigningKey) -> TrustStore {
        TrustStore::from_entries(vec![(
            "fixture-1".into(),
            encode_hex(&key.verifying_key().to_bytes()),
        )])
        .unwrap()
    }
    fn envelope(p: &ReleasePayload, key: &SigningKey) -> Vec<u8> {
        let value = p.to_json();
        json!({"schema": ENVELOPE_SCHEMA, "payload": value.clone(),
            "signatures": [{"keyId": "fixture-1", "algorithm": "ed25519",
                            "signature": sign_payload(&value, key)}]})
        .to_string()
        .into_bytes()
    }
    fn now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(parse_rfc3339_utc("2026-12-25T00:00:00Z").unwrap() as u64)
    }
    fn verify(p: &ReleasePayload) -> Result<VerifiedRelease, String> {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        verify_envelope(&envelope(p, &key), &trust_for(&key), now(), &Freshness::default(), "1.2.0")
    }
    #[test]
    fn valid_envelope_verifies_with_digest_and_major_flag() {
        let v = verify(&payload()).unwrap();
        assert_eq!(v.identity_digest, payload_digest(&v.payload_json));
        assert_eq!(v.metadata_digest, v.identity_digest);
        assert!(!v.is_major_upgrade("1.2.0"));
        assert!(v.is_major_upgrade("0.9.9"));
        assert_eq!(v.payload.severity, "routine", "major is separate from severity");
        assert_eq!(v.to_json()["identityDigest"], v.identity_digest);
    }
    #[test]
    fn rejects_wrong_key_unknown_key_and_tampered_payload() {
        let p = payload();
        let good = SigningKey::from_bytes(&[7u8; 32]);
        let other = SigningKey::from_bytes(&[8u8; 32]);
        assert!(verify_envelope(&envelope(&p, &other), &trust_for(&good), now(), &Freshness::default(), "1.2.0").is_err(), "wrong signing key");
        let mut env: Value = serde_json::from_slice(&envelope(&p, &good)).unwrap();
        env["signatures"][0]["keyId"] = json!("unknown-key");
        assert!(verify_envelope(env.to_string().as_bytes(), &trust_for(&good), now(), &Freshness::default(), "1.2.0").is_err(), "unknown keyId");
        let mut tampered = p.clone();
        tampered.version = "1.3.1".into();
        tampered.tag = "v1.3.1".into();
        let raw = envelope(&p, &good);
        let mut env: Value = serde_json::from_slice(&raw).unwrap();
        env["payload"] = tampered.to_json();
        assert!(verify_envelope(env.to_string().as_bytes(), &trust_for(&good), now(), &Freshness::default(), "1.2.0").is_err(), "tampered payload");
        let mut bad_sig: Value = serde_json::from_slice(&raw).unwrap();
        bad_sig["signatures"][0]["signature"] = json!("zz");
        assert!(verify_envelope(bad_sig.to_string().as_bytes(), &trust_for(&good), now(), &Freshness::default(), "1.2.0").is_err(), "malformed signature");
        assert!(verify_envelope(&raw, &TrustStore::default(), now(), &Freshness::default(), "1.2.0").is_err(), "empty trust store fails closed");
    }
    #[test]
    fn rejects_downgrade_equal_and_accepts_1_10_over_1_9() {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let raw = envelope(&payload(), &key);
        for installed in ["1.3.0", "1.4.0"] {
            assert!(verify_envelope(&raw, &trust_for(&key), now(), &Freshness::default(), installed).is_err(), "{installed}");
        }
        let mut p = payload();
        p.version = "1.10.0".into();
        p.tag = "v1.10.0".into();
        let raw110 = envelope(&p, &key);
        assert!(verify_envelope(&raw110, &trust_for(&key), now(), &Freshness::default(), "1.9.0").is_ok());
        assert!(verify_envelope(&envelope(&payload(), &key), &trust_for(&key), now(), &Freshness::default(), "1.10.0").is_err());
    }
    #[test]
    fn rejects_expired_future_issued_and_overlong_validity() {
        let mut p = payload();
        p.expires_at = "2026-12-24T12:00:00Z".into();
        assert!(verify(&p).is_err(), "expired at fixed now");
        let mut p = payload();
        p.issued_at = "2026-12-25T00:10:00Z".into();
        p.expires_at = "2026-12-31T00:00:00Z".into();
        assert!(verify(&p).is_err(), "issued more than 300s in future");
        let mut p = payload();
        p.expires_at = "2027-02-01T00:00:00Z".into();
        assert!(verify(&p).is_err(), "validity over 30 days");
        let mut p = payload();
        p.issued_at = "2026-12-24T23:59:00Z".into();
        assert!(verify(&p).is_ok(), "within clock skew");
    }
    #[test]
    fn rejects_stale_sequence_equal_sequence_new_digest_and_stale_version() {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let raw = envelope(&payload(), &key);
        let trust = trust_for(&key);
        let f = Freshness { highest_sequence: Some(13), highest_metadata_digest: None, highest_version: None };
        assert!(verify_envelope(&raw, &trust, now(), &f, "1.2.0").is_err(), "sequence 12 < 13");
        let good_digest = payload_digest(&payload().to_json());
        let f = Freshness { highest_sequence: Some(12), highest_metadata_digest: Some("0".repeat(64)), highest_version: None };
        assert!(verify_envelope(&raw, &trust, now(), &f, "1.2.0").is_err(), "equal sequence, different digest");
        let f = Freshness { highest_sequence: Some(12), highest_metadata_digest: Some(good_digest), highest_version: None };
        assert!(verify_envelope(&raw, &trust, now(), &f, "1.2.0").is_ok(), "exact replay allowed");
        let f = Freshness { highest_sequence: None, highest_metadata_digest: None, highest_version: Some("1.9.0".into()) };
        assert!(verify_envelope(&raw, &trust, now(), &f, "1.2.0").is_err(), "version below highest known");
        let f = Freshness { highest_version: Some("1.3.0".into()), ..Default::default() };
        assert!(verify_envelope(&raw, &trust, now(), &f, "1.2.0").is_ok(), "equal highest version allowed");
    }
    #[test]
    fn rejects_wrong_platform_and_bad_reads_schemas_even_when_signed() {
        let mut p = payload();
        p.platform = "linux-x86_64".into();
        assert!(verify(&p).is_err(), "artifact name no longer matches platform");
        let mut p = payload();
        p.reads_data_schemas = vec![2, 1];
        assert!(verify(&p).is_err());
        let mut p = payload();
        p.affected_versions = vec!["latest".into()];
        assert!(verify(&p).is_err());
    }
    #[test]
    fn artifact_bytes_checked_against_sha256_and_size() {
        assert!(verify_artifact(b"hello", &"b".repeat(64), Some(5)).is_err(), "wrong digest");
        let digest = encode_hex(&Sha256::digest(b"hello"));
        assert!(verify_artifact(b"hello", &digest, Some(5)).is_ok());
        assert!(verify_artifact(b"hello!", &digest, Some(5)).is_err(), "truncated/oversized size mismatch");
        assert!(verify_artifact(b"hell", &digest, Some(5)).is_err());
        assert!(verify_artifact(b"hello", &digest, None).is_ok());
    }
    #[test]
    fn manifest_bytes_checked_against_digest_and_existing_validation() {
        let manifest = json!({"schema": "agent-relay.update/v1", "repository": "Ami-Khokhar/agent-relay",
            "version": "v1.3.0", "tag": "v1.3.0", "commit": "a".repeat(40),
            "files": [{"path": "src/main.rs", "mode": "100644", "sha256": "d".repeat(64)}]});
        let bytes = manifest.to_string().into_bytes();
        let mut p = payload();
        p.manifest.sha256 = encode_hex(&Sha256::digest(&bytes));
        let v = verify(&p).unwrap();
        assert!(verify_manifest_bytes(&bytes, &v).is_ok());
        let mut changed = bytes.clone();
        changed[0] = b' ';
        assert!(verify_manifest_bytes(&changed, &v).is_err(), "changed manifest bytes");
        let mut other = payload();
        other.manifest.sha256 = "0".repeat(64);
        let v2 = verify(&other).unwrap();
        assert!(verify_manifest_bytes(&bytes, &v2).is_err(), "digest mismatch");
    }
}
