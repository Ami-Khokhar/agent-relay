//! Durable artifact service replacement after the relay activation commits.
use crate::releases::package_files::{self as files, ARTIFACTD};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::{Seek, SeekFrom},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    time::Duration,
};

const RECORD: &str = "artifact-update.json";
const BACKUP: &str = ".artifactd.previous";
const TEMP: &str = ".artifactd.update.tmp";

fn save(path: &Path, record: &Value) -> Result<(), String> {
    crate::releases::consent::atomic_write(
        path,
        &serde_json::to_vec(record).map_err(|_| "cannot serialize artifact update")?,
    )
}
fn copy(source: &Path, dest: &Path, digest: &str) -> Result<(), String> {
    let mut src = files::checked(source, digest)?;
    src.seek(SeekFrom::Start(0))
        .map_err(|_| "cannot seek artifact binary")?;
    files::remove_private(dest)?;
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dest)
        .map_err(|_| "cannot create artifact temporary")?;
    std::io::copy(&mut src, &mut out).map_err(|_| "cannot copy artifact binary")?;
    out.set_permissions(fs::Permissions::from_mode(0o755))
        .and_then(|_| out.sync_all())
        .map_err(|_| "cannot sync artifact binary")?;
    drop(out);
    files::checked(dest, digest)?;
    Ok(())
}
fn current(path: &Path) -> Result<String, String> {
    files::hash(&mut files::open_file(path, true)?)
}
fn remove(path: &Path, dir: &Path) -> Result<(), String> {
    files::remove_private(path)?;
    files::sync_dir(dir)
}

