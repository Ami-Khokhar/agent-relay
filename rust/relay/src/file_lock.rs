//! An exclusive `flock` that ends when it is dropped.
use std::{fs::File, io, os::fd::AsRawFd};

/// Closing the file is not enough: a child that another thread is starting shares it until it execs.
pub(crate) struct FileLock(pub(crate) File);

impl FileLock {
    /// Fails at once when another holder has the lock.
    pub(crate) fn try_new(file: File) -> io::Result<Self> {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(file))
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dropped_lock_is_free_although_a_starting_child_shares_the_file() {
        let path = crate::testing::temp_dir().join(format!("relay-lock-{}", uuid::Uuid::new_v4()));
        let open = || File::options().create(true).append(true).open(&path).unwrap();
        let file = open();
        let child = file.try_clone().unwrap();
        let lock = FileLock::try_new(file).unwrap();
        assert!(FileLock::try_new(open()).is_err());
        drop(lock);
        assert!(FileLock::try_new(open()).is_ok());
        drop(child);
        std::fs::remove_file(path).unwrap();
    }
}
