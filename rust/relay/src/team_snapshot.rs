//! Worktree snapshots (#881/E7): bounded, opt-in preservation of Relay-owned
//! worktree state. Capture never touches the real index (temporary
//! `GIT_INDEX_FILE`) and never adds untracked, secret or generated files.
//! Restore only ever creates an isolated new worktree; it never resets or
//! overwrites the source worktree. See `docs/team-snapshots.md`.

use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    os::unix::{io::AsRawFd, fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub const KEEP_PERIODIC: usize = 5;
pub const FINAL_OK_SECS: f64 = 24.0 * 3600.0;
pub const FINAL_FAILURE_SECS: f64 = 72.0 * 3600.0;
pub const FINAL_ABANDONED_SECS: f64 = 7.0 * 24.0 * 3600.0;
const GENERATED_DIRS: [&str; 9] = [
    "target", "node_modules", "dist", "build", ".venv", "__pycache__", ".next", ".turbo", "vendor",
];
const NON_TERMINAL: [&str; 6] = [
    "preparing",
    "queued",
    "running",
    "submission_unknown",
    "interrupted",
    "timed_out",
];

fn err(code: u16, kind: &str, msg: impl ToString) -> (u16, Value) {
    (code, json!({"error":kind, "message":msg.to_string()}))
}
fn digest(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))[..20].to_owned()
}
fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

#[derive(Default, Clone)]
pub struct CaptureOpts {
    pub assignment_id: Option<String>,
    pub attempt_id: Option<String>,
    pub successor_attempt_id: Option<String>,
    pub terminal_kind: Option<String>, // completed|cancelled|failed|abandoned
    pub terminal_at: Option<f64>,
    pub pinned: bool,
    pub protections: Vec<String>, // e.g. ["pin","final","handoff","unknown"]
    pub now: f64,                 // 0 = clock now; tests pass a fake clock
    pub opt_in: bool,
    pub fail_before_publish: bool, // crash-injection hook for tests
}
impl CaptureOpts {
    fn clock(&self) -> f64 {
        if self.now > 0.0 { self.now } else { now_secs() }
    }
}

struct Row {
    id: String,
    run_id: String,
    assignment_id: Option<String>,
    attempt_id: Option<String>,
    successor_attempt_id: Option<String>,
    kind: String,
    status: String,
    branch: String,
    head_commit: String,
    snapshot_commit: Option<String>,
    index_tree: Option<String>,
    worktree_path: String,
    source_repo: String,
    pinned: bool,
    protections: Vec<String>,
    terminal_kind: Option<String>,
    terminal_at: Option<f64>,
    expires_at: Option<f64>,
    created: f64,
}
impl Row {
    fn json(&self) -> Value {
        json!({"id":self.id,"runId":self.run_id,"assignmentId":self.assignment_id,
            "attemptId":self.attempt_id,"successorAttemptId":self.successor_attempt_id,
            "kind":self.kind,"status":self.status,"branch":self.branch,"headCommit":self.head_commit,
            "snapshotCommit":self.snapshot_commit,"indexTree":self.index_tree,
            "worktree":self.worktree_path,"sourceRepo":self.source_repo,"pinned":self.pinned,
            "protections":self.protections,"terminalKind":self.terminal_kind,
            "terminalAt":self.terminal_at,"expiresAt":self.expires_at,"created":self.created})
    }
}

fn open(state: &Path) -> Result<Connection, (u16, Value)> {
    let db = crate::team_db::open_write(state.join("teams.sqlite3"))
        .map_err(|e| err(500, "snapshot_db_error", e.to_string()))?;
    ensure_schema(&db)?;
    Ok(db)
}
pub fn ensure_schema(db: &Connection) -> Result<(), (u16, Value)> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS worktree_snapshots(
           id TEXT PRIMARY KEY, run_id TEXT NOT NULL, assignment_id TEXT, attempt_id TEXT,
           successor_attempt_id TEXT, kind TEXT NOT NULL, status TEXT NOT NULL,
           branch TEXT NOT NULL, head_commit TEXT NOT NULL, snapshot_commit TEXT,
           index_tree TEXT, worktree_path TEXT NOT NULL, source_repo TEXT NOT NULL,
           pinned INTEGER NOT NULL DEFAULT 0, protections TEXT NOT NULL DEFAULT '[]',
           terminal_kind TEXT, terminal_at REAL, expires_at REAL, exclusions TEXT,
           created REAL NOT NULL, updated REAL NOT NULL);
         CREATE INDEX IF NOT EXISTS worktree_snapshots_run ON worktree_snapshots(run_id,created);",
    )
    .map_err(|e| err(500, "snapshot_db_error", e.to_string()))
}
// Serialize capture and recovery/cleanup across threads and relay processes.
// A crashed process releases its lock, allowing the next operation to clean up.
fn snapshot_lock(state: &Path) -> Result<fs::File, (u16, Value)> {
    fs::create_dir_all(state).map_err(|e| err(500, "snapshot_io_error", e.to_string()))?;
    let file = fs::OpenOptions::new().create(true).write(true).mode(0o600)
        .open(state.join("snapshot.lock"))
        .map_err(|e| err(500, "snapshot_io_error", e.to_string()))?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(err(500, "snapshot_io_error", std::io::Error::last_os_error().to_string()));
    }
    Ok(file)
}
fn cleanup_pending(state: &Path, db: &Connection) {
    if let Ok(mut stmt) = db.prepare("SELECT id FROM worktree_snapshots WHERE status='pending'") {
        if let Ok(ids) = stmt.query_map([], |r| r.get::<_, String>(0)) {
            for id in ids.flatten() {
                let _ = fs::remove_dir_all(state.join("snapshot-tmp").join(&id));
                let _ = fs::remove_file(state.join("snapshots").join(format!("{id}.json.tmp")));
            }
        }
    }
    let _ = db.execute(
        "DELETE FROM worktree_snapshots WHERE status='pending'",
        [],
    );
    if let Ok(entries) = fs::read_dir(state.join("snapshot-tmp")) {
        for e in entries.flatten() {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}
fn load(db: &Connection, id: &str) -> Result<Option<Row>, (u16, Value)> {
    let poison = || err(500, "snapshot_db_error", "snapshot query failed");
    let mut stmt = db
        .prepare(
            "SELECT id,run_id,assignment_id,attempt_id,successor_attempt_id,kind,status,branch,\
             head_commit,snapshot_commit,index_tree,worktree_path,source_repo,pinned,protections,\
             terminal_kind,terminal_at,expires_at,created FROM worktree_snapshots WHERE id=?1",
        )
        .map_err(|_| poison())?;
    let mut rows = stmt
        .query([id])
        .map_err(|_| poison())?
        .mapped(|r| {
            Ok(Row {
                id: r.get(0)?,
                run_id: r.get(1)?,
                assignment_id: r.get(2)?,
                attempt_id: r.get(3)?,
                successor_attempt_id: r.get(4)?,
                kind: r.get(5)?,
                status: r.get(6)?,
                branch: r.get(7)?,
                head_commit: r.get(8)?,
                snapshot_commit: r.get(9)?,
                index_tree: r.get(10)?,
                worktree_path: r.get(11)?,
                source_repo: r.get(12)?,
                pinned: r.get::<_, i64>(13)? != 0,
                protections: serde_json::from_str(&r.get::<_, String>(14)?).unwrap_or_default(),
                terminal_kind: r.get(15)?,
                terminal_at: r.get(16)?,
                expires_at: r.get(17)?,
                created: r.get(18)?,
            })
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| poison())?;
    Ok(rows.pop())
}
fn load_all(db: &Connection, valid_only: bool) -> Result<Vec<Row>, (u16, Value)> {
    let poison = || err(500, "snapshot_db_error", "snapshot query failed");
    let sql = if valid_only {
        "SELECT id FROM worktree_snapshots WHERE status='valid' ORDER BY created"
    } else {
        "SELECT id FROM worktree_snapshots ORDER BY created"
    };
    let mut stmt = db.prepare(sql).map_err(|_| poison())?;
    let ids = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|_| poison())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| poison())?;
    drop(stmt);
    ids.iter().map(|id| Ok(load(db, id)?.unwrap())).collect()
}

fn candidates(db: &Connection, run: &str, assignment: &str, attempt: &str, id: Option<&str>) -> Result<Vec<Row>, (u16, Value)> {
    let poison = || err(500, "snapshot_db_error", "snapshot query failed");
    let mut stmt = db.prepare("SELECT id FROM worktree_snapshots WHERE status='valid' AND run_id=?1 AND assignment_id=?2 AND attempt_id=?3 AND (?4 IS NULL OR id=?4) ORDER BY created DESC,rowid DESC").map_err(|_| poison())?;
    let ids = stmt.query_map(params![run, assignment, attempt, id], |r| r.get::<_, String>(0))
        .map_err(|_| poison())?.collect::<Result<Vec<_>, _>>().map_err(|_| poison())?;
    drop(stmt);
    ids.iter().map(|id| load(db, id)?.ok_or_else(poison)).collect()
}

/// Same secret-path guard as checkpoint inspection, plus generated dirs.
pub fn excluded(p: &str) -> Option<&'static str> {
    let p = p.replace('\\', "/");
    let trimmed = p.trim_matches('/');
    let name = trimmed.rsplit('/').next().unwrap_or("");
    let secret = matches!(
        trimmed,
        ".env" | ".env.local" | ".claude/settings.json" | ".codex/config.toml"
    ) || name == ".env"
        || (name.starts_with(".env.")
            && !matches!(name, ".env.example" | ".env.sample" | ".env.template"))
        || trimmed.split('/').any(|part| part == "secrets" || part == ".ssh")
        || name == "credentials"
        || name.starts_with("credentials.")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.ends_with(".pfx");
    if secret {
        return Some("secret");
    }
    if trimmed
        .split('/')
        .any(|part| GENERATED_DIRS.contains(&part))
    {
        return Some("generated");
    }
    None
}

