//! Internal executable-only swap. The caller authenticates both expected hashes.
//! This does not update SHA256SUMS, other archive files, services, or admission.
//! All operations require a private package directory and the held swap lock.
//! An interrupted candidate copy can be resumed by prepare or discarded by
//! rollback; a durable commit decision can only be finalized.
use crate::release_package_files::{
    checked, digest_ok, exists, hash, open_file, remove_private, rename_no_replace, sync_checksums,
    sync_dir, validate_checksums, verify_installed_checksums, BIN, DONE, LIMIT, LOCK, SWAP,
};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
    },
    path::{Path, PathBuf},
};
pub(crate) struct Swap {
    dir: PathBuf,
    lock: File,
    directory: File,
    old: String,
    new: String,
}
impl Swap {
    /// Acquire the per-package lock using trusted, independently supplied SHA-256 digests.
    pub(crate) fn open(dir: &Path, old: &str, new: &str) -> Result<Self, String> {
        if !digest_ok(old) || !digest_ok(new) || old == new {
            return Err("invalid swap digests".into());
        }
        let dir = crate::release_checkout::private_dir(dir)?;
        let meta = fs::metadata(&dir).map_err(|_| "invalid package directory")?;
        if meta.mode() & 0o077 != 0 {
            return Err("package directory must be private".into());
        }
        let directory = File::open(&dir).map_err(|_| "cannot open package directory")?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(dir.join(LOCK))
            .map_err(|_| "cannot open swap lock")?;
        let m = lock.metadata().map_err(|_| "cannot inspect swap lock")?;
        if !m.is_file()
            || m.uid() != unsafe { libc::geteuid() }
            || m.nlink() != 1
            || m.mode() & 0o077 != 0
        {
            return Err("unsafe swap lock".into());
        }
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("package swap is locked".into());
        }
        Ok(Self {
            dir,
            lock,
            directory,
            old: old.into(),
            new: new.into(),
        })
    }
    fn tx(&self) -> PathBuf {
        self.dir.join(SWAP)
    }
    fn marker(&self) -> String {
        format!("agent-relay-native-swap-v1\n{}\n{}\n", self.old, self.new)
    }
    fn committed(&self) -> String {
        format!("commit\n{}\n{}\n", self.old, self.new)
    }
    fn verify_root(&self) -> Result<(), String> {
        let root = self
            .directory
            .metadata()
            .map_err(|_| "package directory unavailable")?;
        let named = fs::symlink_metadata(&self.dir).map_err(|_| "package directory changed")?;
        if !named.is_dir()
            || named.uid() != unsafe { libc::geteuid() }
            || named.dev() != root.dev()
            || named.ino() != root.ino()
            || named.mode() & 0o077 != 0
        {
            return Err("package directory changed".into());
        }
        let held = self.lock.metadata().map_err(|_| "swap lock unavailable")?;
        let named = fs::symlink_metadata(self.dir.join(LOCK)).map_err(|_| "swap lock changed")?;
        if !named.is_file()
            || named.dev() != held.dev()
            || named.ino() != held.ino()
            || named.nlink() != 1
            || named.mode() & 0o077 != 0
        {
            return Err("swap lock changed".into());
        }
        Ok(())
    }
    fn guard_path(&self, path: &Path) -> Result<(), String> {
        self.verify_root()?;
        let m = fs::symlink_metadata(path).map_err(|_| "swap transaction missing")?;
        if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
            return Err("unsafe swap transaction".into());
        }
        for entry in fs::read_dir(path).map_err(|_| "cannot inspect transaction")? {
            let name = entry.map_err(|_| "cannot inspect transaction")?.file_name();
            if ![
                "journal",
                "old",
                "old.partial",
                "new",
                "new.partial",
                "commit",
            ]
            .iter()
            .any(|v| name == *v)
            {
                return Err("unrecognized swap artifact".into());
            }
        }
        Ok(())
    }
    fn guard(&self) -> Result<(), String> {
        self.guard_path(&self.tx())
    }
    fn record_executable(&self, executable_sha256: &str) -> Result<(), String> {
        sync_checksums(&self.dir, executable_sha256)?;
        verify_installed_checksums(&self.dir)
    }
    // Complete or discard a reserved partial file after checking its ownership and
    // link relationship. Incomplete copies stay inside the private transaction.
    fn reconcile(&self, name: &str, expected: &str, source: Option<&Path>) -> Result<(), String> {
        let partial = self.tx().join(format!("{name}.partial"));
        if !exists(&partial)? {
            return Ok(());
        }
        let mut f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&partial)
            .map_err(|_| "unsafe swap partial")?;
        let m = f.metadata().map_err(|_| "unsafe swap partial")?;
        if !m.is_file()
            || m.uid() != unsafe { libc::geteuid() }
            || m.mode() & 0o022 != 0
            || m.len() > LIMIT
        {
            return Err("unsafe swap partial".into());
        }
        let dest = self.tx().join(name);
        if exists(&dest)? {
            let d = fs::symlink_metadata(&dest).map_err(|_| "unsafe swap artifact")?;
            if !d.is_file()
                || d.dev() != m.dev()
                || d.ino() != m.ino()
                || m.nlink() != 2
                || hash(&mut f)? != expected
            {
                return Err("swap partial changed".into());
            }
        } else {
            if m.nlink() != 1 {
                return Err("swap partial changed".into());
            }
            if let Some(source) = source {
                let mut original = checked(source, expected)?;
                original
                    .seek(SeekFrom::Start(0))
                    .map_err(|_| "cannot inspect swap partial")?;
                let mut remaining = m.len();
                let mut a = [0u8; 65536];
                let mut b = [0u8; 65536];
                while remaining > 0 {
                    let n = remaining.min(a.len() as u64) as usize;
                    f.read_exact(&mut a[..n])
                        .map_err(|_| "invalid swap partial")?;
                    original
                        .read_exact(&mut b[..n])
                        .map_err(|_| "invalid swap partial")?;
                    if a[..n] != b[..n] {
                        return Err("swap partial changed".into());
                    }
                    remaining -= n as u64;
                }
            } else {
                // Rollback may have no candidate. The prior executable still being
                // installed shows that this unpublished copy was never used.
                checked(&self.dir.join(BIN), &self.old)?;
            }
        }
        fs::remove_file(partial).map_err(|_| "cannot remove swap partial")?;
        sync_dir(&self.tx())
    }
    fn check_marker_at(&self, path: &Path, expected: &str) -> Result<(), String> {
        let mut file = open_file(path, false)?;
        let metadata = file.metadata().map_err(|_| "invalid swap marker")?;
        if metadata.mode() & 0o077 != 0 || metadata.len() != expected.len() as u64 {
            return Err("unsafe swap marker".into());
        }
        let mut text = String::new();
        file.read_to_string(&mut text)
            .map_err(|_| "invalid swap marker")?;
        if text != expected {
            return Err("swap marker mismatch".into());
        }
        Ok(())
    }
    fn check_marker(&self, name: &str, expected: &str) -> Result<(), String> {
        self.check_marker_at(&self.tx().join(name), expected)
    }
    // A crash may leave the exclusively-created marker partially written.
    fn partial_marker(&self, path: &Path, expected: &str) -> Result<bool, String> {
        let mut f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .map_err(|_| "invalid swap marker")?;
        let m = f.metadata().map_err(|_| "invalid swap marker")?;
        if !m.is_file()
            || m.uid() != unsafe { libc::geteuid() }
            || m.nlink() != 1
            || m.mode() & 0o077 != 0
            || m.len() >= expected.len() as u64
        {
            return Err("swap marker mismatch".into());
        }
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes)
            .map_err(|_| "invalid swap marker")?;
        if !expected.as_bytes().starts_with(&bytes) {
            return Err("swap marker mismatch".into());
        }
        Ok(true)
    }
    fn write_marker(&self, name: &str, text: &str) -> Result<(), String> {
        let path = self.tx().join(name);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .map_err(|_| "cannot create swap marker")?;
        file.write_all(text.as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(|_| "cannot persist swap marker")?;
        sync_dir(&self.tx())
    }
    fn copy(&self, source: &Path, dest: &str, expected: &str, mode: u32) -> Result<(), String> {
        let mut input = checked(source, expected)?;
        let tmp = self.tx().join(format!("{dest}.partial"));
        remove_private(&tmp)?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&tmp)
            .map_err(|_| "cannot create swap copy")?;
        input
            .seek(SeekFrom::Start(0))
            .map_err(|_| "cannot seek swap copy")?;
        std::io::copy(&mut input, &mut output).map_err(|_| "cannot copy swap file")?;
        output
            .set_permissions(fs::Permissions::from_mode(mode))
            .map_err(|_| "cannot set swap mode")?;
        output.sync_all().map_err(|_| "cannot persist swap copy")?;
        drop(output);
        checked(&tmp, expected)?;
        // The transaction directory is private and exclusively locked. Never replace an existing artifact.
        fs::hard_link(&tmp, self.tx().join(dest)).map_err(|_| "swap artifact already exists")?;
        fs::remove_file(tmp).map_err(|_| "cannot finish swap copy")?;
        sync_dir(&self.tx())
    }
    /// Create or resume a prepared swap. A completed or interrupted transaction must match both hashes.
    pub(crate) fn prepare(&self, candidate: &Path) -> Result<(), String> {
        self.verify_root()?;
        validate_checksums(&self.dir)?;
        if exists(&self.dir.join(DONE))? {
            return Err("committed cleanup is pending".into());
        }
        checked(candidate, &self.new)?;
        let installed = checked(&self.dir.join(BIN), &self.old)?;
        let mode = installed
            .metadata()
            .map_err(|_| "cannot inspect installed binary")?
            .mode()
            & 0o777;
        let tx = self.tx();
        if !exists(&tx)? {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&tx)
                .map_err(|_| "cannot create swap transaction")?;
            sync_dir(&self.dir)?;
        }
        self.guard()?;
        if exists(&tx.join("commit"))? {
            return Err("swap commit already started".into());
        }
        let journal = tx.join("journal");
        if !exists(&journal)? {
            if fs::read_dir(&tx)
                .map_err(|_| "cannot inspect swap transaction")?
                .next()
                .is_some()
            {
                return Err("unrecognized swap transaction".into());
            }
            self.write_marker("journal", &self.marker())?;
        } else if self.check_marker("journal", &self.marker()).is_err() {
            if fs::read_dir(&tx)
                .map_err(|_| "cannot inspect transaction")?
                .count()
                != 1
                || !self.partial_marker(&journal, &self.marker())?
            {
                return Err("swap marker mismatch".into());
            }
            fs::remove_file(&journal).map_err(|_| "cannot repair swap marker")?;
            self.write_marker("journal", &self.marker())?;
        }
        for (name, source, expected) in [
            ("old", self.dir.join(BIN), self.old.as_str()),
            ("new", candidate.to_owned(), self.new.as_str()),
        ] {
            self.reconcile(name, expected, Some(&source))?;
            if exists(&tx.join(name))? {
                checked(&tx.join(name), expected)?;
            } else {
                self.copy(&source, name, expected, mode)?;
            }
        }
        Ok(())
    }
    /// Atomically replace the executable; repeated calls recognize the already installed new file.
    pub(crate) fn activate(&self) -> Result<(), String> {
        self.guard()?;
        validate_checksums(&self.dir)?;
        self.check_marker("journal", &self.marker())?;
        if exists(&self.tx().join("commit"))? {
            return Err("swap commit already started".into());
        }
        let backup = checked(&self.tx().join("old"), &self.old)?;
        let mut installed = open_file(&self.dir.join(BIN), true)?;
        let current = hash(&mut installed)?;
        if current == self.new {
            if installed
                .metadata()
                .map_err(|_| "cannot inspect executable")?
                .mode()
                & 0o777
                != backup
                    .metadata()
                    .map_err(|_| "cannot inspect backup")?
                    .mode()
                    & 0o777
            {
                return Err("swap mode changed".into());
            }
            if exists(&self.tx().join("new"))? {
                return Err("unexpected staged file".into());
            }
            self.record_executable(&self.new)?;
            return Ok(());
        }
        if current != self.old {
            return Err("installed executable changed".into());
        }
        let staged = checked(&self.tx().join("new"), &self.new)?;
        let old_mode = backup
            .metadata()
            .map_err(|_| "cannot inspect backup")?
            .mode()
            & 0o777;
        if installed
            .metadata()
            .map_err(|_| "cannot inspect executable")?
            .mode()
            & 0o777
            != old_mode
            || staged
                .metadata()
                .map_err(|_| "cannot inspect staged file")?
                .mode()
                & 0o777
                != old_mode
        {
            return Err("swap mode changed".into());
        }
        fs::rename(self.tx().join("new"), self.dir.join(BIN))
            .map_err(|_| "cannot replace executable")?;
        sync_dir(&self.dir)?;
        sync_dir(&self.tx())?;
        checked(&self.dir.join(BIN), &self.new)?;
        self.record_executable(&self.new)?;
        Ok(())
    }
    /// Restore the verified prior executable and remove only this transaction's artifacts.
    pub(crate) fn rollback(&self) -> Result<(), String> {
        self.guard()?;
        validate_checksums(&self.dir)?;
        if exists(&self.tx().join("commit"))? {
            return Err("swap commit already started".into());
        }
        if !exists(&self.tx().join("journal"))? {
            checked(&self.dir.join(BIN), &self.old)?;
            if fs::read_dir(self.tx())
                .map_err(|_| "cannot inspect transaction")?
                .next()
                .is_some()
            {
                return Err("unrecognized swap transaction".into());
            }
            self.record_executable(&self.old)?;
            fs::remove_dir(self.tx()).map_err(|_| "cannot remove transaction")?;
            return sync_dir(&self.dir);
        }
        if self.check_marker("journal", &self.marker()).is_err() {
            checked(&self.dir.join(BIN), &self.old)?;
            if fs::read_dir(self.tx())
                .map_err(|_| "cannot inspect transaction")?
                .count()
                != 1
                || !self.partial_marker(&self.tx().join("journal"), &self.marker())?
            {
                return Err("swap marker mismatch".into());
            }
            self.record_executable(&self.old)?;
            fs::remove_file(self.tx().join("journal")).map_err(|_| "cannot remove swap journal")?;
            sync_dir(&self.tx())?;
            fs::remove_dir(self.tx()).map_err(|_| "cannot remove transaction")?;
            return sync_dir(&self.dir);
        }
        self.reconcile("old", &self.old, Some(&self.dir.join(BIN)))?;
        self.reconcile("new", &self.new, None)?;
        let mut installed = open_file(&self.dir.join(BIN), true)?;
        let current = hash(&mut installed)?;
        if current != self.old && current != self.new {
            return Err("installed executable changed".into());
        }
        let backup = self.tx().join("old");
        let stage = self.tx().join("new");
        if exists(&backup)? {
            let saved = checked(&backup, &self.old)?;
            if saved
                .metadata()
                .map_err(|_| "cannot inspect backup")?
                .mode()
                & 0o777
                != installed
                    .metadata()
                    .map_err(|_| "cannot inspect executable")?
                    .mode()
                    & 0o777
            {
                return Err("swap mode changed".into());
            }
        } else if current == self.new {
            return Err("rollback backup missing".into());
        }
        if exists(&stage)? {
            checked(&stage, &self.new)?;
        }
        if current == self.new {
            fs::rename(&backup, self.dir.join(BIN)).map_err(|_| "cannot restore executable")?;
            sync_dir(&self.dir)?;
            sync_dir(&self.tx())?;
            checked(&self.dir.join(BIN), &self.old)?;
        }
        self.record_executable(&self.old)?;
        for (path, expected) in [(&backup, self.old.as_str()), (&stage, self.new.as_str())] {
            if exists(path)? {
                checked(path, expected)?;
                fs::remove_file(path).map_err(|_| "cannot remove swap artifact")?;
            }
        }
        fs::remove_file(self.tx().join("journal")).map_err(|_| "cannot remove swap journal")?;
        sync_dir(&self.tx())?;
        fs::remove_dir(self.tx()).map_err(|_| "cannot remove swap transaction")?;
        sync_dir(&self.dir)
    }
    /// Irreversibly finalize an activated swap; retries complete a durable commit decision.
    pub(crate) fn commit(&self) -> Result<(), String> {
        self.verify_root()?;
        let installed = checked(&self.dir.join(BIN), &self.new)?;
        let installed_mode = installed
            .metadata()
            .map_err(|_| "cannot inspect executable")?
            .mode()
            & 0o777;
        sync_checksums(&self.dir, &self.new)?;
        verify_installed_checksums(&self.dir)?;
        let done = self.dir.join(DONE);
        if exists(&done)? {
            if exists(&self.tx())? {
                return Err("ambiguous swap cleanup".into());
            }
            self.guard_path(&done)?;
            for entry in fs::read_dir(&done).map_err(|_| "cannot inspect committed transaction")? {
                if entry
                    .map_err(|_| "cannot inspect committed transaction")?
                    .file_name()
                    != "commit"
                {
                    return Err("unexpected committed artifact".into());
                }
            }
            let flag = done.join("commit");
            if exists(&flag)? {
                self.check_marker_at(&flag, &self.committed())?;
                fs::remove_file(flag).map_err(|_| "cannot remove swap decision")?;
                sync_dir(&done)?;
            }
            fs::remove_dir(done).map_err(|_| "cannot remove committed transaction")?;
            return sync_dir(&self.dir);
        }
        self.guard()?;
        let flag = self.tx().join("commit");
        let journal = self.tx().join("journal");
        let backup = self.tx().join("old");
        if exists(&self.tx().join("new"))?
            || exists(&self.tx().join("new.partial"))?
            || exists(&self.tx().join("old.partial"))?
        {
            return Err("unexpected swap artifact".into());
        }
        if exists(&backup)? {
            let saved = checked(&backup, &self.old)?;
            if saved
                .metadata()
                .map_err(|_| "cannot inspect backup")?
                .mode()
                & 0o777
                != installed_mode
            {
                return Err("swap mode changed".into());
            }
        }
        if exists(&flag)? {
            if self.check_marker("commit", &self.committed()).is_err() {
                self.check_marker("journal", &self.marker())?;
                checked(&backup, &self.old)?;
                self.partial_marker(&flag, &self.committed())?;
                fs::remove_file(&flag).map_err(|_| "cannot repair swap decision")?;
                self.write_marker("commit", &self.committed())?;
            }
        } else {
            self.check_marker("journal", &self.marker())?;
            checked(&backup, &self.old)?;
            self.write_marker("commit", &self.committed())?;
        }
        if exists(&journal)? {
            self.check_marker("journal", &self.marker())?;
        }
        if exists(&backup)? {
            let saved = checked(&backup, &self.old)?;
            if saved
                .metadata()
                .map_err(|_| "cannot inspect backup")?
                .mode()
                & 0o777
                != installed_mode
            {
                return Err("swap mode changed".into());
            }
            fs::remove_file(&backup).map_err(|_| "cannot remove swap backup")?;
            sync_dir(&self.tx())?;
        }
        if exists(&journal)? {
            fs::remove_file(journal).map_err(|_| "cannot remove swap journal")?;
            sync_dir(&self.tx())?;
        }
        rename_no_replace(&self.tx(), &done)?;
        sync_dir(&self.dir)?;
        self.guard_path(&done)?;
        self.check_marker_at(&done.join("commit"), &self.committed())?;
        fs::remove_file(done.join("commit")).map_err(|_| "cannot remove swap decision")?;
        sync_dir(&done)?;
        fs::remove_dir(done).map_err(|_| "cannot remove swap transaction")?;
        sync_dir(&self.dir)
    }
}

#[cfg(test)]
#[path = "release_package_swap_tests.rs"]
mod tests;
