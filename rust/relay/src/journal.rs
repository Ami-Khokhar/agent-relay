use rusqlite::{params_from_iter, types::Value as SqlValue, Connection, OpenFlags};
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
    path::Path,
    sync::Mutex,
};

const FIELDS: [&str; 20] = [
    "id",
    "parentTaskId",
    "rootTaskId",
    "depth",
    "sessionId",
    "agentId",
    "workflowId",
    "stepId",
    "teamId",
    "assignmentId",
    "participantId",
    "status",
    "createdAt",
    "startedAt",
    "finishedAt",
    "runtimeMs",
    "inputChars",
    "outputChars",
    "inputTokens",
    "outputTokens",
];

pub struct Journal {
    _lock: File,
    db: Mutex<Connection>,
}
impl Journal {
    pub fn open(dir: &Path) -> Result<Self, String> {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .custom_flags(libc::O_NOFOLLOW)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(dir.join("executions.lock"))
            .map_err(|e| e.to_string())?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let path = dir.join("executions.sqlite3");
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .custom_flags(libc::O_NOFOLLOW)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| e.to_string())?;
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|e| e.to_string())?;
        let columns = FIELDS
            .iter()
            .map(|f| {
                format!(
                    "\"{}\" {}{}",
                    f,
                    if [
                        "depth",
                        "runtimeMs",
                        "inputChars",
                        "outputChars",
                        "inputTokens",
                        "outputTokens"
                    ]
                    .contains(f)
                    {
                        "INTEGER"
                    } else {
                        "TEXT"
                    },
                    if *f == "id" { " PRIMARY KEY" } else { "" }
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        db.execute_batch(&format!("CREATE TABLE IF NOT EXISTS tasks ({columns}); CREATE INDEX IF NOT EXISTS tasks_created ON tasks (createdAt DESC, id DESC);" )).map_err(|e| e.to_string())?;
        for field in [
            "rootTaskId",
            "sessionId",
            "agentId",
            "workflowId",
            "teamId",
            "status",
        ] {
            db.execute_batch(&format!(
                "CREATE INDEX IF NOT EXISTS \"tasks_{field}\" ON tasks (\"{field}\");"
            ))
            .map_err(|e| e.to_string())?;
        }
        db.execute("UPDATE tasks SET status='interrupted', finishedAt=strftime('%Y-%m-%dT%H:%M:%fZ','now'), runtimeMs=NULL WHERE status IN ('queued','running')", []).map_err(|e| e.to_string())?;
        Ok(Self {
            _lock: lock,
            db: Mutex::new(db),
        })
    }
    pub fn record(&self, task: &Value) -> Result<(), String> {
        let id = task
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or("invalid task")?;
        let status = task
            .get("status")
            .and_then(Value::as_str)
            .filter(|s| {
                [
                    "queued",
                    "running",
                    "completed",
                    "failed",
                    "timed_out",
                    "cancelled",
                    "interrupted",
                ]
                .contains(s)
            })
            .ok_or("invalid task")?;
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let mut row: Vec<SqlValue> = FIELDS
            .iter()
            .map(|f| match task.get(*f) {
                Some(Value::String(s)) => SqlValue::Text(s.clone()),
                Some(Value::Number(n)) => {
                    n.as_i64().map(SqlValue::Integer).unwrap_or(SqlValue::Null)
                }
                _ => SqlValue::Null,
            })
            .collect();
        if row[2] == SqlValue::Null || row[2] == SqlValue::Text(String::new()) {
            row[2] = SqlValue::Text(id.into());
        }
        for (idx, alias) in [(8, "_team_id"), (10, "_team_participant_id")] {
            if row[idx] == SqlValue::Null {
                if let Some(s) = task.get(alias).and_then(Value::as_str) {
                    row[idx] = SqlValue::Text(s.into());
                }
            }
        }
        for (idx, key) in [(16, "input"), (17, "output")] {
            row[idx] = task
                .get(key)
                .and_then(Value::as_str)
                .map(|s| SqlValue::Integer(s.chars().count() as i64))
                .unwrap_or_else(|| count(task.get(format!("{key}Chars"))));
        }
        for (idx, key) in [(18, "inputTokens"), (19, "outputTokens")] {
            row[idx] = count(task.get("usage").and_then(|v| v.get(key)));
        }
        row[15] = db
            .query_row(
                "SELECT max(0, CAST((julianday(?2)-julianday(?1))*86400000 AS INTEGER))",
                [&row[13], &row[14]],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        let columns = FIELDS
            .iter()
            .map(|f| format!("\"{f}\""))
            .collect::<Vec<_>>()
            .join(",");
        let updates = FIELDS
            .iter()
            .skip(1)
            .map(|f| format!("\"{f}\"=COALESCE(excluded.\"{f}\",tasks.\"{f}\")"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!("INSERT INTO tasks ({columns}) VALUES ({}) ON CONFLICT(id) DO UPDATE SET {updates} WHERE tasks.status IN ('queued','running') AND NOT (tasks.status='running' AND excluded.status='queued')", vec!["?"; FIELDS.len()].join(","));
        let _ = status;
        db.execute(&sql, params_from_iter(row.iter()))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}
fn count(v: Option<&Value>) -> SqlValue {
    v.and_then(Value::as_u64)
        .map(|n| SqlValue::Integer(n.min(i64::MAX as u64) as i64))
        .unwrap_or(SqlValue::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    fn dir() -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "relay-journal-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }
    #[test]
    fn lock_reopen_and_recover() {
        let p = dir();
        let j = Journal::open(&p).unwrap();
        assert!(Journal::open(&p).is_err());
        j.record(&json!({"id":"a", "status":"running"})).unwrap();
        drop(j);
        let j = Journal::open(&p).unwrap();
        let db = j.db.lock().unwrap();
        let (status, finished): (String, Option<String>) = db
            .query_row(
                "SELECT status, finishedAt FROM tasks WHERE id='a'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(status, "interrupted");
        assert!(finished.unwrap().ends_with('Z'));
        drop(db);
        drop(j);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn metadata_and_terminal_persistence() {
        let p = dir();
        let j = Journal::open(&p).unwrap();
        j.record(&json!({"id":"a","status":"completed","input":"é😀","output":"abc","usage":{"inputTokens":4,"outputTokens":7},"startedAt":"2024-01-01T00:00:00Z","finishedAt":"2024-01-01T00:00:01Z"})).unwrap();
        j.record(&json!({"id":"a","status":"running","input":"changed"}))
            .unwrap();
        let db = j.db.lock().unwrap();
        let row: (String,i64,i64,i64,i64,i64) = db.query_row("SELECT status,inputChars,outputChars,inputTokens,outputTokens,runtimeMs FROM tasks WHERE id='a'", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).unwrap();
        assert_eq!(row.0, "completed");
        assert_eq!((row.1, row.2, row.3, row.4), (2, 3, 4, 7));
        assert!((999..=1000).contains(&row.5));
        drop(db);
        drop(j);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn opens_existing_python_schema() {
        let p = dir();
        {
            let db = Connection::open(p.join("executions.sqlite3")).unwrap();
            db.execute_batch("CREATE TABLE tasks (id TEXT PRIMARY KEY, parentTaskId TEXT, rootTaskId TEXT, depth INTEGER, sessionId TEXT, agentId TEXT, workflowId TEXT, stepId TEXT, teamId TEXT, assignmentId TEXT, participantId TEXT, status TEXT, createdAt TEXT, startedAt TEXT, finishedAt TEXT, runtimeMs INTEGER, inputChars INTEGER, outputChars INTEGER, inputTokens INTEGER, outputTokens INTEGER); INSERT INTO tasks(id,status) VALUES('old','queued');").unwrap();
        }
        let j = Journal::open(&p).unwrap();
        let db = j.db.lock().unwrap();
        assert_eq!(
            db.query_row("SELECT status FROM tasks WHERE id='old'", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "interrupted"
        );
        drop(db);
        drop(j);
        fs::remove_dir_all(p).unwrap();
    }
}
