use serde_json::{json, Value};
use std::{
    fs,
    io::Read,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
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
    let db = match crate::teams::db::open_read(state.join(crate::stores::TEAMS)) {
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

// ---- Structured periodic checkpoints (#880, E6) ----
//
// Storage is a lazily created table in the existing teams.sqlite3, owned
// solely by this module (no teams/schema.sql / teams/db.rs edits). Each row is
// inserted in one IMMEDIATE transaction, so an interrupted write rolls back
// whole and never exposes a partial checkpoint. Evidence is built from a
// whitelist of durable fields only: no prompts, results, file content,
// secrets, or absolute paths outside recorded provenance.

pub const TRIGGERS: [&str; 10] = [
    "periodic",
    "dispatch",
    "handoff",
    "cancellation_requested",
    "completed",
    "failed",
    "cancelled",
    "uncertain",
    "reconciled",
    "resume",
];

fn real_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

pub(crate) fn ensure_table(db: &rusqlite::Connection) -> Result<(), String> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS structured_checkpoints(
            run_id TEXT NOT NULL, assignment_id TEXT NOT NULL, attempt_id TEXT,
            seq INTEGER NOT NULL, trigger TEXT NOT NULL, created REAL NOT NULL,
            digest TEXT NOT NULL, evidence TEXT NOT NULL,
            PRIMARY KEY(run_id, assignment_id, seq));
         CREATE INDEX IF NOT EXISTS structured_checkpoints_lookup
            ON structured_checkpoints(run_id, assignment_id, seq);",
    )
    .map_err(|e| e.to_string())
}

fn fnv_digest(text: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in text.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("fnv1a:{hash:016x}")
}

fn valid_ref(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.contains("..")
        && !unsafe_path(s)
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn collect_refs(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => {
            if valid_ref(s) && !out.iter().any(|x| x == s) && out.len() < 32 {
                out.push(s.clone());
            }
        }
        Value::Array(xs) => {
            for x in xs {
                collect_refs(x, out);
            }
        }
        Value::Object(m) => {
            for k in ["outputObjectId", "output_object_id", "resourceRef", "versionId", "resourceRefs"] {
                if let Some(child) = m.get(k) {
                    collect_refs(child, out);
                }
            }
        }
        _ => {}
    }
}
fn ref_candidates(extra: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for k in ["outputObjectId", "output_object_id", "resourceRef", "resourceRefs"] {
        if let Some(v) = extra.get(k) {
            collect_refs(v, &mut out);
        }
    }
    // Immutable refs carried in a recorded result JSON, when supplied.
    if let Some(r) = extra.get("result").and_then(Value::as_str) {
        if let Ok(parsed) = serde_json::from_str::<Value>(r) {
            collect_refs(&parsed, &mut out);
        }
    }
    out
}

fn basename(p: &str) -> Option<String> {
    Path::new(p)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty() && n.len() <= 128 && !n.contains('/'))
}

