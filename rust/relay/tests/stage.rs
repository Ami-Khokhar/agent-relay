use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};

struct Stage {
    path: PathBuf,
    commit: String,
    manifest: String,
}
impl Stage {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("relay-stage-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("/usr/bin/git")
                .args(args)
                .current_dir(&path)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.invalid"]);
        fs::write(path.join("file"), "content\n").unwrap();
        git(&["add", "file"]);
        git(&["commit", "-qm", "initial"]);
        let commit = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "--detach"]);
        let manifest = serde_json::json!({"schema":"agent-relay.update/v1", "repository":"Ami-Khokhar/agent-relay", "version":"v1.2.3", "tag":"v1.2.3", "commit":commit, "files":[{"path":"file", "mode":"100644", "sha256":format!("{:x}", Sha256::digest(b"content\n"))}]}).to_string();
        Self {
            path,
            commit,
            manifest,
        }
    }
    fn git(&self, args: &[&str]) {
        assert!(Command::new("/usr/bin/git")
            .args(args)
            .current_dir(&self.path)
            .status()
            .unwrap()
            .success());
    }
    fn verify(&self, commit: &str) -> std::process::Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_agent-relay"))
            .args(["release", "verify-stage", "--stage"])
            .arg(&self.path)
            .args(["--commit", commit, "--tag", "v1.2.3"])
            .env_remove("AGENT_RELAY_GIT")
            .env_remove("AGENT_RELAY_WORKER_TOKEN")
            .env_remove("AGENT_RELAY_TEAM_TOKEN")
            .env_remove("AGENT_RELAY_PARENT_TASK_ID")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(self.manifest.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.path).unwrap();
    }
}
#[test]
fn verifies_detached_stage_and_rejects_git_and_inventory_changes() {
    for case in [
        "valid", "head", "branch", "config", "worktree", "index", "content", "extra", "gitlink",
    ] {
        let stage = Stage::new();
        match case {
            "branch" => stage.git(&["checkout", "-qb", "other"]),
            "config" => stage.git(&["config", "filter.evil.clean", "false"]),
            "worktree" => stage.git(&["config", "core.worktree", "/tmp"]),
            "index" => {
                fs::write(stage.path.join("file"), "other\n").unwrap();
                stage.git(&["add", "file"]);
                fs::write(stage.path.join("file"), "content\n").unwrap();
            }
            "content" => fs::write(stage.path.join("file"), "wrong").unwrap(),
            "extra" => fs::write(stage.path.join("extra"), "extra").unwrap(),
            "gitlink" => {
                fs::rename(stage.path.join(".git"), stage.path.join("git-dir")).unwrap();
                std::os::unix::fs::symlink("git-dir", stage.path.join(".git")).unwrap();
            }
            _ => {}
        }
        let commit = if case == "head" {
            "0000000000000000000000000000000000000000"
        } else {
            &stage.commit
        };
        let output = stage.verify(commit);
        assert_eq!(
            output.status.success(),
            case == "valid",
            "{case}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        if case == "valid" {
            let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(value["fileCount"], 1);
        }
    }
}
