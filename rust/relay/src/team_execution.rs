use serde_json::{json, Value};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const TABLE: &str = "team_execution_processes";

/// Lazy, idempotent process-evidence table in the existing teams database.
/// Kept out of team_schema.sql / team_db.rs on purpose (#895).
pub fn ensure_schema(db: &rusqlite::Connection) -> Result<(), String> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS team_execution_processes(
          attempt_id TEXT PRIMARY KEY,
          run_id TEXT NOT NULL,
          assignment_id TEXT NOT NULL,
          pid INTEGER NOT NULL,
          pgid INTEGER NOT NULL,
          started_at REAL NOT NULL
        );",
    )
    .map_err(|e| format!("create {TABLE}: {e}"))
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Record the local adapter child as the attempt's writer process group.
/// The adapter spawns with `.process_group(0)`, so pgid equals the child pid.
pub fn record_spawn(
    state: &Path,
    run: &str,
    assignment: &str,
    attempt: &str,
    pid: u32,
) -> Result<(), String> {
    let db = crate::team_db::open_write(state.join("teams.sqlite3"))
        .map_err(|e| format!("open teams database: {e}"))?;
    ensure_schema(&db)?;
    if pid <= 1 || i32::try_from(pid).is_err() {
        return Err(format!("refusing to record invalid process id {pid}"));
    }
    let recorded = db.execute(
        "INSERT INTO team_execution_processes(attempt_id,run_id,assignment_id,pid,pgid,started_at)
         VALUES(?1,?2,?3,?4,?5,?6)
         ON CONFLICT(attempt_id) DO NOTHING",
        rusqlite::params![
            attempt,
            run,
            assignment,
            i64::from(pid),
            i64::from(pid),
            now_secs(),
        ],
    )
    .map_err(|e| format!("record process evidence: {e}"))?;
    if recorded == 0 { return Err("duplicate process evidence for attempt".into()); }
    Ok(())
}

/// The recorded spawn evidence for an attempt, if any. Missing database or
/// missing table read as no evidence.
pub fn process_record(state: &Path, attempt: &str) -> Option<Value> {
    let db = crate::team_db::open_read(state.join("teams.sqlite3")).ok()?;
    let exists: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='team_execution_processes')",
            [],
            |r| r.get(0),
        )
        .ok()?;
    if !exists {
        return None;
    }
    db.query_row(
        "SELECT run_id,assignment_id,pid,pgid,started_at FROM team_execution_processes WHERE attempt_id=?1",
        [attempt],
        |r| {
            Ok(json!({
                "attemptId": attempt,
                "runId": r.get::<_, String>(0)?,
                "assignmentId": r.get::<_, String>(1)?,
                "pid": r.get::<_, i64>(2)?,
                "pgid": r.get::<_, i64>(3)?,
                "startedAt": r.get::<_, f64>(4)?,
            }))
        },
    )
    .ok()
}

/// Alive when kill(0) succeeds or reports EPERM; dead only for ESRCH.
/// Invalid pgids <= 1 are unverified: they are neither live nor stopped.
pub fn process_group_alive(pgid: i32) -> bool {
    if pgid <= 1 {
        return false;
    }
    let result = unsafe { libc::kill(-pgid, 0) };
    let errno = if result == 0 {
        0
    } else {
        std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(0)
    };
    kill_result_alive(result, errno)
}

fn kill_result_alive(result: i32, errno: i32) -> bool {
    if result == 0 {
        true
    } else {
        match errno {
            libc::ESRCH => false,
            libc::EPERM => true,
            // Dead only for ESRCH: any unexpected failure stays conservative.
            _ => true,
        }
    }
}

