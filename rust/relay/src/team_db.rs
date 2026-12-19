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
    Ok(db)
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
