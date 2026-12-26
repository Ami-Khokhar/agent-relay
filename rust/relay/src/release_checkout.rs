use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

const ORIGIN: &str = "https://github.com/Ami-Khokhar/agent-relay";

pub(crate) fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    run_git(root, args, "")
}
pub(crate) fn network_git(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    run_git(root, args, "https")
}
pub(crate) fn fetch_local(root: &Path, stage: &Path, commit: &str) -> Result<(), String> {
    if !stage.is_absolute()
        || commit.len() != 40
        || !commit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("local fetch requires an absolute stage and exact commit".into());
    }
    let stage = stage.to_str().ok_or("stage path is not UTF-8")?;
    run_git(
        root,
        &["fetch", "--no-recurse-submodules", stage, commit],
        "file",
    )?;
    Ok(())
}
fn run_git(root: &Path, args: &[&str], protocol: &str) -> Result<Vec<u8>, String> {
    let executable = git_path()?;
    let mut child = Command::new(executable)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", protocol)
        .args([
            "--no-optional-locks",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.eol=lf",
            "-c",
            "http.followRedirects=false",
        ])
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run trusted git: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("missing git stdout")?;
    let mut stderr = child.stderr.take().ok_or("missing git stderr")?;
    let out_thread = std::thread::spawn(move || {
        let mut b = Vec::new();
        stdout.read_to_end(&mut b).map(|_| b)
    });
    let err_thread = std::thread::spawn(move || {
        let mut b = Vec::new();
        stderr.read_to_end(&mut b).map(|_| b)
    });
    if protocol == "https" || protocol == "file" {
        let start = std::time::Instant::now();
        loop {
            if child.try_wait().map_err(|e| e.to_string())?.is_some() {
                break;
            }
            if start.elapsed() >= std::time::Duration::from_secs(60) {
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.wait();
                let _ = out_thread.join();
                let _ = err_thread.join();
                return Err("git transfer timed out".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let stdout = out_thread
        .join()
        .map_err(|_| "git stdout reader failed")?
        .map_err(|e| e.to_string())?;
    let stderr = err_thread
        .join()
        .map_err(|_| "git stderr reader failed")?
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!(
            "git {} failed: {}",
            args[0],
            String::from_utf8_lossy(&stderr).trim()
        ));
    }
    Ok(stdout)
}

pub(crate) fn git_path() -> Result<PathBuf, String> {
    let executable = match std::env::var_os("AGENT_RELAY_GIT") {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => ["/usr/bin/git", "/bin/git"]
            .iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
            .ok_or("no trusted git executable found")?,
    };
    let meta = fs::metadata(&executable).map_err(|e| format!("invalid trusted git: {e}"))?;
    if !executable.is_absolute() || !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
        return Err("git must be an absolute path to an executable file".into());
    }
    Ok(executable)
}

pub(crate) fn text(bytes: Vec<u8>) -> Result<String, String> {
    String::from_utf8(bytes).map_err(|_| "git output is not UTF-8".into())
}

pub fn inspect(path: &Path) -> Result<Value, String> {
    let root = private_dir(path)?;
    let system = [
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/etc",
        "/opt",
        "/var",
        "/boot",
        "/System",
        "/Library",
        "/private",
        "/Applications",
    ];
    if root == Path::new("/") || system.iter().any(|p| root.starts_with(p)) {
        return Err("checkout is under a system prefix".into());
    }
    if root.components().any(|p| {
        ["site-packages", "dist-packages", "egg-info"]
            .contains(&p.as_os_str().to_string_lossy().to_lowercase().as_str())
    }) {
        return Err("checkout is in a package-managed location".into());
    }
    let dotgit =
        fs::symlink_metadata(root.join(".git")).map_err(|_| "checkout has no .git directory")?;
    if !dotgit.is_dir() || dotgit.file_type().is_symlink() {
        return Err(".git must be a directory, not a linked worktree".into());
    }
    let origins = config_guard(&root)?;
    if origins.is_empty() {
        return Err(format!("checkout has no origin remote; expected {ORIGIN}"));
    }
    if origins
        .iter()
        .any(|v| v != ORIGIN && *v != format!("{ORIGIN}.git"))
    {
        return Err("origin is not the canonical source remote".into());
    }
    if text(git(&root, &["rev-parse", "--is-bare-repository"])?)?.trim() != "false" {
        return Err("bare repository refused".into());
    }
    let head = text(git(&root, &["rev-parse", "--verify", "HEAD^{commit}"])?)?
        .trim()
        .to_owned();
    if head.len() != 40
        || !head
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err("checkout HEAD is not a 40-character commit".into());
    }
    let worktrees = text(git(&root, &["worktree", "list", "--porcelain"])?)?;
    if worktrees
        .lines()
        .next()
        .and_then(|s| s.strip_prefix("worktree "))
        != root.to_str()
    {
        return Err("checkout is not the main worktree".into());
    }
    for record in git(&root, &["ls-files", "-s", "-z"])?
        .split(|b| *b == 0)
        .filter(|r| !r.is_empty())
    {
        let tab = record
            .iter()
            .position(|b| *b == b'\t')
            .ok_or("invalid index entry")?;
        let (header, path) = (&record[..tab], &record[tab + 1..]);
        let mode = header.split(|b| *b == b' ').next().unwrap_or_default();
        if mode != b"100644" && mode != b"100755" {
            return Err(format!(
                "repository tracks unsafe mode {} at {}",
                String::from_utf8_lossy(mode),
                String::from_utf8_lossy(path)
            ));
        }
        if path.starts_with(b"/")
            || path.starts_with(b"~")
            || path.split(|b| *b == b'/').any(|p| p == b"..")
        {
            return Err("tracked path is not a plain repository path".into());
        }
    }
    if !git(&root, &["status", "--porcelain", "--untracked-files=all"])?.is_empty() {
        return Err("checkout has uncommitted or untracked content".into());
    }
    Ok(
        json!({"root": root.to_str().ok_or("checkout path is not UTF-8")?, "commit": head, "origin": ORIGIN}),
    )
}