fn opt_text(
    db: &rusqlite::Connection,
    sql: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Option<String> {
    db.query_row(sql, params, |r| r.get::<_, Option<String>>(0))
        .ok()
        .flatten()
}

fn opt_real(
    db: &rusqlite::Connection,
    sql: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Option<f64> {
    db.query_row(sql, params, |r| r.get::<_, Option<f64>>(0))
        .ok()
        .flatten()
}

/// Whitelisted evidence for one assignment: latest attempt identity/status,
/// participant scope, and recorded provenance (repo basename, branch, base
/// commit). Raw prompt/result text is never read into evidence.
fn build_evidence(
    db: &rusqlite::Connection,
    run: &str,
    assignment: &str,
    attempt_id: Option<&str>,
    extra: &Value,
) -> Value {
    let attempt = attempt_id
        .map(str::to_owned)
        .or_else(|| {
            db.query_row(
                "SELECT id FROM attempts WHERE run_id=?1 AND assignment_id=?2 ORDER BY created DESC, rowid DESC LIMIT 1",
                [run, assignment],
                |r| r.get::<_, String>(0),
            )
            .ok()
        });
    let mut ev = json!({"runId": run, "assignmentId": assignment, "taskId": assignment});
    if let Some(a) = &attempt {
        ev["attemptId"] = json!(a);
        if let Some(s) = opt_text(db, "SELECT status FROM attempts WHERE run_id=?1 AND id=?2", &[&run, &a]) {
            ev["attemptStatus"] = json!(s);
        }
        if let Some(s) = opt_text(db, "SELECT outcome FROM attempts WHERE run_id=?1 AND id=?2", &[&run, &a]) {
            ev["attemptOutcome"] = json!(s);
        }
        if let Some(w) = opt_text(db, "SELECT worker FROM attempts WHERE run_id=?1 AND id=?2", &[&run, &a]) {
            ev["worker"] = json!(w);
        }
        if let Some(t) = opt_real(db, "SELECT updated FROM attempts WHERE run_id=?1 AND id=?2", &[&run, &a]) {
            ev["attemptUpdated"] = json!(t);
        }
        if let Some(g) = db.query_row("SELECT authorization_generation FROM attempts WHERE run_id=?1 AND id=?2", rusqlite::params![run, a], |r| r.get::<_, i64>(0)).ok() {
            ev["authorizationGeneration"] = json!(g);
        }
    }
    if let Some(p) = opt_text(db, "SELECT participant_id FROM assignments WHERE run_id=?1 AND id=?2", &[&run, &assignment.to_owned()]) {
        ev["participantId"] = json!(p);
    }
    if let Some(rev) = db.query_row("SELECT revision FROM assignments WHERE run_id=?1 AND id=?2", [run, assignment], |r| r.get::<_, i64>(0)).ok() {
        ev["assignmentRevision"] = json!(rev);
    }
    // Provenance: basename + branch + base commit only (no absolute path).
    if let Some(src) = opt_text(db, "SELECT source_repo FROM dispatch_provenance WHERE run_id=?1 AND assignment_id=?2 ORDER BY assignment_revision DESC LIMIT 1", &[&run, &assignment.to_owned()]) {
        if let Some(name) = basename(&src) {
            ev["sourceRepoName"] = json!(name);
        }
    }
    for (col, key) in [("branch", "branch"), ("base_commit", "baseCommit")] {
        if let Some(v) = opt_text(db, &format!("SELECT {col} FROM dispatch_provenance WHERE run_id=?1 AND assignment_id=?2 ORDER BY assignment_revision DESC LIMIT 1"), &[&run, &assignment.to_owned()]) {
            if !v.is_empty() && v.len() <= 256 && !v.contains(['\n', '\r', '\0']) {
                ev[key] = json!(v);
            }
        }
    }
    let refs = ref_candidates(extra);
    if !refs.is_empty() {
        ev["resourceRefs"] = json!(refs);
    }
    ev
}

fn insert_checkpoint(
    db: &rusqlite::Connection,
    run: &str,
    assignment: &str,
    attempt_id: Option<&str>,
    trigger: &str,
    now: f64,
    evidence: &Value,
) -> Result<Value, String> {
    let digest = fnv_digest(&evidence.to_string());
    db.execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| e.to_string())?;
    let result = (|| {
        let seq: i64 = db.query_row(
            "SELECT COALESCE(MAX(seq),0)+1 FROM structured_checkpoints WHERE run_id=?1 AND assignment_id=?2",
            [run, assignment],
            |r| r.get(0),
        )?;
        db.execute(
            "INSERT INTO structured_checkpoints(run_id,assignment_id,attempt_id,seq,trigger,created,digest,evidence) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            rusqlite::params![run, assignment, attempt_id, seq, trigger, now, digest, evidence.to_string()],
        )?;
        Ok::<Value, rusqlite::Error>(json!({
            "taskId": assignment, "assignmentId": assignment, "runId": run,
            "attemptId": attempt_id, "sequence": seq, "seq": seq,
            "trigger": trigger, "createdAt": now, "digest": digest,
            "evidence": evidence,
            "replaySafe": false,
            "sideEffectNote": "A checkpoint is not proof that external side effects are safe to repeat; replay safety is unknown.",
        }))
    })();
    match result {
        Ok(v) => {
            db.execute_batch("COMMIT").map_err(|e| e.to_string())?;
            Ok(v)
        }
        Err(e) => {
            let _ = db.execute_batch("ROLLBACK");
            Err(e.to_string())
        }
    }
}

fn open_db(state: &Path) -> Result<Option<rusqlite::Connection>, String> {
    let path = state.join(crate::stores::TEAMS);
    if !path.is_file() {
        return Ok(None);
    }
    let db = crate::teams::db::open_write(&path).map_err(|e| e.to_string())?;
    ensure_table(&db)?;
    Ok(Some(db))
}

/// Capture one checkpoint now for a meaningful transition. Always writes a
/// new monotonic sequence (immediate events are never deduped away).
pub fn capture_event(
    state: &Path,
    run: &str,
    assignment: &str,
    attempt_id: Option<&str>,
    trigger: &str,
    now: f64,
    extra: &Value,
) -> Result<Value, String> {
    if !TRIGGERS.contains(&trigger) {
        return Err(format!("invalid checkpoint trigger: {trigger}"));
    }
    let Some(db) = open_db(state)? else {
        return Err("team database not found".into());
    };
    let evidence = build_evidence(&db, run, assignment, attempt_id, extra);
    let attempt = evidence.get("attemptId").and_then(Value::as_str).map(str::to_owned);
    let record = insert_checkpoint(&db, run, assignment, attempt.as_deref(), trigger, now, &evidence)?;
    let (snapshot_kind, terminal_kind) = match trigger {
        "periodic" => ("periodic", None),
        "handoff" => ("handoff", None),
        "completed" => ("final", Some("completed")),
        "failed" => ("final", Some("failed")),
        "cancelled" => ("final", Some("cancelled")),
        "uncertain" => ("final", None),
        _ => ("checkpoint", None),
    };
    let _ = crate::teams::snapshot::capture_for_event(
        state,
        run,
        None,
        Some(assignment),
        attempt.as_deref().or(attempt_id),
        snapshot_kind,
        terminal_kind,
        now,
        false,
    );
    Ok(record)
}

/// Periodic capture with an explicit interval. Due when `now - anchor >=
/// interval`, anchor being the last checkpoint time, else the attempt
/// creation time. Unchanged state (same digest as last checkpoint) writes
/// nothing. Returns the number of checkpoints written. No heartbeat, wake,
/// model turn, or process launch is involved.
pub fn capture_due_interval(state: &Path, interval_seconds: i64, now: f64) -> Result<usize, String> {
    capture_due_interval_inner(state, interval_seconds, now, false)
}

fn capture_due_interval_inner(state: &Path, interval_seconds: i64, now: f64, explicit_opt_in: bool) -> Result<usize, String> {
    let interval = interval_seconds.clamp(1, 86400) as f64;
    let Some(db) = open_db(state)? else {
        return Ok(0);
    };
    let assignments: Vec<(String, String, f64)> = match db.prepare("SELECT run_id,id,updated FROM assignments") {
        Err(_) => Vec::new(),
        Ok(mut stmt) => {
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)));
            match rows {
                Err(e) => return Err(e.to_string()),
                Ok(rows) => rows.collect::<Result<_, _>>().map_err(|e| e.to_string())?,
            }
        }
    };
    let mut written = 0;
    for (run, assignment, a_updated) in assignments {
        let attempt_created = opt_real(&db, "SELECT created FROM attempts WHERE run_id=?1 AND assignment_id=?2 ORDER BY created DESC, rowid DESC LIMIT 1", &[&run, &assignment]);
        let Some(_created) = attempt_created else { continue };
        let evidence = build_evidence(&db, &run, &assignment, None, &json!({}));
        let digest = fnv_digest(&evidence.to_string());
        let last: Option<(i64, f64, String)> = db
            .query_row(
                "SELECT seq,created,digest FROM structured_checkpoints WHERE run_id=?1 AND assignment_id=?2 ORDER BY seq DESC LIMIT 1",
                [&run, &assignment],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok();
        let anchor = match &last {
            Some((_, created, _)) => *created,
            None => attempt_created.unwrap_or(a_updated),
        };
        if now - anchor < interval {
            continue;
        }
        // Snapshot scheduling is independent of metadata digest: the worktree
        // can change while the assignment evidence remains identical. Use the
        // last successful periodic snapshot to bound writes to the interval.
        let last_snapshot = opt_real(&db, "SELECT MAX(created) FROM worktree_snapshots WHERE run_id=?1 AND assignment_id=?2 AND kind='periodic' AND status='valid'", &[&run, &assignment]);
        if last_snapshot.is_none_or(|created| now - created >= interval) {
            let attempt = evidence.get("attemptId").and_then(Value::as_str);
            if matches!(crate::teams::snapshot::capture_for_event(state, &run, None, Some(&assignment), attempt, "periodic", None, now, explicit_opt_in), Ok(Some(_))) {
                // A successful capture initializes the store; prune only Relay
                // snapshot refs according to its existing retention policy.
                let _ = crate::teams::snapshot::prune(state, now);
            }
        }
        if last.as_ref().is_some_and(|(_, _, d)| *d == digest) {
            continue;
        }
        let attempt = evidence.get("attemptId").and_then(Value::as_str).map(str::to_owned);
        insert_checkpoint(&db, &run, &assignment, attempt.as_deref(), "periodic", now, &evidence)?;
        written += 1;
    }
    Ok(written)
}

