use serde_json::{json, Value};
use std::{
    fs,
    io::Read,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
fn err(s: impl ToString) -> (u16, Value) {
    (
        400,
        json!({"error":"worktree_error","message":s.to_string()}),
    )
}
// For failures that can pass on their own, such as a timeout or an unmounted
// repository: automatic resume records a permanent block for the 400 above.
fn unavailable(s: impl ToString) -> (u16, Value) {
    (
        503,
        json!({"error":"checkpoint_unavailable","message":s.to_string()}),
    )
}
fn sha(s: &str) -> bool {
    [40, 64].contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn git(cwd: &Path, args: &[&str]) -> Result<(i32, Vec<u8>), (u16, Value)> {
    let exe = ["/usr/bin/git", "/bin/git"]
        .iter()
        .find(|p| Path::new(p).is_file())
        .ok_or_else(|| unavailable("trusted git unavailable"))?;
    let mut c = Command::new(exe)
        .current_dir(cwd)
        .process_group(0)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/nonexistent")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(unavailable)?;
    let mut stdout = c
        .stdout
        .take()
        .ok_or_else(|| unavailable("missing git output"))?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut buf = [0; 8192];
        let mut overflow = false;
        loop {
            match stdout.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if out.len() + n > 8 * 1024 * 1024 {
                        overflow = true;
                    } else if !overflow {
                        out.extend_from_slice(&buf[..n]);
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok((!overflow).then_some(out))
    });
    let start = Instant::now();
    let status = loop {
        if let Some(s) = c.try_wait().map_err(unavailable)? {
            break s;
        }
        if start.elapsed() > Duration::from_secs(20) {
            unsafe {
                libc::kill(-(c.id() as i32), libc::SIGKILL);
            }
            let _ = c.wait();
            return Err(unavailable("git operation timed out"));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let output = reader
        .join()
        .map_err(|_| unavailable("git output reader failed"))?
        .map_err(unavailable)?
        .ok_or_else(|| err("git output truncated"))?;
    Ok((status.code().unwrap_or(-1), output))
}
fn checked(cwd: &Path, args: &[&str]) -> Result<Vec<u8>, (u16, Value)> {
    let (rc, out) = git(cwd, args)?;
    if rc != 0 {
        return Err(err("git checkpoint operation failed"));
    }
    Ok(out)
}
fn unsafe_path(p: &str) -> bool {
    let p = p.replace('\\', "/");
    let p = p.trim_matches('/');
    let name = p.rsplit('/').next().unwrap_or("");
    matches!(
        p,
        ".env" | ".env.local" | ".claude/settings.json" | ".codex/config.toml"
    ) || name == ".env"
        || (name.starts_with(".env.")
            && !matches!(name, ".env.example" | ".env.sample" | ".env.template"))
        || p.split('/').rev().skip(1).any(|part| part == "secrets")
        || [".pem", ".key", ".p12", ".pfx"]
            .iter()
            .any(|s| p.ends_with(s))
}
pub fn checkpoint(provenance: &Value, agent: &Value) -> Result<Value, (u16, Value)> {
    let source = provenance
        .get("source_repo")
        .and_then(Value::as_str)
        .ok_or_else(|| err("recorded source repository is missing"))?;
    let path = Path::new(source);
    if !path.is_absolute() {
        return Err(err("recorded source repository is missing"));
    }
    let source = fs::canonicalize(path).map_err(unavailable)?;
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
            json!({"error":"source_repo_not_allowed","message":"source is outside agent allowed roots"}),
        ));
    }
    let base = provenance
        .get("base_commit")
        .and_then(Value::as_str)
        .filter(|s| sha(s))
        .ok_or_else(|| err("recorded base commit is missing"))?;
    let branch = provenance
        .get("branch")
        .and_then(Value::as_str)
        .filter(|s| s.starts_with("relay/team/") && !s.contains(['\n', '\r', '\0']))
        .ok_or_else(|| err("recorded relay branch is missing"))?;
    let reference = format!("refs/heads/{branch}");
    let tip = checked(
        &source,
        &["rev-parse", "--verify", &format!("{reference}^{{commit}}")],
    )?;
    let tip = std::str::from_utf8(&tip).map_err(err)?.trim();
    if !sha(tip) {
        return Err(err("invalid checkpoint commit"));
    }
    if git(&source, &["merge-base", "--is-ancestor", base, tip])?.0 != 0 {
        return Err(err("checkpoint does not descend from base"));
    }
    let range = format!("{base}..{tip}");
    let log = checked(
        &source,
        &[
            "log",
            "-m",
            "--no-renames",
            "--name-only",
            "--pretty=format:",
            "-z",
            &range,
            "--",
        ],
    )?;
    let diff = checked(
        &source,
        &["diff", "--no-renames", "--name-only", "-z", base, tip, "--"],
    )?;
    let mut paths = std::collections::BTreeSet::new();
    for item in log.split(|b| *b == 0).chain(diff.split(|b| *b == 0)) {
        if item.is_empty() {
            continue;
        }
        let name = std::str::from_utf8(item).map_err(|_| err("changed path is not UTF-8"))?;
        paths.insert(name.to_owned());
    }
    let changed: Vec<_> = paths.into_iter().collect();
    let unsafe_paths: Vec<_> = changed.iter().filter(|p| unsafe_path(p)).cloned().collect();
    Ok(
        json!({"commit":tip,"base":base,"branch":branch,"worktree":provenance.get("worktree").and_then(Value::as_str),"changed":changed,"unsafe":unsafe_paths}),
    )
}

pub fn inspect(state: &Path, registry: &[Value], run: &str, body: &Value) -> (u16, Value) {
    let Some(assignment) = body.get("assignmentId").and_then(Value::as_str) else {
        return (400, json!({"error":"invalid_request"}));
    };
    let db = match crate::team_db::open_read(state.join("teams.sqlite3")) {
        Ok(db) => db,
        Err(_) => return (404, json!({"error":"run_not_found"})),
    };
    let view = match crate::teams::snapshot(&db, run, true) {
        Ok(Some(view)) => view,
        Ok(None) => return (404, json!({"error":"run_not_found"})),
        Err(e) => return (500, json!({"error":"internal_error","message":e})),
    };
    let Some(a) = view["assignments"]
        .as_array()
        .and_then(|xs| xs.iter().find(|a| a["id"] == assignment))
    else {
        return (404, json!({"error":"assignment_not_found"}));
    };
    let Some(provenance) = view["provenance"].as_array().and_then(|xs| {
        xs.iter()
            .find(|p| p["assignment_id"] == assignment && p["assignment_revision"] == a["revision"])
    }) else {
        return (409, json!({"error":"resume_provenance_missing"}));
    };
    let agent_id = view["participants"]
        .as_array()
        .and_then(|xs| xs.iter().find(|p| p["id"] == a["participant_id"]))
        .and_then(|p| p["agentId"].as_str());
    let Some(agent) = registry.iter().find(|a| {
        agent_id.is_some() && (a["id"].as_str() == agent_id || a["agentId"].as_str() == agent_id)
    }) else {
        return (409, json!({"error":"agent_not_configured"}));
    };
    match checkpoint(provenance, agent) {
        Ok(point) => (200, json!({"checkpoint":point})),
        Err(e) => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn git_ok(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("/usr/bin/git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }
    #[test]
    fn checkpoint_reports_secrets_removed_in_later_commits() {
        let dir = std::env::temp_dir().join(format!("checkpoint-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        git_ok(&dir, &["init", "-q"]);
        git_ok(&dir, &["config", "user.email", "test@example.invalid"]);
        git_ok(&dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("safe"), "base").unwrap();
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-qm", "base"]);
        let base = git_ok(&dir, &["rev-parse", "HEAD"]);
        git_ok(&dir, &["checkout", "-qb", "relay/team/test/one"]);
        git_ok(&dir, &["checkout", "-qb", "side"]);
        fs::write(dir.join("side"), "side").unwrap();
        git_ok(&dir, &["add", "side"]);
        git_ok(&dir, &["commit", "-qm", "side"]);
        git_ok(&dir, &["checkout", "-q", "relay/team/test/one"]);
        fs::write(dir.join("main"), "main").unwrap();
        git_ok(&dir, &["add", "main"]);
        git_ok(&dir, &["commit", "-qm", "main"]);
        git_ok(&dir, &["merge", "--no-commit", "--no-ff", "side"]);
        fs::write(dir.join(".env"), "synthetic").unwrap();
        git_ok(&dir, &["add", ".env"]);
        git_ok(&dir, &["commit", "-qm", "merge"]);
        git_ok(&dir, &["mv", ".env", "renamed"]);
        git_ok(&dir, &["commit", "-qm", "rename"]);
        fs::remove_file(dir.join("renamed")).unwrap();
        git_ok(&dir, &["add", "-u"]);
        git_ok(&dir, &["commit", "-qm", "remove"]);
        let provenance =
            json!({"source_repo":dir,"base_commit":base,"branch":"relay/team/test/one"});
        let agent = json!({"cwd":dir});
        let point = checkpoint(&provenance, &agent).unwrap();
        assert!(point["unsafe"].as_array().unwrap().contains(&json!(".env")));
        let denied = checkpoint(&provenance, &json!({"cwd":"/nonexistent"})).unwrap_err();
        assert_eq!(denied.0, 403);
        fs::remove_dir_all(dir).unwrap();
    }
}
