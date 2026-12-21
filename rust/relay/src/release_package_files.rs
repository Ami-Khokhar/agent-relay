//! File and durability helpers for private package swaps.
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::unix::ffi::OsStrExt,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
pub(crate) const SWAP: &str = ".agent-relay-native-swap";
pub(crate) const LOCK: &str = ".agent-relay-native-swap.lock";
pub(crate) const DONE: &str = ".agent-relay-native-swap.done";
pub(crate) const BIN: &str = "agent-relay";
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
