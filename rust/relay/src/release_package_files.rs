//! File and durability helpers for private package swaps.
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::ffi::OsStrExt,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
pub(crate) const SWAP: &str = ".agent-relay-native-swap";
pub(crate) const LOCK: &str = ".agent-relay-native-swap.lock";
pub(crate) const DONE: &str = ".agent-relay-native-swap.done";
pub(crate) const BIN: &str = "agent-relay";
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

// Keep the installed package's SHA256SUMS line for the executable honest after
// an executable swap, commit or rollback. A legacy file without an agent-relay
// line is left untouched; a malformed or unsafe one fails closed.
pub(crate) fn sync_checksums(dir: &Path, executable_sha256: &str) -> Result<(), String> {
    if !digest_ok(executable_sha256) {
        return Err("invalid executable digest".into());
    }
    let path = dir.join(SUMS);
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err("cannot open package checksum file".into()),
    };
    let m = file
        .metadata()
        .map_err(|_| "cannot inspect package checksum file")?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.nlink() != 1
        || m.mode() & 0o022 != 0
        || m.len() > 64 * 1024
    {
        return Err("unsafe package checksum file".into());
    }
    let mut raw = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(64 * 1024 + 1)
        .read_to_end(&mut raw)
        .map_err(|_| "cannot read package checksum file")?;
    if raw.len() > 64 * 1024 {
        return Err("package checksum file is oversized".into());
    }
    let text = std::str::from_utf8(&raw).map_err(|_| "invalid package checksum file".to_string())?;
    let mut changed = false;
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let body = line.strip_suffix('\n').unwrap_or(line);
        if let Some((hash, name)) = body.split_once("  ") {
            if name == BIN {
                if changed || !digest_ok(hash) {
                    return Err("invalid package checksum entry".into());
                }
                out.push_str(executable_sha256);
                out.push_str("  ");
                out.push_str(name);
                if line.ends_with('\n') {
                    out.push('\n');
                }
                changed = true;
                continue;
            }
        }
        out.push_str(line);
    }
    if !changed {
        return Ok(());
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
    fs::rename(&tmp, &path).map_err(|_| "cannot replace package checksum file")?;
    sync_dir(dir)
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
