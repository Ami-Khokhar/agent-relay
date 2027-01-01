//! Durable intake queue for tasks submitted while an update barrier holds
//! admission closed. Separate SQLite DB (`intake-queue.sqlite3`) in the
//! service state dir, outside data restored by a rollback snapshot.
//! Only the listening service process accepts queued work. See `docs/intake-queue.md`.
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{fs::{File, OpenOptions}, os::unix::{fs::OpenOptionsExt, io::AsRawFd}, path::{Path, PathBuf}};

#[allow(dead_code)]
pub(crate) const SCHEMA: &str = "agent-relay.intake-queue/v1";
pub(crate) const FINGERPRINT_VERSION: &str = "agent-relay.task-fingerprint/v1";
const DEFAULT_MAX: usize = 1000;
const DEFAULT_RETAIN_SECS: i64 = 7 * 24 * 3600;
/// Meaningful request fields hashed into the fingerprint. Transport concerns
/// (`waitMs`, `requestId`, timestamps, retry counters) are excluded by omission.
pub(crate) const FINGERPRINT_FIELDS: [&str; 20] = ["agentId", "input", "sessionId", "timeoutMs", "notify", "urgency", "readOnly", "parentTaskId", "rootTaskId", "teamId", "participantId", "assignmentId", "attemptId", "workflowId", "stepId", "cwd", "workspace", "depth", "options", "projectId"];

/// Compact JSON: object keys recursively sorted, array order preserved, UTF-8 out.
pub(crate) fn canonical_json(value: &Value) -> String { let mut out = String::new(); write_canonical(value, &mut out); out }
fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => out.push_str(&serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())),
        Value::Array(items) => { out.push('['); for (i, it) in items.iter().enumerate() { if i > 0 { out.push(','); } write_canonical(it, out); } out.push(']'); }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect(); keys.sort();
            out.push('{');
            for (i, k) in keys.iter().enumerate() { if i > 0 { out.push(','); } out.push_str(&serde_json::to_string(k).unwrap_or_else(|_| "\"\"".into())); out.push(':'); write_canonical(&map[*k], out); }
            out.push('}');
        }
    }
}
fn normalized_field(field: &str, v: &Value) -> Value {
    // cwd/workspace participate normalized: canonical path when it exists,
    // trailing slashes stripped otherwise, so equivalent spellings match.
    if matches!(field, "cwd" | "workspace") {
        if let Some(s) = v.as_str() {
            let p = Path::new(s);
            if let Ok(c) = std::fs::canonicalize(p) { return json!(c.to_string_lossy()); }
            return json!(s.trim_end_matches('/'));
        }
    }
    v.clone()
}
pub(crate) fn fingerprint(request: &Value) -> String {
    let mut filtered = Map::new();
    if let Some(obj) = request.as_object() { for f in FINGERPRINT_FIELDS { if let Some(v) = obj.get(f) { filtered.insert(f.to_owned(), normalized_field(f, v)); } } }
    format!("{:x}", Sha256::digest(canonical_json(&Value::Object(filtered)).as_bytes()))
}
pub(crate) fn now_rfc3339() -> String { chrono::Utc::now().to_rfc3339() }
fn plus_secs(rfc3339: &str, secs: i64) -> String {
    let t = chrono::DateTime::parse_from_rfc3339(rfc3339).map(|d| d.timestamp()).unwrap_or_else(|_| chrono::Utc::now().timestamp());
    chrono::DateTime::from_timestamp(t + secs, 0).map(|d| d.to_rfc3339()).unwrap_or_else(|| rfc3339.to_owned())
}
fn env_usize(name: &str, default: usize) -> usize { std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default) }

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(crate) struct Entry { pub task_id: String, pub submitter_id: String, pub workspace_id: String, pub client_task_id: String, pub fingerprint: String, pub status: String, pub request_json: String, pub receipt_at: String, pub failure: Option<String> }
impl Entry {
    pub(crate) fn request(&self) -> Value { self.parsed().get("data").cloned().unwrap_or_else(|| self.parsed()) }
    fn parsed(&self) -> Value { serde_json::from_str(&self.request_json).unwrap_or(Value::Null) }
    /// Original submission request (pre-enrichment), when stored wrapped {data,request}.
    pub(crate) fn submission_request(&self) -> Value { self.parsed().get("request").cloned().unwrap_or_else(|| self.request()) }
    pub(crate) fn is_wrapped(&self) -> bool { self.parsed().get("request").is_some() }
    pub(crate) fn visible(&self) -> Value {
        let mut v = self.request();
        let Some(obj) = v.as_object_mut() else { return json!({"id":self.task_id,"status":self.status_for_shape(),"createdAt":self.receipt_at}); };
        obj.insert("id".into(), json!(self.task_id));
        obj.insert("status".into(), json!(self.status_for_shape()));
        obj.insert("createdAt".into(), json!(self.receipt_at));
        if self.status == "queued" { obj.insert("durableQueued".into(), json!(true)); } else { obj.remove("durableQueued"); }
        replace_input_with_length(obj);
        if let Some(f) = &self.failure { obj.insert("failure".into(), json!(f)); }
        v
    }
    fn status_for_shape(&self) -> &str { match self.status.as_str() { "transferred" | "ambiguous" => "queued", other => other } }
}

fn replace_input_with_length(task: &mut Map<String, Value>) {
    if let Some(input) = task.remove("input") { task.insert("inputChars".into(), json!(input.as_str().unwrap_or("").chars().count())); }
}
/// The stored form of a task that will not be launched from this database.
fn without_input(request_json: &str) -> String {
    let parsed: Value = serde_json::from_str(request_json).unwrap_or(Value::Null);
    let mut data = parsed.get("data").cloned().unwrap_or(parsed);
    if let Some(obj) = data.as_object_mut() { replace_input_with_length(obj); }
    data.to_string()
}