pub(crate) fn config_guard(root: &Path) -> Result<Vec<String>, String> {
    let config_meta = fs::symlink_metadata(root.join(".git/config"))
        .map_err(|_| "checkout has no local git config")?;
    if !config_meta.is_file() {
        return Err("git config must be a regular file".into());
    }
    let config = git(root, &["config", "--local", "--list", "-z"])?;
    let mut origins = Vec::new();
    for record in config.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let line = std::str::from_utf8(record).map_err(|_| "invalid repository config encoding")?;
        let (key, value) = line.split_once('\n').unwrap_or((line, ""));
        let key = key.to_lowercase();
        if ["filter", "include", "includeif", "submodule", "url"]
            .contains(&key.split('.').next().unwrap_or(""))
            || key == "core.hookspath"
            || key == "core.worktree"
            || key == "extensions.worktreeconfig"
        {
            return Err(format!(
                "repository configuration defines {key}; refusing unsafe git configuration"
            ));
        }
        if key == "remote.origin.url" {
            origins.push(value.to_owned());
        }
    }
    Ok(origins)
}

pub(crate) fn private_dir(path: &Path) -> Result<PathBuf, String> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(path)
    };
    // Check the supplied path before canonicalization so symlinked ancestors are refused.
    let mut current = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::ParentDir => {
                current.pop();
            }
            Component::CurDir => {}
            _ => {
                current.push(part);
                if fs::symlink_metadata(&current)
                    .map_err(|e| format!("directory path inaccessible: {e}"))?
                    .file_type()
                    .is_symlink()
                {
                    return Err("directory path has a symlink component".into());
                }
            }
        }
    }
    let root =
        fs::canonicalize(&absolute).map_err(|e| format!("directory path inaccessible: {e}"))?;
    let meta = fs::symlink_metadata(&root).map_err(|e| e.to_string())?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
        return Err("directory must be user-owned without group or world write access".into());
    }
    Ok(root)
}