pub fn stop_evidence(state: &Path, attempt: &str, now: f64) -> Value {
    let Some(record) = process_record(state, attempt) else {
        return json!({
            "attemptId": attempt,
            "status": "unknown",
            "evidence": "no_process_evidence",
            "checkedAt": now,
            "explanation": "No local execution evidence exists for this attempt; a writable successor requires a verified local process group.",
        });
    };
    let raw_pgid = record["pgid"].as_i64().unwrap_or(0);
    let pgid = i32::try_from(raw_pgid).unwrap_or(0);
    let pid = record["pid"].as_i64().unwrap_or(0);
    if pgid <= 1 {
        json!({
            "attemptId": attempt,
            "status": "unknown",
            "evidence": "invalid_process_evidence",
            "pgid": raw_pgid,
            "pid": pid,
            "checkedAt": now,
            "explanation": "Recorded process group id is invalid; writer stop is unverified.",
        })
    } else if process_group_alive(pgid) {
        json!({
            "attemptId": attempt,
            "status": "unknown",
            "evidence": "writer_alive",
            "pgid": pgid,
            "pid": pid,
            "checkedAt": now,
            "explanation": "A process from the recorded local writer group is still alive; stop is not proven.",
        })
    } else {
        json!({
            "attemptId": attempt,
            "status": "unknown",
            "evidence": "process_group_absent",
            "pgid": pgid,
            "pid": pid,
            "checkedAt": now,
            "explanation": "Recorded local process group has no live members, but detached descendants may still write.",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::process::CommandExt,
        process::{Child, Command, Stdio},
        time::{Duration, Instant},
    };

    fn state_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("team-exec-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    fn empty_team_db(dir: &Path) {
        rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
    }

    fn spawn_sleep(secs: &str) -> Child {
        Command::new("/bin/sleep")
            .arg(secs)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap()
    }

    struct KillGroup(u32);
    impl Drop for KillGroup {
        fn drop(&mut self) {
            unsafe {
                libc::kill(-(self.0 as i32), libc::SIGKILL);
            }
        }
    }

    #[test]
    fn schema_is_idempotent_and_lazy() {
        let dir = state_dir();
        empty_team_db(&dir);
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        ensure_schema(&db).unwrap();
        ensure_schema(&db).unwrap();
        let columns: Vec<(String, String, i64)> = db
            .prepare("SELECT name,type,\"notnull\" FROM pragma_table_info('team_execution_processes') ORDER BY cid")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            columns,
            vec![
                ("attempt_id".to_string(), "TEXT".to_string(), 0),
                ("run_id".to_string(), "TEXT".to_string(), 1),
                ("assignment_id".to_string(), "TEXT".to_string(), 1),
                ("pid".to_string(), "INTEGER".to_string(), 1),
                ("pgid".to_string(), "INTEGER".to_string(), 1),
                ("started_at".to_string(), "REAL".to_string(), 1),
            ]
        );
        // A second open lazily succeeds after the table already exists elsewhere.
        let count: i64 = db
            .query_row("SELECT count(*) FROM team_execution_processes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn live_process_group_is_not_confirmed_stopped() {
        let dir = state_dir();
        empty_team_db(&dir);
        let mut child = spawn_sleep("30");
        let pid = child.id();
        let _guard = KillGroup(pid);
        record_spawn(&dir, "run", "assignment", "attempt", pid).unwrap();

        let record = process_record(&dir, "attempt").expect("record stored");
        assert_eq!(record["attemptId"], json!("attempt"));
        assert_eq!(record["runId"], json!("run"));
        assert_eq!(record["assignmentId"], json!("assignment"));
        assert_eq!(record["pid"], json!(pid));
        assert_eq!(record["pgid"], json!(pid));
        assert!(record["startedAt"].as_f64().unwrap() > 0.0);
        assert!(process_group_alive(pid as i32));

        let evidence = stop_evidence(&dir, "attempt", 1234.5);
        assert_eq!(evidence["attemptId"], json!("attempt"));
        assert_eq!(evidence["status"], json!("unknown"));
        assert_eq!(evidence["evidence"], json!("writer_alive"));
        assert_eq!(evidence["pgid"], json!(pid));
        assert_eq!(evidence["pid"], json!(pid));
        assert_eq!(evidence["checkedAt"], json!(1234.5));
        assert_eq!(
            evidence["explanation"],
            json!("A process from the recorded local writer group is still alive; stop is not proven.")
        );

        drop(_guard);
        let _ = child.wait();
        let deadline = Instant::now() + Duration::from_secs(2);
        while process_group_alive(pid as i32) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!process_group_alive(pid as i32));
        let stopped = stop_evidence(&dir, "attempt", 1235.0);
        assert_eq!(stopped["status"], json!("unknown"));
        assert_eq!(stopped["evidence"], json!("process_group_absent"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn exited_child_group_does_not_prove_writer_stopped() {
        let dir = state_dir();
        empty_team_db(&dir);
        let mut child = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        assert!(child.wait().unwrap().success());
        record_spawn(&dir, "run", "assignment", "attempt-dead", pid).unwrap();

        let evidence = stop_evidence(&dir, "attempt-dead", 2000.0);
        assert_eq!(evidence["attemptId"], json!("attempt-dead"));
        assert_eq!(evidence["status"], json!("unknown"));
        assert_eq!(evidence["evidence"], json!("process_group_absent"));
        assert_eq!(evidence["pgid"], json!(pid));
        assert_eq!(evidence["pid"], json!(pid));
        assert_eq!(evidence["checkedAt"], json!(2000.0));
        assert_eq!(
            evidence["explanation"],
            json!("Recorded local process group has no live members, but detached descendants may still write.")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn no_record_reports_no_process_evidence() {
        let dir = state_dir();
        empty_team_db(&dir);
        assert!(process_record(&dir, "missing").is_none());
        let evidence = stop_evidence(&dir, "missing", 3000.0);
        assert_eq!(evidence["attemptId"], json!("missing"));
        assert_eq!(evidence["status"], json!("unknown"));
        assert_eq!(evidence["evidence"], json!("no_process_evidence"));
        assert_eq!(evidence["checkedAt"], json!(3000.0));
        assert!(evidence.get("pgid").is_none());
        assert!(evidence.get("pid").is_none());
        assert_eq!(
            evidence["explanation"],
            json!("No local execution evidence exists for this attempt; a writable successor requires a verified local process group.")
        );
        // No database at all also reads as no evidence.
        let missing = dir.join("absent");
        assert!(process_record(&missing, "missing").is_none());
        assert_eq!(stop_evidence(&missing, "missing", 1.0)["evidence"], json!("no_process_evidence"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn process_group_alive_handles_invalid_esrch_and_eperm() {
        assert!(!process_group_alive(0));
        assert!(!process_group_alive(1));
        assert!(!process_group_alive(-5));
        // A reaped child's process group is absent (ESRCH).
        let mut child = spawn_sleep("0");
        let pid = child.id();
        let _ = child.wait();
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut alive = true;
        while alive && Instant::now() < deadline {
            alive = process_group_alive(pid as i32);
            if alive {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        assert!(!alive);
        // Classification is conservative: 0 and EPERM stay alive; only ESRCH is dead.
        assert!(kill_result_alive(0, 0));
        assert!(kill_result_alive(-1, libc::EPERM));
        assert!(!kill_result_alive(-1, libc::ESRCH));
        assert!(kill_result_alive(-1, libc::EINVAL));
    }

    #[test]
    fn invalid_recorded_pgid_is_not_confirmed_stopped() {
        let dir = state_dir();
        empty_team_db(&dir);
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        ensure_schema(&db).unwrap();
        db.execute(
            "INSERT INTO team_execution_processes VALUES('attempt','run','assignment',0,0,1.0)",
            [],
        )
        .unwrap();
        drop(db);
        let evidence = stop_evidence(&dir, "attempt", 4000.0);
        assert_eq!(evidence["status"], json!("unknown"));
        assert_eq!(evidence["evidence"], json!("invalid_process_evidence"));
        assert_ne!(evidence["status"], json!("confirmed_stopped"));
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn duplicate_spawn_preserves_original_evidence_and_large_pgid_is_rejected() {
        let dir = state_dir();
        empty_team_db(&dir);
        assert!(record_spawn(&dir, "run", "assignment", "invalid", u32::MAX).is_err());
        record_spawn(&dir, "run", "assignment", "attempt", 12345).unwrap();
        assert!(record_spawn(&dir, "run", "assignment", "attempt", 12346).is_err());
        assert_eq!(process_record(&dir, "attempt").unwrap()["pgid"], 12345);
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute("UPDATE team_execution_processes SET pgid=? WHERE attempt_id='attempt'", [i64::from(i32::MAX) + 12345]).unwrap();
        drop(db);
        assert_eq!(stop_evidence(&dir, "attempt", 2.0)["evidence"], "invalid_process_evidence");
        std::fs::remove_dir_all(dir).unwrap();
    }

}
