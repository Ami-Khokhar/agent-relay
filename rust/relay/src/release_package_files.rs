//! File and durability helpers for private package swaps.
use crate::release_identity::binding::PACKAGE_FILES;
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::fd::AsRawFd,
    os::unix::ffi::OsStrExt,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};
pub(crate) const SWAP: &str = ".agent-relay-native-swap";
pub(crate) const LOCK: &str = ".agent-relay-native-swap.lock";
pub(crate) const DONE: &str = ".agent-relay-native-swap.done";
pub(crate) const BIN: &str = "agent-relay";
// The artifact service. Packages built before #698 do not carry it.
pub(crate) const ARTIFACTD: &str = "artifactd";
pub(crate) const SUMS: &str = "SHA256SUMS";
pub(crate) const LIMIT: u64 = 512 * 1024 * 1024;

pub(crate) fn digest_ok(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub(crate) fn open_file(path: &Path, executable: bool) -> Result<File, String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| "cannot open swap file")?;
    let m = file.metadata().map_err(|_| "cannot inspect swap file")?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.nlink() != 1
        || m.mode() & 0o7022 != 0
        || (executable && m.mode() & 0o111 == 0)
        || m.len() == 0
        || m.len() > LIMIT
    {
        return Err("unsafe swap file".into());
    }
    Ok(file)
}
pub(crate) fn hash(file: &mut File) -> Result<String, String> {
    file.seek(SeekFrom::Start(0))
        .map_err(|_| "cannot seek swap file")?;
    let mut sha = Sha256::new();
    let mut buf = [0u8; 65536];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|_| "cannot read swap file")?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > LIMIT {
            return Err("swap file too large".into());
        }
        sha.update(&buf[..n]);
    }
    Ok(format!("{:x}", sha.finalize()))
}
pub(crate) fn checked(path: &Path, expected: &str) -> Result<File, String> {
    let mut f = open_file(path, true)?;
    if hash(&mut f)? != expected {
        return Err("swap file digest mismatch".into());
    }
    Ok(f)
}
pub(crate) fn exists(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err("cannot inspect swap state".into()),
    }
}
pub(crate) fn sync_dir(path: &Path) -> Result<(), String> {
    File::open(path)
        .and_then(|f| f.sync_all())
        .map_err(|_| "cannot sync swap directory".into())
}
pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> Result<(), String> {
    let from = CString::new(from.as_os_str().as_bytes()).map_err(|_| "invalid swap path")?;
    let to = CString::new(to.as_os_str().as_bytes()).map_err(|_| "invalid swap path")?;
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let result = -1;
    if result != 0 {
        return Err("cannot finalize swap without replacement".into());
    }
    Ok(())
}

pub(crate) fn hand_to_disk(path: &Path) -> std::io::Result<()> {
    let file = File::open(path)?;
    match unsafe { libc::fsync(file.as_raw_fd()) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}
pub(crate) fn put(path: &Path, mode: u32, write: impl FnOnce(&Path) -> std::io::Result<()>) -> Result<(), String> {
    let partial = path.with_file_name(format!(".{}.partial", path.file_name().unwrap_or_default().to_string_lossy()));
    let _ = fs::remove_file(&partial);
    write(&partial)
        .and_then(|()| fs::set_permissions(&partial, fs::Permissions::from_mode(mode)))
        .and_then(|()| hand_to_disk(&partial))
        .and_then(|()| fs::rename(&partial, path))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}
pub(crate) fn copy(from: &Path, to: &Path, mode: u32) -> Result<(), String> {
    put(to, mode, |path| fs::copy(from, path).map(|_| ()))
}
pub(crate) fn copy_package(from: &Path, to: &Path) -> Result<(), String> {
    let partial = to.with_extension("partial");
    let _ = fs::remove_dir_all(&partial);
    fill_package(from, &partial).inspect_err(|_| {
        let _ = fs::remove_dir_all(&partial);
    })?;
    let _ = fs::remove_dir_all(to);
    fs::rename(&partial, to).map_err(|e| format!("cannot write {}: {e}", to.display()))
}

fn fill_package(from: &Path, partial: &Path) -> Result<(), String> {
    crate::release_consent::prepare_state(partial)?;
    let mut sums = String::new();
    for (name, mode) in PACKAGE_FILES.iter().filter(|(name, _)| *name != SUMS) {
        if *name == ARTIFACTD && !exists(&from.join(name))? {
            continue;
        }
        let copied = partial.join(name);
        copy(&from.join(name), &copied, if *mode == "100755" { 0o755 } else { 0o644 })?;
        sums += &format!("{}  {name}\n", hash(&mut open_file(&copied, *mode == "100755")?)?);
    }
    put(&partial.join(SUMS), 0o644, |path| fs::write(path, sums))?;
    sync_dir(partial)
}

pub(crate) const RETIRED_INSTALLER: &str = "install-native-service.sh";
const REQUIRED_SUMS: [&str; 3] = [BIN, "LICENSE", "README.txt"];
const SUMS_LIMIT: usize = 64 * 1024;

fn read_checksums(dir: &Path) -> Result<String, String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(dir.join(SUMS))
        .map_err(|_| "cannot open package checksum file")?;
    let m = file
        .metadata()
        .map_err(|_| "cannot inspect package checksum file")?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.nlink() != 1
        || m.mode() & 0o022 != 0
        || m.len() > SUMS_LIMIT as u64
    {
        return Err("unsafe package checksum file".into());
    }
    let mut raw = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(SUMS_LIMIT as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|_| "cannot read package checksum file")?;
    if raw.len() > SUMS_LIMIT {
        return Err("package checksum file is oversized".into());
    }
    String::from_utf8(raw).map_err(|_| "invalid package checksum file".to_string())
}

