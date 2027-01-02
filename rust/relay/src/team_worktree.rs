use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
struct Lock(std::fs::File);
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
fn lock(state: &Path) -> Result<Lock, (u16, Value)> {
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(state.join(".team-worktrees.lock"))
        .map_err(error)?;
    if !file.metadata().map_err(error)?.is_file() {
        return Err(error("invalid worktree lock"));
    }
    let start = Instant::now();
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Lock(file));
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EWOULDBLOCK) && err.raw_os_error() != Some(libc::EINTR)
        {
            return Err(error(err));
        }
        if start.elapsed() >= Duration::from_secs(20) {
            return Err(error("timed out waiting for team worktree lock"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn error(message: impl ToString) -> (u16, Value) {
    (
        400,
        json!({"error":"worktree_error", "message":message.to_string()}),
    )
}
fn digest(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))[..20].to_owned()
}
fn git(cwd: &Path, hooks: &Path, args: &[&str]) -> Result<(i32, String), (u16, Value)> {
    let executable = ["/usr/bin/git", "/bin/git"]
        .iter()
        .find(|p| Path::new(p).is_file())
        .ok_or_else(|| error("trusted git unavailable"))?;
    let mut child = Command::new(executable)
        .current_dir(cwd)
        .process_group(0)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/nonexistent")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["-c", &format!("core.hooksPath={}", hooks.display())])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(error)?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| error("missing git output"))?;
    let reader = std::thread::spawn(move || {
        let mut output = Vec::new();
        let mut buffer = [0u8; 8192];
        while let Ok(n) = stdout.read(&mut buffer) {
            if n == 0 {
                break;
            }
            if output.len() < 65536 {
                output.extend_from_slice(&buffer[..n.min(65536 - output.len())]);
            }
        }
        output
    });
    let start = Instant::now();
    loop {
        if child.try_wait().map_err(error)?.is_some() {
            break;
        }
        if start.elapsed() > Duration::from_secs(20) {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.wait();
            return Err(error("git operation timed out"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let status = child.wait().map_err(error)?;
    let output = reader
        .join()
        .map_err(|_| error("git output reader failed"))?;
    Ok((
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output).trim().to_owned(),
    ))
}
fn checked(cwd: &Path, hooks: &Path, args: &[&str]) -> Result<String, (u16, Value)> {
    let (code, out) = git(cwd, hooks, args)?;
    if code != 0 {
        return Err(error("git worktree operation failed"));
    }
    Ok(out)
}
fn real_dir(path: &Path) -> Result<(), (u16, Value)> {
    if path
        .symlink_metadata()
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err(error("symlink in worktree state"));
    }
    fs::create_dir_all(path).map_err(error)?;
    if !path.is_dir() {
        return Err(error("invalid worktree directory"));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(error)
}

#[allow(clippy::too_many_arguments)]
pub fn provision(
    state: &Path,
    run: &str,
    participant: &str,
    agent: &Value,
    source: &str,
    base: &str,
    revision: i64,
    require_clean: bool,
) -> Result<(PathBuf, String), (u16, Value)> {
    if run.is_empty()
        || participant.is_empty()
        || revision < 1
        || ![40, 64].contains(&base.len())
        || !base.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(error("invalid worktree identity or base commit"));
    }
    let input = Path::new(source);
    if !input.is_absolute() {
        return Err(error("source must be absolute"));
    }
    let source = fs::canonicalize(input).map_err(error)?;
    let mut roots: Vec<&str> = agent
        .get("allowedRoots")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if let Some(cwd) = agent.get("cwd").and_then(Value::as_str) {
        roots.push(cwd);
    }
    if !roots.iter().any(|r| {
        fs::canonicalize(r)
            .map(|p| source.starts_with(p))
            .unwrap_or(false)
    }) {
        return Err((
            403,
            json!({"error":"source_repo_not_allowed", "message":"source is outside agent allowed roots"}),
        ));
    }
    real_dir(state)?;
    let state = fs::canonicalize(state).map_err(error)?;
    if state.starts_with(&source) {
        return Err(error("state must be outside source checkout"));
    }
    let trees = state.join("worktrees");
    let hooks = state.join(".team-empty-hooks");
    real_dir(&trees)?;
    real_dir(&hooks)?;
    if fs::read_dir(&hooks).map_err(error)?.next().is_some() {
        return Err(error("hook suppression directory is not empty"));
    }
    let top = checked(&source, &hooks, &["rev-parse", "--show-toplevel"])?;
    if fs::canonicalize(top).map_err(error)? != source {
        return Err(error("source must be checkout root"));
    }
    let common = checked(&source, &hooks, &["rev-parse", "--git-common-dir"])?;
    let common = fs::canonicalize(source.join(common)).map_err(error)?;
    let resolved = checked(
        &source,
        &hooks,
        &["rev-parse", "--verify", &format!("{}^{{commit}}", base)],
    )?;
    if !resolved.eq_ignore_ascii_case(base) {
        return Err(error("base must identify a commit"));
    }
    let _lock = lock(&state)?;
    let suffix = if revision == 1 {
        String::new()
    } else {
        format!("-r{}", revision)
    };
    let parent = trees.join(digest(run));
    real_dir(&parent)?;
    let target = parent.join(format!("{}{}", digest(participant), suffix));
    let branch = format!(
        "relay/team/{}/{}{}",
        digest(run),
        digest(participant),
        suffix
    );
    if target.symlink_metadata().is_err() {
        let (rc, _) = git(
            &source,
            &hooks,
            &[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{}", branch),
            ],
        )?;
        if rc == 0 {
            return Err(error("branch already exists without owned worktree"));
        }
        if rc != 1 {
            return Err(error("cannot inspect branch"));
        }
        checked(
            &source,
            &hooks,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                &branch,
                target.to_str().ok_or_else(|| error("invalid path"))?,
                base,
            ],
        )?;
    }
    if target
        .symlink_metadata()
        .map_err(error)?
        .file_type()
        .is_symlink()
        || !target.is_dir()
    {
        return Err(error("invalid owned worktree"));
    }
    if target.join(".git").symlink_metadata().is_err() {
        return Err(error("owned worktree has no .git entry"));
    }
    let top = checked(&target, &hooks, &["rev-parse", "--show-toplevel"])?;
    let other = checked(&target, &hooks, &["rev-parse", "--git-common-dir"])?;
    let current = checked(
        &target,
        &hooks,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
    )?;
    if fs::canonicalize(top).map_err(error)? != fs::canonicalize(&target).map_err(error)?
        || fs::canonicalize(target.join(other)).map_err(error)? != common
        || current != branch
        || git(
            &target,
            &hooks,
            &["merge-base", "--is-ancestor", base, "HEAD"],
        )?
        .0 != 0
    {
        return Err(error("existing worktree mismatch"));
    }
    if require_clean
        && (checked(&target, &hooks, &["rev-parse", "HEAD"])?.trim() != base
            || !checked(
                &target,
                &hooks,
                &[
                    "status",
                    "--porcelain",
                    "--untracked-files=all",
                    "--ignored",
                ],
            )?
            .is_empty())
    {
        return Err(error(
            "unrecorded resume worktree is not clean at the checkpoint",
        ));
    }
    Ok((target, branch))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        root: PathBuf,
        source: PathBuf,
        state: PathBuf,
        base: String,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    impl Fixture {
        fn new() -> Self {
            let root = crate::testing::temp_dir().join(format!("worktree-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&root).unwrap();
            let root = fs::canonicalize(root).unwrap();
            let (source, state) = (root.join("source"), root.join("state"));
            let mut fixture = Self { root, source, state, base: String::new() };
            fs::create_dir_all(fixture.source.join("folder")).unwrap();
            fs::create_dir(&fixture.state).unwrap();
            fixture.git(&fixture.source, &["init", "-q"]);
            fs::write(fixture.source.join("folder/file"), "original").unwrap();
            fixture.git(&fixture.source, &["add", "."]);
            fixture.git(&fixture.source, &["commit", "-qm", "first"]);
            fixture.base = fixture.git(&fixture.source, &["rev-parse", "HEAD"]);
            fixture
        }

        fn git(&self, folder: &Path, args: &[&str]) -> String {
            let done = Command::new("/usr/bin/git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .current_dir(folder)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(done.status.success(), "{args:?}: {done:?}");
            String::from_utf8(done.stdout).unwrap().trim().to_owned()
        }

        fn provision(&self, participant: &str) -> Result<(PathBuf, String), (u16, Value)> {
            self.provision_from(&self.source, &self.base, participant, 1, false)
        }

        fn provision_from(
            &self,
            source: &Path,
            base: &str,
            participant: &str,
            revision: i64,
            require_clean: bool,
        ) -> Result<(PathBuf, String), (u16, Value)> {
            let agent = json!({"cwd": self.source, "allowedRoots": [self.root.join("plain")]});
            let source = source.to_str().unwrap();
            provision(&self.state, "run", participant, &agent, source, base, revision, require_clean)
        }

        fn owned(&self, participant: &str) -> (PathBuf, String) {
            let (run, participant) = (digest("run"), digest(participant));
            (
                self.state.join("worktrees").join(&run).join(&participant),
                format!("relay/team/{run}/{participant}"),
            )
        }

    }

    #[test]
    fn two_editors_get_their_own_branch_and_keep_their_work_and_no_hook_runs() {
        let fixture = Fixture::new();
        let (hook, ran) = (fixture.source.join(".git/hooks/post-checkout"), fixture.root.join("hook ran"));
        fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        let first = fixture.provision("one").unwrap();
        let second = fixture.provision("two").unwrap();
        assert_eq!((&first, &second), (&fixture.owned("one"), &fixture.owned("two")));
        fs::write(first.0.join("folder/file"), "edited").unwrap();
        assert_eq!(fixture.provision("one").unwrap(), first);
        assert_eq!(fs::read_to_string(first.0.join("folder/file")).unwrap(), "edited");
        assert_eq!(fs::read_to_string(second.0.join("folder/file")).unwrap(), "original");
        let next = fixture.provision_from(&fixture.source, &fixture.base, "one", 2, true).unwrap();
        assert_eq!(next.1, format!("{}-r2", first.1));
        assert!(!ran.exists());
        fixture.git(&fixture.source, &["worktree", "add", "-q", fixture.root.join("plain").to_str().unwrap()]);
        assert!(ran.exists());
    }

    #[test]
    fn a_worktree_that_relay_cannot_trust_is_refused_and_nothing_is_lost() {
        type Case = (&'static str, fn(&Fixture) -> Result<(PathBuf, String), (u16, Value)>);
        let cases: [Case; 21] = [
            ("invalid worktree identity", |f| f.provision("")),
            ("invalid worktree identity", |f| f.provision_from(&f.source, "HEAD", "one", 1, false)),
            ("invalid worktree identity", |f| f.provision_from(&f.source, &f.base, "one", 0, false)),
            ("source must be absolute", |f| f.provision_from(Path::new("source"), &f.base, "one", 1, false)),
            ("source is outside agent allowed roots", |f| {
                f.provision_from(&f.root, &f.base, "one", 1, false)
            }),
            ("source must be checkout root", |f| {
                f.provision_from(&f.source.join("folder"), &f.base, "one", 1, false)
            }),
            ("git worktree operation failed", |f| {
                fs::create_dir(f.root.join("plain")).unwrap();
                f.provision_from(&f.root.join("plain"), &f.base, "one", 1, false)
            }),
            ("git worktree operation failed", |f| f.provision_from(&f.source, &"f".repeat(40), "one", 1, false)),
            ("base must identify a commit", |f| {
                f.git(&f.source, &["tag", "-am", "annotated", "release"]);
                let tag = f.git(&f.source, &["rev-parse", "release"]);
                f.provision_from(&f.source, &tag, "one", 1, false)
            }),
            ("state must be outside source checkout", |f| {
                let (agent, source) = (json!({"cwd": f.source}), f.source.to_str().unwrap());
                provision(&f.source.join("state"), "run", "one", &agent, source, &f.base, 1, false)
            }),
            ("symlink in worktree state", |f| {
                std::os::unix::fs::symlink(&f.source, f.state.join("worktrees")).unwrap();
                f.provision("one")
            }),
            ("hook suppression directory is not empty", |f| {
                fs::create_dir(f.state.join(".team-empty-hooks")).unwrap();
                fs::write(f.state.join(".team-empty-hooks/post-checkout"), "").unwrap();
                f.provision("one")
            }),
            ("branch already exists without owned worktree", |f| {
                fs::remove_dir_all(f.provision("one").unwrap().0).unwrap();
                f.provision("one")
            }),
            ("invalid owned worktree", |f| {
                let target = f.owned("one").0;
                fs::create_dir_all(target.parent().unwrap()).unwrap();
                std::os::unix::fs::symlink(&f.source, target).unwrap();
                f.provision("one")
            }),
            ("owned worktree has no .git entry", |f| {
                let target = f.owned("one").0;
                fs::create_dir_all(&target).unwrap();
                fs::write(target.join("notes"), "kept").unwrap();
                f.provision("one")
            }),
            ("existing worktree mismatch", |f| {
                f.git(&f.provision("one").unwrap().0, &["switch", "-qc", "other"]);
                f.provision("one")
            }),
            ("existing worktree mismatch", |f| {
                let (target, branch) = f.owned("one");
                f.git(&f.source, &["clone", "-q", ".", target.to_str().unwrap()]);
                f.git(&target, &["switch", "-qc", &branch]);
                f.provision("one")
            }),
            ("existing worktree mismatch", |f| {
                f.git(&f.source, &["commit", "-qm", "second", "--allow-empty"]);
                let second = f.git(&f.source, &["rev-parse", "HEAD"]);
                let target = f.provision_from(&f.source, &second, "one", 1, false).unwrap().0;
                f.git(&target, &["reset", "-q", "--hard", &f.base]);
                f.provision_from(&f.source, &second, "one", 1, false)
            }),
            ("existing worktree mismatch", |f| {
                let ((target, branch), trees) = (f.owned("one"), f.state.join("worktrees"));
                f.git(&f.source, &["worktree", "add", "-qb", &branch, trees.to_str().unwrap()]);
                fs::create_dir_all(target.join(".git")).unwrap();
                f.provision("one")
            }),
            ("git worktree operation failed", |f| {
                f.git(&f.provision("one").unwrap().0, &["switch", "-q", "--detach"]);
                f.provision("one")
            }),
            ("unrecorded resume worktree is not clean", |f| {
                fs::write(f.provision("one").unwrap().0.join("notes"), "kept").unwrap();
                f.provision_from(&f.source, &f.base, "one", 1, true)
            }),
        ];
        for (reason, case) in cases {
            let fixture = Fixture::new();
            let (status, refusal) = case(&fixture).unwrap_err();
            let message = refusal["message"].as_str().unwrap();
            assert!(message.starts_with(reason), "{reason}: {message}");
            assert_eq!(status, if refusal["error"] == "source_repo_not_allowed" { 403 } else { 400 });
            assert_eq!(fixture.git(&fixture.source, &["status", "--porcelain", "--", "folder"]), "");
            let notes = fixture.owned("one").0.join("notes");
            assert_eq!(notes.exists(), reason.contains("not clean") || reason.contains("no .git"));
        }
    }
}
