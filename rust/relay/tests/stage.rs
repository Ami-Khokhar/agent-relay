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

#[test]
fn verifies_python_receipt_and_rejects_identity_and_stage_tampering() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let stage = Stage::new();
    let identity = serde_json::json!({"repository":"Ami-Khokhar/agent-relay", "releaseId":1, "tag":"v1.2.3", "commit":stage.commit, "assetId":2, "manifestDigest":format!("{:x}", Sha256::digest(stage.manifest.as_bytes())), "publishedAt":"é", "assetUpdatedAt":"now"});
    let receipt_path = stage.path.join("stage-receipt.json");
    let script = r#"import base64, json, sys
sys.path.insert(0, sys.argv[1] + '/src')
import release_identity
identity = json.loads(sys.argv[3])
receipt = dict(schema='agent-relay.stage/v1', identity=identity, identityDigest=release_identity.identity_digest(identity), manifestB64=base64.b64encode(sys.argv[4].encode()).decode(), sourceRoot='/tmp/source', sourceCommit=identity['commit'], stage=sys.argv[2], git='/usr/bin/git', createdAt=1)
with open(sys.argv[2] + '/stage-receipt.json', 'w') as f: json.dump(receipt, f)
"#;
    assert!(Command::new("python3")
        .arg("-c")
        .arg(script)
        .arg(format!("{}/../..", env!("CARGO_MANIFEST_DIR")))
        .arg(&stage.path)
        .arg(identity.to_string())
        .arg(&stage.manifest)
        .status()
        .unwrap()
        .success());
    fs::set_permissions(&receipt_path, fs::Permissions::from_mode(0o600)).unwrap();
    let verify = |input: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_agent-relay"))
            .args(["release", "verify-receipt", "--stage"])
            .arg(&stage.path)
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
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let good = verify(&identity.to_string());
    assert!(
        good.status.success(),
        "{}",
        String::from_utf8_lossy(&good.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&good.stdout).unwrap()["fileCount"],
        1
    );
    let original = fs::read(&receipt_path).unwrap();
    let mut receipt: serde_json::Value = serde_json::from_slice(&original).unwrap();
    receipt["stage"] = "/wrong/path".into();
    fs::write(&receipt_path, receipt.to_string()).unwrap();
    assert!(!verify(&identity.to_string()).status.success());
    fs::write(&receipt_path, &original).unwrap();
    let worker = Command::new(env!("CARGO_BIN_EXE_agent-relay"))
        .args(["release", "verify-receipt", "--stage"])
        .arg(&stage.path)
        .env("AGENT_RELAY_WORKER_TOKEN", "worker")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!worker.status.success());
    assert!(String::from_utf8_lossy(&worker.stderr).contains("owner"));
    let mut wrong = identity.clone();
    wrong["assetId"] = 3.into();
    assert!(!verify(&wrong.to_string()).status.success());
    let duplicate = identity
        .to_string()
        .replacen("{", "{\"tag\":\"v1.2.3\",", 1);
    let output = verify(&duplicate);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("duplicate JSON key"));
    use base64::{engine::general_purpose::STANDARD, Engine};
    let mut receipt: serde_json::Value = serde_json::from_slice(&original).unwrap();
    receipt["manifestB64"] = STANDARD.encode(format!("{} ", stage.manifest)).into();
    fs::write(&receipt_path, receipt.to_string()).unwrap();
    let output = verify(&identity.to_string());
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("manifest does not match"));
    fs::write(&receipt_path, &original).unwrap();
    fs::write(stage.path.join("file"), "tampered").unwrap();
    assert!(!verify(&identity.to_string()).status.success());
    fs::write(stage.path.join("file"), "content\n").unwrap();
    fs::set_permissions(&receipt_path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!verify(&identity.to_string()).status.success());
    fs::remove_file(&receipt_path).unwrap();
    symlink("file", &receipt_path).unwrap();
    assert!(!verify(&identity.to_string()).status.success());
}

#[test]
fn worker_cannot_stage_or_reach_network() {
    let out = Command::new(env!("CARGO_BIN_EXE_agent-relay"))
        .args([
            "release",
            "stage",
            "--tag",
            "v1.2.3",
            "--installation",
            "/does-not-exist",
        ])
        .env("AGENT_RELAY_WORKER_TOKEN", "synthetic")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("only to the relay owner"));
}

#[test]
fn drain_rehearsal_is_owner_only_and_requires_a_stage() {
    let binary = env!("CARGO_BIN_EXE_agent-relay");
    for worker in [true, false] {
        let mut command = Command::new(binary);
        command
            .args([
                "release",
                "rehearse-drain",
                "--stage",
                "/missing",
                "--installation",
                "/missing",
            ])
            .env_remove("AGENT_RELAY_TEAM_TOKEN")
            .env_remove("AGENT_RELAY_PARENT_TASK_ID")
            .stdin(Stdio::null());
        if worker {
            command.env("AGENT_RELAY_WORKER_TOKEN", "synthetic");
        } else {
            command.env_remove("AGENT_RELAY_WORKER_TOKEN");
        }
        let output = command.output().unwrap();
        assert!(!output.status.success());
        if worker {
            assert!(String::from_utf8_lossy(&output.stderr).contains("owner"));
        }
    }
}

#[test]
fn activate_rejects_workers_and_invalid_transaction_without_state_changes() {
    let base = std::env::temp_dir().join(format!("relay-activate-denied-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&base).unwrap();
    let run = |id: &str, worker: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-relay"));
        cmd.args([
            "release",
            "activate",
            "--transaction-id",
            id,
            "--installation",
        ])
        .arg(&base)
        .env("XDG_STATE_HOME", &base)
        .env_remove("AGENT_RELAY_TEAM_TOKEN")
        .env_remove("AGENT_RELAY_WORKER_TOKEN")
        .env_remove("AGENT_RELAY_PARENT_TASK_ID");
        if worker {
            cmd.env("AGENT_RELAY_WORKER_TOKEN", "synthetic");
        }
        cmd.output().unwrap()
    };
    let denied = run("test", true);
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("owner"));
    let invalid = run("../invalid", false);
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("invalid transaction"));
    assert_eq!(fs::read_dir(&base).unwrap().count(), 0);
    fs::remove_dir_all(base).unwrap();
}
