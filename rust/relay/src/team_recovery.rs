use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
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
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|e| e.to_string())?;
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='native_attempt_owners')", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if !exists {
        return Ok(());
    }
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let rows = {
        let mut stmt = tx.prepare("SELECT a.id,a.run_id,a.task_id,a.assignment_id,a.request_id FROM attempts a JOIN native_attempt_owners n ON n.attempt_id=a.id WHERE a.status IN ('preparing','queued','running','submission_unknown')").map_err(|e| e.to_string())?;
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
    let ledger = Connection::open_with_flags(
        state.join("executions.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|e| e.to_string())?;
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
        tx.execute(
            "UPDATE attempts SET status=?,updated=? WHERE id=?",
            params![status, now, id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute("UPDATE runs SET updated=? WHERE id=?", params![now, run])
            .map_err(|e| e.to_string())?;
        let body = json!({"attemptId":id,"assignmentId":assignment,"requestId":request,"status":status,"taskId":task}).to_string();
        tx.execute("INSERT INTO events(id,run_id,kind,actor,body,created) VALUES(?,?,'attempt','relay',?,?)", params![uuid::Uuid::new_v4().to_string(),run,body,now]).map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovers_only_native_active_attempts() {
        let dir = std::env::temp_dir().join(format!("team-recovery-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = Connection::open(dir.join("teams.sqlite3")).unwrap();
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
        let ledger = Connection::open(dir.join("executions.sqlite3")).unwrap();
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
        let count: i64 = db
            .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2);
        drop(ledger);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
