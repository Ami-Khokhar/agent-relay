use crate::{release_checkout, release_inventory};
use serde_json::Value;
use std::{fs, io::Read, path::Path};

pub fn verify(input: impl Read, stage: &Path, tag: &str, commit: &str) -> Result<Value, String> {
    let root = release_checkout::private_dir(stage)?;
    let dotgit = fs::symlink_metadata(root.join(".git"))
        .map_err(|_| "stage has no private git directory")?;
    if !dotgit.is_dir() {
        return Err("stage has no private git directory".into());
    }
    // Guard config before any repository operation that may consult it.
    release_checkout::config_guard(&root)?;
    let head = release_checkout::text(release_checkout::git(
        &root,
        &["rev-parse", "--verify", "HEAD^{commit}"],
    )?)?;
    if head.trim() != commit {
        return Err("stage HEAD is not the approved commit".into());
    }
    let branch =
        release_checkout::text(release_checkout::git(&root, &["branch", "--show-current"])?)?;
    if !branch.trim().is_empty() {
        return Err("stage HEAD must be detached".into());
    }
    let result = release_inventory::verify(input, &root, tag, commit)?;
    if !release_checkout::git(&root, &["status", "--porcelain", "--untracked-files=no"])?.is_empty()
    {
        return Err("staged tree differs from its index".into());
    }
    Ok(result)
}
