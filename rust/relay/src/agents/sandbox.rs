//! The macOS sandbox of a `readOnly` profile with `"sandbox": true`. The README says under
//! "What the sandbox blocks, and what it does not" what it blocks and why.
use serde_json::Value;
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::Read,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::PermissionsExt,
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use crate::tasks::engine::realpath;

#[cfg(not(test))]
fn exec() -> &'static str {
    "/usr/bin/sandbox-exec"
}
#[cfg(test)]
thread_local!(pub(crate) static EXEC: std::cell::Cell<&'static str> = const { std::cell::Cell::new("/usr/bin/sandbox-exec") });
#[cfg(test)]
fn exec() -> &'static str {
    EXEC.get()
}

const GIT_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn available() -> bool {
    let Ok(path) = std::ffi::CString::new(exec()) else {
        return false;
    };
    // SAFETY: `path` is a NUL-terminated string that outlives the call.
    cfg!(target_os = "macos") && unsafe { libc::access(path.as_ptr(), libc::X_OK) } == 0
}

pub(crate) fn owner_token_in_environment() -> bool {
    ["AGENT_RELAY_TOKEN", "A2A_RELAY_TOKEN"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|v| !v.to_string_lossy().trim().is_empty()))
}

fn looks_like_git_dir(path: &Path) -> bool {
    let head = path.join("HEAD");
    (head.is_file() || head.is_symlink())
        && path.join("objects").is_dir()
        && path.join("refs").is_dir()
}

/// The nearest sign of a repository at or above `directory`.
pub(crate) fn git_entry(directory: &Path) -> Option<PathBuf> {
    directory.ancestors().find_map(|candidate| {
        let dot = candidate.join(".git");
        if dot.symlink_metadata().is_ok() {
            return Some(dot);
        }
        looks_like_git_dir(candidate).then(|| candidate.to_owned())
    })
}

fn trusted_git() -> Result<PathBuf, String> {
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

/// What `git rev-parse arg` prints for `cwd`, as an absolute directory. It runs outside the
/// sandbox, so it is a trusted git with none of the relay's environment but HOME.
pub(crate) fn git_path(cwd: &Path, arg: &str, deadline: Instant) -> Result<PathBuf, String> {
    let timeout = GIT_TIMEOUT.min(deadline.saturating_duration_since(Instant::now()));
    if timeout.is_zero() {
        return Err("the task's time ran out first".into());
    }
    let git = trusted_git().map_err(|e| {
        format!("the relay has no trusted git (it never searches PATH): {e}; set AGENT_RELAY_GIT to an absolute path in the relay's environment")
    })?;
    let mut cmd = Command::new(git);
    cmd.arg("-C")
        .arg(cwd)
        .args(["rev-parse", arg])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(home) = std::env::var_os("HOME") {
        cmd.env("HOME", home);
    }
    let could_not = |e: std::io::Error| format!("git rev-parse {arg} could not run: {e}");
    let mut child = cmd.spawn().map_err(could_not)?;
    // rev-parse prints a path or a short message, which fit a pipe's buffer.
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(could_not)? {
            break status;
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "git rev-parse {arg} took longer than {:.1} s",
                timeout.as_secs_f64()
            ));
        }
        thread::sleep(Duration::from_millis(5));
    };
    let mut printed = written_so_far(child.stdout.take()).map_err(could_not)?;
    let said = written_so_far(child.stderr.take()).map_err(could_not)?;
    if !status.success() {
        let said: String = String::from_utf8_lossy(&said)
            .trim()
            .chars()
            .take(200)
            .collect();
        let said = if said.is_empty() {
            "no message".into()
        } else {
            said
        };
        let code = status.code().unwrap_or(-1);
        return Err(format!("git rev-parse {arg} exited {code}: {said}"));
    }
    if printed.last() == Some(&b'\n') {
        printed.pop();
    }
    let path = cwd.join(OsStr::from_bytes(&printed));
    if printed.is_empty() || !path.is_dir() {
        return Err(format!(
            "git rev-parse {arg} printed {path:?}, which is not a directory"
        ));
    }
    Ok(path)
}

fn written_so_far(pipe: Option<impl Read + AsRawFd>) -> std::io::Result<Vec<u8>> {
    let mut written = Vec::new();
    if let Some(mut pipe) = pipe {
        if unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        match pipe.read_to_end(&mut written) {
            Err(e) if e.kind() != std::io::ErrorKind::WouldBlock => return Err(e),
            _ => {}
        }
    }
    Ok(written)
}

/// The real git directory and shared git directory of the repository around `cwd`, or nothing
/// outside any repository. Inside one, git must answer.
fn git_metadata(cwd: &Path, deadline: Instant) -> Result<Vec<PathBuf>, String> {
    let Some(entry) = git_entry(cwd) else {
        return Ok(Vec::new());
    };
    ["--absolute-git-dir", "--git-common-dir"]
        .iter()
        .map(|arg| git_path(cwd, arg, deadline))
        .map(|path| {
            path.map(|p| real(p.as_os_str()))
                .map_err(|e| format!("{e} (git metadata was expected at {})", entry.display()))
        })
        .collect()
}

