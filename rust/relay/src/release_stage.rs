use crate::{release_checkout, release_inventory};
use serde_json::Value;
use std::{fs, io::Read, path::Path};

pub fn verify(input: impl Read, stage: &Path, tag: &str, commit: &str) -> Result<Value, String> {
    let root = release_checkout::private_dir(stage)?;
    let dotgit = fs::symlink_metadata(root.join(".git"))
        .map_err(|_| "stage has no private git directory")?;
    if !dotgit.is_dir() {
        return Err("stage has no private git directory".into());
    }
    // Guard config before any repository operation that may consult it.
    release_checkout::config_guard(&root)?;
    let head = release_checkout::text(release_checkout::git(
        &root,
        &["rev-parse", "--verify", "HEAD^{commit}"],
    )?)?;
    if head.trim() != commit {
        return Err("stage HEAD is not the approved commit".into());
    }
    let branch =
        release_checkout::text(release_checkout::git(&root, &["branch", "--show-current"])?)?;
    if !branch.trim().is_empty() {
        return Err("stage HEAD must be detached".into());
    }
    let result = release_inventory::verify(input, &root, tag, commit)?;
    if !release_checkout::git(&root, &["status", "--porcelain", "--untracked-files=no"])?.is_empty()
    {
        return Err("staged tree differs from its index".into());
    }
    Ok(result)
}

pub fn stage(tag: &str, installation: &Path) -> Result<Value, String> {
    let (identity, manifest) = crate::release_identity::resolve_release(tag)?;
    let state = crate::release_consent::state_dir()?;
    stage_with(
        &state,
        installation,
        &identity,
        &manifest,
        None,
        |root, dest| {
            release_checkout::network_git(
                root,
                &[
                    "clone",
                    "--no-checkout",
                    "--no-hardlinks",
                    "https://github.com/Ami-Khokhar/agent-relay.git",
                    dest.to_str().ok_or("stage path is not UTF-8")?,
                ],
            )?;
            Ok(())
        },
    )
}

