use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
        process::CommandExt,
    },
    path::{Component, Path},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

fn git(repo: &Path, args: &[&str], allow: &[i32]) -> Result<Output, String> {
    let mut cmd = Command::new("/usr/bin/git");
    cmd.arg("-C")
        .arg(repo)
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null());
    cmd.process_group(0);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("git history operation failed: {e}"))?;
    let mut stdout = child.stdout.take().unwrap();
    let out_thread = std::thread::spawn(move || {
        let mut data = Vec::new();
        let _ = stdout.read_to_end(&mut data);
        data
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < Duration::from_secs(15) => {
                std::thread::sleep(Duration::from_millis(25))
            }
            other => {
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.wait();
                let _ = out_thread.join();
                return Err(match other {
                    Err(e) => format!("git history operation failed: {e}"),
                    _ => "git history operation timed out".into(),
                });
            }
        }
    };
    let out = Output {
        status,
        stdout: out_thread.join().unwrap_or_default(),
        stderr: Vec::new(),
    };
    if !allow.contains(&out.status.code().unwrap_or(-1)) {
        return Err(format!(
            "git {} failed ({}): {}",
            args.first().unwrap_or(&"git"),
            out.status.code().unwrap_or(-1),
            "Git command failed"
        ));
    }
    Ok(out)
}
fn lines(out: Output) -> BTreeSet<String> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}
pub fn publish(
    repo: &Path,
    id: &str,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<serde_json::Value, String> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("invalid team run id".into());
    }
    if !repo.is_absolute() || repo.as_os_str().is_empty() {
        return Err("history_repo must be an absolute path".into());
    }
    if repo.is_symlink() {
        return Err("history_repo must not be a symlink".into());
    }
    let parent = repo.parent().ok_or("invalid history repository")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let lockpath = parent.join(format!(
        "{}.export-lock",
        repo.file_name()
            .ok_or("invalid history repository")?
            .to_string_lossy()
    ));
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lockpath)
        .map_err(|e| e.to_string())?;
    let start = Instant::now();
    loop {
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            break;
        }
        if start.elapsed() > Duration::from_secs(15) {
            return Err(format!(
                "timed out waiting for history export lock: {}",
                lockpath.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !repo.exists() {
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(repo).map_err(|e| e.to_string())?;
    }
    match fs::symlink_metadata(repo.join(".git")) {
        Ok(meta) if !meta.file_type().is_dir() => {
            return Err("history repository .git must be a directory".into())
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            git(repo, &["init", "--quiet"], &[0])?;
        }
        Err(e) => return Err(e.to_string()),
    }
    if !git(repo, &["remote"], &[0])?.stdout.is_empty() {
        return Err("history repository has configured remotes; refusing export".into());
    }
    fs::set_permissions(repo, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    let prefix = format!("runs/{id}/");
    for (path, data) in files {
        if !path.starts_with(&prefix)
            || Path::new(path)
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(format!(
                "history export path escapes the repository: {path}"
            ));
        }
        let mut dest = repo.to_path_buf();
        for part in Path::new(path).components() {
            dest.push(part);
            if dest.is_symlink() {
                return Err(format!("history export destination is a symlink: {path}"));
            }
        }
        let dir = dest.parent().unwrap();
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        if fs::read(&dest).ok().as_deref() == Some(data) {
            continue;
        }
        let temp = dir.join(format!(".history-{}", uuid::Uuid::new_v4()));
        let result = (|| {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)?;
            f.write_all(data)?;
            f.sync_all()?;
            fs::rename(&temp, &dest)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result.map_err(|e| e.to_string())?;
    }
    let paths: BTreeSet<String> = files.keys().cloned().collect();
    let head = git(repo, &["rev-parse", "--verify", "--quiet", "HEAD"], &[0, 1])?;
    let committed = if head.status.success() {
        lines(git(
            repo,
            &["ls-tree", "-r", "--name-only", "HEAD", "--", &prefix],
            &[0],
        )?)
    } else {
        BTreeSet::new()
    };
    let indexed = lines(git(repo, &["ls-files", "--", &prefix], &[0])?);
    let remove: BTreeSet<_> = committed
        .intersection(&indexed)
        .filter(|p| !paths.contains(*p))
        .cloned()
        .collect();
    let mut allowed = paths.clone();
    allowed.extend(committed.difference(&paths).cloned());
    let staged = git(repo, &["diff", "--cached", "--name-only", "-z"], &[0])?;
    let unexpected: Vec<_> = staged
        .stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .filter(|p| !allowed.contains(p))
        .collect();
    if !unexpected.is_empty() {
        return Err(format!(
            "history repository has staged files outside this export: {}",
            unexpected.join(", ")
        ));
    }
    if !paths.is_empty() {
        let mut args = vec!["add", "--"];
        args.extend(paths.iter().map(String::as_str));
        git(repo, &args, &[0])?;
    }
    if !remove.is_empty() {
        let mut args = vec!["rm", "--quiet", "--"];
        args.extend(remove.iter().map(String::as_str));
        git(repo, &args, &[0])?;
    }
    let changed = !git(repo, &["diff", "--cached", "--quiet"], &[0, 1])?
        .status
        .success();
    if changed {
        git(
            repo,
            &[
                "-c",
                "commit.gpgSign=false",
                "-c",
                "user.name=Agent Relay",
                "-c",
                "user.email=agent-relay@localhost",
                "commit",
                "--quiet",
                "-m",
                &format!("Export team run {id}"),
            ],
            &[0],
        )?;
    }
    let head = git(repo, &["rev-parse", "HEAD"], &[0])?;
    Ok(
        serde_json::json!({"commit":String::from_utf8_lossy(&head.stdout).trim(),"paths":paths,"changed":changed}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::symlink, path::PathBuf};

    struct Fixture(PathBuf);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Fixture {
        fn new() -> Self {
            let root = crate::testing::temp_dir().join(format!("history-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&root).unwrap();
            Self(fs::canonicalize(root).unwrap())
        }

        fn repo(&self) -> PathBuf {
            self.0.join("history")
        }

        fn publish(&self, text: &str) -> Result<serde_json::Value, String> {
            let files = BTreeMap::from([("runs/one/summary.md".to_owned(), text.as_bytes().to_vec())]);
            publish(&self.repo(), "one", &files)
        }

        fn git(&self, args: &[&str]) -> String {
            String::from_utf8(git(&self.repo(), args, &[0]).unwrap().stdout).unwrap()
        }
    }

    #[test]
    fn a_change_is_committed_once_and_no_hook_of_the_repository_runs() {
        let fixture = Fixture::new();
        let first = fixture.publish("first").unwrap();
        let hook = fixture.repo().join(".git/hooks/pre-commit");
        fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        let again = fixture.publish("first").unwrap();
        assert_eq!((&again["changed"], &again["commit"]), (&false.into(), &first["commit"]));
        assert_eq!(fixture.publish("second").unwrap()["changed"], true);
        assert_eq!(fixture.git(&["rev-list", "--count", "HEAD"]).trim(), "2");
    }

    #[test]
    fn a_repository_that_is_not_only_for_history_is_refused_and_left_as_it_is() {
        let fixture = Fixture::new();
        for repo in ["", "relative/history"] {
            let refusal = publish(Path::new(repo), "one", &BTreeMap::new()).unwrap_err();
            assert!(refusal.contains("absolute path"), "{refusal}");
        }
        symlink(fixture.0.join("elsewhere"), fixture.repo()).unwrap();
        assert!(fixture.publish("x").unwrap_err().contains("must not be a symlink"));
        fs::remove_file(fixture.repo()).unwrap();

        fixture.publish("first").unwrap();
        fs::write(fixture.repo().join("runs/one/mine.md"), "mine").unwrap();
        fixture.git(&["add", "."]);
        assert!(fixture.publish("second").unwrap_err().contains("staged files outside this export: runs/one/mine.md"));
        fixture.git(&["rm", "-q", "--cached", "runs/one/mine.md"]);

        fixture.git(&["remote", "add", "origin", "https://example.invalid/history.git"]);
        fs::set_permissions(fixture.repo(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(fixture.publish("third").unwrap_err().contains("configured remotes"));
        assert_eq!(fs::metadata(fixture.repo()).unwrap().permissions().mode() & 0o777, 0o755);
        fixture.git(&["remote", "remove", "origin"]);

        fs::remove_dir_all(fixture.repo().join("runs/one")).unwrap();
        symlink(fixture.0.join("elsewhere"), fixture.repo().join("runs/one")).unwrap();
        assert!(fixture.publish("fourth").unwrap_err().contains("destination is a symlink"));
        assert!(!fixture.0.join("elsewhere").exists());
        assert_eq!(fixture.git(&["rev-list", "--count", "HEAD"]).trim(), "1");
    }
}
