use std::{
    ffi::{CStr, OsStr},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub(crate) const fn port(installed: u16) -> u16 {
    if cfg!(debug_assertions) {
        installed + 10
    } else {
        installed
    }
}

pub(crate) fn keep_to_a_private_home() -> Result<(), String> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if !cfg!(debug_assertions) || !home.is_some_and(|home| is_own_home(&home)) {
        return Ok(());
    }
    Err("this is a development build, so it stays away from your own home and relay. \
         Try it with scripts/try_relay.py, or set HOME to another folder"
        .into())
}

fn is_own_home(home: &Path) -> bool {
    let account = unsafe {
        let entry = libc::getpwuid(libc::getuid());
        if entry.is_null() {
            return false;
        }
        PathBuf::from(OsStr::from_bytes(CStr::from_ptr((*entry).pw_dir).to_bytes()))
    };
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.into());
    real(home) == real(&account)
}
