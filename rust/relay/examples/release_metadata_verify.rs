//! Verify a signed release envelope and its packaged bytes with runtime rules.
//! Usage: release_metadata_verify --envelope PATH --trust PATH --archive PATH --manifest PATH
#[allow(dead_code)]
#[path = "../src/release_discovery.rs"]
mod release_discovery;
#[allow(dead_code)]
#[path = "../src/release_manifest.rs"]
mod release_manifest;
#[allow(dead_code)]
#[path = "../src/release_metadata.rs"]
mod release_metadata;
#[allow(dead_code)]
#[path = "../src/release_verify.rs"]
mod release_verify;

use std::{env, fs, path::Path, time::SystemTime};

fn arg(args: &[String], name: &str) -> Result<String, String> {
    args.windows(2).find(|pair| pair[0] == name).map(|pair| pair[1].clone())
        .ok_or_else(|| format!("missing {name}"))
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().collect();
    let envelope = fs::read(arg(&args, "--envelope")?).map_err(|e| format!("cannot read envelope: {e}"))?;
    let trust = release_metadata::TrustStore::load_file(Path::new(&arg(&args, "--trust")?))?;
    let verified = release_verify::verify_envelope(
        &envelope, &trust, SystemTime::now(), &release_verify::Freshness::default(), "0.0.0",
    )?;
    let archive = arg(&args, "--archive")?;
    let manifest = arg(&args, "--manifest")?;
    if Path::new(&archive).file_name().and_then(|n| n.to_str()) != Some(&verified.payload.artifact.name) {
        return Err("archive name does not match signed metadata".into());
    }
    if Path::new(&manifest).file_name().and_then(|n| n.to_str()) != Some(&verified.payload.manifest.name) {
        return Err("manifest name does not match signed metadata".into());
    }
    let archive = fs::read(&archive).map_err(|e| format!("cannot read archive: {e}"))?;
    let manifest = fs::read(&manifest).map_err(|e| format!("cannot read manifest: {e}"))?;
    release_verify::verify_artifact(&archive, &verified.payload.artifact.sha256, Some(verified.payload.artifact.size))?;
    release_verify::verify_manifest_digest(&manifest, &verified.payload.manifest.sha256, &verified.payload.tag, &verified.payload.commit)?;
    println!("verified {} {} {}", verified.payload.version, verified.payload.platform, verified.payload.artifact.sha256);
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