#[derive(Debug)]
pub(crate) enum EnqueueError { Conflict, Full, StorageFull(String), Other(String) }
impl EnqueueError {
    fn message(self) -> String {
        match self { Self::Conflict => "request id conflict".into(), Self::Full => "intake queue is full".into(), Self::StorageFull(m) | Self::Other(m) => m }
    }
    fn from_sql(e: rusqlite::Error) -> Self {
        let m = e.to_string(); let l = m.to_ascii_lowercase();
        if l.contains("full") || l.contains("disk") || l.contains("nospc") { EnqueueError::StorageFull(m) } else { EnqueueError::Other(m) }
    }
}
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(crate) struct Enqueued { pub task_id: String, pub receipt_at: String, pub status: String, pub replay: bool }

pub(crate) struct IntakeQueue { dir: PathBuf, max: usize, retain_secs: i64, fault_full: bool }
struct LockGuard(File);
impl Drop for LockGuard { fn drop(&mut self) { unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) }; } }
impl IntakeQueue {
    pub(crate) fn open(dir: &Path) -> Result<Self, String> {
        // Test-only fault injection: AGENT_RELAY_INTAKE_FAULT=storage_full
        // makes enqueue/reserve fail inside the transaction (rolled back,
        // no partial row) with SQLITE_FULL, exercising the 507 path.
        let q = Self { dir: dir.to_owned(), max: env_usize("AGENT_RELAY_MAX_INTAKE_QUEUE", DEFAULT_MAX).max(1), retain_secs: env_usize("AGENT_RELAY_INTAKE_RETAIN_SECS", DEFAULT_RETAIN_SECS as usize) as i64, fault_full: std::env::var("AGENT_RELAY_INTAKE_FAULT").as_deref() == Ok("storage_full") };
        q.with_db(|db| db.execute_batch(concat!(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA busy_timeout=5000;",
            "CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);",
            "CREATE TABLE IF NOT EXISTS entries(entry_id TEXT PRIMARY KEY, submitter_id TEXT NOT NULL, workspace_id TEXT NOT NULL, client_task_id TEXT NOT NULL, fingerprint TEXT NOT NULL, fingerprint_version TEXT NOT NULL, task_id TEXT NOT NULL UNIQUE, request_json TEXT NOT NULL, receipt_at TEXT NOT NULL, status TEXT NOT NULL CHECK(status IN ('queued','transferred','ambiguous','cancelled','failed')), transferred_at TEXT, cancel_requested_at TEXT, failure TEXT, UNIQUE(submitter_id, workspace_id, client_task_id));",
            "CREATE TABLE IF NOT EXISTS dedupe(submitter_id TEXT NOT NULL, workspace_id TEXT NOT NULL, client_task_id TEXT NOT NULL, fingerprint TEXT NOT NULL, fingerprint_version TEXT NOT NULL, task_id TEXT NOT NULL, status TEXT NOT NULL, first_receipt_at TEXT NOT NULL, updated_at TEXT NOT NULL, retain_until TEXT NOT NULL, PRIMARY KEY(submitter_id, workspace_id, client_task_id));",
            "CREATE TABLE IF NOT EXISTS transfers(task_id TEXT PRIMARY KEY, transfer_id TEXT NOT NULL, committed_at TEXT NOT NULL, application_task_json TEXT NOT NULL, state TEXT NOT NULL CHECK(state IN ('committed','dispatched','ambiguous')));",
            "CREATE INDEX IF NOT EXISTS dedupe_task ON dedupe(task_id);",
            "INSERT OR IGNORE INTO meta(key,value) VALUES('schema','agent-relay.intake-queue/v1');")).map_err(|e| e.to_string()))?;
        let _g = q.lock()?; let db = q.connect()?;
        let has_req: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('dedupe') WHERE name='request_json')", [], |r| r.get(0)).map_err(|e| e.to_string())?;
        if !has_req { db.execute("ALTER TABLE dedupe ADD COLUMN request_json TEXT NOT NULL DEFAULT ''", []).map_err(|e| e.to_string())?; }
        Ok(q)
    }
    #[cfg(test)]
    fn with_capacity(dir: &Path, max: usize) -> Result<Self, String> { let mut q = Self::open(dir)?; q.max = max.max(1); Ok(q) }
    fn db_path(&self) -> PathBuf { self.dir.join("intake-queue.sqlite3") }
    fn lock(&self) -> Result<LockGuard, String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let f = OpenOptions::new().create(true).truncate(false).custom_flags(libc::O_NOFOLLOW).read(true).write(true).mode(0o600).open(self.dir.join("intake-queue.lock")).map_err(|e| e.to_string())?;
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 { return Err(std::io::Error::last_os_error().to_string()); }
        Ok(LockGuard(f))
    }
    fn connect(&self) -> Result<Connection, String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let path = self.db_path();
        OpenOptions::new().create(true).truncate(false).custom_flags(libc::O_NOFOLLOW).write(true).mode(0o600).open(&path).map_err(|e| e.to_string())?;
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NOFOLLOW).map_err(|e| e.to_string())?;
        // secure_delete: a dropped prompt must not linger in a free page.
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA busy_timeout=5000; PRAGMA secure_delete=ON;").map_err(|e| e.to_string())?;
        Ok(db)
    }
    fn with_db<T>(&self, f: impl FnOnce(&Connection) -> Result<T, String>) -> Result<T, String> { let _g = self.lock()?; let db = self.connect()?; f(&db) }
    fn with_tx<T>(&self, f: impl FnOnce(&Connection) -> Result<T, EnqueueError>) -> Result<T, EnqueueError> {
        let _g = self.lock().map_err(EnqueueError::Other)?;
        let db = self.connect().map_err(EnqueueError::Other)?;
        db.execute_batch("BEGIN IMMEDIATE").map_err(EnqueueError::from_sql)?;
        match f(&db) { Ok(v) => { db.execute_batch("COMMIT").map_err(EnqueueError::from_sql)?; Ok(v) } Err(e) => { let _ = db.execute_batch("ROLLBACK"); Err(e) } }
    }
    /// Atomically commit queue entry + dedupe row. Never acknowledges before commit.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn enqueue(&self, submitter: &str, workspace: &str, client_task_id: &str, fingerprint: &str, request_json: &str, task_id: &str, receipt_at: &str) -> Result<Enqueued, EnqueueError> {
        let retain_until = plus_secs(receipt_at, self.retain_secs);
        self.with_tx(|db| {
            Self::prune_dedupe(db, receipt_at)?;
            if let Some(row) = db.query_row("SELECT fingerprint, task_id, status, first_receipt_at FROM dedupe WHERE submitter_id=?1 AND workspace_id=?2 AND client_task_id=?3", params![submitter, workspace, client_task_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))).optional().map_err(EnqueueError::from_sql)? {
                if row.0 != fingerprint { return Err(EnqueueError::Conflict); }
                return Ok(Enqueued { task_id: row.1, receipt_at: row.3, status: row.2, replay: true });
            }
            let queued: i64 = db.query_row("SELECT COUNT(*) FROM entries WHERE status='queued'", [], |r| r.get(0)).map_err(EnqueueError::from_sql)?;
            if queued as usize >= self.max { return Err(EnqueueError::Full); }
            db.execute("INSERT INTO entries(entry_id,submitter_id,workspace_id,client_task_id,fingerprint,fingerprint_version,task_id,request_json,receipt_at,status) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'queued')", params![task_id, submitter, workspace, client_task_id, fingerprint, FINGERPRINT_VERSION, task_id, request_json, receipt_at]).map_err(EnqueueError::from_sql)?;
            db.execute("INSERT INTO dedupe(submitter_id,workspace_id,client_task_id,fingerprint,fingerprint_version,task_id,status,first_receipt_at,updated_at,retain_until,request_json) VALUES(?1,?2,?3,?4,?5,?6,'queued',?7,?7,?8,?9)", params![submitter, workspace, client_task_id, fingerprint, FINGERPRINT_VERSION, task_id, receipt_at, retain_until, without_input(request_json)]).map_err(EnqueueError::from_sql)?;
            if self.fault_full { return Err(EnqueueError::StorageFull("SQLITE_FULL (injected test fault)".into())); }
            Ok(Enqueued { task_id: task_id.to_owned(), receipt_at: receipt_at.to_owned(), status: "queued".into(), replay: false })
        })
    }
    /// Drop settled keys past retention, with the entry and transfer they covered.
    fn prune_dedupe(db: &Connection, now: &str) -> Result<(), EnqueueError> {
        db.execute("DELETE FROM dedupe WHERE retain_until < ?1 AND status NOT IN ('queued','transferred','ambiguous')", params![now]).map_err(EnqueueError::from_sql)?;
        db.execute_batch("DELETE FROM entries WHERE task_id NOT IN (SELECT task_id FROM dedupe); DELETE FROM transfers WHERE task_id NOT IN (SELECT task_id FROM entries);").map_err(EnqueueError::from_sql)
    }
    /// An entry that will never be launched from here no longer needs its prompt.
    fn forget_input(db: &Connection, task_id: &str) -> Result<(), rusqlite::Error> {
        let stored: Option<String> = db.query_row("SELECT request_json FROM entries WHERE task_id=?1", params![task_id], |r| r.get(0)).optional()?;
        if let Some(stored) = stored { db.execute("UPDATE entries SET request_json=?2 WHERE task_id=?1", params![task_id, without_input(&stored)])?; }
        Ok(())
    }
    /// Reserve a dedupe row for a normal (non-barrier) submission. Same scoped
    /// key+fingerprint replays the existing task; different fingerprint conflicts.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn reserve_normal(&self, submitter: &str, workspace: &str, client_task_id: &str, fingerprint: &str, task_id: &str, receipt_at: &str, request_json: &str) -> Result<Enqueued, EnqueueError> {
        let retain_until = plus_secs(receipt_at, self.retain_secs);
        self.with_tx(|db| {
            Self::prune_dedupe(db, receipt_at)?;
            if let Some(row) = db.query_row("SELECT fingerprint, task_id, status, first_receipt_at FROM dedupe WHERE submitter_id=?1 AND workspace_id=?2 AND client_task_id=?3", params![submitter, workspace, client_task_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))).optional().map_err(EnqueueError::from_sql)? {
                if row.0 != fingerprint { return Err(EnqueueError::Conflict); }
                return Ok(Enqueued { task_id: row.1, receipt_at: row.3, status: row.2, replay: true });
            }
            db.execute("INSERT INTO dedupe(submitter_id,workspace_id,client_task_id,fingerprint,fingerprint_version,task_id,status,first_receipt_at,updated_at,retain_until,request_json) VALUES(?1,?2,?3,?4,?5,?6,'queued',?7,?7,?8,?9)", params![submitter, workspace, client_task_id, fingerprint, FINGERPRINT_VERSION, task_id, receipt_at, retain_until, without_input(request_json)]).map_err(EnqueueError::from_sql)?;
            if self.fault_full { return Err(EnqueueError::StorageFull("SQLITE_FULL (injected test fault)".into())); }
            Ok(Enqueued { task_id: task_id.to_owned(), receipt_at: receipt_at.to_owned(), status: "queued".into(), replay: false })
        })
    }
    /// Roll back a reservation whose downstream creation failed.
    pub(crate) fn release_reservation(&self, task_id: &str) -> Result<(), String> {
        self.with_db(|db| { db.execute("DELETE FROM dedupe WHERE task_id=?1 AND status='queued'", params![task_id]).map_err(|e| e.to_string())?; Ok(()) })
    }
    /// Settle keys a stopped relay left open. `journal_status` is the task's recorded
    /// status after recovery; a reservation it never recorded did not start, so it is
    /// released for a retry. Entries still waiting for a drain are left alone.
    pub(crate) fn settle_after_restart(&self, journal_status: impl Fn(&str) -> Result<Option<String>, String>) -> Result<(), String> {
        self.with_tx(|db| {
            let mut st = db.prepare("SELECT d.task_id, e.task_id IS NOT NULL FROM dedupe d LEFT JOIN entries e ON e.task_id=d.task_id WHERE d.status IN ('queued','transferred')").map_err(EnqueueError::from_sql)?;
            let open: Vec<(String, bool)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).and_then(Iterator::collect).map_err(EnqueueError::from_sql)?;
            for (task_id, has_entry) in open {
                match journal_status(&task_id).map_err(EnqueueError::Other)? {
                    Some(status) => db.execute("UPDATE dedupe SET status=?2, updated_at=?3 WHERE task_id=?1", params![task_id, status, now_rfc3339()]),
                    None if !has_entry => db.execute("DELETE FROM dedupe WHERE task_id=?1", params![task_id]),
                    None => Ok(0),
                }.map_err(EnqueueError::from_sql)?;
            }
            Ok(())
        }).map_err(EnqueueError::message)
    }
    /// Keep grants while an intake entry or reservation has an unresolved outcome.
    pub(crate) fn needs_consumer_grant(&self, task_id: &str) -> Result<bool, String> {
        self.with_db(|db| db.query_row(
            "SELECT EXISTS(SELECT 1 FROM entries WHERE task_id=?1 AND status IN ('queued','transferred','ambiguous') UNION ALL SELECT 1 FROM dedupe WHERE task_id=?1 AND status IN ('queued','transferred','ambiguous'))",
            params![task_id], |r| r.get(0),
        ).map_err(|e| e.to_string()))
    }
    pub(crate) fn update_task_status(&self, task_id: &str, status: &str) -> Result<(), String> {
        self.with_db(|db| { db.execute("UPDATE dedupe SET status=?2, updated_at=?3 WHERE task_id=?1", params![task_id, status, now_rfc3339()]).map_err(|e| e.to_string())?; Ok(()) })
    }
    pub(crate) fn get_dedupe_by_task(&self, task_id: &str) -> Result<Option<Entry>, String> {
        self.with_db(|db| db.query_row("SELECT task_id,submitter_id,workspace_id,client_task_id,fingerprint,status,request_json,first_receipt_at FROM dedupe WHERE task_id=?1", params![task_id], |r| Ok(Entry { task_id: r.get(0)?, submitter_id: r.get(1)?, workspace_id: r.get(2)?, client_task_id: r.get(3)?, fingerprint: r.get(4)?, status: r.get(5)?, request_json: r.get(6)?, receipt_at: r.get(7)?, failure: None })).optional().map_err(|e| e.to_string()))
    }
    /// Commit transfer + entry/dedupe status in one transaction, before engine adoption.
    pub(crate) fn commit_transfer(&self, task_id: &str, transfer_id: &str, committed_at: &str, application_json: &str) -> Result<(), String> {
        self.with_tx(|db| {
            // The caller's copy may predate a cancellation.
            if db.execute("UPDATE entries SET status='transferred', transferred_at=?2 WHERE task_id=?1 AND status='queued'", params![task_id, committed_at]).map_err(EnqueueError::from_sql)? == 0 {
                return Err(EnqueueError::Other("entry is no longer queued".into()));
            }
            db.execute("INSERT OR IGNORE INTO transfers(task_id,transfer_id,committed_at,application_task_json,state) VALUES(?1,?2,?3,?4,'committed')", params![task_id, transfer_id, committed_at, without_input(application_json)]).map_err(EnqueueError::from_sql)?;
            db.execute("UPDATE dedupe SET status='transferred', updated_at=?2 WHERE task_id=?1", params![task_id, committed_at]).map_err(EnqueueError::from_sql)?;
            Ok(())
        }).map_err(EnqueueError::message)
    }
    pub(crate) fn mark_dispatched(&self, task_id: &str) -> Result<(), String> {
        self.with_tx(|db| { db.execute("UPDATE transfers SET state='dispatched' WHERE task_id=?1", params![task_id]).and_then(|_| Self::forget_input(db, task_id)).map_err(EnqueueError::from_sql) }).map_err(EnqueueError::message)
    }
    pub(crate) fn mark_failed(&self, task_id: &str, reason: &str) -> Result<(), String> {
        self.with_tx(|db| {
            // A cancellation that landed first stands.
            if db.execute("UPDATE entries SET status='failed', failure=?2 WHERE task_id=?1 AND status='queued'", params![task_id, reason]).map_err(EnqueueError::from_sql)? == 0 { return Ok(()); }
            Self::forget_input(db, task_id).map_err(EnqueueError::from_sql)?;
            db.execute("UPDATE dedupe SET status='failed', updated_at=?2 WHERE task_id=?1", params![task_id, now_rfc3339()]).map_err(EnqueueError::from_sql)?;
            Ok(())
        }).map_err(EnqueueError::message)
    }
    /// Close a committed transfer that failed drain-time revalidation. No
    /// task was launched (journal has no record), so the entry is failed with
    /// the exact reason like an ordinarily queued rejection; the transfer row
    /// is retired from `committed` so later drains cannot adopt it.
    pub(crate) fn reject_transfer(&self, task_id: &str, reason: &str) -> Result<(), String> {
        self.with_tx(|db| {
            // A cancellation that landed first stands.
            if db.execute("UPDATE entries SET status='failed', failure=?2 WHERE task_id=?1 AND status='transferred'", params![task_id, reason]).map_err(EnqueueError::from_sql)? == 0 { return Ok(()); }
            Self::forget_input(db, task_id).map_err(EnqueueError::from_sql)?;
            db.execute("UPDATE transfers SET state='ambiguous' WHERE task_id=?1", params![task_id]).map_err(EnqueueError::from_sql)?;
            db.execute("UPDATE dedupe SET status='failed', updated_at=?2 WHERE task_id=?1", params![task_id, now_rfc3339()]).map_err(EnqueueError::from_sql)?;
            Ok(())
        }).map_err(EnqueueError::message)
    }
    pub(crate) fn mark_ambiguous(&self, task_id: &str, reason: &str) -> Result<(), String> {
        self.with_tx(|db| {
            db.execute("UPDATE entries SET status='ambiguous', failure=?2 WHERE task_id=?1", params![task_id, reason]).map_err(EnqueueError::from_sql)?;
            db.execute("UPDATE transfers SET state='ambiguous' WHERE task_id=?1", params![task_id]).map_err(EnqueueError::from_sql)?;
            db.execute("UPDATE dedupe SET status='ambiguous', updated_at=?2 WHERE task_id=?1", params![task_id, now_rfc3339()]).map_err(EnqueueError::from_sql)?;
            Ok(())
        }).map_err(EnqueueError::message)
    }
    pub(crate) fn list_transfers(&self, state: &str) -> Result<Vec<(String, String, String)>, String> {
        self.with_db(|db| { let mut st = db.prepare("SELECT task_id,state,application_task_json FROM transfers WHERE state=?1 ORDER BY committed_at").map_err(|e| e.to_string())?; let rows = st.query_map(params![state], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))).map_err(|e| e.to_string())?; let mut out = Vec::new(); for r in rows { out.push(r.map_err(|e| e.to_string())?); } Ok(out) })
    }
    pub(crate) fn ambiguous_count(&self) -> Result<usize, String> { self.with_db(|db| Ok(db.query_row("SELECT COUNT(*) FROM entries WHERE status='ambiguous'", [], |r| r.get::<_, i64>(0)).map_err(|e| e.to_string())? as usize)) }
    #[allow(dead_code)]
    pub(crate) fn prune(&self, now: &str) -> Result<(), String> { self.with_db(|db| Self::prune_dedupe(db, now).map_err(EnqueueError::message)) }
    pub(crate) fn queued_count(&self) -> Result<usize, String> { self.with_db(|db| Ok(db.query_row("SELECT COUNT(*) FROM entries WHERE status='queued'", [], |r| r.get::<_, i64>(0)).map_err(|e| e.to_string())? as usize)) }
    const ENTRY_COLS: &'static str = "task_id,submitter_id,workspace_id,client_task_id,fingerprint,status,request_json,receipt_at,failure";
    fn row_entry(r: &rusqlite::Row) -> Result<Entry, rusqlite::Error> { Ok(Entry { task_id: r.get(0)?, submitter_id: r.get(1)?, workspace_id: r.get(2)?, client_task_id: r.get(3)?, fingerprint: r.get(4)?, status: r.get(5)?, request_json: r.get(6)?, receipt_at: r.get(7)?, failure: r.get(8)? }) }
    pub(crate) fn get_entry(&self, task_id: &str) -> Result<Option<Entry>, String> { self.with_db(|db| db.query_row(&format!("SELECT {} FROM entries WHERE task_id=?1", Self::ENTRY_COLS), params![task_id], Self::row_entry).optional().map_err(|e| e.to_string())) }
    /// The entry as a caller should see it: after a transfer, the dedupe row has the task's status.
    pub(crate) fn current_entry(&self, task_id: &str) -> Result<Option<Entry>, String> {
        let mut entry = self.get_entry(task_id)?;
        if let Some(entry) = entry.as_mut().filter(|e| e.status == "transferred") {
            if let Some(key) = self.get_dedupe_by_task(task_id)? { entry.status = key.status; }
        }
        Ok(entry)
    }
    pub(crate) fn list_queued(&self, limit: usize) -> Result<Vec<Entry>, String> {
        self.with_db(|db| {
            let mut st = db.prepare(&format!("SELECT {} FROM entries WHERE status='queued' ORDER BY receipt_at, task_id LIMIT ?1", Self::ENTRY_COLS)).map_err(|e| e.to_string())?;
            let rows = st.query_map(params![limit as i64], Self::row_entry).map_err(|e| e.to_string())?;
            let mut out = Vec::new(); for r in rows { out.push(r.map_err(|e| e.to_string())?); } Ok(out)
        })
    }
    /// Cancel an entry whose task never started. Work the engine has taken keeps its own status.
    pub(crate) fn cancel_entry(&self, task_id: &str, now: &str) -> Result<Option<Entry>, String> {
        self.with_tx(|db| {
            let cancelled = db.execute("UPDATE entries SET status='cancelled', failure=NULL, cancel_requested_at=?2 WHERE task_id=?1 AND (status IN ('queued','ambiguous') OR (status='transferred' AND EXISTS(SELECT 1 FROM transfers t JOIN dedupe d ON d.task_id=t.task_id WHERE t.task_id=?1 AND t.state='committed' AND d.status='transferred')))", params![task_id, now]).map_err(EnqueueError::from_sql)?;
            if cancelled > 0 {
                db.execute("UPDATE transfers SET state='ambiguous' WHERE task_id=?1", params![task_id]).map_err(EnqueueError::from_sql)?;
                db.execute("UPDATE dedupe SET status='cancelled', updated_at=?2 WHERE task_id=?1", params![task_id, now]).map_err(EnqueueError::from_sql)?;
                Self::forget_input(db, task_id).map_err(EnqueueError::from_sql)?;
            }
            db.query_row(&format!("SELECT {} FROM entries WHERE task_id=?1", Self::ENTRY_COLS), params![task_id], Self::row_entry).optional().map_err(EnqueueError::from_sql)
        }).map_err(EnqueueError::message)
    }
}
pub(crate) fn owner_submitter(state_dir: &Path) -> String {
    if let Ok(bytes) = std::fs::read(state_dir.join("device-id")) {
        if let Ok(s) = std::str::from_utf8(&bytes) { let s = s.trim(); if s.len() == 32 && s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) { return format!("owner:{s}"); } }
    }
    "owner".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tmp() -> PathBuf { let p = std::env::temp_dir().join(format!("relay-intake-{}", uuid::Uuid::new_v4())); std::fs::create_dir_all(&p).unwrap(); p }
    fn req(input: &str) -> Value { json!({"agentId":"a","input":input,"sessionId":"s1"}) }
    #[test]
    fn enqueue_commits_and_survives_reopen() {
        let dir = tmp(); let q = IntakeQueue::open(&dir).unwrap(); let r = req("hello");
        let e = q.enqueue("owner", "", "req-1", &fingerprint(&r), &r.to_string(), "task-1", "2026-01-01T00:00:00+00:00").unwrap();
        assert!(!e.replay); assert_eq!(q.queued_count().unwrap(), 1); drop(q);
        let q2 = IntakeQueue::open(&dir).unwrap(); let got = q2.get_entry("task-1").unwrap().unwrap();
        assert_eq!(got.receipt_at, "2026-01-01T00:00:00+00:00");
        assert_eq!(got.visible()["durableQueued"], json!(true));
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn same_key_same_fingerprint_replays_different_conflicts() {
        let dir = tmp(); let q = IntakeQueue::open(&dir).unwrap(); let r = req("hello");
        q.enqueue("owner", "", "k1", &fingerprint(&r), &r.to_string(), "t1", "2026-01-01T00:00:00+00:00").unwrap();
        let replay = q.enqueue("owner", "", "k1", &fingerprint(&r), &r.to_string(), "t2", "2026-01-02T00:00:00+00:00").unwrap();
        assert!(replay.replay && replay.task_id == "t1" && replay.receipt_at.starts_with("2026-01-01"));
        assert_eq!(q.queued_count().unwrap(), 1);
        let other = req("changed");
        assert!(matches!(q.enqueue("owner", "", "k1", &fingerprint(&other), &other.to_string(), "t3", "2026-01-03T00:00:00+00:00"), Err(EnqueueError::Conflict)));
        q.enqueue("worker:p1", "", "k1", &fingerprint(&r), &r.to_string(), "t4", "2026-01-01T00:00:00+00:00").unwrap();
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn fingerprint_ignores_key_order_and_transport_fields() {
        let a = json!({"agentId":"a","input":"hi","sessionId":"s","timeoutMs":1000,"notify":"all","options":{"b":2,"a":[1,2]}});
        let reordered = json!({"options":{"a":[1,2],"b":2},"timeoutMs":1000,"input":"hi","notify":"all","agentId":"a","sessionId":"s","waitMs":5000,"requestId":"retry-1","submittedAt":"2026-01-01T00:00:00Z","attempt":3});
        assert_eq!(fingerprint(&a), fingerprint(&reordered));
        assert_eq!(canonical_json(&json!({"b":{"d":1,"c":2},"a":3})), "{\"a\":3,\"b\":{\"c\":2,\"d\":1}}");
    }
    #[test]
    fn fingerprint_changes_with_meaning_and_array_order() {
        let base = json!({"agentId":"a","input":"hi","sessionId":"s","timeoutMs":1000,"notify":"all","urgency":"routine","options":["x","y"]});
        for mutated in [
            json!({"agentId":"a","input":"hi","sessionId":"s","timeoutMs":2000,"notify":"all","urgency":"routine","options":["x","y"]}),
            json!({"agentId":"a","input":"hi2","sessionId":"s","timeoutMs":1000,"notify":"all","urgency":"routine","options":["x","y"]}),
            json!({"agentId":"a","input":"hi","sessionId":"s","timeoutMs":1000,"notify":"silent","urgency":"routine","options":["x","y"]}),
            json!({"agentId":"a","input":"hi","sessionId":"s","timeoutMs":1000,"notify":"all","urgency":"urgent","options":["x","y"]}),
            json!({"agentId":"a","input":"hi","sessionId":"s","timeoutMs":1000,"notify":"all","urgency":"routine","options":["y","x"]}),
            json!({"agentId":"a","input":"hi","sessionId":"s","timeoutMs":1000,"notify":"all","urgency":"routine","readOnly":true,"options":["x","y"]}),
        ] { assert_ne!(fingerprint(&base), fingerprint(&mutated)); }
    }
    #[test]
    fn fingerprint_normalizes_cwd_spelling() {
        let dir = tmp();
        let plain = json!({"agentId":"a","input":"hi","cwd":dir.to_string_lossy()});
        let slashed = json!({"agentId":"a","input":"hi","cwd":format!("{}/", dir.to_string_lossy())});
        assert_eq!(fingerprint(&plain), fingerprint(&slashed));
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn same_client_id_scopes_are_independent() {
        let dir = tmp(); let q = IntakeQueue::open(&dir).unwrap(); let r = req("x"); let fp = fingerprint(&r);
        q.enqueue("owner", "/ws1", "k", &fp, &r.to_string(), "t1", "2026-01-01T00:00:00+00:00").unwrap();
        q.enqueue("owner", "/ws2", "k", &fp, &r.to_string(), "t2", "2026-01-01T00:00:00+00:00").unwrap();
        q.enqueue("worker:p1", "/ws1", "k", &fp, &r.to_string(), "t3", "2026-01-01T00:00:00+00:00").unwrap();
        assert_eq!(q.queued_count().unwrap(), 3);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn reserve_normal_replays_conflicts_and_releases() {
        let dir = tmp(); let q = IntakeQueue::open(&dir).unwrap(); let r = req("x"); let fp = fingerprint(&r);
        let first = q.reserve_normal("owner", "", "k", &fp, "t1", "2026-01-01T00:00:00+00:00", &r.to_string()).unwrap();
        assert!(!first.replay);
        let replay = q.reserve_normal("owner", "", "k", &fp, "t2", "2026-01-05T00:00:00+00:00", &r.to_string()).unwrap();
        assert!(replay.replay && replay.task_id == "t1" && replay.receipt_at.starts_with("2026-01-01"));
        let other = req("y");
        assert!(matches!(q.reserve_normal("owner", "", "k", &fingerprint(&other), "t3", "2026-01-01T00:00:00+00:00", &other.to_string()), Err(EnqueueError::Conflict)));
        q.release_reservation("t1").unwrap();
        assert!(q.get_dedupe_by_task("t1").unwrap().is_none());
        q.reserve_normal("owner", "", "k", &fp, "t4", "2026-01-01T00:00:00+00:00", &r.to_string()).unwrap();
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn prune_removes_only_terminal_rows_past_retain_until() {
        let dir = tmp(); let q = IntakeQueue::open(&dir).unwrap(); let r = req("x"); let fp = fingerprint(&r);
        q.reserve_normal("owner", "", "old-done", &fp, "t1", "2026-01-01T00:00:00+00:00", &r.to_string()).unwrap();
        q.update_task_status("t1", "completed").unwrap();
        q.reserve_normal("owner", "", "old-live", &fp, "t2", "2026-01-01T00:00:00+00:00", &r.to_string()).unwrap();
        q.enqueue("owner", "", "old-queued", &fp, &r.to_string(), "t3", "2026-01-01T00:00:00+00:00").unwrap();
        q.prune("2026-02-01T00:00:00+00:00").unwrap();
        assert!(q.get_dedupe_by_task("t1").unwrap().is_none());
        assert!(q.get_dedupe_by_task("t2").unwrap().is_some());
        assert!(q.get_dedupe_by_task("t3").unwrap().is_some());
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn a_cancelled_entry_cannot_be_transferred_from_a_stale_copy() {
        let dir = tmp(); let q = IntakeQueue::open(&dir).unwrap(); let r = req("x");
        q.enqueue("owner", "", "k", &fingerprint(&r), &r.to_string(), "t1", "2026-01-01T00:00:00+00:00").unwrap();
        let stale = q.list_queued(10).unwrap().remove(0);
        assert_eq!(q.cancel_entry("t1", "2026-01-01T00:00:01+00:00").unwrap().unwrap().status, "cancelled");
        assert!(q.commit_transfer("t1", "xfer", "2026-01-01T00:00:02+00:00", &stale.request_json).is_err());
        assert!(q.list_transfers("committed").unwrap().is_empty());
        assert_eq!(q.get_entry("t1").unwrap().unwrap().status, "cancelled");
        assert_eq!(q.get_dedupe_by_task("t1").unwrap().unwrap().status, "cancelled");
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn a_cancellation_survives_a_late_rejection() {
        let dir = tmp(); let q = IntakeQueue::open(&dir).unwrap(); let r = req("x"); let at = "2026-01-01T00:00:00+00:00";
        q.enqueue("owner", "", "k", &fingerprint(&r), &r.to_string(), "t1", at).unwrap();
        q.cancel_entry("t1", at).unwrap();
        q.mark_failed("t1", "unknown_agent").unwrap();
        assert_eq!(q.get_entry("t1").unwrap().unwrap().visible()["status"], json!("cancelled"));
        assert_eq!(q.get_dedupe_by_task("t1").unwrap().unwrap().status, "cancelled");
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn only_work_that_never_started_can_be_cancelled_here() {
        let dir = tmp(); let q = IntakeQueue::open(&dir).unwrap(); let r = req("x"); let at = "2026-01-01T00:00:00+00:00";
        for id in ["unadoptable", "interrupted", "dispatched"] { q.enqueue("owner", "", id, &fingerprint(&r), &r.to_string(), id, at).unwrap(); }
        for id in ["interrupted", "dispatched"] { q.commit_transfer(id, "xfer", at, &r.to_string()).unwrap(); }
        q.mark_ambiguous("unadoptable", "invalid stored task").unwrap();
        q.update_task_status("interrupted", "interrupted").unwrap(); // it ran, then the relay stopped
        q.mark_dispatched("dispatched").unwrap();
        assert_eq!(q.cancel_entry("unadoptable", at).unwrap().unwrap().status, "cancelled");
        assert_eq!(q.ambiguous_count().unwrap(), 0);
        for id in ["interrupted", "dispatched"] { assert_eq!(q.cancel_entry(id, at).unwrap().unwrap().status, "transferred"); }
        assert_eq!(q.get_dedupe_by_task("interrupted").unwrap().unwrap().status, "interrupted");
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn a_transfer_is_not_dispatched_while_its_prompt_remains() {
        let dir = tmp(); let q = IntakeQueue::open(&dir).unwrap(); let r = req("x"); let at = "2026-01-01T00:00:00+00:00";
        q.enqueue("owner", "", "k", &fingerprint(&r), &r.to_string(), "t1", at).unwrap();
        q.commit_transfer("t1", "xfer", at, &r.to_string()).unwrap();
        q.with_db(|db| db.execute_batch("CREATE TRIGGER refuse BEFORE UPDATE OF request_json ON entries BEGIN SELECT RAISE(ABORT,'disk'); END;").map_err(|e| e.to_string())).unwrap();
        assert!(q.mark_dispatched("t1").is_err());
        assert_eq!(q.list_transfers("committed").unwrap().len(), 1, "the next drain must retry it");
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn prompts_stay_on_disk_only_while_an_entry_can_still_run() {
        let dir = tmp(); let q = IntakeQueue::open(&dir).unwrap(); let at = "2026-01-01T00:00:00+00:00";
        let on_disk = |text: &str| std::fs::read_dir(&dir).unwrap().any(|f| {
            std::fs::read(f.unwrap().path()).unwrap().windows(text.len()).any(|w| w == text.as_bytes())
        });
        let wrapped = |input: &str| json!({"data":req(input),"request":req(input)}).to_string();
        q.reserve_normal("owner", "", "n", &fingerprint(&req("normal-prompt")), "n", at, &req("normal-prompt").to_string()).unwrap();
        assert!(!on_disk("normal-prompt"), "an ordinary submission never needs its prompt again");
        assert_eq!(q.get_dedupe_by_task("n").unwrap().unwrap().visible()["inputChars"], json!(13));
        for end in ["dispatched", "failed", "rejected", "cancelled"] {
            let prompt = format!("{end}-prompt");
            q.enqueue("owner", "", end, &fingerprint(&req(&prompt)), &wrapped(&prompt), end, at).unwrap();
            assert!(on_disk(&prompt), "a queued entry must survive a restart");
            match end {
                "dispatched" => { q.commit_transfer(end, "x1", at, &wrapped(&prompt)).unwrap(); assert!(on_disk(&prompt)); q.mark_dispatched(end).unwrap(); }
                "failed" => q.mark_failed(end, "unknown_agent").unwrap(),
                "rejected" => { q.commit_transfer(end, "x2", at, &wrapped(&prompt)).unwrap(); q.reject_transfer(end, "unknown_agent").unwrap(); }
                _ => { q.cancel_entry(end, at).unwrap(); }
            }
            assert!(!on_disk(&prompt), "{end} entry kept its prompt");
            let shape = q.get_entry(end).unwrap().unwrap().visible();
            assert_eq!(shape["inputChars"], json!(prompt.len())); assert_eq!(shape["agentId"], json!("a"));
        }
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn a_settled_key_can_be_queued_again_after_retention() {
        let dir = tmp(); let q = IntakeQueue::open(&dir).unwrap(); let r = req("x"); let fp = fingerprint(&r);
        q.enqueue("owner", "", "k", &fp, &r.to_string(), "t1", "2026-01-01T00:00:00+00:00").unwrap();
        q.commit_transfer("t1", "xfer", "2026-01-01T00:00:01+00:00", &r.to_string()).unwrap();
        q.mark_dispatched("t1").unwrap(); q.update_task_status("t1", "completed").unwrap();
        let again = q.enqueue("owner", "", "k", &fp, &r.to_string(), "t2", "2026-02-01T00:00:00+00:00").unwrap();
        assert!(!again.replay && again.task_id == "t2");
        assert!(q.get_entry("t1").unwrap().is_none()); assert!(q.list_transfers("dispatched").unwrap().is_empty());
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn capacity_bound_and_cancel() {
        let dir = tmp(); let q = IntakeQueue::with_capacity(&dir, 1).unwrap(); let r = req("x");
        q.enqueue("owner", "", "a", &fingerprint(&r), &r.to_string(), "t1", "2026-01-01T00:00:00+00:00").unwrap();
        assert!(matches!(q.enqueue("owner", "", "b", &fingerprint(&r), &r.to_string(), "t2", "2026-01-01T00:00:00+00:00"), Err(EnqueueError::Full)));
        let c = q.cancel_entry("t1", "2026-01-02T00:00:00+00:00").unwrap().unwrap();
        assert_eq!(c.status, "cancelled"); assert_eq!(q.list_queued(10).unwrap().len(), 0);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn injected_storage_full_rejects_without_partial_row() {
        let dir = tmp(); let mut q = IntakeQueue::open(&dir).unwrap(); q.fault_full = true; let r = req("x");
        let fp = fingerprint(&r);
        assert!(matches!(q.enqueue("owner", "", "k1", &fp, &r.to_string(), "t1", "2026-01-01T00:00:00+00:00"), Err(EnqueueError::StorageFull(_))), "enqueue reports storage full");
        assert_eq!(q.queued_count().unwrap(), 0, "no acknowledged entry");
        assert!(q.get_entry("t1").unwrap().is_none(), "no partial entry row");
        assert!(q.get_dedupe_by_task("t1").unwrap().is_none(), "no partial dedupe row");
        assert!(matches!(q.reserve_normal("owner", "", "k2", &fp, "t2", "2026-01-01T00:00:00+00:00", &r.to_string()), Err(EnqueueError::StorageFull(_))), "normal path reports storage full");
        assert!(q.get_dedupe_by_task("t2").unwrap().is_none(), "no partial reservation");
        // Fault cleared: the same submission succeeds (retry contract).
        q.fault_full = false;
        q.enqueue("owner", "", "k1", &fp, &r.to_string(), "t1", "2026-01-01T00:00:00+00:00").unwrap();
        assert_eq!(q.queued_count().unwrap(), 1);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn committed_transfer_missing_task_marks_ambiguous_and_never_requeues() {
        let dir = tmp(); let q = IntakeQueue::open(&dir).unwrap(); let r = req("x");
        q.enqueue("owner", "", "k1", &fingerprint(&r), &r.to_string(), "t1", "2026-01-01T00:00:00+00:00").unwrap();
        q.commit_transfer("t1", "xfer-1", "2026-01-01T01:00:00+00:00", &r.to_string()).unwrap();
        // Adoption finds no task record: engine marks ambiguous.
        q.mark_ambiguous("t1", "transfer_without_task").unwrap();
        assert_eq!(q.ambiguous_count().unwrap(), 1, "surfaced in intakeAmbiguous counts");
        assert_eq!(q.list_queued(10).unwrap().len(), 0, "never silently relaunched as queued");
        let e = q.get_entry("t1").unwrap().unwrap();
        assert_eq!(e.status, "ambiguous");
        assert_eq!(q.list_transfers("ambiguous").unwrap().len(), 1);
        assert_eq!(q.queued_count().unwrap(), 0);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn same_client_id_scopes_per_submitter_and_workspace() {
        let dir = tmp(); let q = IntakeQueue::open(&dir).unwrap(); let r = req("x"); let fp = fingerprint(&r);
        q.enqueue("owner:dev", "ws-a", "shared", &fp, &r.to_string(), "t1", "2026-01-01T00:00:00+00:00").unwrap();
        q.enqueue("worker:parent-1", "ws-a", "shared", &fp, &r.to_string(), "t2", "2026-01-01T00:00:00+00:00").unwrap();
        q.enqueue("team:t1:p1", "ws-a", "shared", &fp, &r.to_string(), "t3", "2026-01-01T00:00:00+00:00").unwrap();
        q.enqueue("owner:dev", "ws-b", "shared", &fp, &r.to_string(), "t4", "2026-01-01T00:00:00+00:00").unwrap();
        assert_eq!(q.queued_count().unwrap(), 4, "two identities may reuse one local request id");
        let replay = q.enqueue("worker:parent-1", "ws-a", "shared", &fp, &r.to_string(), "t9", "2026-01-02T00:00:00+00:00").unwrap();
        assert!(replay.replay && replay.task_id == "t2");
        std::fs::remove_dir_all(dir).ok();
    }
}
