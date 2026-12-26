//! Fetch the approved release package into the owner's state directory, ready
//! for `release prepare-native`, and chain it into the native update for
//! `release install`. Downloading neither pauses nor restarts the relay.
use crate::release_notices as notices;
use crate::release_package_files::ARTIFACTD;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// The metadata check's five seconds apply to connecting and to each read; a
/// package is too large to fit them as a whole, so it has its own total limit.
const IDLE_LIMIT: Duration = Duration::from_secs(5);
const TOTAL_LIMIT: Duration = Duration::from_secs(600);

/// The exact release the owner has approved for this installation right now.
fn approved(state: &Path, installation: &str) -> Result<String, String> {
    let now = notices::release_now();
    let list = notices::list_notice(state, installation, crate::owner_tools::installed_version()?, now)?;
    let identity = list["approved"]["identityDigest"].as_str().ok_or(
        "not_approved: no release is approved for this installation; run `agent-relay release approve-release`",
    )?;
    notices::approval_for_activation(state, installation, identity, now)
        .map_err(|e| format!("{e}: release approval does not authorize this download"))?;
    Ok(identity.to_owned())
}

/// Signed metadata for `identity`, verified again, and the id of its package
/// asset. No freshness bounds: a newer release does not withdraw an approval,
/// and the approved digest already pins the exact metadata.
fn signed_release(identity: &str) -> Result<(notices::Candidate, u64), String> {
    let trust = crate::release_metadata::TrustStore::from_env()?;
    let (releases, envelopes) = notices::fetch_signed_envelopes()?;
    let (candidates, _) = notices::select_candidates(
        &envelopes,
        &trust,
        notices::release_now(),
        &Default::default(),
        crate::owner_tools::installed_version()?,
    )?;
    let release = candidates
        .into_iter()
        .find(|c| c.identity_digest == identity)
        .ok_or("identity_changed: the approved release is not in the signed metadata for this host; run `agent-relay release updates --check`")?;
    let asset = releases
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["tag_name"] == release.tag.as_str())
        .flat_map(|r| r["assets"].as_array().into_iter().flatten())
        .find(|a| a["name"] == release.artifact_name.as_str())
        .and_then(|a| a["id"].as_u64())
        .ok_or_else(|| format!("release {} has no asset {}", release.tag, release.artifact_name))?;
    Ok((release, asset))
}

fn source(name: &str, asset: u64) -> Result<Box<dyn Read>, String> {
    if let Some(bytes) = notices::controlled_artifact_bytes(name)? {
        return Ok(Box::new(std::io::Cursor::new(bytes)));
    }
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(IDLE_LIMIT)
        .timeout_read(IDLE_LIMIT)
        .build();
    let url = crate::release_identity::asset_url(asset);
    Ok(Box::new(crate::release_identity::open(&agent, &url, true)?.into_reader()))
}

fn private_file(path: &Path, mode: u32) -> Result<File, String> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))
}

/// Copy at most `size` bytes and require exactly the signed size and digest.
fn copy_verified(mut from: impl Read, to: &mut File, size: u64, sha256: &str) -> Result<(), String> {
    let started = Instant::now();
    let (mut hash, mut total, mut buffer) = (Sha256::new(), 0u64, [0u8; 64 * 1024]);
    loop {
        let n = from.read(&mut buffer).map_err(|e| format!("download interrupted: {e}; run it again"))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > size {
            return Err("artifact size does not match signed metadata: larger than signed".into());
        }
        if started.elapsed() > TOTAL_LIMIT {
            return Err("download exceeded ten minutes; run it again".into());
        }
        hash.update(&buffer[..n]);
        to.write_all(&buffer[..n]).map_err(|e| format!("cannot write download: {e}"))?;
    }
    if total != size {
        return Err("artifact size does not match signed metadata".into());
    }
    if format!("{:x}", hash.finalize()) != sha256 {
        return Err("artifact sha256 does not match signed metadata".into());
    }
    to.sync_all().map_err(|e| format!("cannot write download: {e}"))
}

fn verified(path: &Path, size: u64, sha256: &str) -> bool {
    let Ok(file) = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path) else {
        return false;
    };
    if !file.metadata().is_ok_and(|m| m.is_file() && m.len() == size) {
        return false;
    }
    let mut hash = Sha256::new();
    std::io::copy(&mut file.take(size), &mut hash).is_ok() && format!("{:x}", hash.finalize()) == sha256
}

fn lists(archive: &Path, entry: &str) -> Result<bool, String> {
    let listing = Command::new("/usr/bin/tar")
        .arg("-tzf")
        .arg(archive)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run /usr/bin/tar: {e}"))?;
    if !listing.status.success() {
        return Err("cannot list the release package".into());
    }
    Ok(listing.stdout.split(|b| *b == b'\n').any(|line| line == entry.as_bytes()))
}

