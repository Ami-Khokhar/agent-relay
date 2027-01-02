//! Publisher-side metadata generation from final packaged bytes.
//! Private key material is read from a 0600 file, never from argv.
//! Usage:
//!   release_metadata_publish --archive PATH --manifest PATH --version V
//!     --commit HEX --platform NAME --sequence N --key-file PATH --key-id ID
//!     --data-schema N --reads N[,N] --out PATH --trust-out PATH
//!     [--severity routine|important|critical] [--category feature|bugfix|security|maintenance]
//!     [--affected-versions V[,V]]
#[allow(dead_code)]
#[path = "../src/release_discovery.rs"]
mod release_discovery;
#[allow(dead_code)]
#[path = "../src/release_manifest.rs"]
mod release_manifest;
#[allow(dead_code)]
#[path = "../src/release_metadata.rs"]
mod release_metadata;

use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{env, fs, io::Read, os::unix::fs::PermissionsExt, path::Path};

fn arg(args: &[String], name: &str) -> String {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| pair[1].clone())
        .unwrap_or_else(|| panic!("missing {name}"))
}

fn optional_arg(args: &[String], name: &str, default: &str) -> String {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| pair[1].clone())
        .unwrap_or_else(|| default.to_string())
}

fn sha256_file(path: &Path) -> (String, u64) {
    let mut file = fs::File::open(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    (format!("{:x}", hasher.finalize()), size)
}

fn rfc3339(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .expect("timestamp")
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let archive = arg(&args, "--archive");
    let manifest = arg(&args, "--manifest");
    let version = arg(&args, "--version");
    let commit = arg(&args, "--commit");
    let platform = arg(&args, "--platform");
    let sequence: u64 = arg(&args, "--sequence").parse().expect("sequence");
    let key_file = arg(&args, "--key-file");
    let key_id = arg(&args, "--key-id");
    let data_schema: u64 = arg(&args, "--data-schema").parse().expect("data-schema");
    let reads = arg(&args, "--reads");
    let severity = optional_arg(&args, "--severity", "routine");
    let category = optional_arg(&args, "--category", "maintenance");
    let affected = optional_arg(&args, "--affected-versions", "");
    let out = arg(&args, "--out");
    let trust_out = arg(&args, "--trust-out");
    let meta = fs::symlink_metadata(&key_file).expect("signing key file");
    if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 {
        panic!("signing key file must be a private regular file");
    }
    let seed_hex = fs::read_to_string(&key_file).expect("signing key").trim().to_string();
    if !release_metadata::is_lower_hex(&seed_hex, 64) {
        eprintln!("signing key must be 64 lowercase hex characters");
        std::process::exit(1);
    }
    let seed: Vec<u8> = (0..32)
        .map(|i| u8::from_str_radix(&seed_hex[2 * i..2 * i + 2], 16).expect("hex seed"))
        .collect();
    let key = SigningKey::from_bytes(seed.as_slice().try_into().unwrap());
    let (artifact_sha, artifact_size) = sha256_file(Path::new(&archive));
    let (manifest_sha, _) = sha256_file(Path::new(&manifest));
    let artifact_name = Path::new(&archive)
        .file_name()
        .and_then(|n| n.to_str())
        .expect("archive name");
    let manifest_name = Path::new(&manifest)
        .file_name()
        .and_then(|n| n.to_str())
        .expect("manifest name");
    let mut reads_schemas: Vec<u64> = reads
        .split(',')
        .map(|v| v.parse().expect("reads schema"))
        .collect();
    reads_schemas.sort_unstable();
    reads_schemas.dedup();
    let affected_versions: Vec<String> = if affected.is_empty() {
        Vec::new()
    } else {
        affected.split(',').map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).collect()
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let payload = json!({
        "schema": "agent-relay.release-payload/v1",
        "repository": "Ami-Khokhar/agent-relay",
        "sequence": sequence,
        "issuedAt": rfc3339(now),
        "expiresAt": rfc3339(now + 7 * 86400),
        "version": version,
        "tag": format!("v{version}"),
        "commit": commit,
        "platform": platform,
        "artifact": {"name": artifact_name, "sha256": artifact_sha, "size": artifact_size},
        "manifest": {"name": manifest_name, "sha256": manifest_sha},
        "severity": severity,
        "category": category,
        "affectedVersions": affected_versions,
        "notes": format!("signed native package {version}"),
        "dataSchema": data_schema,
        "readsDataSchemas": reads_schemas,
    });
    release_metadata::parse_payload(&payload).expect("invalid release payload");
    let manifest_bytes = fs::read(&manifest).expect("read manifest");
    release_manifest::validate(manifest_bytes.as_slice(), &format!("v{version}"), &commit).expect("invalid release manifest");
    let sig = release_metadata::encode_hex(&key.sign(&release_metadata::canonical_bytes(&payload)).to_bytes());
    let pub_hex: String = key
        .verifying_key()
        .to_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let envelope = json!({
        "schema": "agent-relay.release-metadata/v1",
        "payload": payload,
        "signatures": [{"keyId": key_id, "algorithm": "ed25519", "signature": sig}]
    });
    fs::write(&out, serde_json::to_vec_pretty(&envelope).unwrap()).expect("write envelope");
    fs::set_permissions(&out, fs::Permissions::from_mode(0o600)).ok();
    let trust = json!({
        "schema": "agent-relay.release-trust/v1",
        "keys": [{"keyId": key_id, "algorithm": "ed25519", "publicKey": pub_hex}]
    });
    fs::write(&trust_out, serde_json::to_vec_pretty(&trust).unwrap()).expect("write trust");
    fs::set_permissions(&trust_out, fs::Permissions::from_mode(0o600)).ok();
}
