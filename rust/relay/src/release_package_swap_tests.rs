use super::*;
use sha2::{Digest, Sha256};
use std::os::unix::fs::symlink;

struct Fixture {
    dir: PathBuf,
    candidate: PathBuf,
    old: String,
    new: String,
}
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("native-package-swap-{}", uuid::Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let candidate = dir.join("candidate");
        fs::write(dir.join(BIN), b"original executable").unwrap();
        fs::write(&candidate, b"replacement executable").unwrap();
        fs::set_permissions(dir.join(BIN), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&candidate, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(dir.join("SHA256SUMS"), b"original package checksum file\n").unwrap();
        Self {
            dir,
            candidate,
            old: format!("{:x}", Sha256::digest(b"original executable")),
            new: format!("{:x}", Sha256::digest(b"replacement executable")),
        }
    }
    fn open(&self) -> Swap {
        Swap::open(&self.dir, &self.old, &self.new).unwrap()
    }
    fn current(&self) -> Vec<u8> {
        fs::read(self.dir.join(BIN)).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn interrupted_swap_can_resume_and_rollback_without_touching_package_metadata() {
    let f = Fixture::new();
    let swap = f.open();
    assert!(Swap::open(&f.dir, &f.old, &f.new).is_err());
    swap.prepare(&f.candidate).unwrap();
    swap.activate().unwrap();
    assert_eq!(f.current(), b"replacement executable");
    drop(swap);
    let swap = f.open();
    swap.activate().unwrap();
    swap.rollback().unwrap();
    assert_eq!(f.current(), b"original executable");
    assert!(!swap.tx().exists());
    assert_eq!(
        fs::read(f.dir.join("SHA256SUMS")).unwrap(),
        b"original package checksum file\n"
    );
}
#[test]
fn prepare_recovers_partial_journal_and_published_hard_link() {
    let f = Fixture::new();
    let swap = f.open();
    fs::DirBuilder::new().mode(0o700).create(swap.tx()).unwrap();
    fs::write(swap.tx().join("journal"), &swap.marker().as_bytes()[..5]).unwrap();
    fs::set_permissions(swap.tx().join("journal"), fs::Permissions::from_mode(0o600)).unwrap();
    swap.prepare(&f.candidate).unwrap();
    fs::hard_link(swap.tx().join("new"), swap.tx().join("new.partial")).unwrap();
    swap.prepare(&f.candidate).unwrap();
    swap.activate().unwrap();
    swap.rollback().unwrap();
    assert_eq!(f.current(), b"original executable");
}
#[test]
fn partial_copy_requires_matching_candidate_and_can_resume() {
    let f = Fixture::new();
    let swap = f.open();
    swap.prepare(&f.candidate).unwrap();
    fs::remove_file(swap.tx().join("new")).unwrap();
    fs::write(swap.tx().join("new.partial"), b"replac").unwrap();
    fs::set_permissions(
        swap.tx().join("new.partial"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert!(swap.rollback().is_err());
    swap.prepare(&f.candidate).unwrap();
    swap.rollback().unwrap();
    assert_eq!(f.current(), b"original executable");
}
#[test]
fn commit_decision_resumes_after_backup_removal_and_final_directory_rename() {
    let f = Fixture::new();
    let swap = f.open();
    swap.prepare(&f.candidate).unwrap();
    swap.activate().unwrap();
    swap.write_marker("commit", &swap.committed()).unwrap();
    fs::remove_file(swap.tx().join("old")).unwrap();
    drop(swap);
    let swap = f.open();
    assert!(swap.rollback().is_err());
    swap.commit().unwrap();
    assert_eq!(f.current(), b"replacement executable");
    assert!(!swap.tx().exists());
    let f = Fixture::new();
    let swap = f.open();
    swap.prepare(&f.candidate).unwrap();
    swap.activate().unwrap();
    swap.write_marker("commit", &swap.committed()).unwrap();
    fs::remove_file(swap.tx().join("old")).unwrap();
    fs::remove_file(swap.tx().join("journal")).unwrap();
    rename_no_replace(&swap.tx(), &f.dir.join(DONE)).unwrap();
    swap.commit().unwrap();
    assert!(!f.dir.join(DONE).exists());
}
#[test]
fn refuses_tampering_unsafe_paths_and_foreign_files() {
    let f = Fixture::new();
    let swap = f.open();
    fs::write(&f.candidate, b"wrong").unwrap();
    assert!(swap.prepare(&f.candidate).is_err());
    assert!(!swap.tx().exists());
    fs::write(&f.candidate, b"replacement executable").unwrap();
    swap.prepare(&f.candidate).unwrap();
    fs::write(swap.tx().join("old"), b"tampered").unwrap();
    assert!(swap.activate().is_err());
    assert_eq!(f.current(), b"original executable");
    assert!(swap.rollback().is_err());
    fs::write(swap.tx().join("old"), b"original executable").unwrap();
    fs::write(swap.tx().join("unrelated"), b"do not remove").unwrap();
    assert!(swap.rollback().is_err());
    assert_eq!(
        fs::read(swap.tx().join("unrelated")).unwrap(),
        b"do not remove"
    );
    fs::remove_file(swap.tx().join("unrelated")).unwrap();
    swap.rollback().unwrap();
    drop(swap);
    fs::remove_file(f.dir.join(BIN)).unwrap();
    symlink(&f.candidate, f.dir.join(BIN)).unwrap();
    let swap = f.open();
    assert!(swap.prepare(&f.candidate).is_err());
}

#[test]
fn damaged_modes_or_partial_content_never_finalize_or_clobber() {
    let f = Fixture::new();
    let swap = f.open();
    swap.prepare(&f.candidate).unwrap();
    fs::set_permissions(swap.tx().join("old"), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(swap.activate().is_err());
    assert_eq!(f.current(), b"original executable");
    fs::set_permissions(swap.tx().join("old"), fs::Permissions::from_mode(0o755)).unwrap();
    swap.activate().unwrap();
    fs::set_permissions(swap.tx().join("old"), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(swap.commit().is_err());
    assert!(!swap.tx().join("commit").exists());
    assert!(swap.rollback().is_err());
    fs::set_permissions(swap.tx().join("old"), fs::Permissions::from_mode(0o755)).unwrap();
    swap.rollback().unwrap();
    swap.prepare(&f.candidate).unwrap();
    fs::remove_file(swap.tx().join("new")).unwrap();
    fs::write(swap.tx().join("new.partial"), b"tamper").unwrap();
    fs::set_permissions(
        swap.tx().join("new.partial"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert!(swap.prepare(&f.candidate).is_err());
    assert_eq!(f.current(), b"original executable");
}

#[test]
fn partial_decision_and_empty_finalized_directory_are_recoverable() {
    let f = Fixture::new();
    let swap = f.open();
    swap.prepare(&f.candidate).unwrap();
    swap.activate().unwrap();
    fs::write(swap.tx().join("commit"), b"comm").unwrap();
    fs::set_permissions(swap.tx().join("commit"), fs::Permissions::from_mode(0o600)).unwrap();
    assert!(swap.rollback().is_err());
    swap.commit().unwrap();
    assert_eq!(f.current(), b"replacement executable");
    let f = Fixture::new();
    let swap = f.open();
    swap.prepare(&f.candidate).unwrap();
    swap.activate().unwrap();
    swap.write_marker("commit", &swap.committed()).unwrap();
    fs::remove_file(swap.tx().join("old")).unwrap();
    fs::remove_file(swap.tx().join("journal")).unwrap();
    rename_no_replace(&swap.tx(), &f.dir.join(DONE)).unwrap();
    fs::remove_file(f.dir.join(DONE).join("commit")).unwrap();
    swap.commit().unwrap();
    assert!(!f.dir.join(DONE).exists());
}