fn real(path: &OsStr) -> PathBuf {
    realpath(Path::new(path))
}

fn unique(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen = Vec::new();
    for path in paths {
        if !seen.contains(&path) {
            seen.push(path);
        }
    }
    seen
}

/// Every directory above `path`, up to but not including "/".
fn above(path: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    path.ancestors()
        .skip(1)
        .filter(|p| p.parent().is_some())
        .map(Path::to_owned)
}

/// What goes between `sandbox-exec` and the command. Paths and the port are -D parameters,
/// never profile text.
fn arguments(
    cwd: &str,
    roots: &[&str],
    token: &Path,
    port: &str,
    team_channel: bool,
    deadline: Instant,
) -> Result<Vec<OsString>, String> {
    let cwd = real(cwd.as_ref());
    let trees = std::iter::once(cwd.clone())
        .chain(roots.iter().map(|root| real(root.as_ref())))
        .chain(git_metadata(&cwd, deadline)?);
    let protected = unique(trees);
    let token = realpath(token);
    let parents = unique(
        std::iter::once(&token)
            .chain(&protected)
            .flat_map(|path| above(path)),
    );
    let mut params: Vec<(String, OsString)> = vec![
        ("TOKEN".into(), token.clone().into()),
        ("RELAY_PORT".into(), port.into()),
    ];
    let mut trees = Vec::new();
    for (index, path) in protected.iter().enumerate() {
        params.push((format!("P{index}"), path.into()));
        trees.push(format!("(subpath (param \"P{index}\"))"));
    }
    for (index, path) in parents.iter().enumerate() {
        params.push((format!("A{index}"), path.into()));
    }
    let mut profile = format!(
        "(version 1)(allow default)(deny file-write* {})(deny file-read* file-write* (literal (param \"TOKEN\")))",
        trees.join(" ")
    );
    if !team_channel {
        profile.push_str(
            "(deny network-outbound (remote tcp (string-append \"*:\" (param \"RELAY_PORT\"))))",
        );
    }
    if !parents.is_empty() {
        // a filter-less deny would block every unlink and rename
        let literals: Vec<String> = (0..parents.len())
            .map(|index| format!("(literal (param \"A{index}\"))"))
            .collect();
        profile.push_str(&format!("(deny file-write-unlink {})", literals.join(" ")));
    }
    let mut out = Vec::new();
    for (name, value) in params {
        let mut define = format!("{name}=").into_bytes();
        define.extend(value.into_vec());
        out.extend(["-D".into(), OsString::from_vec(define)]);
    }
    out.extend(["-p".into(), profile.into()]);
    Ok(out)
}

