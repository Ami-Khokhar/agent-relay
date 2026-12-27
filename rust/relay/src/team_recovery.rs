use rusqlite::{params, OptionalExtension};
use serde_json::json;
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub fn recover(state: &Path) -> Result<(), String> {
    let path = state.join("teams.sqlite3");
    if !path.exists() {
        return Ok(());
    }
    let mut db = crate::team_db::open_write(path).map_err(|e| e.to_string())?;
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='native_attempt_owners')", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if !exists {
        return Ok(());
    }
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let rows = {
        let mut stmt = tx.prepare("SELECT a.id,a.run_id,a.task_id,a.assignment_id,a.request_id,a.superseded_at FROM attempts a JOIN native_attempt_owners n ON n.attempt_id=a.id WHERE a.status IN ('preparing','queued','running','submission_unknown') AND a.superseded_at IS NULL").map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    let ledger =
        crate::team_db::open_read(state.join("executions.sqlite3")).map_err(|e| e.to_string())?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs_f64();
    for (id, run, task, assignment, request) in rows {
        let status: Option<String> = match &task {
            Some(task) => ledger
                .query_row(
                    "SELECT status FROM tasks WHERE id=? AND teamId=? AND assignmentId=?",
                    params![task, run, assignment],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?,
            None => None,
        };
        let status = status
            .filter(|s| {
                [
                    "completed",
                    "failed",
                    "cancelled",
                    "interrupted",
                    "timed_out",
                ]
                .contains(&s.as_str())
            })
            .unwrap_or_else(|| "interrupted".to_owned());
        // Recovery only settles still-authorized attempts. A superseded
        // attempt keeps its recorded outcome; its successor is the single
        // authorized attempt. Repeated recover() calls find no active rows,
        // so no duplicate events are emitted.
        tx.execute(
            "UPDATE attempts SET status=?,updated=?,outcome=? WHERE id=? AND superseded_at IS NULL",
            params![status, now, crate::team_db::outcome_for_status(&status), id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute("UPDATE runs SET updated=? WHERE id=?", params![now, run])
            .map_err(|e| e.to_string())?;
        let body = json!({"attemptId":id,"assignmentId":assignment,"requestId":request,"status":status,"taskId":task}).to_string();
        tx.execute("INSERT INTO events(id,run_id,kind,actor,body,created) VALUES(?,?,'attempt','relay',?,?)", params![uuid::Uuid::new_v4().to_string(),run,body,now]).map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())
}

// Only native-owned attempts are eligible: imported Python executions must never
// be started by the native service. A durable block bounds failed admissions.
pub fn auto_resume(
    engine: &std::sync::Arc<crate::engine::Engine>,
    state: &Path,
    registry: &[serde_json::Value],
) -> Result<(), String> {
    let path = state.join("teams.sqlite3");
    if !path.exists() {
        return Ok(());
    }
    let db = crate::team_db::open_read(&path).map_err(|e| e.to_string())?;
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='native_attempt_owners')", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if !exists {
        return Ok(());
    }
    let runs: Vec<String> = {
        let mut stmt = db
            .prepare("SELECT DISTINCT r.id FROM runs r JOIN attempts a ON a.run_id=r.id JOIN native_attempt_owners n ON n.attempt_id=a.id WHERE r.closed=0 AND a.status='interrupted'")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<_, _>>().map_err(|e| e.to_string())?
    };
    for run in runs {
        let Some(view) = crate::teams::snapshot(&db, &run, true)? else {
            continue;
        };
        if view["limits"]["auto_resume"] != true {
            continue;
        }
        for assignment in view["assignments"].as_array().into_iter().flatten() {
            if !["prototype", "implementation"]
                .contains(&assignment["purpose"].as_str().unwrap_or(""))
            {
                continue;
            }
            let Some(id) = assignment["id"].as_str() else {
                continue;
            };
            let Some(attempt) = view["attempts"]
                .as_array()
                .and_then(|xs| xs.iter().rev().find(|a| a["assignment_id"] == id))
            else {
                continue;
            };
            let Some(prior) = attempt["id"].as_str() else {
                continue;
            };
            if attempt["status"] != "interrupted"
                || attempt["assignment_revision"] != assignment["revision"]
            {
                continue;
            }
            let eligible: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM native_attempt_owners WHERE attempt_id=?) AND NOT EXISTS(SELECT 1 FROM events WHERE run_id=? AND assignment_id=? AND kind='resume_blocked' AND json_extract(body,'$.priorAttemptId')=?)", params![prior,run,id,prior], |r| r.get(0)).map_err(|e| e.to_string())?;
            if !eligible {
                continue;
            }
            let (status, result) = crate::team_resume::resume_expected(
                engine,
                state,
                registry,
                &run,
                &json!({"assignmentId":id}),
                Some(prior),
            );
            if status == 200 || status == 202 || result["error"] == "resume_stale" {
                continue;
            }
            let reason = result["error"].as_str().unwrap_or("internal_error");
            if [
                "checkpoint_missing",
                "checkpoint_unsafe",
                "resume_no_checkpoint",
                "resume_not_editing",
                "resume_limit",
                "resume_not_interrupted",
                "resume_provenance_missing",
                "agent_not_configured",
                "source_repo_not_allowed",
                "run_closed",
                "time_limit",
                "communication_none",
                "role_not_supported",
                "team_owner_token_exposed",
                "worktree_failed",
            ]
            .contains(&reason)
            {
                record_block(state, &run, id, prior, reason)?;
            } else {
                eprintln!(
                    "relay: automatic resume failed run={run} assignment={id} reason={reason}"
                );
            }
        }
    }
    Ok(())
}