fn parse_checksums(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut entries: Vec<(String, String)> = Vec::new();
    for line in text.split_inclusive('\n') {
        let body = line.strip_suffix('\n').unwrap_or(line);
        let (digest, name) = body
            .split_once("  ")
            .ok_or("invalid package checksum entry")?;
        let unsafe_name = name.is_empty()
            || name == "."
            || name == ".."
            || name
                .bytes()
                .any(|b| b < 0x20 || b == 0x7f || b == b'/' || b == b'\\');
        if !digest_ok(digest) || unsafe_name || entries.iter().any(|(n, _)| n.as_str() == name) {
            return Err("invalid package checksum entry".into());
        }
        entries.push((name.to_owned(), digest.to_owned()));
    }
    for required in REQUIRED_SUMS {
        if entries.iter().filter(|(n, _)| n.as_str() == required).count() != 1 {
            return Err("package checksum inventory is incomplete".into());
        }
    }
    let optional = entries.iter().filter(|(n, _)| [ARTIFACTD, RETIRED_INSTALLER].contains(&n.as_str())).count();
    if entries.len() != REQUIRED_SUMS.len() + optional {
        return Err("package checksum inventory lists unexpected files".into());
    }
    Ok(entries)
}

// Refuse a missing, malformed or incomplete installed checksum inventory before
// any executable replacement.
pub(crate) fn validate_checksums(dir: &Path) -> Result<(), String> {
    parse_checksums(&read_checksums(dir)?).map(|_| ())
}

// Confirm the installed executable still matches the checksum inventory entry.
pub(crate) fn verify_installed_checksums(dir: &Path) -> Result<(), String> {
    let mut executable = open_file(&dir.join(BIN), true)?;
    let actual = hash(&mut executable)?;
    let entries = parse_checksums(&read_checksums(dir)?)?;
    if entries
        .iter()
        .find(|(n, _)| n.as_str() == BIN)
        .map(|(_, d)| d.as_str())
        != Some(actual.as_str())
    {
        return Err("installed checksum does not match executable".into());
    }
    Ok(())
}

// Keep the installed package's SHA256SUMS line for the executable honest after
// an executable swap, commit or rollback. The whole inventory is validated;
// missing, malformed or duplicate entries fail closed.
pub(crate) fn sync_checksums(dir: &Path, name: &str, executable_sha256: &str) -> Result<(), String> {
    if ![BIN, ARTIFACTD].contains(&name) || !digest_ok(executable_sha256) {
        return Err("invalid executable digest or name".into());
    }
    let text = read_checksums(dir)?;
    parse_checksums(&text)?;
    let mut out = String::with_capacity(text.len());
    let mut found = false;
    for line in text.split_inclusive('\n') {
        let body = line.strip_suffix('\n').unwrap_or(line);
        let line_name = body
            .split_once("  ")
            .map(|(_, name)| name)
            .ok_or("invalid package checksum entry")?;
        if line_name == name {
            found = true;
            out.push_str(executable_sha256);
            out.push_str("  ");
            out.push_str(name);
            if line.ends_with('\n') {
                out.push('\n');
            }
        } else {
            out.push_str(line);
        }
    }
    if !found {
        if !out.is_empty() && !out.ends_with('\n') { out.push('\n'); }
        out.push_str(&format!("{executable_sha256}  {name}\n"));
    }
    let tmp = dir.join(".SHA256SUMS.tmp");
    if exists(&tmp)? {
        remove_private(&tmp)?;
    }
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&tmp)
        .map_err(|_| "cannot create package checksum temporary")?;
    output
        .write_all(out.as_bytes())
        .and_then(|_| output.sync_all())
        .map_err(|_| "cannot persist package checksum file")?;
    drop(output);
    fs::rename(&tmp, dir.join(SUMS)).map_err(|_| "cannot replace package checksum file")?;
    sync_dir(dir)?;
    if parse_checksums(&read_checksums(dir)?)?
        .iter()
        .find(|(n, _)| n.as_str() == name)
        .map(|(_, d)| d.as_str())
        != Some(executable_sha256)
    {
        return Err("package checksum verification failed".into());
    }
    Ok(())
}

pub(crate) fn remove_private(path: &Path) -> Result<(), String> {
    if exists(path)? {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .map_err(|_| "unsafe swap temporary")?;
        let m = file.metadata().map_err(|_| "unsafe swap temporary")?;
        if !m.is_file()
            || m.uid() != unsafe { libc::geteuid() }
            || m.nlink() != 1
            || m.mode() & 0o022 != 0
        {
            return Err("unsafe swap temporary".into());
        }
        fs::remove_file(path).map_err(|_| "cannot remove swap temporary")?;
    }
    Ok(())
}