fn stage_with(
    state: &Path,
    installation: &Path,
    identity: &Value,
    manifest: &[u8],
    now: Option<f64>,
    clone: impl FnOnce(&Path, &Path) -> Result<(), String>,
) -> Result<Value, String> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let source = release_checkout::inspect(installation)?;
    let root = Path::new(source["root"].as_str().ok_or("invalid checkout root")?);
    if !state.is_absolute() || state.starts_with(root) {
        return Err("state must be absolute and outside the installation".into());
    }
    let tag = identity["tag"].as_str().ok_or("missing tag")?;
    let commit = identity["commit"].as_str().ok_or("missing commit")?;
    if format!("{:x}", Sha256::digest(manifest)) != identity["manifestDigest"] {
        return Err("manifest does not match identity".into());
    }
    crate::release_manifest::validate(manifest, tag, commit)?;
    crate::release_consent::consume(state, root, identity, now)?;
    let now = now.unwrap_or(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_secs_f64(),
    );
    let staging = state.join("staging");
    if staging.exists() {
        release_checkout::private_dir(&staging)?;
    } else {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&staging)
            .map_err(|e| e.to_string())?;
    }
    fs::set_permissions(&staging, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    let stage = staging.join(format!("stage-{}", crate::release_consent::random_hex()?));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&stage)
        .map_err(|e| e.to_string())?;
    let result = (|| {
        clone(&staging, &stage)?;
        let origins = release_checkout::config_guard(&stage)?;
        if origins != ["https://github.com/Ami-Khokhar/agent-relay.git"] {
            return Err("stage origin is not canonical".into());
        }
        if release_checkout::git(&stage, &["cat-file", "-e", &format!("{commit}^{{commit}}")])
            .is_err()
        {
            let reference = format!("+refs/tags/{tag}:refs/tags/{tag}");
            release_checkout::network_git(
                &stage,
                &["fetch", "origin", "--no-recurse-submodules", &reference],
            )?;
        }
        release_checkout::git(&stage, &["checkout", "--detach", commit])?;
        verify(manifest, &stage, tag, commit)?;
        let receipt = serde_json::json!({"schema":"agent-relay.stage/v1", "identity":identity, "identityDigest":crate::release_consent::digest(identity), "manifestB64":STANDARD.encode(manifest), "sourceRoot":source["root"], "sourceCommit":source["commit"], "stage":stage.to_str().ok_or("stage path is not UTF-8")?, "git":release_checkout::git_path()?.to_str().ok_or("git path is not UTF-8")?, "createdAt":now});
        crate::release_consent::atomic_write(
            &stage.join("stage-receipt.json"),
            receipt.to_string().as_bytes(),
        )?;
        Ok(receipt)
    })();
    if result.is_err() {
        fs::remove_dir_all(&stage).map_err(|e| format!("cannot remove failed stage: {e}"))?;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::process::Command;
    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("/usr/bin/git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().into()
    }
    #[test]
    fn stages_once_and_cleans_up_failed_clone_without_changing_source() {
        let base = std::env::temp_dir().join(format!(
            "relay-stage-test-{}",
            crate::release_consent::random_hex().unwrap()
        ));
        fs::create_dir(&base).unwrap();
        let source = base.join("source");
        fs::create_dir(&source).unwrap();
        git(&source, &["init", "-q"]);
        git(&source, &["config", "user.email", "test@example.invalid"]);
        git(&source, &["config", "user.name", "Test"]);
        git(
            &source,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/Ami-Khokhar/agent-relay.git",
            ],
        );
        fs::write(source.join("file"), b"content\n").unwrap();
        git(&source, &["add", "file"]);
        git(&source, &["commit", "-qm", "fixture"]);
        let commit = git(&source, &["rev-parse", "HEAD"]);
        let manifest = serde_json::json!({"schema":"agent-relay.update/v1", "repository":"Ami-Khokhar/agent-relay", "version":"v1.2.3", "tag":"v1.2.3", "commit":commit, "files":[{"path":"file", "mode":"100644", "sha256":format!("{:x}", Sha256::digest(b"content\n"))}]}).to_string();
        let identity = serde_json::json!({"repository":"Ami-Khokhar/agent-relay", "releaseId":1, "tag":"v1.2.3", "commit":commit, "assetId":2, "manifestDigest":format!("{:x}", Sha256::digest(manifest.as_bytes())), "publishedAt":"now", "assetUpdatedAt":"now"});
        let state = base.join("state");
        crate::release_consent::record(&state, &source, &identity, 100.0).unwrap();
        for (field, value, time) in [
            ("device", serde_json::json!("0".repeat(32)), 101.0),
            ("identityDigest", serde_json::json!("0".repeat(64)), 101.0),
            ("nonce", serde_json::json!("bad"), 101.0),
            ("device", serde_json::json!("unused"), 1000.0),
        ] {
            crate::release_consent::record(&state, &source, &identity, 100.0).unwrap();
            if time != 1000.0 {
                let path = state.join("consent.json");
                let mut consent: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                consent[field] = value;
                crate::release_consent::atomic_write(&path, consent.to_string().as_bytes())
                    .unwrap();
            }
            assert!(stage_with(
                &state,
                &source,
                &identity,
                manifest.as_bytes(),
                Some(time),
                |_, _| panic!("invalid consent cloned")
            )
            .is_err());
            assert!(!state.join("staging").exists());
        }
        crate::release_consent::record(&state, &source, &identity, 100.0).unwrap();
        let clone = |_: &Path, dest: &Path| {
            git(
                &base,
                &[
                    "clone",
                    "-q",
                    "--no-checkout",
                    source.to_str().unwrap(),
                    dest.to_str().unwrap(),
                ],
            );
            git(
                dest,
                &[
                    "remote",
                    "set-url",
                    "origin",
                    "https://github.com/Ami-Khokhar/agent-relay.git",
                ],
            );
            Ok(())
        };
        let receipt = stage_with(
            &state,
            &source,
            &identity,
            manifest.as_bytes(),
            Some(101.0),
            clone,
        )
        .unwrap();
        let stage = Path::new(receipt["stage"].as_str().unwrap());
        crate::release_receipt::verify(identity.to_string().as_bytes(), stage).unwrap();
        assert!(stage_with(
            &state,
            &source,
            &identity,
            manifest.as_bytes(),
            Some(102.0),
            |_, _| panic!("replayed clone")
        )
        .is_err());
        crate::release_consent::record(&state, &source, &identity, 100.0).unwrap();
        assert!(stage_with(
            &state,
            &source,
            &identity,
            manifest.as_bytes(),
            Some(101.0),
            |_, dir| {
                fs::write(dir.join("partial"), "x").unwrap();
                Err("clone failed".into())
            }
        )
        .is_err());
        assert_eq!(fs::read_dir(state.join("staging")).unwrap().count(), 1);
        assert!(stage_with(
            &state,
            &source,
            &identity,
            manifest.as_bytes(),
            Some(102.0),
            |_, _| panic!("failed clone consent reused")
        )
        .is_err());
        assert!(stage_with(
            &source.join("state"),
            &source,
            &identity,
            manifest.as_bytes(),
            Some(101.0),
            |_, _| panic!("inside source")
        )
        .is_err());
        assert!(!source.join("state").exists());
        assert_eq!(git(&source, &["rev-parse", "HEAD"]), commit);
        assert_eq!(git(&source, &["status", "--porcelain"]), "");
        fs::remove_dir_all(base).unwrap();
    }
}