fn git(cwd: &Path, envs: &[(&str, &str)], args: &[&str]) -> Result<String, (u16, Value)> {
    let exe = ["/usr/bin/git", "/bin/git"]
        .iter()
        .find(|p| Path::new(p).is_file())
        .ok_or_else(|| err(500, "snapshot_git_error", "trusted git unavailable"))?;
    let mut cmd = Command::new(exe);
    cmd.current_dir(cwd)
        .process_group(0)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/nonexistent")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().map_err(|e| err(500, "snapshot_git_error", e.to_string()))?;
    let mut stdout = child.stdout.take().ok_or_else(|| err(500, "snapshot_git_error", "missing git output"))?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        let mut overflow = false;
        loop {
            let n = stdout.read(&mut buf)?;
            if n == 0 { break; }
            if n > 8 * 1024 * 1024 - out.len() { overflow = true; }
            if out.len() < 8 * 1024 * 1024 {
                out.extend_from_slice(&buf[..n.min(8 * 1024 * 1024 - out.len())]);
            }
        }
        Ok::<_, std::io::Error>((out, overflow))
    });
    let start = Instant::now();
    loop {
        if child.try_wait().map_err(|e| err(500, "snapshot_git_error", e.to_string()))?.is_some() {
            break;
        }
        if start.elapsed() > Duration::from_secs(20) {
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL); }
            let _ = child.wait();
            return Err(err(500, "snapshot_git_error", "git operation timed out"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let status = child.wait().map_err(|e| err(500, "snapshot_git_error", e.to_string()))?;
    let (out, overflow) = reader.join().map_err(|_| err(500, "snapshot_git_error", "git output reader failed"))?
        .map_err(|e| err(500, "snapshot_git_error", e.to_string()))?;
    if overflow { return Err(err(500, "snapshot_git_error", "git output exceeds limit")); }
    if !status.success() {
        return Err(err(400, "snapshot_git_error", "git snapshot operation failed"));
    }
    // Trailing newline only: porcelain -z status lines start with a space.
    let output = String::from_utf8(out).map_err(|_| err(400, "snapshot_git_error", "git output is not UTF-8"))?;
    Ok(output.trim_end_matches(['\n', '\r']).to_owned())
}
fn git_ok(cwd: &Path, args: &[&str]) -> Result<String, (u16, Value)> {
    git(cwd, &[], args)
}

fn fsync_dir(dir: &Path) {
    if let Ok(f) = fs::File::open(dir) {
        let _ = f.sync_all();
    }
}

/// Dedicated-only guard: target must be a real (non-symlink) Relay worktree
/// under `<state>/worktrees/<runDigest>/<participantDigest>[-rN]`, on a
/// `relay/team/...` branch, with git top-level exactly the target.
fn validate_dedicated(state: &Path, target: &Path) -> Result<(PathBuf, String, PathBuf), (u16, Value)> {
    let deny = |m: &str| err(403, "snapshot_not_dedicated_worktree", m.to_string());
    if !target.is_absolute() {
        return Err(deny("snapshot target must be an absolute dedicated Relay worktree path"));
    }
    if target.symlink_metadata().map(|m| m.file_type().is_symlink()).unwrap_or(true) {
        return Err(deny("snapshot target must not be a symlink"));
    }
    let state = fs::canonicalize(state).map_err(|_| deny("state directory missing"))?;
    let target = fs::canonicalize(target).map_err(|_| deny("snapshot target missing"))?;
    let rel = target
        .strip_prefix(state.join("worktrees"))
        .map_err(|_| deny("refusing to snapshot shared, user-owned or source checkout"))?;
    let parts: Vec<_> = rel.components().collect();
    let hex20 = |s: &str| s.len() == 20 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if parts.len() != 2 || !hex20(parts[0].as_os_str().to_str().unwrap_or("")) {
        return Err(deny("snapshot target must be worktrees/<runDigest>/<participant>"));
    }
    let dotgit = target.join(".git");
    if !dotgit.is_file() {
        return Err(deny("snapshot target is not a linked Relay worktree"));
    }
    let top = git_ok(&target, &["rev-parse", "--show-toplevel"])?;
    if fs::canonicalize(&top).map_err(|_| deny("invalid top-level"))? != target {
        return Err(deny("git top-level is not the snapshot target"));
    }
    let branch = git_ok(&target, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    if !branch.starts_with("relay/team/") {
        return Err(deny("snapshot branch must be a relay/team/... branch"));
    }
    let common_raw = git_ok(&target, &["rev-parse", "--git-common-dir"])?;
    let common = if Path::new(&common_raw).is_absolute() {
        PathBuf::from(common_raw)
    } else {
        target.join(common_raw)
    };
    let common = fs::canonicalize(&common).map_err(|_| deny("invalid git common dir"))?;
    let source_repo = common.parent().map(|p| p.to_path_buf()).ok_or_else(|| deny("invalid source repo"))?;
    Ok((target, branch, source_repo))
}

pub fn retention_expires(kind: &str, terminal_kind: Option<&str>, terminal_at: Option<f64>, now: f64) -> Option<f64> {
    if kind != "final" {
        return None;
    }
    let at = terminal_at.unwrap_or(now);
    Some(at + match terminal_kind {
        Some("failed") => FINAL_FAILURE_SECS,
        Some("abandoned") => FINAL_ABANDONED_SECS,
        Some("completed") | Some("cancelled") => FINAL_OK_SECS,
        _ => return None,
    })
}

/// Hook for E6 checkpoints and E9 handoff/final events. Returns `Ok(None)`
/// when snapshots are not opted in (default off); never errors the caller
/// for the opt-out case. Explicit `explicit_opt_in` or the owner preference
/// `worktreeSnapshots` enables capture.
#[allow(clippy::too_many_arguments, dead_code)] // E6/E9 hook, wired by lead integration
pub fn capture_for_event(
    state: &Path,
    run_id: &str,
    worktree: Option<&Path>,
    assignment_id: Option<&str>,
    attempt_id: Option<&str>,
    kind: &str,
    terminal_kind: Option<&str>,
    now: f64,
    explicit_opt_in: bool,
) -> Result<Option<Value>, (u16, Value)> {
    let pref = crate::preferences::effective(None, None, Some(run_id))
        .map(|v| v["worktreeSnapshots"].as_bool().unwrap_or(false))
        .unwrap_or(false);
    if !explicit_opt_in && !pref {
        return Ok(None);
    }
    let target = if let (Some(assignment), Some(attempt)) = (assignment_id, attempt_id) {
        let db = crate::team_db::open_read(state.join("teams.sqlite3"))
            .map_err(|e| err(500, "snapshot_db_error", e.to_string()))?;
        let (recorded, _, _) = attempt_workspace(&db, run_id, assignment, attempt)?;
        if let Some(requested) = worktree {
            if fs::canonicalize(requested).ok() != fs::canonicalize(&recorded).ok() {
                return Err(err(409, "snapshot_worktree_mismatch", "workspace does not match attempt"));
            }
        }
        PathBuf::from(recorded)
    } else {
        worktree.map(Path::to_path_buf).or_else(|| provenance_worktree(state, run_id, assignment_id))
            .ok_or_else(|| err(400, "snapshot_worktree_missing", "no dedicated worktree recorded for assignment"))?
    };
    let mut opts = CaptureOpts {
        assignment_id: assignment_id.map(str::to_owned),
        attempt_id: attempt_id.map(str::to_owned),
        terminal_kind: terminal_kind.map(str::to_owned),
        terminal_at: Some(if now > 0.0 { now } else { now_secs() }),
        now,
        opt_in: true,
        ..Default::default()
    };
    if kind == "handoff" {
        opts.protections.push("handoff".into());
    }
    if kind == "final" {
        opts.protections.push("final".into());
    }
    capture(state, run_id, &target, kind, &opts).map(Some)
}

fn provenance_worktree(state: &Path, run_id: &str, assignment_id: Option<&str>) -> Option<PathBuf> {
    let db = crate::team_db::open_read(state.join("teams.sqlite3")).ok()?;
    let found: Option<String> = db
        .query_row(
            "SELECT worktree FROM dispatch_provenance WHERE run_id=?1 AND assignment_id=?2 ORDER BY assignment_revision DESC LIMIT 1",
            params![run_id, assignment_id?],
            |r| r.get(0),
        )
        .ok();
    found.map(PathBuf::from)
}

pub fn capture(
    state: &Path,
    run_id: &str,
    worktree_in: &Path,
    kind: &str,
    opts: &CaptureOpts,
) -> Result<Value, (u16, Value)> {
    if !opts.opt_in {
        return Err(err(403, "snapshot_not_opted_in", "worktree snapshots are opt-in (preference worktreeSnapshots or explicit flag)"));
    }
    let now = opts.clock();
    let (target, branch, source_repo) = validate_dedicated(state, worktree_in)?;
    let head = git_ok(&target, &["rev-parse", "HEAD"])?;
    let id = uuid::Uuid::new_v4().to_string();
    let _lock = snapshot_lock(state)?;
    let db = open(state)?;
    cleanup_pending(state, &db);
    let expires = retention_expires(kind, opts.terminal_kind.as_deref(), opts.terminal_at, now);
    let protections = serde_json::to_string(&opts.protections).unwrap();
    db.execute(
        "INSERT INTO worktree_snapshots(id,run_id,assignment_id,attempt_id,successor_attempt_id,kind,status,branch,head_commit,worktree_path,source_repo,pinned,protections,terminal_kind,terminal_at,expires_at,created,updated) VALUES(?1,?2,?3,?4,?5,?6,'pending',?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?16)",
        params![id, run_id, opts.assignment_id, opts.attempt_id, opts.successor_attempt_id, kind, branch, head, target.to_string_lossy(), source_repo.to_string_lossy(), opts.pinned as i64, protections, opts.terminal_kind, opts.terminal_at, expires, now],
    )
    .map_err(|e| err(500, "snapshot_db_error", e.to_string()))?;

    let tmpdir = state.join("snapshot-tmp").join(&id);
    let attempt = (|| -> Result<(String, String, Value), (u16, Value)> {
        fs::create_dir_all(&tmpdir).map_err(|e| err(500, "snapshot_io_error", e.to_string()))?;
        let tmp_index = tmpdir.join("index");
        let real_index_raw = git_ok(&target, &["rev-parse", "--git-path", "index"])?;
        let real_index = if Path::new(&real_index_raw).is_absolute() {
            PathBuf::from(real_index_raw)
        } else {
            target.join(real_index_raw)
        };
        if real_index.is_file() {
            fs::copy(&real_index, &tmp_index).map_err(|e| err(500, "snapshot_io_error", e.to_string()))?;
        } else {
            git(&target, &[("GIT_INDEX_FILE", tmp_index.to_str().unwrap())], &["read-tree", "HEAD"])?;
        }
        let env = [("GIT_INDEX_FILE", tmp_index.to_str().unwrap())];
        // Paths changed vs HEAD (tracked only; untracked excluded by construction).
        let status = git(&target, &[], &["status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=no"])?;
        let mut excluded_counts = json!({"secret": 0, "generated": 0});
        let mut excluded_paths: Vec<String> = Vec::new();
        for entry in status.split('\0') {
            if entry.len() < 4 {
                continue;
            }
            let path = &entry[3..];
            if let Some(reason) = excluded(path) {
                excluded_counts[reason] = json!(excluded_counts[reason].as_i64().unwrap_or(0) + 1);
                excluded_paths.push(path.to_owned());
            }
        }
        for path in &excluded_paths {
            // Restore HEAD version (or drop staged-new entry) in temp index only.
            let in_head = git(&target, &[], &["cat-file", "-e", &format!("HEAD:{path}")]).is_ok();
            if in_head {
                git(&target, &env, &["restore", "--source=HEAD", "--staged", "--", path])?;
            } else {
                git(&target, &env, &["rm", "--cached", "-r", "--ignore-unmatch", "-q", "--", path])?;
            }
        }
        let index_tree = git(&target, &env, &["write-tree"])?;
        git(&target, &env, &["add", "-u"])?;
        for path in &excluded_paths {
            let in_head = git(&target, &[], &["cat-file", "-e", &format!("HEAD:{path}")]).is_ok();
            if in_head {
                git(&target, &env, &["restore", "--source=HEAD", "--staged", "--", path])?;
            } else {
                git(&target, &env, &["rm", "--cached", "-r", "--ignore-unmatch", "-q", "--", path])?;
            }
        }
        let commit_tree = git(&target, &env, &["write-tree"])?;
        let date = format!("@{} +0000", now as i64);
        let commit_env = [
            ("GIT_INDEX_FILE", tmp_index.to_str().unwrap()),
            ("GIT_AUTHOR_NAME", "agent-relay"),
            ("GIT_AUTHOR_EMAIL", "agent-relay@localhost"),
            ("GIT_COMMITTER_NAME", "agent-relay"),
            ("GIT_COMMITTER_EMAIL", "agent-relay@localhost"),
            ("GIT_AUTHOR_DATE", &date),
            ("GIT_COMMITTER_DATE", &date),
        ];
        let snapshot_commit = git(&target, &commit_env, &["commit-tree", &commit_tree, "-p", &head, "-m", &format!("relay worktree snapshot {id}")])?;
        let exclusions = json!({"policy":"secrets+generated+untracked excluded; tracked-only via git add -u on temp index",
            "counts":excluded_counts,"untracked":"excluded"});
        Ok((snapshot_commit, index_tree, exclusions))
    })();
    let (snapshot_commit, index_tree, exclusions) = match attempt {
        Ok(v) => v,
        Err(e) => {
            let _ = fs::remove_dir_all(&tmpdir);
            return Err(e);
        }
    };
    if opts.fail_before_publish {
        // Simulated crash: pending row + temp files remain for cleanup on
        // next open; nothing valid is listed and the source is untouched.
        return Err(err(500, "snapshot_capture_crashed", "capture interrupted before publish (injected)"));
    }
    // Atomic publication: metadata file staged + fsynced + renamed, ref set,
    // then the pending->valid flip commits in one SQLite transaction.
    let meta_dir = state.join("snapshots");
    fs::create_dir_all(&meta_dir).map_err(|e| err(500, "snapshot_io_error", e.to_string()))?;
    let tmp_file = meta_dir.join(format!("{id}.json.tmp"));
    let final_file = meta_dir.join(format!("{id}.json"));
    let write_meta = (|| -> Result<(), (u16, Value)> {
        let mut f = fs::File::create(&tmp_file).map_err(|e| err(500, "snapshot_io_error", e.to_string()))?;
        use std::io::Write;
        f.write_all(serde_json::to_string(&json!({"id":id,"snapshotCommit":snapshot_commit,"indexTree":index_tree,"exclusions":exclusions})).unwrap().as_bytes())
            .map_err(|e| err(500, "snapshot_io_error", e.to_string()))?;
        f.sync_all().map_err(|e| err(500, "snapshot_io_error", e.to_string()))?;
        drop(f);
        fs::rename(&tmp_file, &final_file).map_err(|e| err(500, "snapshot_io_error", e.to_string()))?;
        fsync_dir(&meta_dir);
        Ok(())
    })();
    write_meta?;
    git_ok(&target, &["update-ref", &format!("refs/relay-snapshots/{id}"), &snapshot_commit])?;
    db.execute_batch("BEGIN IMMEDIATE").map_err(|e| err(500, "snapshot_db_error", e.to_string()))?;
    let flip = db.execute(
        "UPDATE worktree_snapshots SET status='valid',snapshot_commit=?1,index_tree=?2,exclusions=?3,updated=?4 WHERE id=?5 AND status='pending'",
        params![snapshot_commit, index_tree, serde_json::to_string(&exclusions).unwrap(), now, id],
    );
    match flip {
        Ok(1) => {
            db.execute_batch("COMMIT").map_err(|e| err(500, "snapshot_db_error", e.to_string()))?;
        }
        _ => {
            let _ = db.execute_batch("ROLLBACK");
            return Err(err(500, "snapshot_publish_failed", "snapshot publish transaction did not commit"));
        }
    }
    let _ = fs::remove_dir_all(&tmpdir);
    Ok(load(&db, &id)?.unwrap().json())
}

fn successor_exists(db: &Connection, row: &Row) -> bool {
    let has_attempt = |sql: &str, v: &str| -> bool {
        db.query_row(sql, [v], |r| r.get::<_, i64>(0)).map(|n| n > 0).unwrap_or(false)
    };
    if let Some(s) = &row.successor_attempt_id {
        if has_attempt("SELECT COUNT(*) FROM attempts WHERE id=?1", s) {
            return true;
        }
    }
    if let Some(a) = &row.attempt_id {
        return has_attempt("SELECT COUNT(*) FROM attempts WHERE replaces_attempt_id=?1", a);
    }
    false
}
fn unknown_execution(db: &Connection, row: &Row, rolling: bool) -> bool {
    if row.protections.iter().any(|p| p == "unknown") {
        return true;
    }
    let Some(a) = &row.attempt_id else { return false };
    db.query_row("SELECT status,outcome FROM attempts WHERE id=?1", [a], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
    })
    .map(|(status, outcome)| {
        // Known active attempts need their newest rolling snapshots, but do
        // not need every older one. Uncertain outcomes remain protected.
        if rolling && matches!(status.as_str(), "preparing" | "queued" | "running")
            && matches!(outcome.as_deref(), None | Some("pending")) {
            return false;
        }
        NON_TERMINAL.contains(&status.as_str())
            || matches!(outcome.as_deref(), Some("pending") | Some("uncertain"))
    })
    .unwrap_or(false)
}
fn is_protected(db: &Connection, row: &Row, rolling: bool) -> bool {
    if row.pinned || row.protections.iter().any(|p| p == "pin") {
        return true;
    }
    let handoff = row.kind == "handoff" || row.protections.iter().any(|p| p == "handoff");
    if handoff && !successor_exists(db, row) {
        return true;
    }
    unknown_execution(db, row, rolling)
}

/// Prune expired/excess snapshots at explicit `now` (fake-clock friendly).
/// Returns pruned ids. Pruning only flips status and deletes the Relay
/// snapshot ref; metadata rows (history) survive, user worktrees untouched.
pub fn prune(state: &Path, now_in: f64) -> Result<Vec<String>, (u16, Value)> {
    let now = if now_in > 0.0 { now_in } else { now_secs() };
    let _lock = snapshot_lock(state)?;
    let db = open(state)?;
    cleanup_pending(state, &db);
    let rows = load_all(&db, true)?;
    let mut pruned: Vec<String> = Vec::new();
    for row in &rows {
        let expired = retention_expires(&row.kind, row.terminal_kind.as_deref(), row.terminal_at, row.created)
            .or(row.expires_at)
            .map(|e| now >= e)
            .unwrap_or(false);
        if expired && !is_protected(&db, row, false) {
            pruned.push(row.id.clone());
        }
    }
    // Periodic bound: latest KEEP_PERIODIC per (run, assignment, attempt).
    let mut groups: std::collections::BTreeMap<(String, String, String), Vec<&Row>> =
        std::collections::BTreeMap::new();
    for row in &rows {
        if matches!(row.kind.as_str(), "periodic" | "checkpoint") && !pruned.contains(&row.id) {
            groups
                .entry((
                    row.run_id.clone(),
                    row.assignment_id.clone().unwrap_or_default(),
                    row.attempt_id.clone().unwrap_or_default(),
                ))
                .or_default()
                .push(row);
        }
    }
    for group in groups.values() {
        if group.len() > KEEP_PERIODIC {
            let mut sorted: Vec<&&Row> = group.iter().collect();
            sorted.sort_by(|a, b| b.created.partial_cmp(&a.created).unwrap_or(std::cmp::Ordering::Equal));
            for row in sorted.iter().skip(KEEP_PERIODIC) {
                if !is_protected(&db, row, true) {
                    pruned.push(row.id.clone());
                }
            }
        }
    }
    for id in &pruned {
        if let Some(row) = load(&db, id)? {
            let _ = git(&Path::new(&row.source_repo), &[], &["update-ref", "-d", &format!("refs/relay-snapshots/{id}")]);
        }
        db.execute("UPDATE worktree_snapshots SET status='pruned',updated=?1 WHERE id=?2", params![now, id])
            .map_err(|e| err(500, "snapshot_db_error", e.to_string()))?;
    }
    Ok(pruned)
}

pub fn list(state: &Path, run_id: &str) -> Result<Vec<Value>, (u16, Value)> {
    let _lock = snapshot_lock(state)?;
    let db = open(state)?;
    cleanup_pending(state, &db);
    let mut out = Vec::new();
    for row in load_all(&db, true)? {
        if row.run_id == run_id {
            out.push(row.json());
        }
    }
    Ok(out)
}

pub fn set_pin(state: &Path, run_id: &str, id: &str, pinned: bool, now: f64) -> Result<Value, (u16, Value)> {
    let db = open(state)?;
    let row = load(&db, id)?.filter(|r| r.run_id == run_id && r.status == "valid")
        .ok_or_else(|| err(404, "snapshot_not_found", "snapshot not found"))?;
    let mut prots: Vec<String> = row.protections.iter().filter(|p| *p != "pin").cloned().collect();
    if pinned {
        prots.push("pin".into());
    }
    let at = if now > 0.0 { now } else { now_secs() };
    db.execute(
        "UPDATE worktree_snapshots SET pinned=?1,protections=?2,updated=?3 WHERE id=?4",
        params![pinned as i64, serde_json::to_string(&prots).unwrap(), at, id],
    )
    .map_err(|e| err(500, "snapshot_db_error", e.to_string()))?;
    Ok(load(&db, id)?.unwrap().json())
}

fn available(db: &Connection, row: &Row) -> bool {
    if row.expires_at.map_or(false, |at| now_secs() >= at) && !is_protected(db, row, false) { return false; }
    let Some(commit) = row.snapshot_commit.as_deref() else { return false };
    let valid_oid = |s: &str| [40, 64].contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit());
    if row.status != "valid" || !valid_oid(commit) || !row.id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return false;
    }
    let source = Path::new(&row.source_repo);
    if !source.is_absolute() { return false; }
    let reference = format!("refs/relay-snapshots/{}", row.id);
    if git_ok(source, &["rev-parse", "--verify", &format!("{reference}^{{commit}}")]).ok().as_deref() != Some(commit) {
        return false;
    }
    match row.index_tree.as_deref() {
        Some(tree) if valid_oid(tree) => git_ok(source, &["cat-file", "-e", &format!("{tree}^{{tree}}")]).is_ok(),
        _ => false,
    }
}

