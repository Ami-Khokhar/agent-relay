//! Capture a revision only when it describes the Rust sources being built.
use std::{
    env,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn git(root: &Path, args: &[&str]) -> Option<Output> {
    Command::new("/usr/bin/git")
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "diff.external=",
            "--no-optional-locks",
        ])
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
}
fn text(output: Output) -> Option<String> {
    String::from_utf8(output.stdout)
        .ok()
        .map(|v| v.trim().to_owned())
}
fn git_path(root: &Path, name: &str) -> Option<PathBuf> {
    let path = PathBuf::from(text(git(root, &["rev-parse", "--git-path", name])?)?);
    Some(if path.is_absolute() {
        path
    } else {
        root.join(path)
    })
}
fn watch(path: &Path) {
    if path.exists() {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}
fn watch_tree(path: &Path) {
    // Watch an existing ancestor when an input directory is absent, so its
    // later creation triggers a rebuild without watching a missing path.
    if let Some(existing) = path.ancestors().find(|p| p.exists()) {
        watch(existing);
    }
}
fn main() {
    // Always override a caller-supplied value, including every failure path.
    println!("cargo:rustc-env=AGENT_RELAY_BUILD_COMMIT=");
    let Some(manifest) = env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from) else {
        return;
    };
    let Some(root) = manifest.join("../..").canonicalize().ok() else {
        return;
    };
    watch(&manifest.join("Cargo.toml"));
    watch(&manifest.join("Cargo.lock"));
    watch(&manifest.join("build.rs"));
    watch(&manifest.join("src"));
    watch_tree(&root.join("skills/agent-relay"));
    watch_tree(&root.join("src/console"));
    watch_tree(&root.join("src/team_board"));
    watch(&root.join("pyproject.toml"));
    let Some(top) = git(&root, &["rev-parse", "--show-toplevel"])
        .and_then(text)
        .and_then(|s| PathBuf::from(s).canonicalize().ok())
    else {
        return;
    };
    if top != root || manifest.canonicalize().ok() != Some(root.join("rust/relay")) {
        return;
    }
    let Some(before) = git(&root, &["rev-parse", "--verify", "HEAD^{commit}"]).and_then(text)
    else {
        return;
    };
    // HEAD can be a symbolic ref in a worktree; --git-path resolves per-worktree
    // and common storage, including packed refs. Watch directories for new refs.
    for name in ["HEAD", "index", "refs", "packed-refs", "commondir"] {
        if let Some(path) = git_path(&root, name) {
            watch(&path);
        }
    }
    if let Some(head) = git_path(&root, "HEAD").and_then(|p| std::fs::read_to_string(p).ok()) {
        if let Some(reference) = head.trim().strip_prefix("ref: ") {
            if reference.starts_with("refs/") && !reference.contains("..") {
                if let Some(path) = git_path(&root, reference) {
                    watch(&path);
                }
            }
        }
    }
    let paths = [
        "rust/relay/Cargo.toml",
        "rust/relay/Cargo.lock",
        "rust/relay/build.rs",
        "rust/relay/src",
        "skills/agent-relay",
        "src/console",
        "src/team_board",
        "pyproject.toml",
    ];
    let mut diff = vec![
        "diff",
        "--quiet",
        "--no-ext-diff",
        "--no-textconv",
        "HEAD",
        "--",
    ];
    diff.extend(paths);
    if git(&root, &diff).is_none() {
        return;
    }
    let mut untracked = vec!["ls-files", "--others", "--"];
    untracked.extend(paths);
    let Some(out) = git(&root, &untracked) else {
        return;
    };
    if !out.stdout.is_empty() {
        return;
    }
    let Some(commit) = git(&root, &["rev-parse", "--verify", "HEAD^{commit}"]).and_then(text)
    else {
        return;
    };
    if commit == before
        && commit.len() == 40
        && commit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        println!("cargo:rustc-env=AGENT_RELAY_BUILD_COMMIT={commit}");
    }
}
