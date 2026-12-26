//! Independent verification of a signed metadata envelope against packaged bytes.
//! Uses only the public trust file. Empty trust fails closed.
//! Usage:
//!   release_metadata_verify --envelope PATH --trust PATH --archive PATH --manifest PATH
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{env, fs, io::Read, path::Path};

fn canonical(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        Value::Number(n) => out.extend_from_slice(n.to_string().as_bytes()),
        Value::String(s) => out.extend_from_slice(serde_json::to_string(s).unwrap().as_bytes()),
        Value::Array(a) => {
            out.push(b'[');
            a.iter().enumerate().for_each(|(i, x)| {
                if i > 0 {
                    out.push(b',');
                }
                canonical(x, out);
            });
            out.push(b']');
        }
        Value::Object(m) => {
            let mut ks: Vec<_> = m.keys().collect();
            ks.sort();
            out.push(b'{');
            ks.iter().enumerate().for_each(|(i, k)| {
                if i > 0 {
                    out.push(b',');
                }
                out.extend_from_slice(serde_json::to_string(k).unwrap().as_bytes());
                out.push(b':');
                canonical(&m[*k], out);
            });
            out.push(b'}');
        }
    }
}

fn arg(args: &[String], name: &str) -> String {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| pair[1].clone())
        .unwrap_or_else(|| panic!("missing {name}"))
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

fn decode_hex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).expect("hex"))
        .collect()
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let envelope: Value = serde_json::from_slice(&fs::read(arg(&args, "--envelope")).unwrap()).unwrap();
    let trust: Value = serde_json::from_slice(&fs::read(arg(&args, "--trust")).unwrap()).unwrap();
    let keys = trust["keys"].as_array().cloned().unwrap_or_default();
    if keys.is_empty() {
        eprintln!("no trusted release keys configured");
        std::process::exit(1);
    }
    let payload = &envelope["payload"];
    let mut bytes = Vec::new();
    canonical(payload, &mut bytes);
    let signatures = envelope["signatures"].as_array().expect("signatures");
    if signatures.is_empty() {
        eprintln!("envelope has no signatures");
        std::process::exit(1);
    }
    for sig in signatures {
        let key_id = sig["keyId"].as_str().unwrap();
        let key = keys
            .iter()
            .find(|k| k["keyId"] == key_id)
            .unwrap_or_else(|| {
                eprintln!("unknown release signing key: {key_id}");
                std::process::exit(1);
            });
        let verifying = VerifyingKey::from_bytes(
            decode_hex(key["publicKey"].as_str().unwrap())
                .as_slice()
                .try_into()
                .unwrap(),
        )
        .unwrap();
        let signature = Signature::from_bytes(
            decode_hex(sig["signature"].as_str().unwrap())
                .as_slice()
                .try_into()
                .unwrap(),
        );
        if verifying.verify(&bytes, &signature).is_err() {
            eprintln!("release metadata signature verification failed");
            std::process::exit(1);
        }
    }
    let (artifact_sha, artifact_size) = sha256_file(Path::new(&arg(&args, "--archive")));
    let (manifest_sha, _) = sha256_file(Path::new(&arg(&args, "--manifest")));
    if payload["artifact"]["sha256"] != artifact_sha || payload["artifact"]["size"] != artifact_size {
        eprintln!("artifact digest does not match packaged bytes");
        std::process::exit(1);
    }
    if payload["manifest"]["sha256"] != manifest_sha {
        eprintln!("manifest digest does not match packaged bytes");
        std::process::exit(1);
    }
    println!(
        "verified {} {} {}",
        payload["version"].as_str().unwrap(),
        payload["platform"].as_str().unwrap(),
        artifact_sha
    );
}
