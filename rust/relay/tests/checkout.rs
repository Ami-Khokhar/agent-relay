use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Repo(PathBuf);
impl Repo {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "relay-checkout-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let repo = Self(path);
        repo.git(&["init", "-q"]);
        repo.git(&["config", "user.name", "Test"]);
        repo.git(&["config", "user.email", "test@example.invalid"]);
        repo.git(&[
            "remote",
            "add",
            "origin",
            "https://github.com/Ami-Khokhar/agent-relay.git",
        ]);
        fs::write(repo.0.join("file"), "content\n").unwrap();
        repo.git(&["add", "file"]);
        repo.git(&["commit", "-qm", "initial"]);
        repo
    }
    fn git(&self, args: &[&str]) {
        // Isolate runner git config and disable background maintenance so
        // seeding cannot race the inventory snapshot with a transient lock
        // file (e.g. .git/objects/maintenance.lock on Linux CI).
        assert!(Command::new("/usr/bin/git")
            .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .current_dir(&self.0)
            .status()
            .unwrap()
            .success());
    }
    fn inspect(&self) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_agent-relay"))
            .args(["release", "inspect-checkout", "--installation"])
            .arg(&self.0)
            .env_remove("AGENT_RELAY_GIT")
            .env_remove("AGENT_RELAY_WORKER_TOKEN")
            .env_remove("AGENT_RELAY_TEAM_TOKEN")
            .env_remove("AGENT_RELAY_PARENT_TASK_ID")
            .output()
            .unwrap()
    }
}
impl Drop for Repo {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn inventory(path: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn walk(root: &Path, path: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let p = entry.path();
            if entry.file_type().unwrap().is_dir() {
                walk(root, &p, out);
            } else if entry.file_type().unwrap().is_file() {
                out.push((p.strip_prefix(root).unwrap().into(), fs::read(&p).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(path, path, &mut out);
    out.sort();
    out
}
#[test]
fn identifies_clean_checkout_without_writes() {
    let repo = Repo::new();
    let before = inventory(&repo.0);
    let output = repo.inspect();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["root"], repo.0.to_str().unwrap());
    assert_eq!(
        result["origin"],
        "https://github.com/Ami-Khokhar/agent-relay"
    );
    assert_eq!(result["commit"].as_str().unwrap().len(), 40);
    assert_eq!(before, inventory(&repo.0));
}
#[test]
fn rejects_unsafe_checkouts_without_writes_or_execution() {
    for case in [
        "dirty",
        "origin",
        "filter",
        "include",
        "hook",
        "worktree-config",
        "symlink",
    ] {
        let repo = Repo::new();
        match case {
            "dirty" => fs::write(repo.0.join("untracked"), "dirty").unwrap(),
            "origin" => repo.git(&[
                "remote",
                "set-url",
                "origin",
                "https://example.invalid/repo",
            ]),
            "filter" => repo.git(&[
                "config",
                "filter.evil.clean",
                "touch /tmp/relay-should-not-run",
            ]),
            "include" => repo.git(&["config", "include.path", "/tmp/evil"]),
            "hook" => repo.git(&["config", "core.hooksPath", "/tmp/evil"]),
            "worktree-config" => repo.git(&["config", "extensions.worktreeConfig", "true"]),
            "symlink" => {
                std::os::unix::fs::symlink("file", repo.0.join("link")).unwrap();
                repo.git(&["add", "link"]);
            }
            _ => unreachable!(),
        }
        let before = inventory(&repo.0);
        let output = repo.inspect();
        assert!(!output.status.success(), "{case}");
        assert_eq!(before, inventory(&repo.0), "{case}");
    }
}
#[test]
fn fsmonitor_and_external_config_are_disabled() {
    let repo = Repo::new();
    let marker = repo.0.join("executed");
    let hook = repo.0.join(".git/fsmonitor-test");
    fs::write(&hook, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    repo.git(&["config", "core.fsmonitor", hook.to_str().unwrap()]);
    let before = inventory(&repo.0);
    let output = Command::new(env!("CARGO_BIN_EXE_agent-relay"))
        .args(["release", "inspect-checkout", "--installation"])
        .arg(&repo.0)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "filter.evil.clean")
        .env("GIT_CONFIG_VALUE_0", "false")
        .env_remove("AGENT_RELAY_GIT")
        .env_remove("AGENT_RELAY_WORKER_TOKEN")
        .env_remove("AGENT_RELAY_TEAM_TOKEN")
        .env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!marker.exists());
    assert_eq!(before, inventory(&repo.0));
}