// Returns true if the service had to be rolled back. The completed record stays
// until a later transaction, so a crash before journal removal cannot retry it.
pub(crate) fn finish(
    state: &Path,
    installation: &Path,
    candidate: &Path,
    home: &Path,
    binding: &Value,
    id: &str,
) -> Result<bool, String> {
    let Some(target) = binding.get("targetArtifactdSha256").and_then(Value::as_str) else {
        return Ok(false);
    };
    let installed = installation.join(ARTIFACTD);
    let record_path = state.join("update").join(RECORD);
    let backup = installation.join(BACKUP);
    let temp = installation.join(TEMP);
    let mut record = match crate::releases::status::read(&record_path, 16384)? {
        Some(bytes) => {
            serde_json::from_slice::<Value>(&bytes).map_err(|_| "invalid artifact update record")?
        }
        None => Value::Null,
    };
    if !record.is_null() && record["transactionId"] != id {
        if !matches!(record["phase"].as_str(), Some("complete" | "failed")) {
            return Err("unfinished artifact update belongs to another transaction".into());
        }
        remove(&backup, installation)?;
        fs::remove_file(&record_path).map_err(|_| "cannot clear prior artifact update record")?;
        files::sync_dir(record_path.parent().unwrap())?;
        record = Value::Null;
    }
    if record.is_null() {
        if !files::exists(&installed)? {
            return Ok(false);
        }
        let prior = current(&installed)?;
        let kind = binding["service"]["kind"]
            .as_str()
            .ok_or("invalid service kind")?;
        let service = crate::releases::artifact_service::inspect(home, &installed, kind)?;
        let prior_revision = service.as_ref().and_then(|s| crate::releases::artifact_service::prior_revision(s.port));
        let service = service.map(|s| s.receipt());
        record = json!({"priorRevision":prior_revision, "transactionId":id, "bindingDigest":binding["bindingDigest"], "prior":prior, "target":target, "service":service, "phase":"updating"});
        save(&record_path, &record)?;
    }
    if record["transactionId"] != id
        || record["bindingDigest"] != binding["bindingDigest"]
        || record["target"] != target
        || !record["prior"].as_str().is_some_and(files::digest_ok)
        || !matches!(
            record["phase"].as_str(),
            Some("updating" | "rollback" | "complete" | "failed")
        )
    {
        return Err("invalid artifact update record; inspect recovery state".into());
    }
    let prior = record["prior"].as_str().unwrap().to_owned();
    let service = record["service"].clone();
    let kind = binding["service"]["kind"]
        .as_str()
        .ok_or("invalid service kind")?;
    let observed = crate::releases::artifact_service::inspect(home, &installed, kind)?;
    let port = observed.as_ref().map_or(0, |s| s.port);
    if json!(observed.map(|s| s.receipt())) != service {
        return Err(
            "artifact service definition changed; retry recovery after restoring it".into(),
        );
    }
    let phase = record["phase"].as_str().unwrap();
    if phase == "complete" || phase == "failed" {
        let failed = phase == "failed";
        remove(&backup, installation)?;
        return Ok(failed);
    }
    if !files::exists(&backup)? {
        if current(&installed)? != prior {
            return Err("artifact backup missing after replacement; inspect recovery state".into());
        }
        copy(&installed, &temp, &prior)?;
        files::rename_no_replace(&temp, &backup)?;
        files::sync_dir(installation)?;
    }
    files::checked(&backup, &prior)?;
    if record["phase"] == "updating" {
        let actual = current(&installed)?;
        if actual != prior && actual != target {
            return Err("installed artifact changed during update".into());
        }
        if actual != target {
            copy(&candidate.join(ARTIFACTD), &temp, target)?;
            fs::rename(&temp, &installed).map_err(|_| "cannot replace artifact binary")?;
            files::sync_dir(installation)?;
            #[cfg(debug_assertions)]
            if let Some(marker) = std::env::var_os("AGENT_RELAY_TEST_ARTIFACT_RENAMED") {
                let marker = std::path::PathBuf::from(marker);
                let parent = marker.parent().ok_or("invalid artifact test marker")?;
                let meta = fs::symlink_metadata(parent)
                    .map_err(|_| "invalid artifact test marker directory")?;
                use std::os::unix::fs::MetadataExt;
                if !marker.is_absolute()
                    || !meta.is_dir()
                    || meta.uid() != unsafe { libc::geteuid() }
                    || meta.mode() & 0o077 != 0
                {
                    return Err("unsafe artifact test marker".into());
                }
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(marker)
                    .map_err(|_| "cannot create artifact test marker")?;
                loop {
                    std::thread::park();
                }
            }
        }
        files::sync_checksums(installation, ARTIFACTD, target)?;
        let result = if service.is_null() {
            Ok(())
        } else {
            crate::releases::artifact_service::restart(home, &installed, &service).and_then(|_| {
                crate::releases::artifact_service::wait_health(
                    port,
                    crate::releases::artifact_service::runs(binding["targetCommit"].as_str().unwrap_or(""), binding["identity"]["source"].as_str()),
                    Duration::from_secs(10),
                )
            })
        };
        if result.is_ok() {
            record["phase"] = json!("complete");
            save(&record_path, &record)?;
            remove(&backup, installation)?;
            return Ok(false);
        }
        record["phase"] = json!("rollback");
        save(&record_path, &record)?;
    }
    let observed = crate::releases::artifact_service::inspect(home, &installed, kind)?;
    if json!(observed.map(|s| s.receipt())) != service {
        return Err(
            "artifact service definition changed; retry recovery after restoring it".into(),
        );
    }
    let actual = current(&installed)?;
    if actual != prior && actual != target {
        return Err("installed artifact changed during rollback".into());
    }
    if actual != prior {
        copy(&backup, &temp, &prior)?;
        fs::rename(&temp, &installed).map_err(|_| "cannot restore artifact binary")?;
        files::sync_dir(installation)?;
    }
    files::sync_checksums(installation, ARTIFACTD, &prior)?;
    if !service.is_null() {
        crate::releases::artifact_service::restart(home, &installed, &service).map_err(|e| {
            format!("artifactd restored but service restart failed: {e}; retry recovery")
        })?;
        crate::releases::artifact_service::wait_health(
            port,
            |seen| record["priorRevision"].as_str().is_none_or(|prior| seen == Some(prior)),
            Duration::from_secs(10),
        )
        .map_err(|e| format!("artifactd restored but service unhealthy: {e}; retry recovery"))?;
    }
    record["phase"] = json!("failed");
    save(&record_path, &record)?;
    remove(&backup, installation)?;
    Ok(true)
}
