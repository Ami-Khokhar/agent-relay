use crate::file_lock::FileLock;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rusqlite::{
    params, params_from_iter, types::Value as SqlValue, Connection, OpenFlags, OptionalExtension,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::Mutex,
};

const FIELDS: [&str; 24] = [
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
    "projectId",
];

pub const ALERT_WINDOW_SECONDS: f64 = 60.0;

const REPLAY_OUTCOMES_SQL: &str = "SELECT id, taskId, delegator, status, finishedAt, seq FROM task_outcomes WHERE delegator=?1 AND acknowledgedAt IS NULL AND stale=0 AND (?2 IS NULL OR seq>?2) AND ((status='completed' AND COALESCE(notify,'all') IN ('all','automatic','completion')) OR (status IN ('failed','timed_out','interrupted') AND COALESCE(notify,'all') IN ('all','automatic','failure','attention')) OR (status='cancelled' AND COALESCE(notify,'all') IN ('all','automatic','attention'))) ORDER BY seq LIMIT ?3";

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
    db: Mutex<Connection>,
    /// Declared after `db`: fields drop in order, and SQLite closes first.
    _lock: FileLock,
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
        let lock = FileLock::try_new(lock).map_err(|e| e.to_string())?;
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
        db.execute_batch(&format!("CREATE TABLE IF NOT EXISTS tasks ({columns}); CREATE INDEX IF NOT EXISTS tasks_created_order ON tasks ({} DESC, id DESC); DROP INDEX IF EXISTS tasks_created;", crate::ledger::CREATED_OR_EMPTY)).map_err(|e| e.to_string())?;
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
        db.execute_batch("CREATE TABLE IF NOT EXISTS task_outcomes (seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE, taskId TEXT NOT NULL UNIQUE, delegator TEXT NOT NULL, status TEXT NOT NULL, finishedAt TEXT, notify TEXT, urgency TEXT, stale INTEGER NOT NULL DEFAULT 0); CREATE INDEX IF NOT EXISTS task_outcomes_delegator ON task_outcomes (delegator, seq);").map_err(|e| e.to_string())?;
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
        let has_project: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tasks') WHERE name='projectId')",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !has_project {
            db.execute_batch("ALTER TABLE tasks ADD COLUMN \"projectId\" TEXT;")
                .map_err(|e| e.to_string())?;
        }
        let has_ack: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('task_outcomes') WHERE name='acknowledgedAt')",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !has_ack {
            db.execute_batch("ALTER TABLE task_outcomes ADD COLUMN \"acknowledgedAt\" TEXT;")
                .map_err(|e| e.to_string())?;
        }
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
        let has_stale: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('task_outcomes') WHERE name='stale')",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !has_stale {
            db.execute_batch(
                "ALTER TABLE task_outcomes ADD COLUMN stale INTEGER NOT NULL DEFAULT 0;",
            )
            .map_err(|e| e.to_string())?;
        }
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS outcome_cursor_secret (id INTEGER PRIMARY KEY CHECK (id=1), secret TEXT NOT NULL);",
        )
        .map_err(|e| e.to_string())?;
        db.execute(
            "INSERT OR IGNORE INTO outcome_cursor_secret (id, secret) VALUES (1, ?1)",
            params![format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            )],
        )
        .map_err(|e| e.to_string())?;
        for field in [
            "rootTaskId",
            "sessionId",
            "agentId",
            "workflowId",
            "teamId",
            "status",
            "projectId",
        ] {
            db.execute_batch(&format!(
                "CREATE INDEX IF NOT EXISTS \"tasks_{field}_created\" ON tasks (\"{field}\", {} DESC, id DESC); DROP INDEX IF EXISTS \"tasks_{field}\";",
                crate::ledger::CREATED_OR_EMPTY
            ))
            .map_err(|e| e.to_string())?;
        }
        db.execute("UPDATE tasks SET status='interrupted', finishedAt=strftime('%Y-%m-%dT%H:%M:%fZ','now'), runtimeMs=NULL WHERE status IN ('queued','running')", []).map_err(|e| e.to_string())?;
        let terminal: Vec<TerminalTask> = {
            let mut stmt = db
                .prepare("SELECT id, delegator, status, finishedAt, notify, urgency FROM tasks WHERE status IN ('completed','failed','timed_out','cancelled','interrupted') ORDER BY rowid")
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
        let interrupted: Vec<(Value, String)> = {
            let mut stmt = db
                .prepare("SELECT id, sessionId, workflowId, teamId, delegator, projectId FROM tasks WHERE status='interrupted' ORDER BY rowid")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| {
                    let id: String = r.get(0)?;
                    let delegator: Option<String> = r.get(4)?;
                    Ok((
                        json!({
                            "id": id,
                            "status": "interrupted",
                            "sessionId": r.get::<_, Option<String>>(1)?,
                            "workflowId": r.get::<_, Option<String>>(2)?,
                            "teamId": r.get::<_, Option<String>>(3)?,
                            "projectId": r.get::<_, Option<String>>(5)?,
                        }),
                        delegator.unwrap_or_default(),
                    ))
                })
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };
        for (task, delegator) in interrupted {
            if !delegator.trim().is_empty() {
                crate::events::on_task(&task, &delegator);
            }
        }
        if crate::release_schema::CURRENT_DATA_SCHEMA >= 2 {
            let has_generation: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tasks') WHERE name='schemaGeneration')",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?;
            if !has_generation {
                db.execute_batch("ALTER TABLE tasks ADD COLUMN schemaGeneration INTEGER NOT NULL DEFAULT 2;")
                    .map_err(|e| e.to_string())?;
            }
        }
        let schema_path = dir.join("app-schema.json");
        let schema_body = format!("{{\"schema\":{}}}\n", crate::release_schema::CURRENT_DATA_SCHEMA);
        fs::write(&schema_path, schema_body).map_err(|e| e.to_string())?;
        Ok(Self {
            _lock: lock,
            db: Mutex::new(db),
        })
    }
    pub(crate) fn read<T>(&self, query: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, String> {
        query(&self.db.lock().unwrap_or_else(|e| e.into_inner())).map_err(|e| e.to_string())
    }
    pub fn task_status(&self, task_id: &str) -> Result<Option<String>, String> {
        let db = self.db.lock().unwrap_or_else(|e| e.into_inner());
        db.query_row("SELECT status FROM tasks WHERE id=?1", params![task_id], |r| r.get(0)).optional().map_err(|e| e.to_string())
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
        db.prepare_cached(&sql)
            .and_then(|mut stmt| stmt.execute(params_from_iter(row.iter())))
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
        drop(db);
        crate::events::on_task(task, delegator);
        Ok(())
    }

    pub fn mark_stale(&self, task_ids: &[String]) -> Result<(), String> {
        if task_ids.is_empty() {
            return Ok(());
        }
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let marks = task_ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        db.execute(
            &format!(
                "UPDATE task_outcomes SET stale=1 WHERE status != 'cancelled' AND taskId IN ({marks})"
            ),
            params_from_iter(task_ids.iter()),
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn outcome_rows(&self, delegator: &str) -> Result<Vec<(Value, bool)>, String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let mut stmt = db
            .prepare("SELECT id, taskId, delegator, status, finishedAt, notify, urgency, stale, acknowledgedAt FROM task_outcomes WHERE delegator=?1 ORDER BY seq")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([delegator], |r| {
                let notify: Option<String> = r.get(5)?;
                let urgency: Option<String> = r.get(6)?;
                let acked: Option<String> = r.get(8)?;
                Ok((json!({
                    "eventId": r.get::<_, String>(0)?,
                    "taskId": r.get::<_, String>(1)?,
                    "delegator": r.get::<_, String>(2)?,
                    "status": r.get::<_, String>(3)?,
                    "finishedAt": r.get::<_, Option<String>>(4)?,
                    "notify": notify.unwrap_or_else(|| "all".into()),
                    "stale": r.get::<_, i64>(7)? != 0,
                    "urgency": if urgency.as_deref() == Some("urgent") { "urgent" } else { "routine" }
                }), acked.is_some()))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    pub fn outcomes(&self, delegator: &str) -> Result<Vec<Value>, String> {
        Ok(self
            .outcome_rows(delegator)?
            .into_iter()
            .filter(|(row, _)| outcome_alerts(row))
            .map(|(row, _)| row)
            .collect())
    }
    pub fn pending_outcomes(
        &self,
        delegator: &str,
        limit: usize,
        after_seq: Option<i64>,
    ) -> Result<(Vec<Value>, Option<String>), String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let mut stmt = db
            .prepare(REPLAY_OUTCOMES_SQL)
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![delegator, after_seq, limit as i64 + 1], |r| {
                Ok((
                    json!({
                        "eventId": r.get::<_, String>(0)?,
                        "taskId": r.get::<_, String>(1)?,
                        "delegator": r.get::<_, String>(2)?,
                        "status": r.get::<_, String>(3)?,
                        "finishedAt": r.get::<_, Option<String>>(4)?
                    }),
                    r.get::<_, i64>(5)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut rows: Vec<(Value, i64)> = rows
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        let next = if rows.len() > limit {
            rows.truncate(limit);
            let secret = cursor_secret(&db)?;
            rows.last()
                .map(|(_, seq)| encode_cursor(&secret, delegator, *seq))
        } else {
            None
        };
        Ok((rows.into_iter().map(|(row, _)| row).collect(), next))
    }
    pub fn stream_outcomes(
        &self,
        delegator: &str,
        limit: usize,
        after_seq: Option<i64>,
    ) -> Result<Vec<(i64, String, Value)>, String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let mut stmt = db
            .prepare(REPLAY_OUTCOMES_SQL)
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![delegator, after_seq, limit as i64], |r| {
                Ok((
                    r.get::<_, i64>(5)?,
                    json!({
                        "eventId": r.get::<_, String>(0)?,
                        "taskId": r.get::<_, String>(1)?,
                        "delegator": r.get::<_, String>(2)?,
                        "status": r.get::<_, String>(3)?,
                        "finishedAt": r.get::<_, Option<String>>(4)?
                    }),
                ))
            })
            .map_err(|e| e.to_string())?;
        let secret = cursor_secret(&db)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map(|rows| {
                rows.into_iter()
                    .map(|(seq, row)| (seq, encode_cursor(&secret, delegator, seq), row))
                    .collect()
            })
            .map_err(|e| e.to_string())
    }
    /// `ancestorSessionId` is set only when every ancestor up to the root is in one session:
    /// a worker may place a child in any session, so the parent alone proves nothing.
    #[rustfmt::skip]
    pub fn outcome_for_task(&self, task_id: &str) -> Result<Option<Value>, String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        db.query_row("SELECT t.sessionId, t.agentId, t.status, t.notify, o.id, o.delegator, o.status, o.stale, o.acknowledgedAt, t.parentTaskId, (WITH RECURSIVE a(id, parentTaskId, sessionId) AS (SELECT id, parentTaskId, sessionId FROM tasks WHERE id = t.parentTaskId UNION SELECT p.id, p.parentTaskId, p.sessionId FROM tasks p JOIN a ON p.id = a.parentTaskId) SELECT CASE WHEN COUNT(sessionId) = COUNT(*) AND COUNT(DISTINCT sessionId) = 1 AND SUM(parentTaskId IS NULL) = 1 THEN MIN(sessionId) END FROM a) FROM tasks t LEFT JOIN task_outcomes o ON o.taskId = t.id WHERE t.id = ?1", [task_id], |r| {
            Ok(json!({"taskId": task_id, "sessionId": r.get::<_, Option<String>>(0)?, "agentId": r.get::<_, Option<String>>(1)?,
                "taskStatus": r.get::<_, Option<String>>(2)?, "notify": r.get::<_, Option<String>>(3)?.unwrap_or_else(|| "all".into()),
                "eventId": r.get::<_, Option<String>>(4)?, "delegator": r.get::<_, Option<String>>(5)?, "status": r.get::<_, Option<String>>(6)?,
                "stale": r.get::<_, Option<i64>>(7)?.unwrap_or(0) != 0, "acknowledged": r.get::<_, Option<String>>(8)?.is_some(),
                "parentTaskId": r.get::<_, Option<String>>(9)?, "ancestorSessionId": r.get::<_, Option<String>>(10)?}))
        }).optional().map_err(|e| e.to_string())
    }
    pub fn decode_outcome_cursor(&self, delegator: &str, cursor: &str) -> Result<i64, String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        decode_cursor(&cursor_secret(&db)?, delegator, cursor)
    }
    pub fn acknowledge_outcome(&self, delegator: &str, event_id: &str) -> Result<bool, String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let exists: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM task_outcomes WHERE id=?1 AND delegator=?2)",
                params![event_id, delegator],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !exists {
            return Ok(false);
        }
        db.execute(
            "UPDATE task_outcomes SET acknowledgedAt=COALESCE(acknowledgedAt, strftime('%Y-%m-%dT%H:%M:%fZ','now')) WHERE id=?1 AND delegator=?2",
            params![event_id, delegator],
        )
        .map_err(|e| e.to_string())?;
        Ok(true)
    }
    pub fn alerts(&self, delegator: &str, now: f64) -> Result<Value, String> {
        let rows: Vec<Value> = self
            .outcome_rows(delegator)?
            .into_iter()
            .filter(|(row, acked)| {
                !*acked && row["stale"] != true && outcome_alerts(row)
            })
            .map(|(row, _)| row)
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
fn outcome_alerts(row: &Value) -> bool {
    let mode = row["notify"].as_str().unwrap_or("all");
    crate::preferences::valid_notify_mode(mode)
        && crate::preferences::alerts(Some(mode), row["status"].as_str().unwrap_or(""))
}
fn cursor_secret(db: &Connection) -> Result<String, String> {
    db.query_row(
        "SELECT secret FROM outcome_cursor_secret WHERE id=1",
        [],
        |r| r.get(0),
    )
    .map_err(|e| e.to_string())
}
fn encode_cursor(secret: &str, delegator: &str, seq: i64) -> String {
    let expires = chrono::Utc::now().timestamp() + 7 * 86_400;
    let encoded =
        URL_SAFE_NO_PAD.encode(json!({"v":1,"d":delegator,"s":seq,"exp":expires}).to_string());
    format!(
        "{encoded}.{}",
        hex(&hmac_sha256(secret.as_bytes(), encoded.as_bytes()))
    )
}
fn decode_cursor(secret: &str, delegator: &str, cursor: &str) -> Result<i64, String> {
    let invalid = || "invalid_cursor".to_owned();
    let (encoded, signature) = cursor.split_once('.').ok_or_else(invalid)?;
    let expected = hex(&hmac_sha256(secret.as_bytes(), encoded.as_bytes()));
    if signature.len() != expected.len()
        || signature
            .bytes()
            .zip(expected.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            != 0
    {
        return Err(invalid());
    }
    let payload = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| invalid())?;
    let value: Value = serde_json::from_slice(&payload).map_err(|_| invalid())?;
    if value.get("v") != Some(&json!(1)) || value.get("d") != Some(&json!(delegator)) {
        return Err(invalid());
    }
    if value
        .get("exp")
        .and_then(Value::as_i64)
        .is_none_or(|expires| expires <= chrono::Utc::now().timestamp())
    {
        return Err(invalid());
    }
    value
        .get("s")
        .and_then(Value::as_i64)
        .filter(|seq| *seq > 0)
        .ok_or_else(invalid)
}
fn hmac_sha256(key: &[u8], message: &[u8]) -> Vec<u8> {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = block.iter().map(|b| b ^ 0x36).collect::<Vec<_>>();
    inner.extend_from_slice(message);
    let mut outer = block.iter().map(|b| b ^ 0x5c).collect::<Vec<_>>();
    outer.extend_from_slice(&Sha256::digest(inner));
    Sha256::digest(outer).to_vec()
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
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
                json!({"eventId":"task-outcome:child-1","taskId":"child-1","delegator":"lead-1","status":"completed","finishedAt":"2024-01-01T00:00:01Z","notify":"all","stale":false,"urgency":"routine"})
            ]
        );
        j.mark_stale(&["child-1".to_owned()]).unwrap();
        j.mark_stale(&["child-1".to_owned()]).unwrap();
        let rows = j.outcomes("lead-1").unwrap();
        assert_eq!(rows[0]["stale"], true);
        assert_eq!(rows[0]["status"], "completed");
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
        let (pending, _) = j.pending_outcomes("lead", 10, None).unwrap();
        assert_eq!(
            pending
                .iter()
                .map(|r| r["taskId"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["bad"]
        );
        let streamed = j.stream_outcomes("lead", 10, None).unwrap();
        assert_eq!(streamed.len(), 1);
        assert_eq!(streamed[0].2["taskId"], "bad");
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
        assert!(j
            .acknowledge_outcome("lead-a", "task-outcome:urgent-1")
            .unwrap());
        for index in 0..10 {
            assert!(j
                .acknowledge_outcome("lead-a", &format!("task-outcome:routine-{index}"))
                .unwrap());
        }
        let acked = j.alerts("lead-a", t0 + 61.0).unwrap();
        assert!(acked["urgent"].as_array().unwrap().is_empty());
        assert!(acked["batches"].as_array().unwrap().is_empty());
        assert_eq!(acked["pendingRoutine"], 0);
        assert_eq!(j.outcomes("lead-a").unwrap().len(), 11);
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
    fn pending_outcomes_replay_ack_and_cursor_binding() {
        let p = dir();
        let j = Journal::open(&p).unwrap();
        for (id, delegator) in [("a", "lead-1"), ("b", "lead-1"), ("c", "other")] {
            j.record(
                &json!({"id":id,"status":"completed","finishedAt":"2024-01-01T00:00:01Z"}),
                delegator,
            )
            .unwrap();
        }
        let (page, cursor) = j.pending_outcomes("lead-1", 1, None).unwrap();
        assert_eq!(page[0]["eventId"], "task-outcome:a");
        let cursor = cursor.unwrap();
        let (replay, replay_cursor) = j.pending_outcomes("lead-1", 1, None).unwrap();
        assert_eq!(replay, page);
        let after = j.decode_outcome_cursor("lead-1", &cursor).unwrap();
        // Cursors embed wall-clock expiry, so compare decoded seq, not strings.
        assert_eq!(
            j.decode_outcome_cursor("lead-1", replay_cursor.as_deref().unwrap())
                .unwrap(),
            after
        );
        let (page, next) = j.pending_outcomes("lead-1", 1, Some(after)).unwrap();
        assert_eq!(page[0]["eventId"], "task-outcome:b");
        assert!(next.is_none());
        assert!(j.decode_outcome_cursor("other", &cursor).is_err());
        let mut tampered = cursor.clone();
        tampered.pop();
        tampered.push(if cursor.ends_with('0') { '1' } else { '0' });
        assert!(j.decode_outcome_cursor("lead-1", &tampered).is_err());
        assert!(j.decode_outcome_cursor("lead-1", "not-a-cursor").is_err());
        assert!(j.decode_outcome_cursor("lead-1", "").is_err());
        let secret = cursor_secret(&j.db.lock().unwrap()).unwrap();
        let expired_payload =
            URL_SAFE_NO_PAD.encode(json!({"v":1,"d":"lead-1","s":1,"exp":1}).to_string());
        let expired = format!(
            "{expired_payload}.{}",
            hex(&hmac_sha256(secret.as_bytes(), expired_payload.as_bytes()))
        );
        assert!(j.decode_outcome_cursor("lead-1", &expired).is_err());
        assert!(j.acknowledge_outcome("lead-1", "task-outcome:a").unwrap());
        assert!(j.acknowledge_outcome("lead-1", "task-outcome:a").unwrap());
        assert!(!j.acknowledge_outcome("lead-1", "task-outcome:c").unwrap());
        assert!(!j
            .acknowledge_outcome("lead-1", "task-outcome:missing")
            .unwrap());
        let (page, _) = j.pending_outcomes("lead-1", 10, None).unwrap();
        assert_eq!(
            page.iter()
                .map(|r| r["eventId"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["task-outcome:b"]
        );
        assert_eq!(j.outcomes("lead-1").unwrap().len(), 2);
        drop(j);
        let j = Journal::open(&p).unwrap();
        assert_eq!(j.decode_outcome_cursor("lead-1", &cursor).unwrap(), after);
        let (page, _) = j.pending_outcomes("lead-1", 10, None).unwrap();
        assert_eq!(page[0]["eventId"], "task-outcome:b");
        assert!(j.acknowledge_outcome("lead-1", "task-outcome:a").unwrap());
        assert!(j.acknowledge_outcome("lead-1", "task-outcome:b").unwrap());
        assert!(j.pending_outcomes("lead-1", 10, None).unwrap().0.is_empty());
        drop(j);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn outcome_readers_filter_stored_notification_modes_consistently() {
        let p = dir();
        let j = Journal::open(&p).unwrap();
        for (id, status, mode) in [
            ("legacy", "completed", None),
            ("allowed", "failed", Some("failure")),
            ("silent", "completed", Some("silent")),
            ("wrong-status", "completed", Some("failure")),
            ("unknown", "completed", Some("legacy-mode")),
        ] {
            j.record(
                &json!({"id":id,"status":status,"notify":mode,"urgency":"urgent"}),
                "lead-1",
            )
            .unwrap();
        }
        let expected = vec!["legacy", "allowed"];
        let outcomes = j.outcomes("lead-1").unwrap();
        assert_eq!(
            outcomes.iter().map(|row| row["taskId"].as_str().unwrap()).collect::<Vec<_>>(),
            expected
        );
        let pending = j.pending_outcomes("lead-1", 10, None).unwrap().0;
        assert_eq!(
            pending.iter().map(|row| row["taskId"].as_str().unwrap()).collect::<Vec<_>>(),
            expected
        );
        let streamed = j.stream_outcomes("lead-1", 10, None).unwrap();
        assert_eq!(
            streamed.iter().map(|(_, _, row)| row["taskId"].as_str().unwrap()).collect::<Vec<_>>(),
            expected
        );
        let alerts = j.alerts("lead-1", 100.0).unwrap();
        assert_eq!(
            alerts["urgent"].as_array().unwrap().iter().map(|row| row["taskId"].as_str().unwrap()).collect::<Vec<_>>(),
            expected
        );
        drop(j);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn stream_outcomes_cursors_replay_until_acknowledged() {
        let p = dir();
        let j = Journal::open(&p).unwrap();
        for id in ["a", "b"] {
            j.record(
                &json!({"id":id,"status":"completed","finishedAt":"2024-01-01T00:00:01Z"}),
                "lead-1",
            )
            .unwrap();
        }
        let rows = j.stream_outcomes("lead-1", 10, None).unwrap();
        let (seq_a, cursor_a, row_a) = rows[0].clone();
        let (seq_b, cursor_b, row_b) = rows[1].clone();
        assert_eq!(row_a["eventId"], "task-outcome:a");
        assert_eq!(row_b["eventId"], "task-outcome:b");
        // Cursors embed wall-clock expiry (now + 7d), so a replay across a
        // second boundary regenerates a different string. Compare the events
        // and decode each cursor instead of comparing cursor strings.
        assert_eq!(j.decode_outcome_cursor("lead-1", &cursor_a).unwrap(), seq_a);
        assert_eq!(j.decode_outcome_cursor("lead-1", &cursor_b).unwrap(), seq_b);
        // Inclusive resume is seq_a - 1 as the exclusive bound: A replays.
        let replay = j.stream_outcomes("lead-1", 10, Some(seq_a - 1)).unwrap();
        assert_eq!(
            replay
                .iter()
                .map(|(seq, _cursor, value)| (*seq, value.clone()))
                .collect::<Vec<_>>(),
            rows.iter()
                .map(|(seq, _cursor, value)| (*seq, value.clone()))
                .collect::<Vec<_>>()
        );
        for (seq, cursor, _value) in &replay {
            assert_eq!(j.decode_outcome_cursor("lead-1", cursor).unwrap(), *seq);
        }
        // Acknowledging A removes it from the replay without hiding B.
        assert!(j.acknowledge_outcome("lead-1", "task-outcome:a").unwrap());
        let rows = j.stream_outcomes("lead-1", 10, Some(seq_a - 1)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, seq_b);
        assert_eq!(rows[0].2, row_b);
        assert_eq!(rows[0].2["eventId"], "task-outcome:b");
        assert_eq!(
            j.decode_outcome_cursor("lead-1", &rows[0].1).unwrap(),
            seq_b
        );
        drop(j);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn stale_rows_are_omitted_from_replay_but_kept_in_outcomes() {
        let p = dir();
        let j = Journal::open(&p).unwrap();
        for (id, status) in [
            ("fresh", "completed"),
            ("stale-one", "completed"),
            ("failed-fresh", "failed"),
        ] {
            j.record(
                &json!({"id":id,"status":status,"finishedAt":"2024-01-01T00:00:01Z"}),
                "lead-1",
            )
            .unwrap();
        }
        j.mark_stale(&["stale-one".to_owned()]).unwrap();
        let rows = j.outcomes("lead-1").unwrap();
        assert_eq!(
            rows.iter()
                .map(|r| r["taskId"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["fresh", "stale-one", "failed-fresh"]
        );
        assert_eq!(
            rows.iter()
                .map(|r| r["stale"].as_bool().unwrap())
                .collect::<Vec<_>>(),
            vec![false, true, false]
        );
        let expected = vec!["fresh", "failed-fresh"];
        let (pending, _) = j.pending_outcomes("lead-1", 10, None).unwrap();
        assert_eq!(
            pending
                .iter()
                .map(|r| r["taskId"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
        for row in &pending {
            let mut keys: Vec<&str> = row
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            keys.sort_unstable();
            assert_eq!(
                keys,
                vec!["delegator", "eventId", "finishedAt", "status", "taskId"]
            );
        }
        let streamed = j.stream_outcomes("lead-1", 10, None).unwrap();
        assert_eq!(
            streamed
                .iter()
                .map(|r| r.2["taskId"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
        assert!(streamed
            .iter()
            .all(|r| !r.2.as_object().unwrap().contains_key("stale")));
        // Cursor pages skip the stale middle row without hiding the non-stale failure after it.
        let (page, cursor) = j.pending_outcomes("lead-1", 1, None).unwrap();
        assert_eq!(page[0]["taskId"], "fresh");
        let after = j.decode_outcome_cursor("lead-1", &cursor.unwrap()).unwrap();
        let (page, next) = j.pending_outcomes("lead-1", 1, Some(after)).unwrap();
        assert_eq!(page[0]["taskId"], "failed-fresh");
        assert!(next.is_none());
        let streamed_after = j.stream_outcomes("lead-1", 10, Some(after)).unwrap();
        assert_eq!(streamed_after.len(), 1);
        assert_eq!(streamed_after[0].2["taskId"], "failed-fresh");
        // Ack semantics unchanged: stale rows stay ackable, acked rows leave replay, durable outcomes remain.
        assert!(j
            .acknowledge_outcome("lead-1", "task-outcome:stale-one")
            .unwrap());
        assert!(j
            .acknowledge_outcome("lead-1", "task-outcome:fresh")
            .unwrap());
        let (pending, _) = j.pending_outcomes("lead-1", 10, None).unwrap();
        assert_eq!(
            pending
                .iter()
                .map(|r| r["taskId"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["failed-fresh"]
        );
        assert_eq!(j.outcomes("lead-1").unwrap().len(), 3);
        drop(j);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn opens_existing_python_schema() {
        let p = dir();
        {
            let db = Connection::open(p.join("executions.sqlite3")).unwrap();
            db.execute_batch("CREATE TABLE tasks (id TEXT PRIMARY KEY, parentTaskId TEXT, rootTaskId TEXT, depth INTEGER, sessionId TEXT, agentId TEXT, workflowId TEXT, stepId TEXT, teamId TEXT, assignmentId TEXT, participantId TEXT, status TEXT, createdAt TEXT, startedAt TEXT, finishedAt TEXT, runtimeMs INTEGER, inputChars INTEGER, outputChars INTEGER, inputTokens INTEGER, outputTokens INTEGER); INSERT INTO tasks(id,status) VALUES('old','queued'); CREATE TABLE task_outcomes (seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE, taskId TEXT NOT NULL UNIQUE, delegator TEXT NOT NULL, status TEXT NOT NULL, finishedAt TEXT); INSERT INTO task_outcomes(id,taskId,delegator,status,finishedAt) VALUES('task-outcome:old2','old2','lead-old','completed','2024-01-01T00:00:01Z');").unwrap();
        }
        let j = Journal::open(&p).unwrap();
        let old_outcomes = j.outcomes("lead-old").unwrap();
        assert_eq!(old_outcomes[0]["status"], "completed");
        assert_eq!(old_outcomes[0]["stale"], false);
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

    fn filtered_page_plan(db: &Connection, field: &str, cursor: Option<[&str; 2]>) -> String {
        let mut args = vec!["value".to_string()];
        let cursor = cursor.map(|c| c.map(String::from).to_vec());
        let sql = crate::ledger::tasks_sql(vec![format!("\"{field}\" = ?")], &mut args, cursor, 50, false);
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let steps = stmt
            .query_map(rusqlite::params_from_iter(args.iter()), |r| r.get(3))
            .unwrap();
        steps.collect::<Result<Vec<String>, _>>().unwrap().join(" ")
    }

    #[test]
    fn migrates_legacy_filter_indexes_to_composite_created_indexes() {
        let p = dir();
        {
            let db = Connection::open(p.join("executions.sqlite3")).unwrap();
            db.execute_batch(
                "CREATE TABLE tasks (id TEXT PRIMARY KEY, parentTaskId TEXT, rootTaskId TEXT, depth INTEGER, sessionId TEXT, agentId TEXT, workflowId TEXT, stepId TEXT, teamId TEXT, assignmentId TEXT, participantId TEXT, status TEXT, createdAt TEXT, startedAt TEXT, finishedAt TEXT, runtimeMs INTEGER, inputChars INTEGER, outputChars INTEGER, inputTokens INTEGER, outputTokens INTEGER);
                 CREATE INDEX tasks_agentId ON tasks (\"agentId\");
                 INSERT INTO tasks(id,agentId,status,createdAt) VALUES('t1','a1','completed','2026-01-01T00:00:01Z');
                 INSERT INTO tasks(id,agentId,status,createdAt) VALUES('t2','a1','failed','2026-01-01T00:00:02Z');",
            )
            .unwrap();
            let before_plan = filtered_page_plan(&db, "agentId", None);
            assert!(before_plan.contains("TEMP B-TREE"), "expected temp b-tree before migration: {before_plan}");
        }
        let j = Journal::open(&p).unwrap();
        let db = j.db.lock().unwrap();
        for field in ["rootTaskId", "sessionId", "agentId", "workflowId", "teamId", "status", "projectId"] {
            let index = format!("SEARCH tasks USING INDEX tasks_{field}_created");
            assert_eq!(filtered_page_plan(&db, field, None), format!("{index} ({field}=?)"));
            for created in ["", "2026-01-01T00:00:00Z"] {
                assert_eq!(
                    filtered_page_plan(&db, field, Some([created, "t1"])),
                    format!("{index} ({field}=? AND <expr><?)")
                );
            }
            let legacy: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?)",
                    [format!("tasks_{field}")],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(!legacy, "legacy index tasks_{field} should be dropped");
        }
        let count: i64 = db.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 2);
        drop(db);
        drop(j);
        fs::remove_dir_all(p).unwrap();
    }
}