/// Periodic capture resolving the owner-configured interval per task from
/// preferences (default 900s = 15 minutes). The registry is accepted for
/// symmetry with `inspect` and future E7 hooks; periodic capture reads no
/// worker state and launches nothing.
pub fn capture_due(state: &Path, _registry: &[Value], now: f64) -> Result<usize, String> {
    // Resolve once globally; per-task narrowing is applied inside via the
    // explicit-interval core when callers supply it. Default: 900s.
    let interval = crate::preferences::effective(None, None, None)
        .map(|v| crate::preferences::checkpoint_interval_seconds(&v))
        .unwrap_or(crate::preferences::CHECKPOINT_INTERVAL_DEFAULT_SECONDS);
    capture_due_interval(state, interval, now)
}

/// Background tick for service startup: sleeps between ticks, then runs the
/// same `capture_due` the fake-clock tests call with explicit `now`.
pub fn spawn_periodic(state: PathBuf, registry: Vec<Value>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(60));
        let _ = capture_due(&state, &registry, real_now());
    })
}

fn row_to_json(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let evidence: String = r.get(6)?;
    Ok(json!({
        "runId": r.get::<_, String>(0)?,
        "assignmentId": r.get::<_, String>(1)?,
        "taskId": r.get::<_, String>(1)?,
        "attemptId": r.get::<_, Option<String>>(2)?,
        "sequence": r.get::<_, i64>(3)?,
        "seq": r.get::<_, i64>(3)?,
        "trigger": r.get::<_, String>(4)?,
        "createdAt": r.get::<_, f64>(5)?,
        "digest": r.get::<_, String>(7)?,
        "evidence": serde_json::from_str::<Value>(&evidence).unwrap_or(Value::Null),
        "replaySafe": false,
        "sideEffectNote": "A checkpoint is not proof that external side effects are safe to repeat; replay safety is unknown.",
    }))
}

