use super::*;
use sha2::{Digest, Sha256};

#[test]
fn interrupted_swap_resumes_and_rolls_back() {
    let dir = std::env::temp_dir().join(format!("native-swap-{}", uuid::Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let binary = dir.join(BIN);
    let candidate = dir.join("candidate");
    fs::write(&binary, b"old").unwrap();
    fs::write(&candidate, b"new").unwrap();
    for path in [&binary, &candidate] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let old = format!("{:x}", Sha256::digest(b"old"));
    let new = format!("{:x}", Sha256::digest(b"new"));
    let swap = Swap::open(&dir, &old, &new).unwrap();
    assert!(Swap::open(&dir, &old, &new).is_err());
    swap.prepare(&candidate).unwrap();
    swap.activate().unwrap();
    drop(swap);
    let swap = Swap::open(&dir, &old, &new).unwrap();
    swap.activate().unwrap();
    swap.rollback().unwrap();
    assert_eq!(fs::read(&binary).unwrap(), b"old");
    assert!(!swap.tx().exists());
    drop(swap);
    fs::remove_dir_all(dir).unwrap();
}
