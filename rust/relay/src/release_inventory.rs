use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufReader, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

fn walk(
    root: &Path,
    current: &Path,
    files: &mut BTreeMap<PathBuf, fs::Metadata>,
    dirs: &mut BTreeSet<PathBuf>,
) -> Result<(), String> {
    for item in fs::read_dir(current).map_err(|e| format!("cannot read stage directory: {e}"))? {
        let item = item.map_err(|e| format!("cannot read stage entry: {e}"))?;
        let path = item.path();
        let relative = path
            .strip_prefix(root)
            .map_err(|e| e.to_string())?
            .to_path_buf();
        let info = fs::symlink_metadata(&path)
            .map_err(|e| format!("cannot inspect {}: {e}", path.display()))?;
        if info.is_dir() {
            if current == root && relative == Path::new(".git") {
                continue;
            }
            dirs.insert(relative);
            walk(root, &path, files, dirs)?;
        } else {
            if current == root && relative == Path::new("stage-receipt.json") && info.is_file() {
                continue;
            }
            if !info.is_file() {
                return Err(format!(
                    "staged {} is not a regular file or directory",
                    relative.display()
                ));
            }
            if info.mode() & 0o6022 != 0 {
                return Err(format!(
                    "staged {} has an unsafe file mode",
                    relative.display()
                ));
            }
            files.insert(relative, info);
        }
    }
    Ok(())
}

pub fn verify(input: impl Read, stage: &Path, tag: &str, commit: &str) -> Result<Value, String> {
    let (manifest, digest) = crate::release_manifest::parse(input, tag, commit)?;
    let root_info =
        fs::symlink_metadata(stage).map_err(|e| format!("cannot inspect stage: {e}"))?;
    if !root_info.is_dir()
        || root_info.uid() != unsafe { libc::geteuid() }
        || root_info.mode() & 0o022 != 0
    {
        return Err("stage must be a private, user-owned directory".into());
    }
    let mut files = BTreeMap::new();
    let mut dirs = BTreeSet::new();
    walk(stage, stage, &mut files, &mut dirs)?;
    let entries = manifest["files"].as_array().unwrap();
    let mut expected = BTreeSet::new();
    let mut expected_dirs = BTreeSet::new();
    for entry in entries {
        let path = PathBuf::from(entry["path"].as_str().unwrap());
        let mut parent = path.parent();
        while let Some(dir) = parent.filter(|p| !p.as_os_str().is_empty()) {
            expected_dirs.insert(dir.to_path_buf());
            parent = dir.parent();
        }
        expected.insert(path);
    }
    if let Some(path) = dirs.difference(&expected_dirs).next() {
        return Err(format!("stage contains extra directory {}", path.display()));
    }
    if let Some(path) = files.keys().find(|p| !expected.contains(*p)) {
        return Err(format!("stage contains extra file {}", path.display()));
    }
    if let Some(path) = expected.iter().find(|p| !files.contains_key(*p)) {
        return Err(format!("stage is missing file {}", path.display()));
    }
    for entry in entries {
        let path = Path::new(entry["path"].as_str().unwrap());
        let info = &files[path];
        let mode = if info.permissions().mode() & 0o111 != 0 {
            "100755"
        } else {
            "100644"
        };
        if entry["mode"] != mode {
            return Err(format!(
                "staged {} mode does not match manifest",
                path.display()
            ));
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(stage.join(path))
            .map_err(|e| format!("cannot open staged {}: {e}", path.display()))?;
        let opened = file
            .metadata()
            .map_err(|e| format!("cannot inspect staged {}: {e}", path.display()))?;
        if !opened.is_file()
            || opened.dev() != info.dev()
            || opened.ino() != info.ino()
            || opened.mode() != info.mode()
        {
            return Err(format!(
                "staged {} changed during verification",
                path.display()
            ));
        }
        let mut reader = BufReader::new(file);
        let mut hash = Sha256::new();
        let mut buffer = [0; 65536];
        loop {
            let n = reader
                .read(&mut buffer)
                .map_err(|e| format!("cannot read staged {}: {e}", path.display()))?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
        }
        if entry["sha256"] != format!("{:x}", hash.finalize()) {
            return Err(format!(
                "staged {} content does not match manifest sha256",
                path.display()
            ));
        }
    }
    Ok(json!({"sha256": digest, "fileCount": entries.len()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    const TAG: &str = "v1.2.3";
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    fn manifest() -> String {
        json!({"schema":"agent-relay.update/v1", "repository":"Ami-Khokhar/agent-relay", "version":TAG, "tag":TAG, "commit":COMMIT, "files":[{"path":"src/a", "mode":"100644", "sha256":format!("{:x}", Sha256::digest(b"hello"))}]}).to_string()
    }
    fn check(path: &Path) -> Result<Value, String> {
        verify(manifest().as_bytes(), path, TAG, COMMIT)
    }
    #[test]
    fn checks_inventory_and_rejects_changes() {
        let root = std::env::temp_dir().join(format!("inventory-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/a"), "hello").unwrap();
        assert_eq!(check(&root).unwrap()["fileCount"], 1);
        fs::write(root.join("src/a"), "wrong").unwrap();
        assert!(check(&root).is_err());
        fs::write(root.join("src/a"), "hello").unwrap();
        fs::set_permissions(root.join("src/a"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(check(&root).is_err());
        fs::set_permissions(root.join("src/a"), fs::Permissions::from_mode(0o666)).unwrap();
        assert!(check(&root).is_err());
        fs::set_permissions(root.join("src/a"), fs::Permissions::from_mode(0o644)).unwrap();
        fs::create_dir(root.join("extra")).unwrap();
        assert!(check(&root).is_err());
        fs::remove_dir(root.join("extra")).unwrap();
        fs::write(root.join("extra"), "x").unwrap();
        assert!(check(&root).is_err());
        fs::remove_file(root.join("extra")).unwrap();
        fs::remove_file(root.join("src/a")).unwrap();
        assert!(check(&root).is_err());
        symlink("/etc/passwd", root.join("src/a")).unwrap();
        assert!(check(&root).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