pub fn list_checkpoints(
    state: &Path,
    run: &str,
    assignment: Option<&str>,
    trigger: Option<&str>,
    limit: usize,
) -> Result<Value, (u16, Value)> {
    let path = state.join(crate::stores::TEAMS);
    let interval = crate::preferences::effective(None, None, assignment)
        .map(|v| crate::preferences::checkpoint_interval_seconds(&v))
        .unwrap_or(crate::preferences::CHECKPOINT_INTERVAL_DEFAULT_SECONDS);
    let snapshots = if let Some(assignment) = assignment {
        crate::teams::snapshot::restorable(state, run, Some(assignment))?
    } else { Vec::new() };
    let latest = snapshots.first().cloned();
    let empty = |run: &str| {
        json!({"runId": run, "checkpoints": [], "restorableSnapshots": snapshots, "latestRestorableSnapshot": latest,
               "checkpointIntervalSeconds": interval,
               "checkpointIntervalMinutes": crate::preferences::checkpoint_interval_minutes(interval)})
    };
    let Ok(db) = crate::teams::db::open_read(&path) else {
        return Ok(empty(run));
    };
    let exists: bool = db
        .query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='structured_checkpoints')", [], |r| r.get(0))
        .unwrap_or(false);
    if !exists {
        return Ok(empty(run));
    }
    let limit = limit.clamp(1, 500);
    let mut sql = String::from(
        "SELECT run_id,assignment_id,attempt_id,seq,trigger,created,evidence,digest FROM structured_checkpoints WHERE run_id=?1",
    );
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(run.to_owned())];
    if let Some(a) = assignment {
        sql.push_str(" AND assignment_id=?2");
        params.push(Box::new(a.to_owned()));
    }
    if let Some(t) = trigger {
        sql.push_str(&format!(" AND trigger=?{}", params.len() + 1));
        params.push(Box::new(t.to_owned()));
    }
    sql.push_str(&format!(" ORDER BY assignment_id,seq LIMIT {}", limit));
    let refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|p| p.as_ref()).collect();
    let mut stmt = db.prepare(&sql).map_err(|e| (500, json!({"error":"internal_error","message":e.to_string()})))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(refs.iter()), row_to_json)
        .map_err(|e| (500, json!({"error":"internal_error","message":e.to_string()})))?;
    let mut checkpoints = Vec::new();
    for row in rows {
        checkpoints.push(row.map_err(|e| (500, json!({"error":"internal_error","message":e.to_string()})))?);
    }
    Ok(json!({"runId": run, "checkpoints": checkpoints, "restorableSnapshots": snapshots, "latestRestorableSnapshot": latest,
              "checkpointIntervalSeconds": interval,
              "checkpointIntervalMinutes": crate::preferences::checkpoint_interval_minutes(interval)}))
}

