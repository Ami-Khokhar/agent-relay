use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

const IDENTITY_LIMIT: usize = 64 * 1024;
const RECEIPT_LIMIT: usize = 1024 * 1024;

fn read_json(input: impl Read, limit: usize, name: &str) -> Result<Value, String> {
    let mut bytes = Vec::new();
    input
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read {name}: {e}"))?;
    if bytes.len() > limit {
        return Err(format!("{name} exceeds size limit"));
    }
    let crate::release_manifest::Strict(value) =
        serde_json::from_slice(&bytes).map_err(|e| format!("invalid {name} JSON: {e}"))?;
    Ok(value)
}
fn hex(v: &Value, len: usize) -> bool {
    v.as_str().is_some_and(|s| {
        s.len() == len
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
pub(crate) fn identity(v: &Value) -> Result<(), String> {
    let obj = v.as_object().ok_or("identity must be an object")?;
    let keys = [
        "repository",
        "releaseId",
        "tag",
        "commit",
        "assetId",
        "manifestDigest",
        "publishedAt",
        "assetUpdatedAt",
    ];
    if obj.len() != keys.len()
        || keys.iter().any(|k| !obj.contains_key(*k))
        || v["repository"] != "Ami-Khokhar/agent-relay"
        || !v["releaseId"].as_u64().is_some_and(|n| n > 0)
        || !v["assetId"].as_u64().is_some_and(|n| n > 0)
        || !hex(&v["commit"], 40)
        || !hex(&v["manifestDigest"], 64)
        || ["publishedAt", "assetUpdatedAt"]
            .iter()
            .any(|k| !v[*k].as_str().is_some_and(|s| !s.is_empty()))
    {
        return Err("invalid release identity shape".into());
    }
    crate::release_discovery::validate_stable(v["tag"].as_str().ok_or("invalid identity tag")?)
}
pub fn verify(input: impl Read, stage: &Path) -> Result<Value, String> {
    verify_bound(input, stage).map(|(_, result)| result)
}
pub(crate) fn verify_bound(input: impl Read, stage: &Path) -> Result<(Value, Value), String> {
    let expected = read_json(input, IDENTITY_LIMIT, "release identity")?;
    identity(&expected)?;
    let root = crate::release_checkout::private_dir(stage)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root.join("stage-receipt.json"))
        .map_err(|e| format!("cannot open stage receipt: {e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot inspect stage receipt: {e}"))?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err("stage receipt must be a private regular file owned by this user".into());
    }
    let receipt = read_json(file, RECEIPT_LIMIT, "stage receipt")?;
    let object = receipt
        .as_object()
        .ok_or("stage receipt must be an object")?;
    let keys = [
        "schema",
        "identity",
        "identityDigest",
        "manifestB64",
        "sourceRoot",
        "sourceCommit",
        "stage",
        "git",
        "createdAt",
    ];
    if object.len() != keys.len()
        || keys.iter().any(|key| !object.contains_key(*key))
        || ["sourceRoot", "stage", "git"]
            .iter()
            .any(|key| !receipt[*key].as_str().is_some_and(|s| !s.is_empty()))
        || !hex(&receipt["sourceCommit"], 40)
        || !hex(&receipt["identityDigest"], 64)
        || !receipt["createdAt"].is_number()
    {
        return Err("invalid stage receipt shape".into());
    }
    if receipt["schema"] != "agent-relay.stage/v1" {
        return Err("invalid stage receipt schema".into());
    }
    identity(&receipt["identity"])?;
    let digest = crate::release_consent::digest(&expected);
    if receipt["identityDigest"] != digest
        || crate::release_consent::digest(&receipt["identity"]) != digest
    {
        return Err("stage receipt identity does not match expected release identity".into());
    }
    if receipt["stage"].as_str() != Some(root.to_str().ok_or("stage path is not UTF-8")?) {
        return Err("stage receipt path does not match stage".into());
    }
    let raw = STANDARD
        .decode(
            receipt["manifestB64"]
                .as_str()
                .ok_or("stage receipt has no manifest")?,
        )
        .map_err(|_| "invalid stage receipt manifest encoding")?;
    if format!("{:x}", Sha256::digest(&raw)) != expected["manifestDigest"] {
        return Err("stage receipt manifest does not match release identity".into());
    }
    let verified = crate::release_stage::verify(
        raw.as_slice(),
        &root,
        expected["tag"].as_str().unwrap(),
        expected["commit"].as_str().unwrap(),
    )?;
    Ok((receipt, verified))
}