fn record_block(
    state: &Path,
    run: &str,
    assignment: &str,
    prior: &str,
    reason: &str,
) -> Result<(), String> {
    let db = crate::team_db::open_write(state.join("teams.sqlite3")).map_err(|e| e.to_string())?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs_f64();
    let body = json!({"priorAttemptId":prior,"reason":reason}).to_string();
    db.execute("INSERT INTO events(id,run_id,kind,actor,assignment_id,body,created) SELECT ?,?,'resume_blocked','relay',?,?,? WHERE EXISTS(SELECT 1 FROM runs WHERE id=? AND closed=0) AND NOT EXISTS(SELECT 1 FROM events WHERE run_id=? AND assignment_id=? AND kind='resume_blocked' AND json_extract(body,'$.priorAttemptId')=?)", params![uuid::Uuid::new_v4().to_string(),run,assignment,body,now,run,run,assignment,prior]).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn records_a_single_block_per_attempt_and_skips_closed_runs() {
        let dir = std::env::temp_dir().join(format!("team-block-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("team_schema.sql")).unwrap();
        db.execute_batch(
            "INSERT INTO runs VALUES('run','objective','lead','build',NULL,1,0,'{}',0,0,NULL);",
        )
        .unwrap();
        record_block(&dir, "run", "assignment", "attempt", "checkpoint_missing").unwrap();
        record_block(&dir, "run", "assignment", "attempt", "resume_limit").unwrap();
        let (count, body): (i64, String) = db
            .query_row(
                "SELECT count(*), body FROM events WHERE kind='resume_blocked'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap(),
            json!({"priorAttemptId":"attempt", "reason":"checkpoint_missing"})
        );
        db.execute("UPDATE runs SET closed=1", []).unwrap();
        record_block(&dir, "run", "assignment", "other", "resume_limit").unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn recovers_only_native_active_attempts() {
        let dir = std::env::temp_dir().join(format!("team-recovery-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("team_schema.sql")).unwrap();
        db.execute_batch("CREATE TABLE native_attempt_owners(attempt_id TEXT PRIMARY KEY); INSERT INTO runs VALUES('run','objective','lead','build',NULL,1,0,'{}',0,0,NULL);").unwrap();
        for (id, task, status, native) in [
            ("native", Some("task"), "running", true),
            ("lost", None, "preparing", true),
            ("python", None, "running", false),
            ("terminal", None, "completed", true),
        ] {
            db.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,task_id,created,updated) VALUES(?,'run','assignment',1,?,'prompt','research',?,?,0,0)",params![id,id,status,task]).unwrap();
            if native {
                db.execute("INSERT INTO native_attempt_owners VALUES(?)", [id])
                    .unwrap();
            }
        }
        let ledger = rusqlite::Connection::open(dir.join("executions.sqlite3")).unwrap();
        ledger.execute_batch("CREATE TABLE tasks(id TEXT, teamId TEXT, assignmentId TEXT, status TEXT); INSERT INTO tasks VALUES('task','run','assignment','timed_out');").unwrap();
        recover(&dir).unwrap();
        for (id, expected) in [
            ("native", "timed_out"),
            ("lost", "interrupted"),
            ("python", "running"),
            ("terminal", "completed"),
        ] {
            let status: String = db
                .query_row("SELECT status FROM attempts WHERE id=?", [id], |r| r.get(0))
                .unwrap();
            assert_eq!(status, expected);
        }
        // Repeated recover() is a no-op: no duplicate events, and outcomes
        // record uncertainty instead of confirmed failure for lost work.
        recover(&dir).unwrap();
        let count: i64 = db
            .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2);
        let outcomes: Vec<(String, String)> = db.prepare("SELECT id,outcome FROM attempts WHERE id IN ('native','lost') ORDER BY id").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(outcomes, vec![("lost".to_string(), "uncertain".to_string()), ("native".to_string(), "uncertain".to_string())]);
        drop(ledger);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
