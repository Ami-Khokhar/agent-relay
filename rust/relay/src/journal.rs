use rusqlite::{
    params, params_from_iter, types::Value as SqlValue, Connection, OpenFlags, OptionalExtension,
};
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
    path::Path,
    sync::Mutex,
};

const FIELDS: [&str; 23] = [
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
    "delegator",
    "notify",
    "urgency",
];

pub const ALERT_WINDOW_SECONDS: f64 = 60.0;

type TerminalTask = (
    String,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);
type StoredTask = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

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
        let has_delegator: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tasks') WHERE name='delegator')",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !has_delegator {
            db.execute_batch("ALTER TABLE tasks ADD COLUMN \"delegator\" TEXT;")
                .map_err(|e| e.to_string())?;
        }
        let has_notify: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tasks') WHERE name='notify')",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !has_notify {
            db.execute_batch("ALTER TABLE tasks ADD COLUMN \"notify\" TEXT;")
                .map_err(|e| e.to_string())?;
        }
        let has_urgency: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tasks') WHERE name='urgency')",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !has_urgency {
            db.execute_batch("ALTER TABLE tasks ADD COLUMN \"urgency\" TEXT;")
                .map_err(|e| e.to_string())?;
        }
        db.execute_batch("CREATE TABLE IF NOT EXISTS task_outcomes (seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE, taskId TEXT NOT NULL UNIQUE, delegator TEXT NOT NULL, status TEXT NOT NULL, finishedAt TEXT, notify TEXT, urgency TEXT); CREATE INDEX IF NOT EXISTS task_outcomes_delegator ON task_outcomes (delegator, seq);").map_err(|e| e.to_string())?;
        let outcome_notify: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('task_outcomes') WHERE name='notify')",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !outcome_notify {
            db.execute_batch("ALTER TABLE task_outcomes ADD COLUMN \"notify\" TEXT;")
                .map_err(|e| e.to_string())?;
        }
        let outcome_urgency: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('task_outcomes') WHERE name='urgency')",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !outcome_urgency {
            db.execute_batch("ALTER TABLE task_outcomes ADD COLUMN \"urgency\" TEXT;")
                .map_err(|e| e.to_string())?;
        }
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
        let terminal: Vec<TerminalTask> = {
            let mut stmt = db
                .prepare("SELECT id, delegator, status, finishedAt, notify, urgency FROM tasks WHERE status IN ('completed','failed','timed_out','cancelled','interrupted')")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };
        for (id, delegator, status, finished_at, notify, urgency) in terminal {
            if let Some(delegator) = delegator.filter(|d| !d.trim().is_empty()) {
                insert_outcome(
                    &db,
                    &id,
                    &delegator,
                    &status,
                    finished_at.as_deref(),
                    notify.as_deref(),
                    urgency.as_deref(),
                )?;
            }
        }
        Ok(Self {
            _lock: lock,
            db: Mutex::new(db),
        })
    }
    pub fn record(&self, task: &Value, delegator: &str) -> Result<(), String> {
        if delegator.trim().is_empty() {
            return Err("invalid delegator".into());
        }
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
            .map(|f| {
                if *f == "delegator" {
                    return SqlValue::Text(delegator.to_owned());
                }
                match task.get(*f) {
                    Some(Value::String(s)) => SqlValue::Text(s.clone()),
                    Some(Value::Number(n)) => {
                        n.as_i64().map(SqlValue::Integer).unwrap_or(SqlValue::Null)
                    }
                    _ => SqlValue::Null,
                }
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
        let stored: Option<StoredTask> = db
            .query_row(
                "SELECT status, finishedAt, delegator, notify, urgency FROM tasks WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if let Some((stored_status, finished_at, Some(stored_delegator), notify, urgency)) = stored
        {
            if terminal_status(&stored_status) && !stored_delegator.trim().is_empty() {
                insert_outcome(
                    &db,
                    id,
                    &stored_delegator,
                    &stored_status,
                    finished_at.as_deref(),
                    notify.as_deref(),
                    urgency.as_deref(),
                )?;
            }
        }
        Ok(())
    }

    fn outcome_rows(&self, delegator: &str) -> Result<Vec<Value>, String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let mut stmt = db
            .prepare("SELECT id, taskId, delegator, status, finishedAt, notify, urgency FROM task_outcomes WHERE delegator=?1 ORDER BY seq")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([delegator], |r| {
                let notify: Option<String> = r.get(5)?;
                let urgency: Option<String> = r.get(6)?;
                Ok(json!({
                    "eventId": r.get::<_, String>(0)?,
                    "taskId": r.get::<_, String>(1)?,
                    "delegator": r.get::<_, String>(2)?,
                    "status": r.get::<_, String>(3)?,
                    "finishedAt": r.get::<_, Option<String>>(4)?,
                    "notify": notify.unwrap_or_else(|| "all".into()),
                    "urgency": if urgency.as_deref() == Some("urgent") { "urgent" } else { "routine" }
                }))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    pub fn outcomes(&self, delegator: &str) -> Result<Vec<Value>, String> {
        Ok(self
            .outcome_rows(delegator)?
            .into_iter()
            .filter(|row| {
                crate::preferences::alerts(
                    row["notify"].as_str(),
                    row["status"].as_str().unwrap_or(""),
                )
            })
            .collect())
    }

    pub fn alerts(&self, delegator: &str, now: f64) -> Result<Value, String> {
        let rows: Vec<Value> = self
            .outcome_rows(delegator)?
            .into_iter()
            .filter(|row| {
                crate::preferences::alerts(
                    row["notify"].as_str(),
                    row["status"].as_str().unwrap_or(""),
                )
            })
            .collect();
        let mut urgent = Vec::new();
        let mut routine = Vec::new();
        for row in rows {
            if row["urgency"] == "urgent" {
                urgent.push(row);
            } else {
                routine.push(row);
            }
        }
        routine.sort_by(|a, b| finished_epoch(a).total_cmp(&finished_epoch(b)));
        let mut batches = Vec::new();
        let mut pending = 0;
        let mut start = 0;
        while start < routine.len() {
            let ready_at = finished_epoch(&routine[start]) + ALERT_WINDOW_SECONDS;
            let mut end = start;
            while end < routine.len() && finished_epoch(&routine[end]) <= ready_at {
                end += 1;
            }
            if now < ready_at {
                pending = routine.len() - start;
                break;
            }
            let items: Vec<Value> = routine[start..end].to_vec();
            batches.push(json!({
                "kind": "summary",
                "count": items.len(),
                "windowStartedAt": routine[start]["finishedAt"],
                "readyAt": rfc3339(ready_at),
                "items": items
            }));
            start = end;
        }
        Ok(json!({
            "urgent": urgent,
            "batches": batches,
            "pendingRoutine": pending,
            "windowSeconds": ALERT_WINDOW_SECONDS as u64
        }))
    }
}
fn terminal_status(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "timed_out" | "cancelled" | "interrupted"
    )
}
fn finished_epoch(row: &Value) -> f64 {
    row["finishedAt"]
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.timestamp_millis() as f64 / 1000.0)
        .unwrap_or(0.0)
}
fn rfc3339(epoch: f64) -> Value {
    chrono::DateTime::from_timestamp(epoch as i64, 0)
        .map(|t| json!(t.to_rfc3339()))
        .unwrap_or(Value::Null)
}
fn insert_outcome(
    db: &Connection,
    task_id: &str,
    delegator: &str,
    status: &str,
    finished_at: Option<&str>,
    notify: Option<&str>,
    urgency: Option<&str>,
) -> Result<(), String> {
    let event_id = format!("task-outcome:{task_id}");
    db.execute(
        "INSERT OR IGNORE INTO task_outcomes (id, taskId, delegator, status, finishedAt, notify, urgency) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![event_id, task_id, delegator, status, finished_at, notify, urgency],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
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
        j.record(&json!({"id":"a", "status":"running"}), "owner")
            .unwrap();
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
        j.record(&json!({"id":"a","status":"completed","input":"é😀","output":"abc","usage":{"inputTokens":4,"outputTokens":7},"startedAt":"2024-01-01T00:00:00Z","finishedAt":"2024-01-01T00:00:01Z"}), "owner").unwrap();
        j.record(
            &json!({"id":"a","status":"running","input":"changed"}),
            "owner",
        )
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
    fn outcomes_are_idempotent_and_recipient_scoped() {
        let p = dir();
        let j = Journal::open(&p).unwrap();
        let task = json!({"id":"child-1","status":"completed","finishedAt":"2024-01-01T00:00:01Z","input":"secret","output":"private"});
        j.record(&task, "lead-1").unwrap();
        j.record(&task, "lead-1").unwrap();
        let rows = j.outcomes("lead-1").unwrap();
        assert_eq!(
            rows,
            vec![
                json!({"eventId":"task-outcome:child-1","taskId":"child-1","delegator":"lead-1","status":"completed","finishedAt":"2024-01-01T00:00:01Z","notify":"all","urgency":"routine"})
            ]
        );
        assert!(j.outcomes("other").unwrap().is_empty());
        drop(j);
        let j = Journal::open(&p).unwrap();
        assert_eq!(j.outcomes("lead-1").unwrap(), rows);
        drop(j);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn notification_modes_filter_alerts_but_keep_rows() {
        let p = dir();
        let j = Journal::open(&p).unwrap();
        j.record(&json!({"id":"quiet","status":"completed","notify":"silent","finishedAt":"2024-01-01T00:00:01Z"}), "lead").unwrap();
        j.record(&json!({"id":"loud","status":"completed","notify":"failure","finishedAt":"2024-01-01T00:00:02Z"}), "lead").unwrap();
        j.record(&json!({"id":"bad","status":"failed","notify":"failure","finishedAt":"2024-01-01T00:00:03Z"}), "lead").unwrap();
        let rows = j.outcomes("lead").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["taskId"], "bad");
        assert_eq!(rows[0]["notify"], "failure");
        let db = j.db.lock().unwrap();
        let stored: i64 = db
            .query_row("SELECT count(*) FROM task_outcomes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, 3);
        drop(db);
        drop(j);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn alert_batches_group_routine_and_pass_urgent() {
        let p = dir();
        let j = Journal::open(&p).unwrap();
        let at = |secs: i64| {
            chrono::DateTime::from_timestamp(1_700_000_000 + secs, 0)
                .unwrap()
                .to_rfc3339()
        };
        for index in 0..10 {
            j.record(
                &json!({"id":format!("routine-{index}"),"status":"completed","urgency":"routine","finishedAt":at(index)}),
                "lead-a",
            )
            .unwrap();
        }
        j.record(
            &json!({"id":"urgent-1","status":"failed","urgency":"urgent","finishedAt":at(5)}),
            "lead-a",
        )
        .unwrap();
        j.record(
            &json!({"id":"quiet-urgent","status":"completed","notify":"silent","urgency":"urgent","finishedAt":at(6)}),
            "lead-a",
        )
        .unwrap();
        j.record(
            &json!({"id":"other-1","status":"completed","urgency":"routine","finishedAt":at(1)}),
            "lead-b",
        )
        .unwrap();
        let t0 = 1_700_000_000.0;
        let early = j.alerts("lead-a", t0 + 30.0).unwrap();
        assert_eq!(early["urgent"].as_array().unwrap().len(), 1);
        assert_eq!(early["urgent"][0]["taskId"], "urgent-1");
        assert!(early["batches"].as_array().unwrap().is_empty());
        assert_eq!(early["pendingRoutine"], 10);
        let ready = j.alerts("lead-a", t0 + 61.0).unwrap();
        assert_eq!(ready["batches"].as_array().unwrap().len(), 1);
        let batch = &ready["batches"][0];
        assert_eq!(batch["kind"], "summary");
        assert_eq!(batch["count"], 10);
        assert_eq!(batch["items"].as_array().unwrap().len(), 10);
        assert!(batch["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["urgency"] == "routine"));
        assert_eq!(ready["pendingRoutine"], 0);
        let other = j.alerts("lead-b", t0 + 61.0).unwrap();
        assert_eq!(other["batches"].as_array().unwrap().len(), 1);
        assert_eq!(other["batches"][0]["count"], 1);
        assert_eq!(other["batches"][0]["items"][0]["taskId"], "other-1");
        let revoked = j.alerts("revoked-lead", t0 + 61.0).unwrap();
        assert!(revoked["urgent"].as_array().unwrap().is_empty());
        assert!(revoked["batches"].as_array().unwrap().is_empty());
        assert_eq!(revoked["pendingRoutine"], 0);
        drop(j);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn startup_records_interrupted_outcomes_once() {
        let p = dir();
        {
            let j = Journal::open(&p).unwrap();
            j.record(&json!({"id":"job-1","status":"running"}), "lead-2")
                .unwrap();
            assert!(j.outcomes("lead-2").unwrap().is_empty());
        }
        let j = Journal::open(&p).unwrap();
        let rows = j.outcomes("lead-2").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["eventId"], "task-outcome:job-1");
        assert_eq!(rows[0]["delegator"], "lead-2");
        assert_eq!(rows[0]["status"], "interrupted");
        assert!(rows[0]["finishedAt"]
            .as_str()
            .is_some_and(|s| s.ends_with('Z')));
        drop(j);
        let j = Journal::open(&p).unwrap();
        assert_eq!(j.outcomes("lead-2").unwrap(), rows);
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