pub(crate) fn attempt_workspace(db: &Connection, run: &str, assignment: &str, attempt: &str) -> Result<(String, String, String), (u16, Value)> {
    let request: String = db.query_row("SELECT request_id FROM attempts WHERE run_id=?1 AND assignment_id=?2 AND id=?3", params![run, assignment, attempt], |r| r.get(0))
        .map_err(|_| err(409, "snapshot_provenance_missing", "attempt is unavailable"))?;
    if request.starts_with("handoff:") {
        db.query_row("SELECT worktree,source_repo,branch FROM team_handoff_workspaces WHERE attempt_id=?1", [attempt], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
    } else {
        db.query_row("SELECT p.worktree,p.source_repo,p.branch FROM attempts a JOIN dispatch_provenance p ON p.run_id=a.run_id AND p.assignment_id=a.assignment_id AND p.assignment_revision=a.assignment_revision WHERE a.run_id=?1 AND a.assignment_id=?2 AND a.id=?3", params![run, assignment, attempt], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
    }.map_err(|_| err(409, "snapshot_provenance_missing", "attempt workspace provenance is unavailable"))
}

/// Saved points whose immutable ref and index tree are still available.
pub fn restorable(state: &Path, run: &str, assignment: Option<&str>) -> Result<Vec<Value>, (u16, Value)> {
    let path = state.join("teams.sqlite3");
    if !path.exists() { return Ok(Vec::new()); }
    let db = crate::team_db::open_read(&path).map_err(|e| err(500, "snapshot_db_error", e.to_string()))?;
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='worktree_snapshots')", [], |r| r.get(0))
        .map_err(|e| err(500, "snapshot_db_error", e.to_string()))?;
    if !exists { return Ok(Vec::new()); }
    let now = now_secs();
    let Some(assignment) = assignment else { return Ok(Vec::new()) };
    use rusqlite::OptionalExtension;
    let attempt: Option<String> = db.query_row("SELECT id FROM attempts WHERE run_id=?1 AND assignment_id=?2 AND superseded_at IS NULL ORDER BY created DESC,rowid DESC LIMIT 1", params![run, assignment], |r| r.get(0))
        .optional().map_err(|e| err(500, "snapshot_db_error", e.to_string()))?;
    let Some(attempt) = attempt else { return Ok(Vec::new()) };
    let rows = candidates(&db, run, assignment, &attempt, None)?;
    if rows.is_empty() { return Ok(Vec::new()); }
    let (worktree, source, branch) = attempt_workspace(&db, run, assignment, &attempt)?;
    let same_path = |a: &str, b: &str| match (fs::canonicalize(a), fs::canonicalize(b)) { (Ok(a), Ok(b)) => a == b, _ => false };
    let mut points = Vec::new();
    for row in rows {
        if row.run_id == run && row.assignment_id.as_deref() == Some(assignment)
            && row.attempt_id.as_deref() == Some(&attempt) && row.branch == branch
            && same_path(&row.worktree_path, &worktree) && same_path(&row.source_repo, &source) && available(&db, &row) {
            points.push(json!({"id":row.id,"assignmentId":row.assignment_id,"attemptId":row.attempt_id,
                "createdAt":row.created,"ageSeconds":(now - row.created).max(0.0),
                "snapshotCommit":row.snapshot_commit,"hasRestorableFiles":true}));
        }
    }
    Ok(points)
}

/// Resolve a point only when its saved workspace belongs to this exact attempt.
pub fn resolve_for_attempt(state: &Path, run: &str, assignment: &str, attempt: &str, id: Option<&str>) -> Result<Value, (u16, Value)> {
    let _lock = snapshot_lock(state)?;
    let db = open(state)?;
    let provenance = attempt_workspace(&db, run, assignment, attempt)?;
    let same_path = |a: &str, b: &str| match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    for row in candidates(&db, run, assignment, attempt, id)? {
        if row.run_id == run && row.assignment_id.as_deref() == Some(assignment)
            && row.attempt_id.as_deref() == Some(attempt) && id.map_or(true, |id| row.id == id)
            && row.branch == provenance.2 && same_path(&row.worktree_path, &provenance.0)
            && same_path(&row.source_repo, &provenance.1) && available(&db, &row) {
            return Ok(json!({"id":row.id,"assignmentId":row.assignment_id,"attemptId":row.attempt_id,
                "createdAt":row.created,"ageSeconds":(now_secs() - row.created).max(0.0),
                "snapshotCommit":row.snapshot_commit,"hasRestorableFiles":true}));
        }
    }
    Err(err(409, "snapshot_not_valid", "no available saved snapshot matches this attempt and workspace"))
}

/// Restore only the recorded immutable snapshot into a fresh managed worktree.
pub fn restore_into_isolated(state: &Path, run_id: &str, id: &str) -> Result<Value, (u16, Value)> {
    let _lock = snapshot_lock(state)?;
    let db = open(state)?;
    cleanup_pending(state, &db);
    let row = load(&db, id)?.filter(|r| r.run_id == run_id)
        .ok_or_else(|| err(404, "snapshot_not_found", "snapshot not found"))?;
    if !available(&db, &row) {
        return Err(err(409, "snapshot_not_valid", "saved snapshot or its index is unavailable"));
    }
    let commit = row.snapshot_commit.as_deref().unwrap();
    let state_c = fs::canonicalize(state).map_err(|e| err(500, "snapshot_io_error", e.to_string()))?;
    let trees = state_c.join("worktrees");
    let parent = trees.join(digest(run_id));
    for dir in [&trees, &parent] {
        if dir.symlink_metadata().map(|m| m.file_type().is_symlink()).unwrap_or(false) {
            return Err(err(403, "snapshot_restore_failed", "symlink in managed worktree path"));
        }
        fs::create_dir_all(dir).map_err(|e| err(500, "snapshot_io_error", e.to_string()))?;
    }
    let nonce = uuid::Uuid::new_v4().to_string();
    let target = parent.join(format!("snapshot-{nonce}"));
    let branch = format!("relay/team/{}/restore-{nonce}", digest(run_id));
    let source = Path::new(&row.source_repo);
    let target_text = target.to_str().ok_or_else(|| err(500, "snapshot_io_error", "invalid worktree path"))?;
    git(source, &[], &["worktree", "add", "--quiet", "-b", &branch, target_text, commit])
        .map_err(|_| err(400, "snapshot_restore_failed", "could not create isolated restore worktree"))?;
    if git(&target, &[], &["read-tree", row.index_tree.as_deref().unwrap()]).is_err() {
        let _ = git(source, &[], &["worktree", "remove", "--force", target_text]);
        let _ = git(source, &[], &["branch", "-D", &branch]);
        return Err(err(409, "snapshot_restore_failed", "could not restore saved index"));
    }
    Ok(json!({"snapshotId":id,"worktree":target.to_string_lossy(),"branch":branch,"commit":commit,"indexTree":row.index_tree}))
}

pub fn route(method: &str, path: &str, body: &Value, state: &Path) -> (u16, Value) {
    // Owner-only: service.rs gates route_teams on is_owner before owner_route.
    let Some(rest) = path.strip_prefix("/v1/teams/") else {
        return (404, json!({"error":"not_found"}));
    };
    let parts: Vec<_> = rest.split('/').collect();
    let wrap = |r: Result<Value, (u16, Value)>| -> (u16, Value) {
        match r {
            Ok(v) => (200, v),
            Err(e) => e,
        }
    };
    match parts.as_slice() {
        [id, "snapshots"] if !id.is_empty() => {
            if method == "GET" {
                wrap(list(state, id).map(|xs| json!({"snapshots": xs})))
            } else if method == "POST" {
                let kind = body["kind"].as_str().unwrap_or("periodic").to_string();
                let assignment = body["assignmentId"].as_str();
                let target = body["worktree"].as_str().map(PathBuf::from).or_else(|| provenance_worktree(state, id, assignment));
                let Some(target) = target else {
                    return (400, json!({"error":"snapshot_worktree_missing"}));
                };
                let opts = CaptureOpts {
                    assignment_id: assignment.map(str::to_owned),
                    attempt_id: body["attemptId"].as_str().map(str::to_owned),
                    successor_attempt_id: body["successorAttemptId"].as_str().map(str::to_owned),
                    terminal_kind: body["terminalKind"].as_str().map(str::to_owned),
                    terminal_at: body["terminalAt"].as_f64(),
                    pinned: body["pinned"].as_bool().unwrap_or(false),
                    protections: body["protections"].as_array().map(|xs| xs.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default(),
                    now: body["now"].as_f64().unwrap_or(0.0),
                    opt_in: body["optIn"].as_bool().unwrap_or(false),
                    fail_before_publish: body["failBeforePublish"].as_bool().unwrap_or(false),
                };
                wrap(capture(state, id, &target, &kind, &opts).map(|v| json!({"snapshot": v})))
            } else {
                (405, json!({"error":"method_not_allowed"}))
            }
        }
        [id, "snapshots", "prune"] if !id.is_empty() => {
            if method != "POST" {
                return (405, json!({"error":"method_not_allowed"}));
            }
            match prune(state, body["now"].as_f64().unwrap_or(0.0)) {
                Ok(pruned) => (200, json!({"pruned": pruned})),
                Err(e) => e,
            }
        }
        [id, "snapshots", snap, action @ ("pin" | "unpin" | "restore")] if !id.is_empty() && !snap.is_empty() => {
            if method != "POST" {
                return (405, json!({"error":"method_not_allowed"}));
            }
            match *action {
                "restore" => wrap(restore_into_isolated(state, id, snap).map(|v| json!({"restore": v}))),
                _ => wrap(set_pin(state, id, snap, *action == "pin", body["now"].as_f64().unwrap_or(0.0)).map(|v| json!({"snapshot": v}))),
            }
        }
        _ => (404, json!({"error":"not_found"})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as Proc;

    fn sh(dir: &Path, args: &[&str]) -> String {
        let o = Proc::new("/usr/bin/git").current_dir(dir).args(args).output().unwrap();
        assert!(o.status.success(), "{} {:?}", String::from_utf8_lossy(&o.stderr), args);
        String::from_utf8(o.stdout).unwrap().trim().to_owned()
    }
    struct Fixture { root: PathBuf, state: PathBuf, source: PathBuf, target: PathBuf, branch: String }
    fn fixture() -> Fixture {
        let root = std::env::temp_dir().join(format!("snap-e7-{}", uuid::Uuid::new_v4()));
        let state = root.join("state");
        let source = root.join("source");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&source).unwrap();
        sh(&source, &["init", "-q"]);
        sh(&source, &["config", "user.email", "t@example.invalid"]);
        sh(&source, &["config", "user.name", "T"]);
        fs::write(source.join("a.txt"), "base-a").unwrap();
        fs::write(source.join("b.txt"), "base-b").unwrap();
        fs::write(source.join(".env"), "base-secret").unwrap();
        sh(&source, &["add", "."]);
        sh(&source, &["commit", "-qm", "base"]);
        let base = sh(&source, &["rev-parse", "HEAD"]);
        let agent = json!({"cwd": source.to_string_lossy()});
        let (target, branch) = crate::team_worktree::provision(&state, "run-1", "worker-1", &agent, source.to_str().unwrap(), &base, 1, false).unwrap();
        let db = Connection::open(state.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("team_schema.sql")).unwrap();
        drop(db);
        Fixture { root, state, source, target, branch }
    }
    fn index_hash(target: &Path) -> String {
        let p = sh(target, &["rev-parse", "--git-path", "index"]);
        let path = if Path::new(&p).is_absolute() { PathBuf::from(p) } else { target.join(p) };
        format!("{:x}", Sha256::digest(fs::read(path).unwrap()))
    }
    fn opts(now: f64) -> CaptureOpts {
        CaptureOpts { opt_in: true, now, ..Default::default() }
    }
    fn insert_row(f: &Fixture, id: &str, kind: &str, attempt: Option<&str>, successor: Option<&str>, terminal: Option<(&str, f64)>, protections: &[&str], pinned: bool, created: f64) {
        let db = open(&f.state).unwrap();
        let (tk, ta) = terminal.map(|(k, t)| (Some(k.to_string()), Some(t))).unwrap_or((None, None));
        let expires = retention_expires(kind, tk.as_deref(), ta, created);
        db.execute(
            "INSERT INTO worktree_snapshots(id,run_id,assignment_id,attempt_id,successor_attempt_id,kind,status,branch,head_commit,snapshot_commit,worktree_path,source_repo,pinned,protections,terminal_kind,terminal_at,expires_at,created,updated) VALUES(?1,'run-1','asg',?2,?3,?4,'valid',?5,'cafe','beef',?6,?7,?8,?9,?10,?11,?12,?13,?13)",
            params![id, attempt, successor, kind, f.branch, f.target.to_string_lossy(), f.source.to_string_lossy(), pinned as i64, serde_json::to_string(&protections).unwrap(), tk, ta, expires, created],
        ).unwrap();
    }
    fn status_of(f: &Fixture, id: &str) -> String {
        let db = Connection::open(f.state.join("teams.sqlite3")).unwrap();
        db.query_row("SELECT status FROM worktree_snapshots WHERE id=?1", [id], |r| r.get(0)).unwrap()
    }

    #[test]
    fn concurrent_capture_and_listing_preserve_both_snapshots() {
        let f = fixture();
        fs::write(f.target.join("a.txt"), "changed").unwrap();
        let state = f.state.clone();
        let target = f.target.clone();
        let first = std::thread::spawn(move || capture(&state, "run-1", &target, "periodic", &opts(1000.0)));
        let state = f.state.clone();
        let target = f.target.clone();
        let second = std::thread::spawn(move || capture(&state, "run-1", &target, "periodic", &opts(1001.0)));
        let state = f.state.clone();
        let reader = std::thread::spawn(move || list(&state, "run-1"));
        first.join().unwrap().unwrap();
        second.join().unwrap().unwrap();
        reader.join().unwrap().unwrap();
        assert_eq!(list(&f.state, "run-1").unwrap().len(), 2);
        fs::remove_dir_all(&f.root).unwrap();
    }

    #[test]
    fn rename_and_literal_secret_path_are_safe() {
        let f = fixture();
        fs::write(f.target.join("éfile"), "content").unwrap();
        sh(&f.target, &["add", "éfile"]);
        sh(&f.target, &["commit", "-qm", "add unicode"]);
        sh(&f.target, &["mv", "éfile", "renamed"]);
        fs::create_dir_all(f.target.join(":(glob)")).unwrap();
        fs::write(f.target.join(":(glob)/.env"), "secret").unwrap();
        sh(&f.target, &["--literal-pathspecs", "add", ":(glob)/.env"]);
        let snap = capture(&f.state, "run-1", &f.target, "periodic", &opts(1000.0)).unwrap();
        let commit = snap["snapshotCommit"].as_str().unwrap();
        let names = sh(&f.target, &["ls-tree", "-r", "--name-only", commit]);
        assert!(!names.contains(":(glob)/.env"));
        assert!(names.lines().any(|p| p == "renamed"));
        fs::remove_dir_all(&f.root).unwrap();
    }

    #[test]
    fn non_utf8_changed_path_fails_closed() {
        use std::os::unix::ffi::OsStringExt;
        let f = fixture();
        let name = std::ffi::OsString::from_vec(b"bad-\xff.key".to_vec());
        fs::write(f.target.join(&name), "secret").unwrap();
        let status = std::process::Command::new("git").current_dir(&f.target)
            .arg("add").arg(&name).status().unwrap();
        assert!(status.success());
        assert!(capture(&f.state, "run-1", &f.target, "periodic", &opts(1000.0)).is_err());
        assert!(list(&f.state, "run-1").unwrap().is_empty());
        fs::remove_dir_all(&f.root).unwrap();
    }

    #[test]
    fn opt_in_default_off_and_shared_checkout_denied() {
        let f = fixture();
        let no = CaptureOpts { now: 1000.0, ..Default::default() };
        assert_eq!(capture(&f.state, "run-1", &f.target, "periodic", &no).unwrap_err().0, 403);
        assert_eq!(capture(&f.state, "run-1", &f.source, "periodic", &opts(1000.0)).unwrap_err().0, 403);
        assert!(list(&f.state, "run-1").unwrap().is_empty());
        fs::remove_dir_all(&f.root).unwrap();
    }

    #[test]
    fn capture_preserves_index_exclusions_and_restores_isolated() {
        let f = fixture();
        fs::write(f.target.join("a.txt"), "edit-a").unwrap();
        fs::write(f.target.join("b.txt"), "staged-b").unwrap();
        sh(&f.target, &["add", "b.txt"]);
        fs::write(f.target.join("b.txt"), "edit-b").unwrap();
        fs::write(f.target.join(".env"), "new-secret").unwrap();
        fs::write(f.target.join("untracked.txt"), "nope").unwrap();
        fs::create_dir_all(f.target.join("node_modules/pkg")).unwrap();
        fs::write(f.target.join("node_modules/pkg/x.js"), "gen").unwrap();
        let before = index_hash(&f.target);
        let snap = capture(&f.state, "run-1", &f.target, "periodic", &opts(2000.0)).unwrap();
        assert_eq!(index_hash(&f.target), before, "real index byte-for-byte unchanged");
        assert_eq!(snap["status"], "valid");
        let commit = snap["snapshotCommit"].as_str().unwrap().to_string();
        assert_eq!(sh(&f.target, &["show", &format!("{commit}:a.txt")]), "edit-a");
        assert_eq!(sh(&f.target, &["show", &format!("{commit}:b.txt")]), "edit-b");
        assert_eq!(sh(&f.target, &["show", &format!("{commit}:.env")]), "base-secret", "secret edit excluded");
        assert!(sh(&f.target, &["ls-tree", "-r", "--name-only", &commit]).lines().all(|p| !p.contains("untracked") && !p.contains("node_modules")));
        // Subsequent edit on the original must survive restore untouched.
        fs::write(f.target.join("a.txt"), "after").unwrap();
        let restored = restore_into_isolated(&f.state, "run-1", snap["id"].as_str().unwrap()).unwrap();
        assert_eq!(fs::read_to_string(f.target.join("a.txt")).unwrap(), "after");
        assert_eq!(index_hash(&f.target), before);
        let rpath = PathBuf::from(restored["worktree"].as_str().unwrap());
        assert_ne!(rpath, f.target);
        assert_eq!(fs::read_to_string(rpath.join("a.txt")).unwrap(), "edit-a");
        assert_eq!(fs::read_to_string(rpath.join("b.txt")).unwrap(), "edit-b");
        assert_eq!(sh(&rpath, &["show", ":b.txt"]), "staged-b", "staged index state reconstructed");
        assert!(restored["branch"].as_str().unwrap().starts_with("relay/team/"));
        assert!(!rpath.join(".env").exists() || fs::read_to_string(rpath.join(".env")).unwrap() == "base-secret");
        fs::remove_dir_all(&f.root).unwrap();
    }

    #[test]
    fn discovery_and_restore_reject_missing_or_changed_saved_ref() {
        let f = fixture();
        fs::write(f.target.join("a.txt"), "first").unwrap();
        let o = CaptureOpts { assignment_id: Some("asg".into()), attempt_id: Some("attempt".into()), ..opts(2000.0) };
        let snap = capture(&f.state, "run-1", &f.target, "checkpoint", &o).unwrap();
        let id = snap["id"].as_str().unwrap();
        let db = Connection::open(f.state.join("teams.sqlite3")).unwrap();
        db.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated) VALUES('attempt','run-1','asg',1,'request','p','implementation','running',0,0)", []).unwrap();
        db.execute("INSERT INTO dispatch_provenance(run_id,assignment_id,assignment_revision,source_repo,branch,worktree,created) VALUES('run-1','asg',1,?1,?2,?3,0)", params![f.source.to_string_lossy(), f.branch, f.target.to_string_lossy()]).unwrap();
        drop(db);
        let points = restorable(&f.state, "run-1", Some("asg")).unwrap();
        assert_eq!(points.len(), 1);
        assert_eq!(points[0]["id"], id);
        assert!(restorable(&f.state, "run-1", Some("other")).unwrap().is_empty());
        fs::write(f.target.join("a.txt"), "later").unwrap();
        let restore = restore_into_isolated(&f.state, "run-1", id).unwrap();
        assert_eq!(fs::read_to_string(Path::new(restore["worktree"].as_str().unwrap()).join("a.txt")).unwrap(), "first");
        assert_eq!(fs::read_to_string(f.target.join("a.txt")).unwrap(), "later");
        sh(&f.source, &["update-ref", "-d", &format!("refs/relay-snapshots/{id}")]);
        assert!(restorable(&f.state, "run-1", Some("asg")).unwrap().is_empty());
        assert_eq!(restore_into_isolated(&f.state, "run-1", id).unwrap_err().0, 409);
        assert_eq!(fs::read_to_string(f.target.join("a.txt")).unwrap(), "later");
        fs::remove_dir_all(&f.root).unwrap();
    }

    #[test]
    fn successor_checkpoints_use_its_recorded_worktree() {
        let f = fixture();
        fs::write(f.target.join("a.txt"), "first").unwrap();
        let first = capture(&f.state, "run-1", &f.target, "checkpoint", &opts(2000.0)).unwrap();
        let restored = restore_into_isolated(&f.state, "run-1", first["id"].as_str().unwrap()).unwrap();
        let target = PathBuf::from(restored["worktree"].as_str().unwrap());
        fs::write(f.target.join("a.txt"), "original later").unwrap();
        fs::write(target.join("a.txt"), "successor edit").unwrap();
        let db = Connection::open(f.state.join("teams.sqlite3")).unwrap();
        db.execute_batch("CREATE TABLE team_handoff_workspaces(attempt_id TEXT PRIMARY KEY,snapshot_id TEXT NOT NULL,worktree TEXT NOT NULL,source_repo TEXT NOT NULL,branch TEXT NOT NULL)").unwrap();
        db.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated,replaces_attempt_id) VALUES('next','run-1','asg',1,'handoff:next','p','implementation','running',1,1,'prior')", []).unwrap();
        db.execute("INSERT INTO team_handoff_workspaces VALUES('next',?1,?2,?3,?4)", params![first["id"].as_str(), target.to_string_lossy(), f.source.to_string_lossy(), restored["branch"].as_str()]).unwrap();
        drop(db);
        let snap = capture_for_event(&f.state, "run-1", None, Some("asg"), Some("next"), "periodic", None, 3000.0, true).unwrap().unwrap();
        let commit = snap["snapshotCommit"].as_str().unwrap();
        assert_eq!(sh(&target, &["show", &format!("{commit}:a.txt")]), "successor edit");
        assert_eq!(fs::read_to_string(f.target.join("a.txt")).unwrap(), "original later");
        assert_eq!(restorable(&f.state, "run-1", Some("asg")).unwrap()[0]["id"], snap["id"]);
        assert!(resolve_for_attempt(&f.state, "run-1", "asg", "next", snap["id"].as_str()).is_ok());
        assert!(capture_for_event(&f.state, "run-1", Some(&f.target), Some("asg"), Some("next"), "periodic", None, 3001.0, true).is_err());
        fs::remove_dir_all(&f.root).unwrap();
    }

    #[test]
    fn discovery_ignores_historical_points_without_current_workspace() {
        let f = fixture();
        insert_row(&f, "old", "periodic", Some("old-attempt"), None, None, &[], false, 1000.0);
        let db = Connection::open(f.state.join("teams.sqlite3")).unwrap();
        db.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated) VALUES('current','run-1','asg',1,'req','p','research','running',2,2)", []).unwrap();
        drop(db);
        assert!(restorable(&f.state, "run-1", Some("asg")).unwrap().is_empty());
        fs::remove_dir_all(&f.root).unwrap();
    }

    #[test]
    fn crash_before_publish_leaves_nothing_valid_and_cleans_up() {
        let f = fixture();
        fs::write(f.target.join("a.txt"), "edit").unwrap();
        let before = index_hash(&f.target);
        let o = CaptureOpts { opt_in: true, now: 3000.0, fail_before_publish: true, ..Default::default() };
        assert!(capture(&f.state, "run-1", &f.target, "periodic", &o).is_err());
        assert_eq!(index_hash(&f.target), before);
        assert!(list(&f.state, "run-1").unwrap().is_empty());
        prune(&f.state, 3000.0).unwrap();
        let db = Connection::open(f.state.join("teams.sqlite3")).unwrap();
        let n: i64 = db.query_row("SELECT COUNT(*) FROM worktree_snapshots WHERE status='pending'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
        fs::remove_dir_all(&f.root).unwrap();
    }

    #[test]
    fn prune_keeps_latest_five_periodic_per_attempt() {
        let f = fixture();
        for i in 0..7 {
            insert_row(&f, &format!("p{i}"), "periodic", Some("att-1"), None, None, &[], false, 1000.0 + i as f64);
        }
        prune(&f.state, 9000.0).unwrap();
        assert_eq!(status_of(&f, "p0"), "pruned");
        assert_eq!(status_of(&f, "p1"), "pruned");
        assert_eq!(status_of(&f, "p6"), "valid");
        // History rows survive pruning.
        let db = Connection::open(f.state.join("teams.sqlite3")).unwrap();
        let n: i64 = db.query_row("SELECT COUNT(*) FROM worktree_snapshots", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 7);
        fs::remove_dir_all(&f.root).unwrap();
    }

    #[test]
    fn rolling_prune_bounds_known_running_attempt_but_protects_uncertainty_and_pin() {
        let f = fixture();
        let db = Connection::open(f.state.join("teams.sqlite3")).unwrap();
        for (id, status, outcome) in [("active", "running", "pending"), ("unknown", "submission_unknown", "uncertain")] {
            db.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated,outcome) VALUES(?1,'run-1','asg',1,?1,'p','implementation',?2,0,0,?3)", params![id, status, outcome]).unwrap();
        }
        drop(db);
        for i in 0..7 {
            insert_row(&f, &format!("active-{i}"), "periodic", Some("active"), None, None, &[], i == 0, 1000.0 + i as f64);
            insert_row(&f, &format!("unknown-{i}"), "periodic", Some("unknown"), None, None, &[], false, 1000.0 + i as f64);
        }
        prune(&f.state, 9000.0).unwrap();
        assert_eq!(status_of(&f, "active-0"), "valid", "pin protects an older snapshot");
        assert_eq!(status_of(&f, "active-1"), "pruned");
        assert_eq!(status_of(&f, "active-2"), "valid");
        assert_eq!(status_of(&f, "unknown-0"), "valid");
        fs::remove_dir_all(&f.root).unwrap();
    }

    #[test]
    fn prune_final_windows_pin_overlap_and_unpin() {
        let f = fixture();
        let t = 10_000.0;
        insert_row(&f, "fin-ok", "final", Some("a1"), None, Some(("completed", t)), &["final"], false, t);
        insert_row(&f, "fin-fail", "final", Some("a2"), None, Some(("failed", t)), &["final"], false, t);
        insert_row(&f, "fin-abandoned", "final", Some("a3"), None, Some(("abandoned", t)), &["final"], false, t);
        insert_row(&f, "overlap", "final", Some("a4"), None, Some(("completed", t)), &["pin", "final"], true, t);
        prune(&f.state, t + FINAL_OK_SECS + 1.0).unwrap();
        assert_eq!(status_of(&f, "fin-ok"), "pruned");
        assert_eq!(status_of(&f, "fin-fail"), "valid");
        assert_eq!(status_of(&f, "overlap"), "valid", "pin still protects past final expiry");
        prune(&f.state, t + FINAL_FAILURE_SECS + 1.0).unwrap();
        assert_eq!(status_of(&f, "fin-fail"), "pruned");
        assert_eq!(status_of(&f, "overlap"), "valid");
        set_pin(&f.state, "run-1", "overlap", false, t).unwrap();
        prune(&f.state, t + FINAL_FAILURE_SECS + 2.0).unwrap();
        assert_eq!(status_of(&f, "overlap"), "pruned", "once every protection releases it prunes");
        assert_eq!(status_of(&f, "fin-abandoned"), "valid");
        prune(&f.state, t + FINAL_ABANDONED_SECS + 1.0).unwrap();
        assert_eq!(status_of(&f, "fin-abandoned"), "pruned");
        fs::remove_dir_all(&f.root).unwrap();
    }

    #[test]
    fn handoff_and_unknown_execution_never_expire_early() {
        let f = fixture();
        let t = 20_000.0;
        insert_row(&f, "hand", "handoff", Some("att-old"), None, Some(("completed", t)), &["handoff"], false, t);
        let db = Connection::open(f.state.join("teams.sqlite3")).unwrap();
        db.execute("UPDATE worktree_snapshots SET expires_at=?1 WHERE id='hand'", [t + 10.0]).unwrap();
        db.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated,outcome) VALUES('att-old','run-1','asg',1,'r1','p','implementation','submission_unknown',0,0,'uncertain')", []).unwrap();
        drop(db);
        prune(&f.state, t + 1_000_000.0).unwrap();
        assert_eq!(status_of(&f, "hand"), "valid", "unknown execution blocks expiry");
        let db = Connection::open(f.state.join("teams.sqlite3")).unwrap();
        db.execute("UPDATE attempts SET status='completed',outcome='succeeded' WHERE id='att-old'", []).unwrap();
        drop(db);
        prune(&f.state, t + 1_000_000.0).unwrap();
        assert_eq!(status_of(&f, "hand"), "valid", "handoff protected until successor exists");
        let db = Connection::open(f.state.join("teams.sqlite3")).unwrap();
        db.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated,outcome,replaces_attempt_id,authorization_generation) VALUES('att-new','run-1','asg',1,'r2','p','implementation','completed',0,0,'succeeded','att-old',2)", []).unwrap();
        drop(db);
        prune(&f.state, t + 1_000_000.0).unwrap();
        assert_eq!(status_of(&f, "hand"), "pruned", "expired handoff prunes once successor exists");
        fs::remove_dir_all(&f.root).unwrap();
    }

    #[test]
    fn exclusion_policy_covers_secrets_generated_and_paths() {
        assert_eq!(excluded(".env"), Some("secret"));
        assert_eq!(excluded("sub/.env.local"), Some("secret"));
        assert_eq!(excluded("certs/key.pem"), Some("secret"));
        assert_eq!(excluded("a/target/x"), Some("generated"));
        assert_eq!(excluded("node_modules/pkg/i.js"), Some("generated"));
        assert_eq!(excluded(".env.example"), None);
        assert_eq!(excluded("src/main.rs"), None);
    }

    #[test]
    fn route_list_capture_pin_restore() {
        let f = fixture();
        let (code, body) = route("GET", "/v1/teams/run-1/snapshots", &json!({}), &f.state);
        assert_eq!(code, 200);
        assert_eq!(body["snapshots"].as_array().unwrap().len(), 0);
        fs::write(f.target.join("a.txt"), "via-route").unwrap();
        let (code, body) = route("POST", "/v1/teams/run-1/snapshots", &json!({"worktree":f.target,"kind":"periodic","optIn":true,"now":4000.0,"assignmentId":"asg"}), &f.state);
        assert_eq!(code, 200, "{body}");
        let id = body["snapshot"]["id"].as_str().unwrap().to_string();
        let (code, body) = route("POST", &format!("/v1/teams/run-1/snapshots/{id}/pin"), &json!({}), &f.state);
        assert_eq!(code, 200);
        assert_eq!(body["snapshot"]["pinned"], true);
        let (code, body) = route("POST", &format!("/v1/teams/run-1/snapshots/{id}/restore"), &json!({}), &f.state);
        assert_eq!(code, 200, "{body}");
        assert!(Path::new(body["restore"]["worktree"].as_str().unwrap()).join("a.txt").exists());
        let (code, _) = route("POST", "/v1/teams/run-1/snapshots", &json!({"worktree":f.source,"optIn":true}), &f.state);
        assert_eq!(code, 403, "shared checkout refused on route too");
        fs::remove_dir_all(&f.root).unwrap();
    }
}
