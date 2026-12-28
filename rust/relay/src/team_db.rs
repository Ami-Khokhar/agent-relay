use rusqlite::{Connection, OpenFlags};
use std::{path::Path, time::Duration};

fn open(path: impl AsRef<Path>, mode: OpenFlags) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(path, mode | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.busy_timeout(Duration::from_secs(10))?;
    Ok(db)
}

pub fn open_read(path: impl AsRef<Path>) -> rusqlite::Result<Connection> {
    open(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
}

pub fn open_write(path: impl AsRef<Path>) -> rusqlite::Result<Connection> {
    let db = open(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    ensure_event_columns(&db)?;
    ensure_attempt_columns(&db)?;
    Ok(db)
}

/// Additive, idempotent migration for attempt identity (#878). Old rows keep
/// their prompt/result/status untouched; only the new identity columns are
/// backfilled (worker from the assignment participant, generation 1, outcome
/// derived from status). The unique partial index makes a second successor
/// for the same prior attempt impossible even if a caller races past the
/// transactional check.
fn ensure_attempt_columns(db: &Connection) -> rusqlite::Result<()> {
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='attempts')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(());
    }
    db.execute_batch("BEGIN IMMEDIATE")?;
    let result = (|| {
        let columns: Vec<String> = {
            let mut stmt = db.prepare("SELECT name FROM pragma_table_info('attempts')")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect::<Result<_, _>>()?
        };
        let has = |name: &str| columns.iter().any(|c| c == name);
        if !has("worker") {
            db.execute("ALTER TABLE attempts ADD COLUMN worker TEXT", [])?;
        }
        if !has("authorization_generation") {
            db.execute("ALTER TABLE attempts ADD COLUMN authorization_generation INTEGER NOT NULL DEFAULT 1", [])?;
        }
        if !has("outcome") {
            db.execute("ALTER TABLE attempts ADD COLUMN outcome TEXT NOT NULL DEFAULT 'pending'", [])?;
        }
        if !has("replaces_attempt_id") {
            db.execute("ALTER TABLE attempts ADD COLUMN replaces_attempt_id TEXT", [])?;
        }
        if !has("superseded_at") {
            db.execute("ALTER TABLE attempts ADD COLUMN superseded_at REAL", [])?;
        }
        db.execute(
            "UPDATE attempts SET worker=(SELECT participant_id FROM assignments a WHERE a.run_id=attempts.run_id AND a.id=attempts.assignment_id) WHERE worker IS NULL AND EXISTS(SELECT 1 FROM assignments a WHERE a.run_id=attempts.run_id AND a.id=attempts.assignment_id)",
            [],
        )?;
        db.execute(
            "UPDATE attempts SET authorization_generation=1 WHERE authorization_generation IS NULL OR authorization_generation<1",
            [],
        )?;
        db.execute(
            "UPDATE attempts SET outcome=CASE status WHEN 'completed' THEN 'succeeded' WHEN 'failed' THEN 'confirmed_failure' WHEN 'cancelled' THEN 'cancelled' WHEN 'interrupted' THEN 'uncertain' WHEN 'submission_unknown' THEN 'uncertain' WHEN 'timed_out' THEN 'uncertain' ELSE 'pending' END WHERE outcome IS NULL OR outcome='' OR outcome='pending' AND status IN ('completed','failed','cancelled','interrupted','submission_unknown','timed_out')",
            [],
        )?;
        db.execute(
            "CREATE UNIQUE INDEX IF NOT EXISTS attempts_one_successor ON attempts(replaces_attempt_id) WHERE replaces_attempt_id IS NOT NULL",
            [],
        )?;
        Ok::<(), rusqlite::Error>(())
    })();
    match result {
        Ok(()) => db.execute_batch("COMMIT"),
        Err(e) => {
            let _ = db.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// Outcome is about what is known about execution, not the lifecycle status.
/// A lost connection, interruption or timeout with no confirmed exit is
/// `uncertain`, never a confirmed failure.
pub(crate) fn outcome_for_status(status: &str) -> &'static str {
    match status {
        "completed" => "succeeded",
        "failed" => "confirmed_failure",
        "cancelled" => "cancelled",
        "interrupted" | "submission_unknown" | "timed_out" => "uncertain",
        _ => "pending",
    }
}

fn ensure_event_columns(db: &Connection) -> rusqlite::Result<()> {
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='events')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(());
    }
    db.execute_batch("BEGIN IMMEDIATE")?;
    let result = (|| {
        for name in ["request_kind", "reply_to"] {
            let present: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('events') WHERE name=?1)",
                [name],
                |r| r.get(0),
            )?;
            if !present {
                db.execute(&format!("ALTER TABLE events ADD COLUMN {name} TEXT"), [])?;
            }
        }
        db.execute(
            "UPDATE events SET request_kind=kind WHERE request_kind IS NULL AND actor<>'relay' \
             AND kind IN ('question','request','blocker','review_request')",
            [],
        )?;
        Ok::<(), rusqlite::Error>(())
    })();
    match result {
        Ok(()) => db.execute_batch("COMMIT"),
        Err(e) => {
            let _ = db.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn missing_database_is_not_created() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("teams.sqlite3");
        assert!(open_read(&path).is_err());
        assert!(open_write(&path).is_err());
        assert!(!path.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn read_connection_cannot_write() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("teams.sqlite3");
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE t (id INTEGER)")
            .unwrap();
        let db = open_read(&path).unwrap();
        assert!(db.execute("INSERT INTO t VALUES (1)", []).is_err());
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn write_open_migrates_legacy_events_columns_and_backfills_requests() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("teams.sqlite3");
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch(
                "CREATE TABLE events(id TEXT,run_id TEXT,kind TEXT,actor TEXT,recipient TEXT,thread_id TEXT,assignment_id TEXT,body TEXT,created REAL);
                 INSERT INTO events VALUES('q','run','question','codex','lead',NULL,NULL,'?',0);
                 INSERT INTO events VALUES('m','run','message','lead','codex',NULL,NULL,'hi',0);
                 INSERT INTO events VALUES('a','run','attempt','relay',NULL,NULL,NULL,'{}',0);",
            )
            .unwrap();
        }
        let db = open_write(&path).unwrap();
        let rows: Vec<(String, Option<String>)> = db
            .prepare("SELECT id,request_kind FROM events ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                ("a".to_string(), None),
                ("m".to_string(), None),
                ("q".to_string(), Some("question".to_string())),
            ]
        );
        drop(db);
        open_write(&path).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn write_open_migrates_legacy_attempts_idempotently() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("teams.sqlite3");
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch(
                "CREATE TABLE assignments(id TEXT PRIMARY KEY,run_id TEXT NOT NULL,participant_id TEXT NOT NULL); INSERT INTO assignments VALUES('a','run','worker');
                 CREATE TABLE attempts(id TEXT PRIMARY KEY,run_id TEXT NOT NULL,assignment_id TEXT NOT NULL,assignment_revision INTEGER NOT NULL,request_id TEXT NOT NULL,prompt TEXT NOT NULL,purpose TEXT NOT NULL,status TEXT NOT NULL,task_id TEXT,result TEXT,created REAL NOT NULL,updated REAL NOT NULL);
                 INSERT INTO attempts VALUES('done','run','a',1,'r1','p','research','completed',NULL,'res',0,0);
                 INSERT INTO attempts VALUES('bad','run','a',1,'r2','p','research','failed',NULL,'err',0,0);
                 INSERT INTO attempts VALUES('maybe','run','a',1,'r3','p','research','submission_unknown',NULL,NULL,0,0);
                 INSERT INTO attempts VALUES('live','run','a',1,'r4','p','research','running',NULL,NULL,0,0);",
            ).unwrap();
        }
        for _ in 0..2 {
            let db = open_write(&path).unwrap();
            let rows: Vec<(String, Option<String>, i64, String)> = db.prepare("SELECT id,worker,authorization_generation,outcome FROM attempts ORDER BY id").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().collect::<Result<_, _>>().unwrap();
            assert_eq!(rows, vec![
                ("bad".to_string(), Some("worker".to_string()), 1, "confirmed_failure".to_string()),
                ("done".to_string(), Some("worker".to_string()), 1, "succeeded".to_string()),
                ("live".to_string(), Some("worker".to_string()), 1, "pending".to_string()),
                ("maybe".to_string(), Some("worker".to_string()), 1, "uncertain".to_string()),
            ]);
            // Prompt/result history is not copied or altered by migration.
            let kept: (String, Option<String>) = db.query_row("SELECT prompt,result FROM attempts WHERE id='done'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            assert_eq!(kept, ("p".to_string(), Some("res".to_string())));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn connections_reject_database_symlinks() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let target = dir.join("target.sqlite3");
        Connection::open(&target).unwrap();
        let link = dir.join("teams.sqlite3");
        symlink(&target, &link).unwrap();
        assert!(open_read(&link).is_err());
        assert!(open_write(&link).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