/// Owner route body for POST /v1/teams/{id}/checkpoints (explicit capture
/// for execution events and tests). `now` in the body is the fake-clock
/// seam; real callers omit it.
pub fn capture_route(state: &Path, run: &str, body: &Value) -> (u16, Value) {
    let Some(assignment) = body.get("assignmentId").and_then(Value::as_str) else {
        return (400, json!({"error":"invalid_request","message":"assignmentId is required"}));
    };
    let trigger = body.get("trigger").and_then(Value::as_str).unwrap_or("periodic");
    if !TRIGGERS.contains(&trigger) {
        return (400, json!({"error":"invalid_trigger","message":format!("unknown checkpoint trigger: {trigger}")}));
    }
    let now = body.get("now").and_then(Value::as_f64).unwrap_or_else(real_now);
    let attempt = body.get("attemptId").and_then(Value::as_str);
    match capture_event(state, run, assignment, attempt, trigger, now, body) {
        Ok(record) => (201, json!({"checkpoint": record})),
        Err(e) => (400, json!({"error":"checkpoint_error","message":e})),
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
        let dir = crate::testing::temp_dir().join(format!("checkpoint-{}", uuid::Uuid::new_v4()));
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

    fn seed_state() -> PathBuf {
        let dir = crate::testing::temp_dir().join(format!("ckpt880-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(
            "CREATE TABLE assignments(id TEXT PRIMARY KEY,run_id TEXT NOT NULL,participant_id TEXT NOT NULL,revision INTEGER NOT NULL DEFAULT 1,updated REAL NOT NULL);
             CREATE TABLE attempts(id TEXT PRIMARY KEY,run_id TEXT NOT NULL,assignment_id TEXT NOT NULL,status TEXT NOT NULL,worker TEXT,request_id TEXT NOT NULL DEFAULT 'req',assignment_revision INTEGER NOT NULL DEFAULT 1,replaces_attempt_id TEXT,authorization_generation INTEGER NOT NULL DEFAULT 1,outcome TEXT NOT NULL DEFAULT 'pending',created REAL NOT NULL,updated REAL NOT NULL);
             CREATE TABLE participants(run_id TEXT NOT NULL,id TEXT NOT NULL,role TEXT NOT NULL);
             CREATE TABLE dispatch_provenance(run_id TEXT NOT NULL,assignment_id TEXT NOT NULL,assignment_revision INTEGER NOT NULL,source_repo TEXT,base_commit TEXT,branch TEXT,worktree TEXT);
             INSERT INTO assignments VALUES('a1','run1','w1',1,1000);
             INSERT INTO attempts(id,run_id,assignment_id,status,worker,authorization_generation,outcome,created,updated) VALUES('at1','run1','a1','running','w1',1,'pending',1000,1000);
             INSERT INTO dispatch_provenance VALUES('run1','a1',1,'/srv/repos/demo','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','relay/team/x/y','/srv/worktrees/y');",
        )
        .unwrap();
        drop(db);
        // Canonicalize so SQLITE_OPEN_NOFOLLOW sees no symlink components.
        fs::canonicalize(&dir).unwrap()
    }
    fn count(state: &Path) -> usize {
        list_checkpoints(state, "run1", None, None, 100).unwrap()["checkpoints"].as_array().unwrap().len()
    }
    fn touch(state: &Path, updated: f64, status: &str) {
        let db = rusqlite::Connection::open(state.join("teams.sqlite3")).unwrap();
        db.execute("UPDATE attempts SET updated=?1,status=?2 WHERE id='at1'", rusqlite::params![updated, status]).unwrap();
    }

    #[test]
    fn periodic_no_5min_default_changed_at_15min_and_unchanged_skips() {
        let state = seed_state();
        // 5 minutes after attempt creation: nothing periodic (default 900s).
        assert_eq!(capture_due_interval(&state, 900, 1300.0).unwrap(), 0);
        assert_eq!(count(&state), 0);
        // State changed, then the 15-minute tick writes exactly one.
        touch(&state, 1500.0, "running");
        assert_eq!(capture_due_interval(&state, 900, 1900.0).unwrap(), 1);
        let listed = list_checkpoints(&state, "run1", None, None, 100).unwrap();
        assert_eq!(listed["checkpointIntervalSeconds"], 900);
        assert_eq!(listed["checkpointIntervalMinutes"], 15);
        let cp = &listed["checkpoints"][0];
        assert_eq!(cp["trigger"], "periodic");
        assert_eq!(cp["sequence"], 1);
        assert_eq!(cp["taskId"], "a1");
        assert_eq!(cp["attemptId"], "at1");
        assert_eq!(cp["replaySafe"], false);
        assert_eq!(cp["evidence"]["branch"], "relay/team/x/y");
        assert_eq!(cp["evidence"]["sourceRepoName"], "demo");
        // Unchanged state at the next due tick writes nothing.
        assert_eq!(capture_due_interval(&state, 900, 2800.0).unwrap(), 0);
        assert_eq!(count(&state), 1);
        // A later change writes again at the next due tick.
        touch(&state, 2700.0, "running");
        assert_eq!(capture_due_interval(&state, 900, 2800.0).unwrap(), 1);
        assert_eq!(count(&state), 2);
        fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn periodic_owner_override_60s_changes_due_time() {
        let state = seed_state();
        touch(&state, 1050.0, "running");
        assert_eq!(capture_due_interval(&state, 60, 1059.0).unwrap(), 0);
        assert_eq!(capture_due_interval(&state, 60, 1060.0).unwrap(), 1);
        fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn periodic_snapshots_capture_worktree_only_changes_at_interval() {
        let state = seed_state();
        let source = state.join("source");
        fs::create_dir(&source).unwrap();
        git_ok(&source, &["init", "-q"]);
        git_ok(&source, &["config", "user.email", "test@example.invalid"]);
        git_ok(&source, &["config", "user.name", "Test"]);
        fs::write(source.join("file"), "base").unwrap();
        git_ok(&source, &["add", "."]);
        git_ok(&source, &["commit", "-qm", "base"]);
        let base = git_ok(&source, &["rev-parse", "HEAD"]);
        let (target, branch) = crate::teams::worktree::provision(&state, "run1", "w1", &json!({"cwd": source}), source.to_str().unwrap(), &base, 1, false).unwrap();
        let db = rusqlite::Connection::open(state.join("teams.sqlite3")).unwrap();
        db.execute("UPDATE dispatch_provenance SET worktree=?1,source_repo=?2,branch=?3 WHERE assignment_id='a1'", rusqlite::params![target.to_str().unwrap(), source.to_str().unwrap(), branch]).unwrap();
        drop(db);
        fs::write(target.join("file"), "first").unwrap();
        assert_eq!(capture_due_interval_inner(&state, 60, 1060.0, true).unwrap(), 1);
        fs::write(target.join("file"), "second").unwrap();
        assert_eq!(capture_due_interval_inner(&state, 60, 1119.0, true).unwrap(), 0);
        assert_eq!(capture_due_interval_inner(&state, 60, 1120.0, true).unwrap(), 0);
        let db = rusqlite::Connection::open(state.join("teams.sqlite3")).unwrap();
        let commits: Vec<String> = db.prepare("SELECT snapshot_commit FROM worktree_snapshots WHERE status='valid' ORDER BY created").unwrap()
            .query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(commits.len(), 2);
        assert_eq!(git_ok(&target, &["show", &format!("{}:file", commits[0])]), "first");
        assert_eq!(git_ok(&target, &["show", &format!("{}:file", commits[1])]), "second");
        drop(db);
        for i in 3..=6 {
            fs::write(target.join("file"), format!("version-{i}")).unwrap();
            assert_eq!(capture_due_interval_inner(&state, 60, 1000.0 + 60.0 * i as f64, true).unwrap(), 0);
        }
        let db = rusqlite::Connection::open(state.join("teams.sqlite3")).unwrap();
        let valid: i64 = db.query_row("SELECT COUNT(*) FROM worktree_snapshots WHERE status='valid'", [], |r| r.get(0)).unwrap();
        let pruned: i64 = db.query_row("SELECT COUNT(*) FROM worktree_snapshots WHERE status='pruned'", [], |r| r.get(0)).unwrap();
        assert_eq!((valid, pruned), (5, 1));
        assert_eq!(fs::read_to_string(target.join("file")).unwrap(), "version-6");
        drop(db);
        fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn immediate_events_write_monotonic_sequences() {
        let state = seed_state();
        for (i, trigger) in ["handoff", "cancellation_requested", "completed"].iter().enumerate() {
            let rec = capture_event(&state, "run1", "a1", Some("at1"), trigger, 1100.0 + i as f64 * 100.0, &json!({})).unwrap();
            assert_eq!(rec["sequence"], (i + 1) as i64);
            assert_eq!(rec["trigger"], *trigger);
        }
        assert!(capture_event(&state, "run1", "a1", None, "bogus", 1400.0, &json!({})).is_err());
        let handoffs = list_checkpoints(&state, "run1", Some("a1"), Some("handoff"), 100).unwrap();
        assert_eq!(handoffs["checkpoints"].as_array().unwrap().len(), 1);
        assert_eq!(count(&state), 3);
        fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn interrupted_write_rolls_back_and_next_capture_recovers() {
        let state = seed_state();
        {
            let db = crate::teams::db::open_write(state.join("teams.sqlite3")).unwrap();
            ensure_table(&db).unwrap();
            db.execute_batch("BEGIN IMMEDIATE").unwrap();
            db.execute("INSERT INTO structured_checkpoints VALUES('run1','a1','at1',1,'periodic',1000,'fnv1a:partial','{}')", []).unwrap();
            db.execute_batch("ROLLBACK").unwrap();
        }
        assert_eq!(count(&state), 0);
        let rec = capture_event(&state, "run1", "a1", None, "periodic", 2000.0, &json!({})).unwrap();
        assert_eq!(rec["sequence"], 1);
        assert_eq!(count(&state), 1);
        fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn evidence_excludes_raw_content_and_secrets_but_keeps_valid_refs() {
        let state = seed_state();
        let extra = json!({
            "prompt": "RAW-PROMPT-SECRET", "secret": "RAW-SECRET-TOKEN",
            "outputObjectId": "obj-123",
            "resourceRefs": ["art_1", "bad/path/.env", "../escape", "ok-2"],
            "result": "{\"outputObjectId\":\"obj-from-result\"}"
        });
        let rec = capture_event(&state, "run1", "a1", Some("at1"), "completed", 1500.0, &extra).unwrap();
        let text = serde_json::to_string(&rec).unwrap();
        assert!(!text.contains("RAW-PROMPT-SECRET"), "{text}");
        assert!(!text.contains("RAW-SECRET-TOKEN"), "{text}");
        assert!(!text.contains("bad/path"), "{text}");
        assert!(!text.contains("escape"), "{text}");
        assert!(!text.contains("/srv/repos/demo"), "{text}");
        assert_eq!(rec["evidence"]["resourceRefs"], json!(["obj-123", "art_1", "ok-2", "obj-from-result"]));
        assert_eq!(rec["replaySafe"], false);
        fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn terminal_dispatch_persist_writes_an_immediate_sanitized_checkpoint() {
        let dir = crate::testing::temp_dir().join(format!("checkpoint-hook-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        db.execute_batch(
            "INSERT INTO runs VALUES('run','objective','lead','build',NULL,1,0,'{}',1000,1000,NULL);
             INSERT INTO assignments(id,run_id,participant_id,text,dependencies,updated,purpose,revision,dependency_revisions) VALUES('asg','run','worker','do work','[]',1000,'implementation',1,'{}');
             INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,task_id,created,updated,worker,authorization_generation,outcome) VALUES('attempt','run','asg',1,'req','secret prompt','implementation','running','task-1',1000,1000,'worker',1,'pending');",
        )
        .unwrap();
        drop(db);
        crate::teams::dispatch::persist(
            &dir,
            "run",
            "attempt",
            Some("task-1"),
            "completed",
            Some(&json!({"output":"secret output","task_status":"completed"})),
        )
        .unwrap();
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        let (trigger, evidence): (String, String) = db
            .query_row(
                "SELECT trigger,evidence FROM structured_checkpoints WHERE run_id='run' AND assignment_id='asg'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(trigger, "completed");
        let value: Value = serde_json::from_str(&evidence).unwrap();
        assert_eq!(value["attemptId"], "attempt");
        assert_eq!(value["attemptStatus"], "completed");
        assert_eq!(value["attemptOutcome"], "succeeded");
        assert!(!evidence.contains("secret output"));
        assert!(!evidence.contains("secret prompt"));
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

}