/// `command` run under the sandbox. An error means nothing may run. The caller sets the
/// environment, directory and pipes on the result.
pub(crate) fn wrap(
    command: &Command,
    agent: &Value,
    task: &Value,
    team_token: &str,
    deadline: Instant,
) -> Result<Command, String> {
    let cwd = task["cwd"]
        .as_str()
        .or_else(|| agent["cwd"].as_str())
        .filter(|c| !c.is_empty())
        .ok_or("Read-only execution is unsupported")?;
    let roots: Vec<&str> = agent["allowedRoots"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let token = crate::client::token_path().ok_or("relay token unavailable")?;
    let port = crate::client::relay_port();
    let team_channel = task["teamId"].is_string()
        && !team_token.is_empty()
        && agent["communication"] != "none"
        && !owner_token_in_environment();
    let arguments = arguments(cwd, &roots, &token, &port, team_channel, deadline)
        .map_err(|e| {
            format!("read_only_git_unknown: cannot protect the git metadata of {cwd}, so the task did not start: {e}. Fix git for this directory (the relay ignores the global git configuration, so safe.directory there does not apply), or submit without readOnly")
        })?;
    let mut wrapped = Command::new(exec());
    wrapped
        .args(arguments)
        .arg(command.get_program())
        .args(command.get_args());
    Ok(wrapped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scratch() -> PathBuf {
        let base = crate::testing::temp_dir().join(format!("sandbox-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&base).unwrap();
        std::fs::canonicalize(base).unwrap()
    }

    /// Every shape of repository, and names a profile must not read as its own text.
    const FIXTURE: &str = r#"
        mkdir -p home outside/sub "$1"
        git init -q main && git -C main commit -qm c --allow-empty
        git -C main worktree add -q ../linked
        git -C main -c protocol.file.allow=always submodule add -q ../main module
        git init -q --separate-git-dir apart.git separate
        git init -q --bare mirror.git
        git init -q "$1" && mkdir main/deep
        ln -s linked alias && ln -s nowhere dangling"#;

    #[test]
    fn protects_the_tree_its_git_metadata_and_the_folders_above_them() {
        let base = scratch();
        let odd = r#"o dd "q" \b"#;
        let fixture = Command::new("/bin/sh")
            .args(["-ec", FIXTURE, "sh", odd])
            .current_dir(&base)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &base)
            .envs([("GIT_AUTHOR_NAME", "t"), ("GIT_AUTHOR_EMAIL", "t@t")])
            .envs([("GIT_COMMITTER_NAME", "t"), ("GIT_COMMITTER_EMAIL", "t@t")])
            .output()
            .unwrap();
        assert!(fixture.status.success(), "{fixture:?}");
        let at = |name: &str| base.join(name).to_str().unwrap().to_owned();
        let token = base.join("home/conf/token");
        let odd_git = format!("{odd}/.git");
        let worktree = ["main/.git/worktrees/linked", "main/.git"];
        let linked = ["main/.git/worktrees", "main/.git", "main"];
        let roots = [odd, "dangling", "alias/../missing", "main"];
        let none: &[&str] = &[];
        let cases: [(&str, &[&str], bool, Vec<&str>, &[&str]); 10] = [
            (
                "outside/sub",
                none,
                false,
                vec!["outside/sub"],
                &["outside"],
            ),
            (
                "main",
                none,
                false,
                vec!["main", "main/.git"],
                &["main"],
            ),
            (
                "main/deep",
                none,
                false,
                vec!["main/deep", "main/.git"],
                &["main"],
            ),
            (
                "linked",
                none,
                false,
                vec!["linked", worktree[0], worktree[1]],
                &linked,
            ),
            (
                "separate",
                none,
                false,
                vec!["separate", "apart.git"],
                none,
            ),
            (
                "main/module",
                none,
                false,
                vec!["main/module", "main/.git/modules/module"],
                &["main", "main/.git/modules", "main/.git"],
            ),
            (
                "mirror.git/hooks",
                none,
                false,
                vec!["mirror.git/hooks", "mirror.git"],
                &["mirror.git"],
            ),
            (
                "alias",
                none,
                false,
                vec!["linked", worktree[0], worktree[1]],
                &linked,
            ),
            (odd, none, false, vec![odd, &odd_git], &[odd]),
            (
                "linked",
                &roots,
                true,
                vec![
                    "linked",
                    odd,
                    "nowhere",
                    "missing",
                    "main",
                    worktree[0],
                    worktree[1],
                ],
                &linked,
            ),
        ];
        for (cwd, roots, team, protected, parents) in cases {
            let roots: Vec<String> = roots.iter().map(|root| at(root)).collect();
            let roots: Vec<&str> = roots.iter().map(String::as_str).collect();
            let deadline = Instant::now() + Duration::from_secs(30);
            let actual =
                arguments(&at(cwd), &roots, &token, "4545", team, deadline).unwrap();
            let actual: Vec<&str> = actual.iter().map(|a| a.to_str().unwrap()).collect();

            let owned = |path: &Path| path.to_str().unwrap().to_owned();
            let protected: Vec<String> = protected.iter().map(|path| at(path)).collect();
            let mut kept: Vec<String> = token
                .ancestors()
                .skip(1)
                .filter(|path| *path != Path::new("/"))
                .map(owned)
                .collect();
            kept.extend(parents.iter().map(|path| at(path)));
            let mut expected = vec![
                "-D".into(),
                format!("TOKEN={}", owned(&token)),
                "-D".into(),
                "RELAY_PORT=4545".into(),
            ];
            for (name, paths) in [("P", &protected), ("A", &kept)] {
                for (number, path) in paths.iter().enumerate() {
                    expected.extend(["-D".to_owned(), format!("{name}{number}={path}")]);
                }
            }
            let each = |paths: &[String], rule: &dyn Fn(usize) -> String| {
                (0..paths.len()).map(rule).collect::<String>()
            };
            expected.extend([
                "-p".to_owned(),
                format!(
                    "(version 1)(allow default)(deny file-write*{})(deny file-read* file-write* (literal (param \"TOKEN\"))){}(deny file-write-unlink{})",
                    each(&protected, &|n| format!(" (subpath (param \"P{n}\"))")),
                    if team { "" } else { "(deny network-outbound (remote tcp (string-append \"*:\" (param \"RELAY_PORT\"))))" },
                    each(&kept, &|n| format!(" (literal (param \"A{n}\"))")),
                ),
            ]);
            assert_eq!(actual, expected, "{cwd}");
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_repository_git_cannot_describe_runs_nothing() {
        let base = scratch();
        std::fs::create_dir(base.join(".git")).unwrap();
        let task = json!({"cwd": base.to_str().unwrap()});
        let soon = Instant::now() + Duration::from_secs(30);
        for (deadline, why) in [(soon, "exited 128"), (Instant::now(), "time ran out")] {
            let command = Command::new("/usr/bin/true");
            let error = wrap(&command, &json!({}), &task, "", deadline).unwrap_err();
            assert!(
                error.starts_with("read_only_git_unknown: cannot protect the git metadata of "),
                "{error}"
            );
            assert!(
                error.contains(why) && error.contains("git metadata was expected at"),
                "{error}"
            );
        }
        std::fs::remove_dir_all(base).unwrap();
    }
}
