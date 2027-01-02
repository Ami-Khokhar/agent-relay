//! Signed release metadata (lane A1, contract in
//! `docs/release-metadata.md`). B/C consume `VerifiedRelease` from
//! `release_verify`; this module owns the envelope shape, canonical signed
//! bytes and the trust store only.
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

pub(crate) const ENVELOPE_SCHEMA: &str = "agent-relay.release-metadata/v1";
pub(crate) const PAYLOAD_SCHEMA: &str = "agent-relay.release-payload/v1";
pub(crate) const TRUST_SCHEMA: &str = "agent-relay.release-trust/v1";
pub(crate) const REPOSITORY: &str = "Ami-Khokhar/agent-relay";
pub(crate) const TRUST_FILE_ENV: &str = "AGENT_RELAY_RELEASE_TRUST_FILE";
const MAX_ENVELOPE_BYTES: usize = 64 * 1024;
const MAX_NOTES_CHARS: usize = 2000;
pub(crate) const PLATFORMS: [&str; 4] = [
    "linux-x86_64",
    "linux-aarch64",
    "macos-x86_64",
    "macos-aarch64",
];

/// Release archive name written by `scripts/package-native.sh`.
/// Platform ids use `aarch64`; the packager spells that architecture `arm64`.
pub(crate) fn artifact_name_for_platform(platform: &str) -> Option<&'static str> {
    match platform {
        "linux-x86_64" => Some("agent-relay-native-linux-x86_64.tar.gz"),
        "linux-aarch64" => Some("agent-relay-native-linux-arm64.tar.gz"),
        "macos-x86_64" => Some("agent-relay-native-macos-x86_64.tar.gz"),
        "macos-aarch64" => Some("agent-relay-native-macos-arm64.tar.gz"),
        _ => None,
    }
}
/// Production trust anchors, compiled in. Empty until the offline production
/// signing key is provisioned (see docs/release-metadata.md): with no keys
/// every envelope is rejected, which fails closed rather than trusting a
/// downloaded key. Keys are identified by `keyId` and may overlap on rotation.
const PRODUCTION_PUBLIC_KEYS: &[(&str, &str)] = &[];

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ArtifactRef {
    pub name: String,
    pub sha256: String,
    pub size: u64,
}
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ManifestRef {
    pub name: String,
    pub sha256: String,
}
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ReleasePayload {
    pub sequence: u64,
    pub issued_at: String,
    pub expires_at: String,
    pub version: String,
    pub tag: String,
    pub commit: String,
    pub platform: String,
    pub artifact: ArtifactRef,
    pub manifest: ManifestRef,
    pub severity: String,
    pub category: String,
    pub affected_versions: Vec<String>,
    pub notes: String,
    pub data_schema: u32,
    pub reads_data_schemas: Vec<u32>,
}
#[cfg(test)]
impl ReleasePayload {
    pub(crate) fn to_json(&self) -> Value {
        serde_json::json!({
            "schema": PAYLOAD_SCHEMA, "repository": REPOSITORY,
            "sequence": self.sequence, "issuedAt": self.issued_at,
            "expiresAt": self.expires_at, "version": self.version,
            "tag": self.tag, "commit": self.commit, "platform": self.platform,
            "artifact": {"name": self.artifact.name, "sha256": self.artifact.sha256, "size": self.artifact.size},
            "manifest": {"name": self.manifest.name, "sha256": self.manifest.sha256},
            "severity": self.severity, "category": self.category,
            "affectedVersions": self.affected_versions, "notes": self.notes,
            "dataSchema": self.data_schema, "readsDataSchemas": self.reads_data_schemas,
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SignatureEntry {
    pub key_id: String,
    pub algorithm: String,
    pub signature_hex: String,
}
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Envelope {
    pub payload: Value,
    pub signatures: Vec<SignatureEntry>,
}

pub(crate) fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub(crate) fn decode_hex(s: &str, len: usize) -> Result<Vec<u8>, String> {
    if !is_lower_hex(s, len) {
        return Err(format!("expected {len} lowercase hex characters"));
    }
    Ok((0..len / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect())
}
pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
/// Stable semver without leading `v`, prerelease or build suffix.
pub(crate) fn validate_plain_version(version: &str, what: &str) -> Result<(), String> {
    if version.starts_with('v') || version.contains('-') || version.contains('+') {
        return Err(format!("{what} must be a plain stable semver without 'v'"));
    }
    crate::releases::discovery::validate_stable(&format!("v{version}"))
        .map_err(|_| format!("{what} is not valid semver"))
}
pub(crate) fn parse_rfc3339_utc(s: &str) -> Result<i64, String> {
    if !s.ends_with('Z') {
        return Err("timestamp must be RFC3339 UTC ending in Z".into());
    }
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|t| t.timestamp())
        .map_err(|_| "timestamp is not valid RFC3339".to_string())
}
fn exact_keys(obj: &Map<String, Value>, expected: &[&str], what: &str) -> Result<(), String> {
    if obj.len() != expected.len() || expected.iter().any(|k| !obj.contains_key(*k)) {
        return Err(format!("{what} has missing or unexpected fields"));
    }
    Ok(())
}
fn req_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    obj.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{key} must be a string"))
}
fn req_u64(obj: &Map<String, Value>, key: &str) -> Result<u64, String> {
    obj.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{key} must be an unsigned integer"))
}
/// Validate every payload field except signature, freshness and time-relative
/// rules (owned by `release_verify`).
pub(crate) fn parse_payload(value: &Value) -> Result<ReleasePayload, String> {
    let obj = value.as_object().ok_or("payload must be an object")?;
    exact_keys(
        obj,
        &[
            "schema", "repository", "sequence", "issuedAt", "expiresAt", "version", "tag",
            "commit", "platform", "artifact", "manifest", "severity", "category",
            "affectedVersions", "notes", "dataSchema", "readsDataSchemas",
        ],
        "payload",
    )?;
    if req_str(obj, "schema")? != PAYLOAD_SCHEMA {
        return Err("payload schema mismatch".into());
    }
    if req_str(obj, "repository")? != REPOSITORY {
        return Err("payload repository mismatch".into());
    }
    let issued_at = req_str(obj, "issuedAt")?.to_string();
    let expires_at = req_str(obj, "expiresAt")?.to_string();
    parse_rfc3339_utc(&issued_at)?;
    parse_rfc3339_utc(&expires_at)?;
    let version = req_str(obj, "version")?.to_string();
    validate_plain_version(&version, "version")?;
    let tag = req_str(obj, "tag")?.to_string();
    if tag != format!("v{version}") && tag != version {
        return Err("tag must be version or v+version".into());
    }
    let commit = req_str(obj, "commit")?.to_string();
    if !is_lower_hex(&commit, 40) {
        return Err("commit must be 40 lowercase hex characters".into());
    }
    let platform = req_str(obj, "platform")?.to_string();
    if !PLATFORMS.contains(&platform.as_str()) {
        return Err("unsupported platform".into());
    }
    let art = obj["artifact"].as_object().ok_or("artifact must be an object")?;
    exact_keys(art, &["name", "sha256", "size"], "artifact")?;
    let artifact = ArtifactRef {
        name: req_str(art, "name")?.to_string(),
        sha256: req_str(art, "sha256")?.to_string(),
        size: req_u64(art, "size")?,
    };
    if artifact_name_for_platform(&platform) != Some(artifact.name.as_str()) {
        return Err("artifact name does not match platform".into());
    }
    if !is_lower_hex(&artifact.sha256, 64) {
        return Err("artifact sha256 must be 64 lowercase hex".into());
    }
    let man = obj["manifest"].as_object().ok_or("manifest must be an object")?;
    exact_keys(man, &["name", "sha256"], "manifest")?;
    let manifest = ManifestRef {
        name: req_str(man, "name")?.to_string(),
        sha256: req_str(man, "sha256")?.to_string(),
    };
    if manifest.name != "agent-relay-manifest.json" {
        return Err("manifest name must be agent-relay-manifest.json".into());
    }
    if !is_lower_hex(&manifest.sha256, 64) {
        return Err("manifest sha256 must be 64 lowercase hex".into());
    }
    let severity = req_str(obj, "severity")?.to_string();
    if !["routine", "important", "critical"].contains(&severity.as_str()) {
        return Err("invalid severity".into());
    }
    let category = req_str(obj, "category")?.to_string();
    if !["feature", "bugfix", "security", "maintenance"].contains(&category.as_str()) {
        return Err("invalid category".into());
    }
    let affected_versions = obj["affectedVersions"]
        .as_array()
        .ok_or("affectedVersions must be an array")?
        .iter()
        .map(|v| v.as_str().map(str::to_string).ok_or("affectedVersions entries must be strings"))
        .collect::<Result<Vec<_>, _>>()?;
    let mut seen = HashSet::new();
    for v in &affected_versions {
        validate_plain_version(v, "affectedVersions entry")?;
        if !seen.insert(v.clone()) {
            return Err("affectedVersions contains a duplicate".into());
        }
    }
    let notes = req_str(obj, "notes")?.to_string();
    if notes.chars().count() > MAX_NOTES_CHARS {
        return Err("notes exceeds 2000 characters".into());
    }
    let data_schema = u32::try_from(req_u64(obj, "dataSchema")?)
        .map_err(|_| "dataSchema out of range".to_string())?;
    if data_schema == 0 {
        return Err("dataSchema must be >= 1".into());
    }
    let reads = obj["readsDataSchemas"]
        .as_array()
        .ok_or("readsDataSchemas must be an array")?
        .iter()
        .map(|v| {
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or("readsDataSchemas entries must be u32")
        })
        .collect::<Result<Vec<u32>, _>>()?;
    if reads.is_empty()
        || reads.iter().any(|&n| n == 0)
        || !reads.windows(2).all(|w| w[0] < w[1])
        || !reads.contains(&data_schema)
    {
        return Err("readsDataSchemas must be sorted unique, >=1, and contain dataSchema".into());
    }
    Ok(ReleasePayload {
        sequence: req_u64(obj, "sequence")?,
        issued_at,
        expires_at,
        version,
        tag,
        commit,
        platform,
        artifact,
        manifest,
        severity,
        category,
        affected_versions,
        notes,
        data_schema,
        reads_data_schemas: reads,
    })
}
/// Strict envelope parse: size bound, duplicate-key rejection at any depth,
/// exact top-level and signature-entry shapes.
pub(crate) fn parse_envelope(raw: &[u8]) -> Result<Envelope, String> {
    if raw.len() > MAX_ENVELOPE_BYTES {
        return Err("release metadata exceeds 64 KiB".into());
    }
    let crate::releases::manifest::Strict(value) =
        serde_json::from_slice(raw).map_err(|e| format!("invalid release metadata JSON: {e}"))?;
    let obj = value.as_object().ok_or("release metadata must be an object")?;
    exact_keys(obj, &["schema", "payload", "signatures"], "envelope")?;
    if req_str(obj, "schema")? != ENVELOPE_SCHEMA {
        return Err("envelope schema mismatch".into());
    }
    let sigs = obj["signatures"]
        .as_array()
        .ok_or("signatures must be an array")?;
    if sigs.is_empty() || sigs.len() > 8 {
        return Err("signatures must contain 1 to 8 entries".into());
    }
    let mut signatures = Vec::new();
    let mut key_ids = HashSet::new();
    for sig in sigs {
        let s = sig.as_object().ok_or("signature entry must be an object")?;
        exact_keys(s, &["keyId", "algorithm", "signature"], "signature")?;
        let entry = SignatureEntry {
            key_id: req_str(s, "keyId")?.to_string(),
            algorithm: req_str(s, "algorithm")?.to_string(),
            signature_hex: req_str(s, "signature")?.to_string(),
        };
        if entry.key_id.is_empty() || !key_ids.insert(entry.key_id.clone()) {
            return Err("signature keyId empty or duplicated".into());
        }
        signatures.push(entry);
    }
    Ok(Envelope {
        payload: obj["payload"].clone(),
        signatures,
    })
}
/// Canonical signed bytes: compact JSON, object keys sorted recursively,
/// arrays in order, strings via serde_json escaping (non-ASCII as raw UTF-8).
pub(crate) fn canonical_bytes(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write_canonical(value, &mut out);
    out
}
fn write_canonical(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        Value::Number(n) => out.extend_from_slice(n.to_string().as_bytes()),
        Value::String(s) => out.extend_from_slice(serde_json::to_string(s).unwrap().as_bytes()),
        Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 { out.push(b','); }
                write_canonical(item, out);
            }
            out.push(b']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push(b'{');
            for (i, key) in keys.iter().enumerate() {
                if i > 0 { out.push(b','); }
                out.extend_from_slice(serde_json::to_string(key).unwrap().as_bytes());
                out.push(b':');
                write_canonical(&map[*key], out);
            }
            out.push(b'}');
        }
    }
}
pub(crate) fn payload_digest(payload: &Value) -> String {
    encode_hex(&Sha256::digest(canonical_bytes(payload)))
}
/// Sign canonical payload bytes with a fixture/test key. Production signing
/// happens offline on the publisher side; see docs/release-metadata.md.
#[cfg(test)]
pub(crate) fn sign_payload(payload: &Value, signing_key: &ed25519_dalek::SigningKey) -> String {
    use ed25519_dalek::Signer;
    encode_hex(&signing_key.sign(&canonical_bytes(payload)).to_bytes())
}
pub(crate) fn verify_signature(
    payload: &Value,
    public_key: &[u8; 32],
    signature_hex: &str,
) -> bool {
    let Ok(sig_bytes) = decode_hex(signature_hex, 128) else { return false };
    let Ok(key) = VerifyingKey::from_bytes(public_key) else { return false };
    let sig_array = <[u8; 64]>::try_from(sig_bytes.as_slice()).unwrap_or([0; 64]);
    let sig = Signature::from_bytes(&sig_array);
    ed25519_dalek::Verifier::verify(&key, &canonical_bytes(payload), &sig).is_ok()
}
/// Trusted publisher keys keyed by `keyId`. Never populated from a download,
/// the artifact, the envelope or the installation.
#[derive(Debug, Clone, Default)]
pub(crate) struct TrustStore {
    entries: Vec<(String, [u8; 32])>,
}
impl TrustStore {
    pub(crate) fn from_entries(
        entries: Vec<(String, String)>,
    ) -> Result<Self, String> {
        let mut seen = HashSet::new();
        let mut parsed = Vec::new();
        for (key_id, hex_key) in entries {
            if key_id.is_empty() || !seen.insert(key_id.clone()) {
                return Err("trust keyId empty or duplicated".into());
            }
            let raw = decode_hex(&hex_key, 64)?;
            parsed.push((key_id, <[u8; 32]>::try_from(raw.as_slice()).unwrap()));
        }
        Ok(Self { entries: parsed })
    }
    pub(crate) fn production() -> Self {
        Self::from_entries(
            PRODUCTION_PUBLIC_KEYS.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        )
        .expect("compiled-in production keys are valid hex")
    }
    /// Fixture/test override only: private 0600 owner-only regular file,
    /// opened without following symlinks.
    pub(crate) fn load_file(path: &Path) -> Result<Self, String> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|e| format!("cannot open release trust file: {e}"))?;
        let meta = file.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & 0o077 != 0
        {
            return Err("release trust file is not a private owner-only regular file".into());
        }
        let mut raw = Vec::new();
        file.take((MAX_ENVELOPE_BYTES + 1) as u64)
            .read_to_end(&mut raw)
            .map_err(|e| format!("cannot read release trust file: {e}"))?;
        if raw.len() > MAX_ENVELOPE_BYTES {
            return Err("release trust file exceeds size limit".into());
        }
        let crate::releases::manifest::Strict(value) = serde_json::from_slice(&raw)
            .map_err(|e| format!("invalid release trust JSON: {e}"))?;
        let obj = value.as_object().ok_or("release trust must be an object")?;
        exact_keys(obj, &["schema", "keys"], "release trust")?;
        if req_str(obj, "schema")? != TRUST_SCHEMA {
            return Err("release trust schema mismatch".into());
        }
        let keys = obj["keys"].as_array().ok_or("trust keys must be an array")?;
        if keys.is_empty() {
            return Err("release trust contains no keys".into());
        }
        let mut entries = Vec::new();
        for entry in keys {
            let e = entry.as_object().ok_or("trust key entry must be an object")?;
            exact_keys(e, &["keyId", "algorithm", "publicKey"], "trust key")?;
            if req_str(e, "algorithm")? != "ed25519" {
                return Err("trust key algorithm must be ed25519".into());
            }
            entries.push((req_str(e, "keyId")?.to_string(), req_str(e, "publicKey")?.to_string()));
        }
        Self::from_entries(entries)
    }
    pub(crate) fn from_env() -> Result<Self, String> {
        match std::env::var_os(TRUST_FILE_ENV) {
            Some(v) if !v.is_empty() => Self::load_file(Path::new(&v)),
            _ => Ok(Self::production()),
        }
    }
    pub(crate) fn get(&self, key_id: &str) -> Option<&[u8; 32]> {
        self.entries.iter().find(|(id, _)| id == key_id).map(|(_, k)| k)
    }
    pub(crate) fn is_empty(&self) -> bool { self.entries.is_empty() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    pub(crate) fn fixture_payload() -> Value {
        json!({
            "schema": PAYLOAD_SCHEMA, "repository": REPOSITORY, "sequence": 12,
            "issuedAt": "2026-12-24T00:00:00Z", "expiresAt": "2026-12-31T00:00:00Z",
            "version": "1.3.0", "tag": "v1.3.0", "commit": "a".repeat(40),
            "platform": "macos-aarch64",
            "artifact": {"name": "agent-relay-native-macos-arm64.tar.gz", "sha256": "b".repeat(64), "size": 12345},
            "manifest": {"name": "agent-relay-manifest.json", "sha256": "c".repeat(64)},
            "severity": "routine", "category": "feature", "affectedVersions": ["1.2.0"],
            "notes": "héllo", "dataSchema": 2, "readsDataSchemas": [1, 2],
        })
    }
    #[test]
    fn canonical_sorts_keys_recursively_and_keeps_array_order_and_utf8() {
        let v = json!({"b": {"d": 1, "c": [3, 1]}, "a": "é"});
        assert_eq!(canonical_bytes(&v), "{\"a\":\"é\",\"b\":{\"c\":[3,1],\"d\":1}}".as_bytes());
        assert_eq!(
            payload_digest(&v),
            encode_hex(&Sha256::digest(canonical_bytes(&v)))
        );
    }
    #[test]
    fn parse_payload_roundtrip_and_rejections() {
        let p = parse_payload(&fixture_payload()).unwrap();
        assert_eq!(p.version, "1.3.0");
        assert_eq!(parse_payload(&p.to_json()).unwrap(), p);
        let mut bad = fixture_payload();
        bad["platform"] = json!("windows-x86_64");
        assert!(parse_payload(&bad).is_err());
        bad = fixture_payload();
        bad["extra"] = json!(1);
        assert!(parse_payload(&bad).is_err(), "unexpected field");
        bad = fixture_payload();
        bad["readsDataSchemas"] = json!([2, 1]);
        assert!(parse_payload(&bad).is_err(), "unsorted readsDataSchemas");
        bad = fixture_payload();
        bad["readsDataSchemas"] = json!([1]);
        assert!(parse_payload(&bad).is_err(), "readsDataSchemas missing dataSchema");
        bad = fixture_payload();
        bad["version"] = json!("v1.3.0");
        assert!(parse_payload(&bad).is_err());
        bad = fixture_payload();
        bad["commit"] = json!("A".repeat(40));
        assert!(parse_payload(&bad).is_err());
        bad = fixture_payload();
        bad["artifact"]["name"] = json!("../evil.tar.gz");
        assert!(parse_payload(&bad).is_err());
        bad = fixture_payload();
        bad["artifact"]["name"] = json!("agent-relay-macos-aarch64.tar.gz");
        assert!(parse_payload(&bad).is_err(), "signed name must be the packager archive");
        assert_eq!(
            artifact_name_for_platform("linux-aarch64"),
            Some("agent-relay-native-linux-arm64.tar.gz")
        );
    }
    #[test]
    fn envelope_rejects_duplicates_unknown_fields_and_oversize() {
        let env = json!({"schema": ENVELOPE_SCHEMA, "payload": fixture_payload(),
            "signatures": [{"keyId":"k1","algorithm":"ed25519","signature":"0".repeat(128)}]});
        assert_eq!(parse_envelope(env.to_string().as_bytes()).unwrap().signatures.len(), 1);
        assert!(parse_envelope(b"{\"schema\":\"x\",\"schema\":\"y\"}").is_err());
        let mut big = env.to_string().into_bytes();
        big.resize(MAX_ENVELOPE_BYTES + 1, b' ');
        assert!(parse_envelope(&big).is_err());
    }
    #[test]
    fn trust_store_rejects_duplicate_and_bad_keys() {
        let good = "d".repeat(64);
        assert!(TrustStore::from_entries(vec![("k".into(), good.clone())]).is_ok());
        assert!(TrustStore::from_entries(vec![("k".into(), good.clone()), ("k".into(), good.clone())]).is_err());
        assert!(TrustStore::from_entries(vec![("k".into(), "D".repeat(64))]).is_err());
        assert!(TrustStore::from_entries(vec![("k".into(), "d".repeat(63))]).is_err());
    }
    #[test]
    fn trust_file_requires_private_owner_only_file() {
        let dir = crate::testing::temp_dir().join(format!("relay-trust-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("trust.json");
        let doc = json!({"schema": TRUST_SCHEMA, "keys": [
            {"keyId": "fixture-1", "algorithm": "ed25519", "publicKey": "e".repeat(64)}]});
        std::fs::write(&path, doc.to_string()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(TrustStore::load_file(&path).is_err(), "world-readable trust file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let store = TrustStore::load_file(&path).unwrap();
        assert!(store.get("fixture-1").is_some());
        let dup = json!({"schema": TRUST_SCHEMA, "keys": [
            {"keyId": "k", "algorithm": "ed25519", "publicKey": "e".repeat(64)},
            {"keyId": "k", "algorithm": "ed25519", "publicKey": "f".repeat(64)}]});
        std::fs::write(&path, dup.to_string()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(TrustStore::load_file(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn fixture_signing_verifies_and_detects_tamper() {
        let key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let payload = fixture_payload();
        let sig = sign_payload(&payload, &key);
        let pubkey = key.verifying_key().to_bytes();
        assert!(verify_signature(&payload, &pubkey, &sig));
        let mut tampered = payload.clone();
        tampered["version"] = json!("1.3.1");
        assert!(!verify_signature(&tampered, &pubkey, &sig));
    }
}
