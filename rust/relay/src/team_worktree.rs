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
