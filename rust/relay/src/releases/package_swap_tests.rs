use super::*;
use crate::releases::package_files::ARTIFACTD;
use sha2::{Digest, Sha256};
use std::os::unix::fs::symlink;

struct Fixture {
    dir: PathBuf,
    candidate: PathBuf,
    old: String,
    new: String,
}
fn inventory(executable: &str) -> Vec<u8> {
    let (license, readme, installer) = ("1".repeat(64), "2".repeat(64), "3".repeat(64));
    format!(
        "{executable}  agent-relay\n{license}  LICENSE\n{readme}  README.txt\n{installer}  install-native-service.sh\n"
    )
    .into_bytes()
}
fn other_lines(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|line| !line.ends_with("  agent-relay"))
        .collect()
}
impl Fixture {
    fn new() -> Self {
        let dir = crate::testing::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("native-package-swap-{}", uuid::Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let candidate = dir.join("candidate");
        fs::write(dir.join(BIN), b"original executable").unwrap();
        fs::write(&candidate, b"replacement executable").unwrap();
        fs::set_permissions(dir.join(BIN), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&candidate, fs::Permissions::from_mode(0o755)).unwrap();
        let old = format!("{:x}", Sha256::digest(b"original executable"));
        fs::write(dir.join("SHA256SUMS"), inventory(&old)).unwrap();
        Self {
            dir,
            candidate,
            old,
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
    let initial = fs::read(f.dir.join("SHA256SUMS")).unwrap();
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
    assert_eq!(fs::read(f.dir.join("SHA256SUMS")).unwrap(), initial);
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
fn partial_copy_can_resume_or_rollback_without_the_candidate() {
    let f = Fixture::new();
    let swap = f.open();
    swap.prepare(&f.candidate).unwrap();
    let interrupt = || {
        fs::remove_file(swap.tx().join("new")).unwrap();
        fs::write(swap.tx().join("new.partial"), b"replac").unwrap();
        fs::set_permissions(
            swap.tx().join("new.partial"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    };
    interrupt();
    swap.prepare(&f.candidate).unwrap();
    interrupt();
    fs::remove_file(&f.candidate).unwrap();
    // Only the still-installed prior executable proves the copy was never used.
    fs::write(f.dir.join(BIN), b"replacement executable").unwrap();
    assert!(swap.rollback().is_err());
    assert!(swap.tx().join("new.partial").exists());
    fs::write(f.dir.join(BIN), b"original executable").unwrap();
    swap.rollback().unwrap();
    assert_eq!(f.current(), b"original executable");
    assert!(!swap.tx().exists());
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

#[test]
fn checksum_sync_adds_and_replaces_artifact_entry() {
    let f = Fixture::new();
    sync_checksums(&f.dir, ARTIFACTD, &f.new).unwrap();
    let text = fs::read_to_string(f.dir.join("SHA256SUMS")).unwrap();
    assert!(text.lines().any(|line| line == format!("{}  artifactd", f.new)));
    sync_checksums(&f.dir, ARTIFACTD, &f.old).unwrap();
    let text = fs::read_to_string(f.dir.join("SHA256SUMS")).unwrap();
    assert_eq!(text.lines().filter(|line| line.ends_with("  artifactd")).count(), 1);
    assert!(text.lines().any(|line| line == format!("{}  artifactd", f.old)));
}

#[test]
fn invalid_checksum_inventories_are_refused_before_replacement() {
    let valid = String::from_utf8(inventory(&format!(
        "{:x}",
        Sha256::digest(b"original executable")
    )))
    .unwrap();
    let remove = |suffix: &str| {
        valid
            .lines()
            .filter(|l| !l.ends_with(suffix))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    };
    // A package that also ships artifactd is complete; a swap keeps its line.
    let f = Fixture::new();
    let shipped = format!("{}  artifactd", "4".repeat(64));
    fs::write(f.dir.join("SHA256SUMS"), format!("{valid}{shipped}\n")).unwrap();
    sync_checksums(&f.dir, BIN, &f.new).unwrap();
    let text = fs::read_to_string(f.dir.join("SHA256SUMS")).unwrap();
    assert!(text.contains(&shipped), "{text}");
    let invalid = [
        format!("{valid}{shipped}\n{shipped}\n"),
        format!("{valid}{}  unexpected\n", "4".repeat(64)),
        String::new(),
        remove("  agent-relay"),
        remove("  LICENSE"),
        valid.replace("  agent-relay", " agent-relay"),
        valid.replacen("  LICENSE", "  ../LICENSE", 1),
        format!("{valid}{}\n", valid.lines().next().unwrap()),
    ];
    for bad in invalid {
        let f = Fixture::new();
        fs::write(f.dir.join("SHA256SUMS"), bad).unwrap();
        let before = fs::read(f.dir.join("SHA256SUMS")).unwrap();
        let swap = f.open();
        assert!(swap.prepare(&f.candidate).is_err());
        assert_eq!(f.current(), b"original executable");
        assert!(!swap.tx().exists());
        assert!(sync_checksums(&f.dir, BIN, &f.new).is_err());
        assert_eq!(fs::read(f.dir.join("SHA256SUMS")).unwrap(), before);
        assert_eq!(f.current(), b"original executable");
    }
    let f = Fixture::new();
    fs::remove_file(f.dir.join("SHA256SUMS")).unwrap();
    let swap = f.open();
    assert!(swap.prepare(&f.candidate).is_err());
    assert_eq!(f.current(), b"original executable");
}

#[test]
fn invalid_checksum_inventory_after_prepare_is_refused_before_replacement() {
    let f = Fixture::new();
    let swap = f.open();
    swap.prepare(&f.candidate).unwrap();
    fs::write(f.dir.join("SHA256SUMS"), b"broken\n").unwrap();
    assert!(swap.activate().is_err());
    assert_eq!(f.current(), b"original executable");
    assert_eq!(fs::read(f.dir.join("SHA256SUMS")).unwrap(), b"broken\n");
    fs::write(f.dir.join("SHA256SUMS"), inventory(&f.old)).unwrap();
    swap.activate().unwrap();
    fs::write(f.dir.join("SHA256SUMS"), b"broken\n").unwrap();
    assert!(swap.rollback().is_err());
    assert_eq!(f.current(), b"replacement executable");
}

#[test]
fn checksums_match_installed_executable_after_success_and_rollback() {
    let check = |dir: &Path, expected: &str, siblings: &[&str]| {
        let installed = format!("{:x}", Sha256::digest(fs::read(dir.join(BIN)).unwrap()));
        assert_eq!(installed, expected);
        let text = fs::read_to_string(dir.join("SHA256SUMS")).unwrap();
        assert!(text.lines().any(|l| l == format!("{expected}  agent-relay")));
        assert_eq!(other_lines(&text), siblings);
    };
    let f = Fixture::new();
    let initial = fs::read_to_string(f.dir.join("SHA256SUMS")).unwrap();
    let siblings = other_lines(&initial);
    let swap = f.open();
    swap.prepare(&f.candidate).unwrap();
    swap.activate().unwrap();
    check(&f.dir, &f.new, &siblings);
    swap.rollback().unwrap();
    assert_eq!(f.current(), b"original executable");
    check(&f.dir, &f.old, &siblings);

    let f = Fixture::new();
    let initial = fs::read_to_string(f.dir.join("SHA256SUMS")).unwrap();
    let siblings = other_lines(&initial);
    let swap = f.open();
    swap.prepare(&f.candidate).unwrap();
    swap.activate().unwrap();
    swap.commit().unwrap();
    check(&f.dir, &f.new, &siblings);
}