/// Unpack the named package files only, one at a time through tar's standard
/// output, so no name or link inside the archive chooses where bytes land.
fn unpack(archive: &Path, prefix: &str, package: &Path) -> Result<(), String> {
    let partial = package.with_extension("partial");
    let _ = fs::remove_dir_all(&partial);
    crate::release_consent::prepare_state(&partial)?;
    for (name, mode) in crate::release_identity::binding::PACKAGE_FILES {
        if name == ARTIFACTD && !lists(archive, &format!("{prefix}/{name}"))? {
            continue;
        }
        let out = private_file(&partial.join(name), if mode == "100755" { 0o700 } else { 0o600 })?;
        let status = Command::new("/usr/bin/tar")
            .arg("-xzOf")
            .arg(archive)
            .arg(format!("{prefix}/{name}"))
            .stdin(Stdio::null())
            .stdout(out)
            .status()
            .map_err(|e| format!("cannot run /usr/bin/tar: {e}"))?;
        if !status.success() {
            return Err(format!("cannot unpack {name} from the release package"));
        }
    }
    let _ = fs::remove_dir_all(package);
    fs::rename(&partial, package).map_err(|e| format!("cannot keep unpacked package: {e}"))
}

/// Other releases' downloads are done with, unless an update in progress may
/// still point at one.
fn remove_older(state: &Path, keep: &Path) {
    if ["transaction.json", "acquisition-intent.json"].iter().any(|f| state.join("update").join(f).exists()) {
        return;
    }
    let others = keep.parent().and_then(|d| fs::read_dir(d).ok());
    for entry in others.into_iter().flatten().flatten() {
        if entry.path() != keep {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

pub(crate) fn download() -> Result<Value, String> {
    let installation = notices::default_installation()?;
    let state = notices::owner_state_dir()?;
    // Refuse before any lookup, so nothing is fetched without an approval.
    let identity = approved(&state, &installation)?;
    let (release, asset) = signed_release(&identity)?;

    let downloads = state.join("downloads");
    let folder = downloads.join(&identity);
    for dir in [&downloads, &folder] {
        crate::release_consent::prepare_state(dir)?;
    }
    let lock = File::open(&folder).map_err(|e| format!("cannot lock download folder: {e}"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err("cannot lock download folder".into());
    }
    let name = &release.artifact_name;
    let (size, sha256) = (release.artifact_size, release.artifact_sha256.as_str());
    let archive = folder.join(name);
    let downloaded = !verified(&archive, size, sha256);
    // Room for the archive and its unpacked files.
    let needed = size.saturating_mul(5);
    let free = crate::release_snapshot::free_space(&folder)?;
    if free < needed {
        return Err(format!("insufficient_space_for_download: need {needed} free bytes, have {free}"));
    }
    if downloaded {
        let partial = folder.join(format!("{name}.partial"));
        let _ = fs::remove_file(&partial);
        let result = private_file(&partial, 0o600)
            .and_then(|mut file| copy_verified(source(name, asset)?, &mut file, size, sha256))
            .and_then(|()| {
                if approved(&state, &installation)? != identity {
                    return Err("superseded: the approval changed during the download".into());
                }
                fs::rename(&partial, &archive).map_err(|e| format!("cannot keep download: {e}"))
            });
        if result.is_err() {
            let _ = fs::remove_file(&partial);
        }
        result?;
    }
    let prefix = name.strip_suffix(".tar.gz").ok_or("release package is not a .tar.gz archive")?;
    let package = folder.join(prefix);
    unpack(&archive, prefix, &package)?;
    remove_older(&state, &folder);

    let binary = std::env::current_exe().map_err(|e| e.to_string())?;
    let package = package.to_str().ok_or("package path is not UTF-8")?;
    Ok(json!({
        "version": release.version, "tag": release.tag, "identityDigest": identity,
        "downloaded": downloaded, "artifact": archive, "package": package,
        "next": format!(
            "{} release prepare-native --tag {} --package {}",
            quote(&binary.to_string_lossy()), quote(&release.tag), quote(package)
        ),
    }))
}

/// Download, then `prepare-native` and `apply-native` with their own waits,
/// approval checks and rollback.
pub(crate) fn install(wait: Duration) -> Result<Value, String> {
    use crate::release_package_operations::{activate_native, prepare_native};
    let binary = std::env::current_exe().map_err(|e| e.to_string())?;
    let downloads = notices::owner_state_dir()?.join("downloads");
    let mut unpacked = PathBuf::new();
    let installed = chain(
        &format!("{} release", quote(&binary.to_string_lossy())),
        download,
        |tag, package| {
            unpacked = package.into();
            prepare_native(tag, &unpacked, None, wait)
        },
        |transaction| activate_native(transaction, wait),
    )?;
    let folder = notices::default_installation()?;
    Ok(finish_install(installed, &unpacked, Path::new(&folder), &downloads))
}

/// `apply-native` swaps only the relay (#824). A package with `artifactd` is
/// kept, since the owner still has to copy it from there.
fn finish_install(mut installed: Value, package: &Path, folder: &Path, downloads: &Path) -> Value {
    let new = package.join(ARTIFACTD);
    if new.is_file() {
        installed["artifactd"] = json!(format!(
            "not updated: stop the artifact service, copy {} over {}, then start it",
            quote(&new.to_string_lossy()),
            quote(&folder.join(ARTIFACTD).to_string_lossy())
        ));
    } else {
        let _ = fs::remove_dir_all(downloads);
    }
    installed
}

/// Stop at the first refusal and say what was left behind and how to go on.
fn chain(
    release: &str,
    download: impl FnOnce() -> Result<Value, String>,
    prepare: impl FnOnce(&str, &str) -> Result<Value, String>,
    apply: impl FnOnce(&str) -> Result<Value, String>,
) -> Result<Value, String> {
    let fetched = download().map_err(|e| {
        format!("{e}\nNothing was installed. Fix this, then run `{release} install` again.")
    })?;
    let field = |value: &Value, key: &str| {
        value[key].as_str().map(str::to_owned).ok_or_else(|| format!("{key} is missing"))
    };
    let next = field(&fetched, "next")?;
    let prepared = prepare(&field(&fetched, "tag")?, &field(&fetched, "package")?).map_err(|e| {
        format!(
            "{e}\nThe release is downloaded and no executable was swapped. Run `{release} status-native`: \
             finish a transaction it reports with `{release} recover-native ID`, then continue with `{next}`."
        )
    })?;
    let id = field(&prepared, "transactionId")?;
    apply(&id).map_err(|e| {
        if e == crate::release_package_operations::ROLLED_BACK {
            return format!(
                "{e}\nThe old version is running again. To try once more, approve the release again \
                 (`{release} updates` shows how), then run `{release} install`."
            );
        }
        format!(
            "{e}\nTransaction {id} did not activate. Run `{release} status-native`: while it is prepared, \
             `{release} apply-native --transaction-id {id}` retries it; `{release} recover-native {id}` \
             finishes or rolls it back."
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fetched() -> Result<Value, String> {
        Ok(json!({"tag": "v1.3.0", "package": "/p", "next": "NEXT"}))
    }

    #[test]
    fn install_keeps_a_package_whose_artifactd_the_owner_must_still_copy() {
        let root = std::env::temp_dir().join(format!("install-{}", crate::release_consent::random_hex().unwrap()));
        let (downloads, package) = (root.join("downloads"), root.join("downloads/id/pkg"));
        fs::create_dir_all(&package).unwrap();
        fs::write(package.join(ARTIFACTD), "new").unwrap();
        let done = finish_install(json!({"phase": "activated"}), &package, Path::new("/opt"), &downloads);
        let said = done["artifactd"].as_str().unwrap();
        assert!(said.starts_with("not updated") && said.contains("'/opt/artifactd'"), "{said}");
        assert!(package.join(ARTIFACTD).is_file());

        fs::remove_file(package.join(ARTIFACTD)).unwrap();
        let done = finish_install(json!({"phase": "activated"}), &package, Path::new("/opt"), &downloads);
        assert_eq!(done, json!({"phase": "activated"}));
        assert!(!downloads.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn install_prepares_the_downloaded_package_and_applies_that_transaction() {
        let done = chain(
            "relay release",
            fetched,
            |tag, package| {
                assert_eq!((tag, package), ("v1.3.0", "/p"));
                Ok(json!({"transactionId": "update-1"}))
            },
            |id| Ok(json!({"transactionId": id, "phase": "activated"})),
        );
        assert_eq!(done.unwrap(), json!({"transactionId": "update-1", "phase": "activated"}));
    }

    #[test]
    fn install_stops_at_the_first_refusal_and_says_how_to_continue() {
        let error = chain(
            "relay release",
            || Err("not_approved".into()),
            |_, _| panic!("prepared without a download"),
            |_| panic!("applied without a download"),
        )
        .unwrap_err();
        assert!(error.starts_with("not_approved\nNothing was installed."), "{error}");

        let error = chain("relay release", fetched, |_, _| Err("busy".into()), |_| {
            panic!("applied without a transaction")
        })
        .unwrap_err();
        assert!(error.starts_with("busy\n") && error.contains("`NEXT`"), "{error}");

        let error = chain(
            "relay release",
            fetched,
            |_, _| Ok(json!({"transactionId": "update-1"})),
            |_| Err("unhealthy".into()),
        )
        .unwrap_err();
        assert!(error.starts_with("unhealthy\n"), "{error}");
        assert!(error.contains("`relay release apply-native --transaction-id update-1`"), "{error}");
        assert!(error.contains("`relay release recover-native update-1`"), "{error}");

        let error = chain(
            "relay release",
            fetched,
            |_, _| Ok(json!({"transactionId": "update-1"})),
            |_| Err(crate::release_package_operations::ROLLED_BACK.into()),
        )
        .unwrap_err();
        assert!(error.contains("The old version is running again"), "{error}");
        assert!(error.contains("approve the release again"), "{error}");
        assert!(!error.contains("recover-native"), "{error}");
    }
}
