//! Immutable task-output storage (#871) with per-reference retention,
//! expiry and cleanup (#872). See rust/relay/README.md "Immutable task
//! outputs" for the schema, permissions, retention policy and HTTP API.
//!
//! Invariants: content is durable (fsynced, renamed) before metadata commits;
//! a (task, attempt) pair binds to exactly one object ID and bytes; reference
//! IDs are separate from object IDs; neither grants access — every read checks
//! the caller's principal against the reference scope (owner, or exact match)
//! and the reference's liveness at access time. Expiry is denied immediately,
//! before cleanup runs, and an expired reference can never be extended,
//! pinned or otherwise resurrected. Bytes are reclaimed only when no live
//! reference, dependency hold or read lease remains.
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
};

pub const POLICY_ENV: &str = "AGENT_RELAY_OUTPUT_STORE";
pub const QUOTA_ENV: &str = "AGENT_RELAY_OUTPUT_STORE_MAX_BYTES";
pub const DEFAULT_QUOTA: u64 = 64 * 1024 * 1024;
pub const KINDS: [&str; 4] = ["owner", "delegator", "task", "worker"];
pub const MAX_PAGE: usize = 1024 * 1024;
pub const DEFAULT_PAGE: usize = 64 * 1024;
pub const DEFAULT_CONTENT_TYPE: &str = "text/plain; charset=utf-8";
/// Default retention for ordinary references in the persistent store:
/// 86,400 seconds (24 h) from the object's completion time.
pub const DEFAULT_TTL_SECS: u64 = 86_400;
/// Ceiling for a single TTL or extension, from the moment it is set: 30 days.
pub const MAX_TTL_SECS: u64 = 2_592_000;
/// Read leases keep bytes alive for at most this long (5 minutes).
pub const LEASE_TTL_MS: i64 = 300_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Transient,
    Persistent,
}
/// Test-only crash points. Production callers use `publish`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FailPoint {
    None,
    BeforeWrite,
    AfterFileBeforeCommit,
    AfterCommit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Principal {
    pub kind: String,
    pub id: String,
}
impl Principal {
    pub fn owner() -> Self {
        Self { kind: "owner".into(), id: "owner".into() }
    }
    pub fn new(kind: &str, id: &str) -> Result<Self, String> {
        valid(kind, id)?;
        Ok(Self { kind: kind.into(), id: id.into() })
    }
    fn allows_ref(&self, scope_kind: &str, scope_id: &str) -> bool {
        self.kind == "owner" || (self.kind == scope_kind && self.id == scope_id)
    }
    fn allows_object(&self, m: &ObjectMeta) -> bool {
        self.kind == "owner"
            || (self.kind == "delegator" && self.id == m.delegator)
            || (self.kind == "task" && self.id == m.task_id)
    }
}

#[derive(Clone, Debug)]
pub struct ObjectMeta {
    pub object_id: String,
    pub task_id: String,
    pub attempt_id: String,
    pub delegator: String,
    pub byte_len: u64,
    pub truncated: bool,
    pub sha256: String,
    pub created_at: String,
    /// Completion time (epoch ms) used for default retention. 0 for rows
    /// whose timestamp could not be parsed during migration.
    pub created_at_ms: i64,
    /// Default retention deadline (epoch ms): completion + 86,400 s in the
    /// persistent store, `None` in transient mode (process lifetime).
    pub expires_at_ms: Option<i64>,
    pub content_type: String,
}
fn rfc3339_ms(ms: Option<i64>) -> Value {
    match ms.and_then(chrono::DateTime::from_timestamp_millis) {
        Some(d) => json!(d.to_rfc3339()),
        None => Value::Null,
    }
}
impl ObjectMeta {
    pub fn to_json(&self, ref_id: Option<&str>) -> Value {
        json!({"objectId":self.object_id,"version":self.object_id,"refId":ref_id,"taskId":self.task_id,
          "attemptId":self.attempt_id,"delegator":self.delegator,"byteLen":self.byte_len,
          "truncated":self.truncated,"complete":!self.truncated,"sha256":self.sha256,"createdAt":self.created_at,
          "createdAtMs":self.created_at_ms,"expiresAtMs":self.expires_at_ms,"expiresAt":rfc3339_ms(self.expires_at_ms),
          "contentType":self.content_type,"type":self.content_type})
    }
}
/// Per-reference retention policy (#872). `Transient` lives only with the
/// process (transient mode) or until explicit removal; `TaskLifetime` has no
/// time expiry but is revoked when its task's lifetime ends
/// (`revoke_task_lifetime`); `TtlSeconds` expires at a fixed epoch-ms
/// deadline; `Pinned` never expires until the owner unpins or removes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retention {
    Transient,
    TaskLifetime,
    TtlSeconds(u64),
    Pinned,
}
#[allow(dead_code)]
impl Retention {
    pub fn kind(&self) -> &'static str {
        match self {
            Retention::Transient => "transient",
            Retention::TaskLifetime => "task_lifetime",
            Retention::TtlSeconds(_) => "ttl_seconds",
            Retention::Pinned => "pinned",
        }
    }
    /// Parse an API retention object: `{kind}` plus `ttlSeconds` for
    /// `ttl_seconds`. Unknown kinds and out-of-range TTLs are rejected.
    pub fn parse(kind: &str, ttl_seconds: Option<u64>) -> Result<Self, String> {
        match kind {
            "transient" => Ok(Retention::Transient),
            "task_lifetime" => Ok(Retention::TaskLifetime),
            "pinned" => Ok(Retention::Pinned),
            "ttl_seconds" => match ttl_seconds {
                Some(s) if (1..=MAX_TTL_SECS).contains(&s) => Ok(Retention::TtlSeconds(s)),
                _ => Err("invalid_request: ttlSeconds must be between 1 and 2592000".into()),
            },
            other => Err(format!("invalid_request: unknown retention kind {other}")),
        }
    }
    fn from_kind(kind: &str) -> Self {
        match kind {
            "transient" => Retention::Transient,
            "task_lifetime" => Retention::TaskLifetime,
            "pinned" => Retention::Pinned,
            _ => Retention::TtlSeconds(DEFAULT_TTL_SECS),
        }
    }
}
/// A live reference: not revoked and not past its deadline at `now_ms`.
fn ref_live(r: &Reference, now_ms: i64) -> bool {
    !r.revoked && r.expires_at_ms.is_none_or(|e| now_ms < e)
}
fn check_ref_live(r: &Reference, now_ms: i64) -> Result<(), String> {
    // Expiry wins over revocation so task-lifetime termination (which sets
    // both) reads as expired; an explicit revoke with no deadline is forbidden.
    if r.expires_at_ms.is_some_and(|e| now_ms >= e) {
        return Err("expired: reference has expired".into());
    }
    if r.revoked {
        return Err("forbidden: reference revoked".into());
    }
    Ok(())
}
/// One bounded byte page. Offsets and limits are in bytes, never chars.
#[derive(Clone, Debug)]
pub struct Page {
    pub reference: Reference,
    pub meta: ObjectMeta,
    pub offset: u64,
    pub limit: usize,
    pub bytes: Vec<u8>,
    pub next_offset: Option<u64>,
    pub eof: bool,
}
impl Page {
    pub fn to_json(&self) -> Value {
        let mut v = self.reference.to_json(&self.meta);
        v["offset"] = json!(self.offset);
        v["limit"] = json!(self.limit);
        v["bytesReturned"] = json!(self.bytes.len());
        v["byteLenReturned"] = json!(self.bytes.len());
        v["nextOffset"] = json!(self.next_offset);
        v["eof"] = json!(self.eof);
        v["contentBase64"] = json!(base64_of(&self.bytes));
        v["text"] = match std::str::from_utf8(&self.bytes) {
            Ok(t) => json!(t),
            Err(_) => Value::Null,
        };
        v
    }
}
fn base64_of(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}
/// An active read lease: while any lease on an object is live, cleanup must
/// not reclaim its bytes.
#[derive(Clone, Debug)]
pub struct ReadLeaseInfo {
    pub lease_id: String,
    pub object_id: String,
    pub ref_id: Option<String>,
    pub expires_at_ms: i64,
}
/// RAII read guard from `begin_read`: dropping it releases the lease.
pub struct ReadGuard {
    store: std::sync::Arc<OutputStore>,
    pub info: ReadLeaseInfo,
}
impl ReadGuard {
    pub fn object_id(&self) -> &str {
        &self.info.object_id
    }
}
impl Drop for ReadGuard {
    fn drop(&mut self) {
        let _ = self.store.release_read_lease(&self.info.lease_id);
    }
}
/// An independent workflow dependency hold on one exact object version.
/// A hold protects bytes from cleanup until the downstream step finishes; it
/// grants no read access by itself (reads still check scope and expiry).
#[derive(Clone, Debug)]
pub struct DependencyHold {
    pub hold_id: String,
    pub workflow_id: String,
    pub step_id: String,
    pub object_id: String,
    pub created_at_ms: i64,
}
impl DependencyHold {
    pub fn to_json(&self) -> Value {
        json!({"holdId":self.hold_id,"workflowId":self.workflow_id,"stepId":self.step_id,
          "objectId":self.object_id,"createdAtMs":self.created_at_ms})
    }
}
/// Outcome of one `cleanup()` pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CleanupReport {
    pub objects_deleted: usize,
    pub refs_deleted: usize,
    pub bytes_reclaimed: u64,
    pub objects_kept: usize,
}
impl CleanupReport {
    pub fn to_json(&self) -> Value {
        json!({"objectsDeleted":self.objects_deleted,"refsDeleted":self.refs_deleted,
          "bytesReclaimed":self.bytes_reclaimed,"objectsKept":self.objects_kept})
    }
}
#[derive(Clone, Debug)]
pub struct Reference {
    pub ref_id: String,
    pub object_id: String,
    pub scope_kind: String,
    pub scope_id: String,
    pub created_by: String,
    pub created_at: String,
    pub retention_kind: String,
    /// Epoch-ms deadline, `None` for transient/task-lifetime/pinned.
    pub expires_at_ms: Option<i64>,
    pub pinned: bool,
    pub revoked: bool,
}
#[allow(dead_code)]
impl Reference {
    pub fn retention(&self) -> Retention {
        Retention::from_kind(&self.retention_kind)
    }
    pub fn is_live(&self, now_ms: i64) -> bool {
        ref_live(self, now_ms)
    }
    pub fn to_json(&self, m: &ObjectMeta) -> Value {
        let mut v = m.to_json(Some(&self.ref_id));
        v["scopeKind"] = json!(self.scope_kind);
        v["scopeId"] = json!(self.scope_id);
        v["createdBy"] = json!(self.created_by);
        v["retentionKind"] = json!(self.retention_kind);
        v["expiresAtMs"] = json!(self.expires_at_ms);
        v["expiresAt"] = rfc3339_ms(self.expires_at_ms.or(m.expires_at_ms));
        if self.expires_at_ms.is_none() && m.expires_at_ms.is_none() { v["expiresAt"] = Value::Null; }
        v["pinned"] = json!(self.pinned);
        v
    }
}

fn valid(kind: &str, id: &str) -> Result<(), String> {
    if !KINDS.contains(&kind) {
        return Err(format!("invalid_request: unknown scope kind {kind}"));
    }
    if id.is_empty() || id.len() > 256 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b)) {
        return Err("invalid_request: invalid scope id".into());
    }
    Ok(())
}
fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

struct MemObject {
    meta: ObjectMeta,
    bytes: Vec<u8>,
}
fn clock_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
type Clock = std::sync::Arc<dyn Fn() -> i64 + Send + Sync>;
enum Inner {
    Transient {
        objects: HashMap<String, MemObject>,
        refs: HashMap<String, Reference>,
        leases: HashMap<String, ReadLeaseInfo>,
        holds: HashMap<String, DependencyHold>,
    },
    Persistent { objects_dir: PathBuf, db: Connection },
}

pub struct OutputStore {
    inner: Mutex<Inner>,
    mode: Mode,
    quota: u64,
    clock: Clock,
    range_bytes_read: AtomicU64,
}

pub fn policy_from_env() -> Mode {
    match std::env::var(POLICY_ENV).or_else(|_| std::env::var("A2A_RELAY_OUTPUT_STORE")) {
        Ok(v) if v.eq_ignore_ascii_case("persistent") => Mode::Persistent,
        _ => Mode::Transient,
    }
}
fn quota_from_env() -> u64 {
    std::env::var(QUOTA_ENV)
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|n: &u64| *n > 0)
        .unwrap_or(DEFAULT_QUOTA)
}
fn meta(row: &rusqlite::Row) -> rusqlite::Result<ObjectMeta> {
    Ok(ObjectMeta {
        object_id: row.get(0)?,
        task_id: row.get(1)?,
        attempt_id: row.get(2)?,
        delegator: row.get(3)?,
        byte_len: row.get(4)?,
        truncated: row.get::<_, i64>(5)? != 0,
        sha256: row.get(6)?,
        created_at: row.get(7)?,
        created_at_ms: row.get::<_, Option<i64>>(8)?.unwrap_or(0),
        expires_at_ms: row.get(9)?,
        content_type: row.get::<_, Option<String>>(10)?.unwrap_or_else(|| DEFAULT_CONTENT_TYPE.into()),
    })
}
const META_SQL: &str = "SELECT object_id,task_id,attempt_id,delegator,byte_len,truncated,sha256,created_at,created_at_ms,expires_at_ms,content_type FROM objects";
const REF_SQL: &str = "SELECT ref_id,object_id,scope_kind,scope_id,created_by,created_at,retention_kind,expires_at_ms,pinned,revoked FROM refs";
/// Idempotent #872 migration for #871 databases: add retention columns if
/// absent (no data loss) and backfill timestamps from the stored RFC3339
/// `created_at`. Existing references become `ttl_seconds` expiring 86,400 s
/// after their object's completion.
fn ensure_retention_columns(db: &Connection) -> Result<(), String> {
    let cols = |table: &str| -> Result<Vec<String>, String> {
        let mut stmt = db.prepare(&format!("PRAGMA table_info({table})")).map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1)).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    };
    for (table, adds) in [
        ("objects", vec![("created_at_ms", "INTEGER"), ("expires_at_ms", "INTEGER"), ("content_type", "TEXT NOT NULL DEFAULT 'text/plain; charset=utf-8'")]),
        (
            "refs",
            vec![
                ("retention_kind", "TEXT NOT NULL DEFAULT 'ttl_seconds'"),
                ("expires_at_ms", "INTEGER"),
                ("pinned", "INTEGER NOT NULL DEFAULT 0"),
                ("revoked", "INTEGER NOT NULL DEFAULT 0"),
            ],
        ),
    ] {
        let have = cols(table)?;
        for (name, ty) in adds {
            if !have.iter().any(|c| c == name) {
                db.execute(&format!("ALTER TABLE {table} ADD COLUMN {name} {ty}"), [])
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    // Backfill object timestamps from created_at (RFC3339).
    let pending: Vec<(String, String)> = {
        let mut stmt = db.prepare("SELECT object_id,created_at FROM objects WHERE created_at_ms IS NULL").map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(|e| e.to_string())?;
        let mut v = Vec::new();
        for r in rows {
            v.push(r.map_err(|e| e.to_string())?);
        }
        v
    };
    for (id, created) in pending {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&created) {
            let ms = dt.timestamp_millis();
            db.execute(
                "UPDATE objects SET created_at_ms=?1,expires_at_ms=?2 WHERE object_id=?3",
                params![ms, ms + DEFAULT_TTL_SECS as i64 * 1000, id],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    db.execute(
        "UPDATE refs SET expires_at_ms=(SELECT expires_at_ms FROM objects WHERE objects.object_id=refs.object_id) WHERE expires_at_ms IS NULL AND retention_kind='ttl_seconds' AND pinned=0",
        [],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[allow(dead_code)]
impl OutputStore {
    pub fn open(state_dir: &Path) -> Result<Self, String> {
        Self::open_with(state_dir, policy_from_env(), quota_from_env())
    }
    pub fn open_with(state_dir: &Path, mode: Mode, quota: u64) -> Result<Self, String> {
        Self::open_with_clock(state_dir, mode, quota, std::sync::Arc::new(clock_ms))
    }
    /// Open with an injectable epoch-ms clock (tests use a controlled clock;
    /// production passes the current time via `open_with`).
    pub fn open_with_clock(state_dir: &Path, mode: Mode, quota: u64, clock: Clock) -> Result<Self, String> {
        if mode == Mode::Transient {
            return Ok(Self {
                inner: Mutex::new(Inner::Transient {
                    objects: HashMap::new(),
                    refs: HashMap::new(),
                    leases: HashMap::new(),
                    holds: HashMap::new(),
                }),
                mode,
                quota,
                clock,
                range_bytes_read: AtomicU64::new(0),
            });
        }
        let dir = state_dir.join("outputs");
        let objects_dir = dir.join("objects");
        for d in [&dir, &objects_dir] {
            fs::DirBuilder::new().recursive(true).mode(0o700).create(d).map_err(|e| e.to_string())?;
            fs::set_permissions(d, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
        }
        let db_path = dir.join("outputs.sqlite3");
        OpenOptions::new().create(true).write(true).mode(0o600).open(&db_path).map_err(|e| e.to_string())?;
        let db = Connection::open(&db_path).map_err(|e| e.to_string())?;
        db.pragma_update(None, "synchronous", "FULL").map_err(|e| e.to_string())?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS objects(object_id TEXT PRIMARY KEY,task_id TEXT NOT NULL,attempt_id TEXT NOT NULL,delegator TEXT NOT NULL,byte_len INTEGER NOT NULL,truncated INTEGER NOT NULL DEFAULT 0,sha256 TEXT NOT NULL,created_at TEXT NOT NULL,created_at_ms INTEGER,expires_at_ms INTEGER,content_type TEXT NOT NULL DEFAULT 'text/plain; charset=utf-8',UNIQUE(task_id,attempt_id));
             CREATE TABLE IF NOT EXISTS refs(ref_id TEXT PRIMARY KEY,object_id TEXT NOT NULL REFERENCES objects(object_id),scope_kind TEXT NOT NULL,scope_id TEXT NOT NULL,created_by TEXT NOT NULL,created_at TEXT NOT NULL,retention_kind TEXT NOT NULL DEFAULT 'ttl_seconds',expires_at_ms INTEGER,pinned INTEGER NOT NULL DEFAULT 0,revoked INTEGER NOT NULL DEFAULT 0,UNIQUE(object_id,scope_kind,scope_id));
             CREATE TABLE IF NOT EXISTS leases(lease_id TEXT PRIMARY KEY,object_id TEXT NOT NULL,ref_id TEXT,expires_at_ms INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS dependency_holds(hold_id TEXT PRIMARY KEY,workflow_id TEXT NOT NULL,step_id TEXT NOT NULL,object_id TEXT NOT NULL,created_at_ms INTEGER NOT NULL,UNIQUE(workflow_id,step_id,object_id));",
        )
        .map_err(|e| e.to_string())?;
        ensure_retention_columns(&db)?;
        reconcile(&db, &objects_dir)?;
        Ok(Self { inner: Mutex::new(Inner::Persistent { objects_dir, db }), mode, quota, clock, range_bytes_read: AtomicU64::new(0) })
    }
    pub fn is_persistent(&self) -> bool {
        self.mode == Mode::Persistent
    }
    fn now_ms(&self) -> i64 {
        (self.clock)()
    }
    fn now_at(&self, ms: i64) -> String {
        chrono::DateTime::from_timestamp_millis(ms)
            .map(|d| d.to_rfc3339())
            .unwrap_or_else(|| now())
    }
    /// Publish `bytes` once for (task, attempt). A retry with identical bytes
    /// returns the existing object; different bytes are a conflict, never an overwrite.
    pub fn publish(&self, task_id: &str, attempt_id: &str, delegator: &str, bytes: &[u8], truncated: bool) -> Result<ObjectMeta, String> {
        self.publish_with(task_id, attempt_id, delegator, bytes, truncated, FailPoint::None)
    }
    pub fn publish_typed(&self, task_id: &str, attempt_id: &str, delegator: &str, bytes: &[u8], truncated: bool, content_type: &str, expires_at: Option<&str>) -> Result<ObjectMeta, String> {
        let exp_ms = match expires_at {
            None => None,
            Some(t) => Some(chrono::DateTime::parse_from_rfc3339(t).map_err(|_| "invalid_request: expiresAt must be RFC3339")?.timestamp_millis()),
        };
        self.publish_inner(task_id, attempt_id, delegator, bytes, truncated, FailPoint::None, content_type, exp_ms)
    }
    pub fn publish_with(&self, task_id: &str, attempt_id: &str, delegator: &str, bytes: &[u8], truncated: bool, fail: FailPoint) -> Result<ObjectMeta, String> {
        self.publish_inner(task_id, attempt_id, delegator, bytes, truncated, fail, DEFAULT_CONTENT_TYPE, None)
    }
    fn publish_inner(&self, task_id: &str, attempt_id: &str, delegator: &str, bytes: &[u8], truncated: bool, fail: FailPoint, content_type: &str, expires_override_ms: Option<i64>) -> Result<ObjectMeta, String> {
        for (v, name) in [(task_id, "taskId"), (attempt_id, "attemptId"), (delegator, "delegator")] {
            if v.is_empty() || v.len() > 512 {
                return Err(format!("invalid_request: bad {name}"));
            }
        }
        if fail == FailPoint::BeforeWrite {
            return Err("injected_failure: before_write".into());
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = lookup(&inner, task_id, attempt_id)? {
            let current = read_object_bytes(&inner, &existing)?;
            if sha(bytes) == existing.sha256 && current.as_slice() == bytes {
                return Ok(existing);
            }
            return Err("conflict: task attempt already bound to different output".into());
        }
        let used = used_bytes(&inner)?;
        if used.saturating_add(bytes.len() as u64) > self.quota {
            return Err("quota_exceeded: output store quota".into());
        }
        let created_ms = self.now_ms();
        let meta = ObjectMeta {
            object_id: uuid::Uuid::new_v4().to_string(),
            task_id: task_id.into(),
            attempt_id: attempt_id.into(),
            delegator: delegator.into(),
            byte_len: bytes.len() as u64,
            truncated,
            sha256: sha(bytes),
            created_at: self.now_at(created_ms),
            created_at_ms: created_ms,
            // Ordinary retained outputs: 86,400 s from completion, persistent
            // store only. Transient mode is process-lifetime (no deadline)
            // because persistence was never opted into there.
            expires_at_ms: expires_override_ms.or_else(|| (self.mode == Mode::Persistent)
                .then(|| created_ms + DEFAULT_TTL_SECS as i64 * 1000)),
            content_type: if content_type.is_empty() { DEFAULT_CONTENT_TYPE.into() } else { content_type.into() },
        };
        match &mut *inner {
            Inner::Transient { objects, .. } => {
                objects.insert(meta.object_id.clone(), MemObject { meta: meta.clone(), bytes: bytes.to_vec() });
            }
            Inner::Persistent { objects_dir, db, .. } => {
                write_file(objects_dir, &meta.object_id, bytes)?;
                if fail == FailPoint::AfterFileBeforeCommit {
                    return Err("injected_failure: after_file_before_commit".into());
                }
                insert_meta(db, &meta)?;
            }
        }
        if fail == FailPoint::AfterCommit {
            return Err("injected_failure: after_commit".into());
        }
        Ok(meta)
    }
    pub fn get_by_task_attempt(&self, task_id: &str, attempt_id: &str) -> Result<Option<ObjectMeta>, String> {
        lookup(&self.inner.lock().unwrap_or_else(|e| e.into_inner()), task_id, attempt_id)
    }
    /// Create a reference with the default retention (persistent: TTL
    /// 86,400 s from the object's completion; transient mode: transient).
    /// Repeating a scope returns the existing reference unchanged — an
    /// expired reference is never resurrected by re-creation.
    pub fn create_reference(&self, object_id: &str, scope_kind: &str, scope_id: &str, created_by: &str) -> Result<Reference, String> {
        self.create_reference_with(object_id, scope_kind, scope_id, created_by, None, None)
    }
    /// Create a reference with an explicit retention. Only the owner
    /// principal may pin; pinning by anyone else is `forbidden`.
    pub fn create_reference_for(&self, object_id: &str, scope_kind: &str, scope_id: &str, retention: Retention, principal: &Principal) -> Result<Reference, String> {
        let created_by = if principal.kind == "owner" { "owner".to_owned() } else { format!("{}:{}", principal.kind, principal.id) };
        self.create_reference_with(object_id, scope_kind, scope_id, &created_by, Some(retention), Some(principal))
    }
    /// Create the relay-owned grant for an admitted consumer task.
    pub(crate) fn create_consumer_reference(&self, object_id: &str, task_id: &str) -> Result<Reference, String> {
        self.create_reference_with(object_id, "worker", task_id, "relay-consumer-task", Some(Retention::TaskLifetime), Some(&Principal::owner()))
    }
    /// Revoke relay-created task grants that no durable intake entry still needs.
    pub(crate) fn reconcile_consumer_references(&self, keep: impl Fn(&str) -> Result<bool, String>) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *inner {
            Inner::Transient { refs, .. } => {
                for r in refs.values_mut() {
                    if r.created_by == "relay-consumer-task" && !r.revoked && !keep(&r.scope_id)? { r.revoked = true; }
                }
            }
            Inner::Persistent { db, .. } => {
                let grants: Vec<(String, String)> = {
                    let mut st = db.prepare("SELECT ref_id, scope_id FROM refs WHERE created_by='relay-consumer-task' AND revoked=0").map_err(|e| e.to_string())?;
                    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(|e| e.to_string())?;
                    rows.collect::<Result<_, _>>().map_err(|e| e.to_string())?
                };
                for (ref_id, task_id) in grants {
                    if !keep(&task_id)? { db.execute("UPDATE refs SET revoked=1 WHERE ref_id=?1", params![ref_id]).map_err(|e| e.to_string())?; }
                }
            }
        }
        Ok(())
    }
    fn default_retention(&self, m: &ObjectMeta) -> (String, Option<i64>, bool) {
        if self.mode == Mode::Persistent {
            ("ttl_seconds".into(), m.expires_at_ms, false)
        } else {
            ("transient".into(), None, false)
        }
    }
    fn retention_deadline(&self, retention: Retention, _m: &ObjectMeta) -> Result<(String, Option<i64>, bool), String> {
        Ok(match retention {
            Retention::Transient => ("transient".into(), None, false),
            Retention::TaskLifetime => ("task_lifetime".into(), None, false),
            Retention::Pinned => ("pinned".into(), None, true),
            Retention::TtlSeconds(s) => {
                if !(1..=MAX_TTL_SECS).contains(&s) {
                    return Err(format!("invalid_request: ttlSeconds must be between 1 and {MAX_TTL_SECS}"));
                }
                ("ttl_seconds".into(), Some(self.now_ms() + s as i64 * 1000), false)
            }
        })
    }
    fn create_reference_with(&self, object_id: &str, scope_kind: &str, scope_id: &str, created_by: &str, retention: Option<Retention>, principal: Option<&Principal>) -> Result<Reference, String> {
        valid(scope_kind, scope_id)?;
        if retention == Some(Retention::Pinned) {
            let allowed = principal.is_some_and(|p| p.kind == "owner");
            if !allowed {
                return Err("forbidden: only the owner may pin retained output".into());
            }
        }
        let now_ms = self.now_ms();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let meta = get_meta_inner(&inner, object_id)?.ok_or("not_found: object")?;
        let (kind, expires, pinned) = match retention {
            Some(r) => self.retention_deadline(r, &meta)?,
            None => self.default_retention(&meta),
        };
        match &mut *inner {
            Inner::Transient { refs, .. } => {
                if let Some(r) = refs.values().find(|r| r.object_id == object_id && r.scope_kind == scope_kind && r.scope_id == scope_id) {
                    return Ok(r.clone());
                }
                let r = Reference {
                    ref_id: uuid::Uuid::new_v4().to_string(), object_id: object_id.into(),
                    scope_kind: scope_kind.into(), scope_id: scope_id.into(),
                    created_by: created_by.into(), created_at: self.now_at(now_ms),
                    retention_kind: kind, expires_at_ms: expires, pinned, revoked: false,
                };
                refs.insert(r.ref_id.clone(), r.clone());
                Ok(r)
            }
            Inner::Persistent { db, .. } => {
                let existing: Option<Reference> = db
                    .query_row(&format!("{REF_SQL} WHERE object_id=?1 AND scope_kind=?2 AND scope_id=?3"), params![object_id, scope_kind, scope_id], ref_row)
                    .optional()
                    .map_err(|e| e.to_string())?;
                if let Some(r) = existing {
                    return Ok(r);
                }
                let r = Reference {
                    ref_id: uuid::Uuid::new_v4().to_string(), object_id: object_id.into(),
                    scope_kind: scope_kind.into(), scope_id: scope_id.into(),
                    created_by: created_by.into(), created_at: self.now_at(now_ms),
                    retention_kind: kind, expires_at_ms: expires, pinned, revoked: false,
                };
                insert_ref(db, &r)?;
                Ok(r)
            }
        }
    }
    fn update_ref(&self, r: &Reference) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *inner {
            Inner::Transient { refs, .. } => {
                refs.insert(r.ref_id.clone(), r.clone());
                Ok(())
            }
            Inner::Persistent { db, .. } => db
                .execute(
                    "UPDATE refs SET retention_kind=?1,expires_at_ms=?2,pinned=?3,revoked=?4 WHERE ref_id=?5",
                    params![r.retention_kind, r.expires_at_ms, r.pinned as i64, r.revoked as i64, r.ref_id],
                )
                .map(|_| ())
                .map_err(|e| e.to_string()),
        }
    }
    fn owner_ref(&self, ref_id: &str, principal: &Principal) -> Result<Reference, String> {
        if principal.kind != "owner" {
            return Err("forbidden: only the owner may change retention".into());
        }
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        get_ref(&inner, ref_id)?.ok_or_else(|| "not_found: reference".into())
    }
    /// Extend a live `ttl_seconds` reference by `ttl_secs` from now (owner
    /// only). The new deadline must lie beyond the current one and within
    /// MAX_TTL_SECS from now. Expired references can never be extended.
    pub fn extend_reference(&self, ref_id: &str, principal: &Principal, ttl_secs: u64) -> Result<Reference, String> {
        let mut r = self.owner_ref(ref_id, principal)?;
        let now_ms = self.now_ms();
        check_ref_live(&r, now_ms)?;
        if r.retention_kind != "ttl_seconds" {
            return Err("invalid_request: only ttl_seconds references can be extended".into());
        }
        if !(1..=MAX_TTL_SECS).contains(&ttl_secs) {
            return Err(format!("invalid_request: ttlSeconds must be between 1 and {MAX_TTL_SECS}"));
        }
        let new_expiry = now_ms + ttl_secs as i64 * 1000;
        if r.expires_at_ms.is_some_and(|e| new_expiry <= e) {
            return Err("invalid_request: extension must move expiry beyond its current deadline".into());
        }
        r.expires_at_ms = Some(new_expiry);
        self.update_ref(&r)?;
        Ok(r)
    }
    /// Pin a live reference (owner only). Expired references cannot be pinned.
    pub fn pin_reference(&self, ref_id: &str, principal: &Principal) -> Result<Reference, String> {
        let mut r = self.owner_ref(ref_id, principal)?;
        check_ref_live(&r, self.now_ms())?;
        r.retention_kind = "pinned".into();
        r.expires_at_ms = None;
        r.pinned = true;
        self.update_ref(&r)?;
        Ok(r)
    }
    /// Unpin a pinned reference (owner only), giving it a TTL from now
    /// (default 86,400 s).
    pub fn unpin_reference(&self, ref_id: &str, principal: &Principal, ttl_secs: Option<u64>) -> Result<Reference, String> {
        let mut r = self.owner_ref(ref_id, principal)?;
        if !r.pinned {
            return Err("invalid_request: reference is not pinned".into());
        }
        let ttl = ttl_secs.unwrap_or(DEFAULT_TTL_SECS);
        if !(1..=MAX_TTL_SECS).contains(&ttl) {
            return Err(format!("invalid_request: ttlSeconds must be between 1 and {MAX_TTL_SECS}"));
        }
        r.retention_kind = "ttl_seconds".into();
        r.expires_at_ms = Some(self.now_ms() + ttl as i64 * 1000);
        r.pinned = false;
        self.update_ref(&r)?;
        Ok(r)
    }
    /// Remove one reference (owner only). This unlinks only that reference:
    /// other references, dependency holds and object-level access are
    /// unaffected, and bytes are reclaimed later by `cleanup()` once nothing
    /// protects them. Copies already exported outside the store are not
    /// recalled by unlinking.
    pub fn remove_reference(&self, ref_id: &str, principal: &Principal) -> Result<(), String> {
        if principal.kind != "owner" {
            return Err("forbidden: only the owner may remove a reference".into());
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *inner {
            Inner::Transient { refs, .. } => {
                if refs.remove(ref_id).is_none() {
                    return Err("not_found: reference".into());
                }
                Ok(())
            }
            Inner::Persistent { db, .. } => {
                if db.execute("DELETE FROM refs WHERE ref_id=?1", params![ref_id]).map_err(|e| e.to_string())? == 0 {
                    return Err("not_found: reference".into());
                }
                Ok(())
            }
        }
    }
    /// End the lifetime of every `task_lifetime` reference to `task_id`'s
    /// objects: they expire immediately and can never be extended.
    pub fn revoke_task_lifetime(&self, task_id: &str) -> Result<usize, String> {
        let now_ms = self.now_ms();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let object_ids: Vec<String> = match &*inner {
            Inner::Transient { objects, .. } => objects.values().filter(|o| o.meta.task_id == task_id).map(|o| o.meta.object_id.clone()).collect(),
            Inner::Persistent { db, .. } => {
                let mut stmt = db.prepare("SELECT object_id FROM objects WHERE task_id=?1").map_err(|e| e.to_string())?;
                let rows = stmt.query_map(params![task_id], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?;
                let mut v = Vec::new();
                for r in rows { v.push(r.map_err(|e| e.to_string())?); }
                v
            }
        };
        let mut n = 0;
        match &mut *inner {
            Inner::Transient { refs, .. } => {
                for r in refs.values_mut() {
                    if object_ids.contains(&r.object_id) && r.retention_kind == "task_lifetime" && ref_live(r, now_ms) {
                        r.revoked = true;
                        r.expires_at_ms = Some(now_ms);
                        n += 1;
                    }
                }
            }
            Inner::Persistent { db, .. } => {
                for oid in &object_ids {
                    n += db.execute(
                        "UPDATE refs SET revoked=1,expires_at_ms=?1 WHERE object_id=?2 AND retention_kind='task_lifetime' AND revoked=0",
                        params![now_ms, oid],
                    ).map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(n)
    }
    /// Acquire a workflow dependency hold on an exact object version.
    /// Idempotent per (workflow, step, object). A hold blocks cleanup while
    /// the downstream step is unfinished but grants no read access.
    pub fn acquire_dependency_hold(&self, workflow_id: &str, step_id: &str, object_id: &str) -> Result<DependencyHold, String> {
        if workflow_id.is_empty() || step_id.is_empty() || object_id.is_empty() {
            return Err("invalid_request: workflowId, stepId and objectId are required".into());
        }
        let now_ms = self.now_ms();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if get_meta_inner(&inner, object_id)?.is_none() {
            return Err("not_found: object".into());
        }
        let hold = DependencyHold {
            hold_id: uuid::Uuid::new_v4().to_string(),
            workflow_id: workflow_id.into(), step_id: step_id.into(),
            object_id: object_id.into(), created_at_ms: now_ms,
        };
        match &mut *inner {
            Inner::Transient { holds, .. } => {
                if let Some(h) = holds.values().find(|h| h.workflow_id == workflow_id && h.step_id == step_id && h.object_id == object_id) {
                    return Ok(h.clone());
                }
                holds.insert(hold.hold_id.clone(), hold.clone());
                Ok(hold)
            }
            Inner::Persistent { db, .. } => {
                let existing: Option<DependencyHold> = db.query_row(
                    "SELECT hold_id,workflow_id,step_id,object_id,created_at_ms FROM dependency_holds WHERE workflow_id=?1 AND step_id=?2 AND object_id=?3",
                    params![workflow_id, step_id, object_id], hold_row,
                ).optional().map_err(|e| e.to_string())?;
                if let Some(h) = existing {
                    return Ok(h);
                }
                db.execute(
                    "INSERT INTO dependency_holds VALUES(?1,?2,?3,?4,?5)",
                    params![hold.hold_id, hold.workflow_id, hold.step_id, hold.object_id, hold.created_at_ms],
                ).map_err(|e| e.to_string())?;
                Ok(hold)
            }
        }
    }
    pub fn release_dependency_holds_for_step(&self, workflow_id: &str, step_id: &str) -> Result<usize, String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *inner {
            Inner::Transient { holds, .. } => {
                let before = holds.len();
                holds.retain(|_, h| !(h.workflow_id == workflow_id && h.step_id == step_id));
                Ok(before - holds.len())
            }
            Inner::Persistent { db, .. } => db.execute(
                "DELETE FROM dependency_holds WHERE workflow_id=?1 AND step_id=?2",
                params![workflow_id, step_id],
            ).map_err(|e| e.to_string()),
        }
    }
    pub fn release_dependency_holds_for_workflow(&self, workflow_id: &str) -> Result<usize, String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *inner {
            Inner::Transient { holds, .. } => {
                let before = holds.len();
                holds.retain(|_, h| h.workflow_id != workflow_id);
                Ok(before - holds.len())
            }
            Inner::Persistent { db, .. } => db.execute(
                "DELETE FROM dependency_holds WHERE workflow_id=?1",
                params![workflow_id],
            ).map_err(|e| e.to_string()),
        }
    }
    /// Acquire a read lease on a live reference for `principal`. While the
    /// lease is live, cleanup cannot reclaim the object's bytes.
    pub fn acquire_read_lease(&self, ref_id: &str, principal: &Principal) -> Result<ReadLeaseInfo, String> {
        let now_ms = self.now_ms();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let r = get_ref(&inner, ref_id)?.ok_or("not_found: reference")?;
        if !principal.allows_ref(&r.scope_kind, &r.scope_id) {
            return Err("forbidden: reference scope".into());
        }
        check_ref_live(&r, now_ms)?;
        if get_meta_inner(&inner, &r.object_id)?.is_none() {
            return Err("not_found: object".into());
        }
        let lease = ReadLeaseInfo {
            lease_id: uuid::Uuid::new_v4().to_string(),
            object_id: r.object_id.clone(), ref_id: Some(ref_id.into()),
            expires_at_ms: now_ms + LEASE_TTL_MS,
        };
        insert_lease(&mut inner, &lease)?;
        Ok(lease)
    }
    pub fn release_read_lease(&self, lease_id: &str) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *inner {
            Inner::Transient { leases, .. } => {
                leases.remove(lease_id);
                Ok(())
            }
            Inner::Persistent { db, .. } => db.execute("DELETE FROM leases WHERE lease_id=?1", params![lease_id]).map(|_| ()).map_err(|e| e.to_string()),
        }
    }
    /// Read a reference while holding a read lease (RAII guard). Bytes are
    /// copied under the lease, so a concurrent cleanup cannot reclaim them
    /// mid-read; the guard's drop releases the lease.
    pub fn begin_read(self: &std::sync::Arc<Self>, ref_id: &str, principal: &Principal) -> Result<(ReadGuard, ObjectMeta, Vec<u8>), String> {
        let info = self.acquire_read_lease(ref_id, principal)?;
        match self.read_by_reference(ref_id, principal) {
            Ok((m, bytes)) => Ok((ReadGuard { store: self.clone(), info }, m, bytes)),
            Err(e) => {
                let _ = self.release_read_lease(&info.lease_id);
                Err(e)
            }
        }
    }
    /// Reclaim bytes whose protection has ended: no live reference, no
    /// dependency hold and no live read lease. Expired leases are pruned
    /// first. Pinned, unexpired and held data is never evicted; when the
    /// quota is full of protected data, publishing simply fails with
    /// `quota_exceeded` (see `publish_with`) instead of evicting it.
    /// Restart-safe: state is derived from the persisted rows each pass.
    pub fn cleanup(&self) -> Result<CleanupReport, String> {
        let now_ms = self.now_ms();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        prune_expired_leases(&mut inner, now_ms)?;
        let mut report = CleanupReport::default();
        match &mut *inner {
            Inner::Transient { objects, refs, leases, holds } => {
                let ids: Vec<String> = objects.keys().cloned().collect();
                for oid in ids {
                    let lease_live = leases.values().any(|l| l.object_id == oid && l.expires_at_ms > now_ms);
                    let hold_live = holds.values().any(|h| h.object_id == oid);
                    let mut any_ref = false;
                    let mut live_ref = false;
                    for r in refs.values() {
                        if r.object_id == oid {
                            any_ref = true;
                            live_ref |= ref_live(r, now_ms);
                        }
                    }
                    let m = &objects[&oid].meta;
                    let reclaimable = !live_ref && !hold_live && !lease_live
                        && (any_ref || m.expires_at_ms.is_some_and(|e| now_ms >= e));
                    if reclaimable {
                        if let Some(obj) = objects.remove(&oid) {
                            report.objects_deleted += 1;
                            report.bytes_reclaimed += obj.meta.byte_len;
                        }
                        let before = refs.len();
                        refs.retain(|_, r| r.object_id != oid);
                        report.refs_deleted += before - refs.len();
                    } else {
                        report.objects_kept += 1;
                    }
                }
            }
            Inner::Persistent { objects_dir, db, .. } => {
                let obj_rows: Vec<(String, u64, Option<i64>)> = {
                    let mut stmt = db.prepare("SELECT object_id,byte_len,expires_at_ms FROM objects").map_err(|e| e.to_string())?;
                    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?, r.get::<_, Option<i64>>(2)?))).map_err(|e| e.to_string())?;
                    let mut v = Vec::new();
                    for r in rows { v.push(r.map_err(|e| e.to_string())?); }
                    v
                };
                for (oid, len, obj_expires) in obj_rows {
                    let live_refs: i64 = db.query_row(
                        "SELECT count(*) FROM refs WHERE object_id=?1 AND revoked=0 AND (pinned=1 OR expires_at_ms IS NULL OR expires_at_ms>?2)",
                        params![oid, now_ms], |r| r.get(0),
                    ).map_err(|e| e.to_string())?;
                    let any_refs: i64 = db.query_row("SELECT count(*) FROM refs WHERE object_id=?1", params![oid], |r| r.get(0)).map_err(|e| e.to_string())?;
                    let holds: i64 = db.query_row("SELECT count(*) FROM dependency_holds WHERE object_id=?1", params![oid], |r| r.get(0)).map_err(|e| e.to_string())?;
                    let leases: i64 = db.query_row("SELECT count(*) FROM leases WHERE object_id=?1 AND expires_at_ms>?2", params![oid, now_ms], |r| r.get(0)).map_err(|e| e.to_string())?;
                    let past_default = obj_expires.is_some_and(|e| now_ms >= e);
                    let reclaimable = live_refs == 0 && holds == 0 && leases == 0 && (any_refs > 0 || past_default);
                    if reclaimable {
                        let _ = fs::remove_file(object_path(objects_dir, &oid));
                        report.refs_deleted += db.execute("DELETE FROM refs WHERE object_id=?1", params![oid]).map_err(|e| e.to_string())?;
                        db.execute("DELETE FROM leases WHERE object_id=?1", params![oid]).map_err(|e| e.to_string())?;
                        db.execute("DELETE FROM objects WHERE object_id=?1", params![oid]).map_err(|e| e.to_string())?;
                        report.objects_deleted += 1;
                        report.bytes_reclaimed += len;
                    } else {
                        report.objects_kept += 1;
                    }
                }
            }
        }
        Ok(report)
    }
    pub fn resolve(&self, ref_id: &str, principal: &Principal) -> Result<(Reference, ObjectMeta), String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let r = get_ref(&inner, ref_id)?.ok_or("not_found: reference")?;
        if !principal.allows_ref(&r.scope_kind, &r.scope_id) {
            return Err("forbidden: reference scope".into());
        }
        check_ref_live(&r, self.now_ms())?;
        let m = get_meta_inner(&inner, &r.object_id)?.ok_or("not_found: object")?;
        Ok((r, m))
    }
    pub fn inspect(&self, ref_id: &str, principal: &Principal) -> Result<(Reference, ObjectMeta), String> {
        self.resolve(ref_id, principal)
    }
    /// Revoke a reference immediately; next inspect/page is forbidden (403).
    pub fn revoke_reference(&self, ref_id: &str) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *inner {
            Inner::Transient { refs, .. } => {
                let r = refs.get_mut(ref_id).ok_or("not_found: reference")?;
                r.revoked = true;
                Ok(())
            }
            Inner::Persistent { db, .. } => {
                if db.execute("UPDATE refs SET revoked=1 WHERE ref_id=?1", params![ref_id]).map_err(|e| e.to_string())? == 0 {
                    return Err("not_found: reference".into());
                }
                Ok(())
            }
        }
    }
    /// Revoke all live references for one scope (e.g. a consumer task/worker
    /// on terminal). Returns count revoked.
    pub fn revoke_references_for_scope(&self, scope_kind: &str, scope_id: &str) -> Result<usize, String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *inner {
            Inner::Transient { refs, .. } => {
                let mut n = 0;
                for r in refs.values_mut() {
                    if r.scope_kind == scope_kind && r.scope_id == scope_id && !r.revoked { r.revoked = true; n += 1; }
                }
                Ok(n)
            }
            Inner::Persistent { db, .. } => {
                let n = db.execute("UPDATE refs SET revoked=1 WHERE scope_kind=?1 AND scope_id=?2 AND revoked=0", params![scope_kind, scope_id]).map_err(|e| e.to_string())?;
                Ok(n)
            }
        }
    }
    /// Set/clear object expiry (RFC3339). Also moves plain ttl_seconds refs
    /// to the same deadline so page reads deny expired immediately. Pinned
    /// and task_lifetime refs are unaffected (they carry no deadline).
    pub fn set_object_expiry(&self, object_id: &str, expires_at: Option<&str>) -> Result<(), String> {
        let exp_ms: Option<i64> = match expires_at {
            None => None,
            Some(t) => Some(chrono::DateTime::parse_from_rfc3339(t).map_err(|_| "invalid_request: expiresAt must be RFC3339")?.timestamp_millis()),
        };
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *inner {
            Inner::Transient { objects, refs, .. } => {
                let o = objects.get_mut(object_id).ok_or("not_found: object")?;
                o.meta.expires_at_ms = exp_ms;
                for r in refs.values_mut() {
                    if r.object_id == object_id && r.retention_kind == "ttl_seconds" && !r.pinned { r.expires_at_ms = exp_ms; }
                }
                Ok(())
            }
            Inner::Persistent { db, .. } => {
                if db.execute("UPDATE objects SET expires_at_ms=?2 WHERE object_id=?1", params![object_id, exp_ms]).map_err(|e| e.to_string())? == 0 {
                    return Err("not_found: object".into());
                }
                db.execute("UPDATE refs SET expires_at_ms=?2 WHERE object_id=?1 AND retention_kind='ttl_seconds' AND pinned=0", params![object_id, exp_ms]).map_err(|e| e.to_string())?;
                Ok(())
            }
        }
    }
    pub fn read_by_reference(&self, ref_id: &str, principal: &Principal) -> Result<(ObjectMeta, Vec<u8>), String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let r = get_ref(&inner, ref_id)?.ok_or("not_found: reference")?;
        if !principal.allows_ref(&r.scope_kind, &r.scope_id) {
            return Err("forbidden: reference scope".into());
        }
        check_ref_live(&r, self.now_ms())?;
        let m = get_meta_inner(&inner, &r.object_id)?.ok_or("not_found: object")?;
        Ok((m.clone(), read_object_bytes(&inner, &m)?))
    }
    /// Legacy clamped page read: offset past EOF clamps to an empty tail.
    pub fn read_range(&self, ref_id: &str, principal: &Principal, offset: u64, max_len: usize) -> Result<(ObjectMeta, Vec<u8>), String> {
        let page = self.read_page_clamped(ref_id, principal, offset, max_len)?;
        Ok((page.meta, page.bytes))
    }
    fn read_page_clamped(&self, ref_id: &str, principal: &Principal, offset: u64, max_len: usize) -> Result<Page, String> {
        let (r, m) = self.resolve(ref_id, principal)?;
        let start = offset.min(m.byte_len);
        let eff = max_len.min(MAX_PAGE);
        let lease = self.acquire_read_lease(ref_id, principal)?;
        let res = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            // re-check liveness under lock after lease acquisition
            let rr = get_ref(&inner, ref_id)?.ok_or("not_found: reference")?;
            check_ref_live(&rr, self.now_ms())?;
            read_slice(&inner, &m, start, eff)
        };
        let bytes = match res { Ok(b) => b, Err(e) => { let _ = self.release_read_lease(&lease.lease_id); return Err(e); } };
        self.range_bytes_read.fetch_add(bytes.len() as u64, Ordering::SeqCst);
        let _ = self.release_read_lease(&lease.lease_id);
        Ok(make_page(r, m, start, eff, bytes))
    }
    /// Strict bounded page: zero limit and offset > byteLen are invalid_request;
    /// offset == byteLen is an empty EOF page. Re-checks scope/revoke/expiry
    /// per page and reads only the requested slice under a read lease.
    pub fn read_page(&self, ref_id: &str, principal: &Principal, offset: u64, limit: usize) -> Result<Page, String> {
        if limit == 0 { return Err("invalid_request: limit must be positive".into()); }
        let (r, m) = self.resolve(ref_id, principal)?;
        if offset > m.byte_len { return Err("invalid_request: offset out of bounds".into()); }
        let eff = limit.min(MAX_PAGE);
        let lease = self.acquire_read_lease(ref_id, principal)?;
        let res = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let rr = get_ref(&inner, ref_id)?.ok_or("not_found: reference")?;
            check_ref_live(&rr, self.now_ms())?;
            read_slice(&inner, &m, offset, eff)
        };
        let bytes = match res { Ok(b) => b, Err(e) => { let _ = self.release_read_lease(&lease.lease_id); return Err(e); } };
        self.range_bytes_read.fetch_add(bytes.len() as u64, Ordering::SeqCst);
        let _ = self.release_read_lease(&lease.lease_id);
        Ok(make_page(r, m, offset, eff, bytes))
    }
    pub fn range_bytes_read(&self) -> u64 { self.range_bytes_read.load(Ordering::SeqCst) }
    /// Live references for an object (owner/admin views, tests).
    pub fn references_for_object(&self, object_id: &str) -> Result<Vec<Reference>, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &*inner {
            Inner::Transient { refs, .. } => Ok(refs.values().filter(|r| r.object_id == object_id).cloned().collect()),
            Inner::Persistent { db, .. } => {
                let mut stmt = db.prepare(&format!("{REF_SQL} WHERE object_id=?1")).map_err(|e| e.to_string())?;
                let rows = stmt.query_map(params![object_id], ref_row).map_err(|e| e.to_string())?;
                let mut v = Vec::new();
                for r in rows { v.push(r.map_err(|e| e.to_string())?); }
                Ok(v)
            }
        }
    }
    pub fn read_by_object(&self, object_id: &str, principal: &Principal) -> Result<(ObjectMeta, Vec<u8>), String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let m = get_meta_inner(&inner, object_id)?.ok_or("not_found: object")?;
        if !principal.allows_object(&m) {
            return Err("forbidden: object access".into());
        }
        // Object-level reads follow the object's default deadline unless a
        // live reference or dependency hold still protects the bytes. A
        // hold alone blocks cleanup, never grants this read.
        let now_ms = self.now_ms();
        if let Some(e) = m.expires_at_ms {
            if now_ms >= e && !object_protected(&inner, object_id, now_ms) {
                return Err("expired: object retention has expired".into());
            }
        }
        Ok((m.clone(), read_object_bytes(&inner, &m)?))
    }
    pub(crate) fn counts(&self) -> (usize, usize) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &*inner {
            Inner::Transient { objects, refs, .. } => (objects.len(), refs.len()),
            Inner::Persistent { db, .. } => {
                let o: i64 = db.query_row("SELECT count(*) FROM objects", [], |r| r.get(0)).unwrap_or(0);
                let r: i64 = db.query_row("SELECT count(*) FROM refs", [], |r| r.get(0)).unwrap_or(0);
                (o as usize, r as usize)
            }
        }
    }
}

fn ref_row(row: &rusqlite::Row) -> rusqlite::Result<Reference> {
    Ok(Reference {
        ref_id: row.get(0)?, object_id: row.get(1)?, scope_kind: row.get(2)?,
        scope_id: row.get(3)?, created_by: row.get(4)?, created_at: row.get(5)?,
        retention_kind: row.get::<_, Option<String>>(6)?.unwrap_or_else(|| "ttl_seconds".into()),
        expires_at_ms: row.get(7)?,
        pinned: row.get::<_, i64>(8)? != 0,
        revoked: row.get::<_, i64>(9)? != 0,
    })
}
fn hold_row(row: &rusqlite::Row) -> rusqlite::Result<DependencyHold> {
    Ok(DependencyHold { hold_id: row.get(0)?, workflow_id: row.get(1)?, step_id: row.get(2)?, object_id: row.get(3)?, created_at_ms: row.get(4)? })
}
fn insert_ref(db: &Connection, r: &Reference) -> Result<(), String> {
    db.execute(
        "INSERT INTO refs(ref_id,object_id,scope_kind,scope_id,created_by,created_at,retention_kind,expires_at_ms,pinned,revoked) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![r.ref_id, r.object_id, r.scope_kind, r.scope_id, r.created_by, r.created_at, r.retention_kind, r.expires_at_ms, r.pinned as i64, r.revoked as i64],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}
fn insert_lease(inner: &mut Inner, lease: &ReadLeaseInfo) -> Result<(), String> {
    match inner {
        Inner::Transient { leases, .. } => {
            leases.insert(lease.lease_id.clone(), lease.clone());
            Ok(())
        }
        Inner::Persistent { db, .. } => db.execute(
            "INSERT INTO leases VALUES(?1,?2,?3,?4)",
            params![lease.lease_id, lease.object_id, lease.ref_id, lease.expires_at_ms],
        ).map(|_| ()).map_err(|e| e.to_string()),
    }
}
fn prune_expired_leases(inner: &mut Inner, now_ms: i64) -> Result<(), String> {
    match inner {
        Inner::Transient { leases, .. } => {
            leases.retain(|_, l| l.expires_at_ms > now_ms);
            Ok(())
        }
        Inner::Persistent { db, .. } => db.execute("DELETE FROM leases WHERE expires_at_ms<=?1", params![now_ms]).map(|_| ()).map_err(|e| e.to_string()),
    }
}
fn object_protected(inner: &Inner, object_id: &str, now_ms: i64) -> bool {
    match inner {
        Inner::Transient { refs, holds, .. } => {
            refs.values().any(|r| r.object_id == object_id && ref_live(r, now_ms))
                || holds.values().any(|h| h.object_id == object_id)
        }
        Inner::Persistent { db, .. } => {
            let live: i64 = db.query_row(
                "SELECT count(*) FROM refs WHERE object_id=?1 AND revoked=0 AND (pinned=1 OR expires_at_ms IS NULL OR expires_at_ms>?2)",
                params![object_id, now_ms], |r| r.get(0),
            ).unwrap_or(0);
            let holds: i64 = db.query_row("SELECT count(*) FROM dependency_holds WHERE object_id=?1", params![object_id], |r| r.get(0)).unwrap_or(0);
            live > 0 || holds > 0
        }
    }
}
fn make_page(r: Reference, m: ObjectMeta, offset: u64, limit: usize, bytes: Vec<u8>) -> Page {
    let next = offset.saturating_add(bytes.len() as u64);
    let eof = next >= m.byte_len;
    Page { reference: r, meta: m, offset, limit, bytes, next_offset: if eof { None } else { Some(next) }, eof }
}
fn read_slice(inner: &Inner, m: &ObjectMeta, offset: u64, limit: usize) -> Result<Vec<u8>, String> {
    match inner {
        Inner::Transient { objects, .. } => {
            let o = objects.get(&m.object_id).ok_or("not_found: object")?;
            let start = (offset as usize).min(o.bytes.len());
            let end = start.saturating_add(limit).min(o.bytes.len());
            Ok(o.bytes[start..end].to_vec())
        }
        Inner::Persistent { objects_dir, .. } => {
            let path = object_path(objects_dir, &m.object_id);
            let mut f = File::open(&path).map_err(|e| format!("store_error: {e}"))?;
            f.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
            let want = limit.min(m.byte_len.saturating_sub(offset) as usize);
            let mut buf = Vec::with_capacity(want);
            (&mut f).take(limit as u64).read_to_end(&mut buf).map_err(|e| e.to_string())?;
            Ok(buf)
        }
    }
}
fn get_meta(db: &Connection, object_id: &str) -> Result<Option<ObjectMeta>, String> {
    db.query_row(&format!("{META_SQL} WHERE object_id=?1"), params![object_id], meta).optional().map_err(|e| e.to_string())
}
fn get_ref(inner: &Inner, ref_id: &str) -> Result<Option<Reference>, String> {
    match inner {
        Inner::Transient { refs, .. } => Ok(refs.get(ref_id).cloned()),
        Inner::Persistent { db, .. } => db.query_row(&format!("{REF_SQL} WHERE ref_id=?1"), params![ref_id], ref_row).optional().map_err(|e| e.to_string()),
    }
}
fn get_meta_inner(inner: &Inner, object_id: &str) -> Result<Option<ObjectMeta>, String> {
    match inner {
        Inner::Transient { objects, .. } => Ok(objects.get(object_id).map(|o| o.meta.clone())),
        Inner::Persistent { db, .. } => get_meta(db, object_id),
    }
}
fn lookup(inner: &Inner, task_id: &str, attempt_id: &str) -> Result<Option<ObjectMeta>, String> {
    match inner {
        Inner::Transient { objects, .. } => Ok(objects.values().find(|o| o.meta.task_id == task_id && o.meta.attempt_id == attempt_id).map(|o| o.meta.clone())),
        Inner::Persistent { db, .. } => db
            .query_row(&format!("{META_SQL} WHERE task_id=?1 AND attempt_id=?2"), params![task_id, attempt_id], meta)
            .optional()
            .map_err(|e| e.to_string()),
    }
}
fn used_bytes(inner: &Inner) -> Result<u64, String> {
    match inner {
        Inner::Transient { objects, .. } => Ok(objects.values().map(|o| o.meta.byte_len).sum()),
        Inner::Persistent { db, .. } => db.query_row("SELECT COALESCE(sum(byte_len),0) FROM objects", [], |r| r.get::<_, i64>(0)).map(|n| n as u64).map_err(|e| e.to_string()),
    }
}
fn insert_meta(db: &Connection, m: &ObjectMeta) -> Result<(), String> {
    db.execute(
        "INSERT INTO objects(object_id,task_id,attempt_id,delegator,byte_len,truncated,sha256,created_at,created_at_ms,expires_at_ms,content_type) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![m.object_id, m.task_id, m.attempt_id, m.delegator, m.byte_len as i64, m.truncated as i64, m.sha256, m.created_at, m.created_at_ms, m.expires_at_ms, m.content_type],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}
fn object_path(dir: &Path, object_id: &str) -> PathBuf {
    dir.join(format!("{object_id}.bin"))
}
fn write_file(objects_dir: &Path, object_id: &str, bytes: &[u8]) -> Result<(), String> {
    let tmp = objects_dir.join(format!("{object_id}.tmp-{}", uuid::Uuid::new_v4()));
    {
        let mut f = OpenOptions::new().create_new(true).write(true).mode(0o600).open(&tmp).map_err(|e| e.to_string())?;
        f.write_all(bytes).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
    }
    fs::rename(&tmp, object_path(objects_dir, object_id)).map_err(|e| e.to_string())?;
    File::open(objects_dir).and_then(|d| d.sync_all()).map_err(|e| e.to_string())?;
    Ok(())
}
fn read_object_bytes(inner: &Inner, m: &ObjectMeta) -> Result<Vec<u8>, String> {
    match inner {
        Inner::Transient { objects, .. } => objects.get(&m.object_id).map(|o| o.bytes.clone()).ok_or("not_found: object".into()),
        Inner::Persistent { objects_dir, .. } => {
            let path = object_path(objects_dir, &m.object_id);
            let mut f = File::open(&path).map_err(|e| format!("store_error: {e}"))?;
            let mut bytes = Vec::with_capacity(m.byte_len as usize);
            f.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
            if bytes.len() as u64 != m.byte_len || sha(&bytes) != m.sha256 {
                return Err("store_error: object bytes do not match committed metadata".into());
            }
            Ok(bytes)
        }
    }
}
/// Drop tmp files and object files with no committed metadata (crash before
/// commit), and metadata rows whose file never landed. A reference is therefore
/// never exposed for incomplete content.
fn reconcile(db: &Connection, objects_dir: &Path) -> Result<(), String> {
    let mut keep: Vec<String> = Vec::new();
    let mut stmt = db.prepare("SELECT object_id FROM objects").map_err(|e| e.to_string())?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?;
    for id in rows {
        keep.push(id.map_err(|e| e.to_string())?);
    }
    drop(stmt);
    let keep: std::collections::HashSet<&str> = keep.iter().map(String::as_str).collect();
    for entry in fs::read_dir(objects_dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let orphan = name.contains(".tmp-") || name.strip_suffix(".bin").is_some_and(|id| !keep.contains(id));
        if orphan {
            let _ = fs::remove_file(entry.path());
        }
    }
    for id in keep {
        if !object_path(objects_dir, id).exists() {
            db.execute("DELETE FROM refs WHERE object_id=?1", params![id]).map_err(|e| e.to_string())?;
            db.execute("DELETE FROM dependency_holds WHERE object_id=?1", params![id]).map_err(|e| e.to_string())?;
            db.execute("DELETE FROM leases WHERE object_id=?1", params![id]).map_err(|e| e.to_string())?;
            db.execute("DELETE FROM objects WHERE object_id=?1", params![id]).map_err(|e| e.to_string())?;
        }
    }
    // Leases never survive a restart: a dead process holds no read.
    let _ = db.execute("DELETE FROM leases", []);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("relay-out-{tag}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&p).unwrap();
        p
    }
    fn principal(kind: &str, id: &str) -> Principal {
        Principal::new(kind, id).unwrap()
    }

    #[test]
    fn one_payload_three_scoped_references_retry_unchanged() {
        let dir = tmp("refs");
        let store = OutputStore::open_with(&dir, Mode::Persistent, 1 << 20).unwrap();
        let m = store.publish("task1", "att1", "boss", b"report-body", false).unwrap();
        let again = store.publish("task1", "att1", "boss", b"report-body", false).unwrap();
        assert_eq!(again.object_id, m.object_id);
        assert_eq!(store.counts(), (1, 0));
        let conflict = store.publish("task1", "att1", "boss", b"changed", false).unwrap_err();
        assert!(conflict.starts_with("conflict"), "{conflict}");
        let scopes = [("delegator", "alice"), ("task", "parent9"), ("worker", "w7")];
        let mut refs = Vec::new();
        for (k, id) in scopes {
            let r = store.create_reference(&m.object_id, k, id, "owner").unwrap();
            assert_ne!(r.ref_id, m.object_id);
            refs.push(r);
        }
        assert_eq!(store.counts(), (1, 3));
        assert_eq!(fs::read_dir(dir.join("outputs/objects")).unwrap().count(), 1);
        for (r, (k, id)) in refs.iter().zip(scopes) {
            let (got, bytes) = store.read_by_reference(&r.ref_id, &principal(k, id)).unwrap();
            assert_eq!(got.object_id, m.object_id);
            assert_eq!(bytes, b"report-body");
        }
        let dup = store.create_reference(&m.object_id, "delegator", "alice", "owner").unwrap();
        assert_eq!(dup.ref_id, refs[0].ref_id);
        assert_eq!(store.counts(), (1, 3));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cross_scope_and_bare_ids_do_not_grant() {
        let dir = tmp("scope");
        let store = OutputStore::open_with(&dir, Mode::Persistent, 1 << 20).unwrap();
        let m = store.publish("t", "a", "boss", b"secret", false).unwrap();
        let r = store.create_reference(&m.object_id, "delegator", "alice", "owner").unwrap();
        assert!(store.read_by_reference(&r.ref_id, &principal("delegator", "bob")).unwrap_err().starts_with("forbidden"));
        assert!(store.read_by_reference(&r.ref_id, &principal("task", "alice")).unwrap_err().starts_with("forbidden"));
        assert!(store.read_by_object(&m.object_id, &principal("worker", "w")).unwrap_err().starts_with("forbidden"));
        assert_eq!(store.read_by_object(&m.object_id, &Principal::owner()).unwrap().1, b"secret");
        assert_eq!(store.read_by_object(&m.object_id, &principal("delegator", "boss")).unwrap().1, b"secret");
        assert_eq!(store.read_by_reference(&r.ref_id, &Principal::owner()).unwrap().1, b"secret");
        assert!(store.read_by_reference("nope", &Principal::owner()).unwrap_err().starts_with("not_found"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn transient_policy_writes_nothing_durable() {
        let dir = tmp("transient");
        let store = OutputStore::open_with(&dir, Mode::Transient, 1 << 20).unwrap();
        let m = store.publish("t", "a", "boss", b"ephemeral", true).unwrap();
        assert!(m.truncated);
        let r = store.create_reference(&m.object_id, "delegator", "alice", "owner").unwrap();
        assert_eq!(store.read_by_reference(&r.ref_id, &principal("delegator", "alice")).unwrap().1, b"ephemeral");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "transient store must create no files");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn quota_rejects_without_payload_or_reference() {
        let dir = tmp("quota");
        let store = OutputStore::open_with(&dir, Mode::Persistent, 5).unwrap();
        assert!(store.publish("t", "a", "boss", b"123456", false).unwrap_err().starts_with("quota_exceeded"));
        assert_eq!(store.counts(), (0, 0));
        assert_eq!(fs::read_dir(dir.join("outputs/objects")).unwrap().count(), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn failure_before_commit_leaves_no_reference_and_reopen_recovers() {
        let dir = tmp("crash-before");
        {
            let store = OutputStore::open_with(&dir, Mode::Persistent, 1 << 20).unwrap();
            for fail in [FailPoint::BeforeWrite, FailPoint::AfterFileBeforeCommit] {
                assert!(store.publish_with("t", "a", "boss", b"body", false, fail).unwrap_err().starts_with("injected_failure"));
                assert_eq!(store.counts(), (0, 0));
                assert!(store.get_by_task_attempt("t", "a").unwrap().is_none());
            }
        }
        let store = OutputStore::open_with(&dir, Mode::Persistent, 1 << 20).unwrap();
        assert_eq!(fs::read_dir(dir.join("outputs/objects")).unwrap().count(), 0);
        let m = store.publish("t", "a", "boss", b"body", false).unwrap();
        let r = store.create_reference(&m.object_id, "worker", "w1", "owner").unwrap();
        drop(store);
        let store = OutputStore::open_with(&dir, Mode::Persistent, 1 << 20).unwrap();
        assert_eq!(store.read_by_reference(&r.ref_id, &principal("worker", "w1")).unwrap().1, b"body");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn failure_after_commit_is_visible_after_restart_and_retry_returns_same_object() {
        let dir = tmp("crash-after");
        {
            let store = OutputStore::open_with(&dir, Mode::Persistent, 1 << 20).unwrap();
            assert!(store.publish_with("t", "a", "boss", b"body", false, FailPoint::AfterCommit).unwrap_err().starts_with("injected_failure"));
        }
        let store = OutputStore::open_with(&dir, Mode::Persistent, 1 << 20).unwrap();
        let m = store.get_by_task_attempt("t", "a").unwrap().expect("commit landed");
        let retry = store.publish("t", "a", "boss", b"body", false).unwrap();
        assert_eq!(retry.object_id, m.object_id);
        assert_eq!(store.counts(), (1, 0));
        assert_eq!(store.read_by_object(&m.object_id, &Principal::owner()).unwrap().1, b"body");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn permissions_are_owner_only_and_range_reads_page() {
        let dir = tmp("perms");
        let store = OutputStore::open_with(&dir, Mode::Persistent, 1 << 20).unwrap();
        let m = store.publish("t", "a", "boss", b"0123456789", false).unwrap();
        let r = store.create_reference(&m.object_id, "delegator", "alice", "owner").unwrap();
        assert_eq!(fs::metadata(dir.join("outputs")).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(dir.join("outputs/objects")).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(dir.join(format!("outputs/objects/{}.bin", m.object_id))).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(dir.join("outputs/outputs.sqlite3")).unwrap().permissions().mode() & 0o777, 0o600);
        let (_, page) = store.read_range(&r.ref_id, &principal("delegator", "alice"), 3, 4).unwrap();
        assert_eq!(page, b"3456");
        let (_, tail) = store.read_range(&r.ref_id, &principal("delegator", "alice"), 8, 99).unwrap();
        assert_eq!(tail, b"89");
        let _ = fs::remove_dir_all(dir);
    }
    // ---- #872 retention / expiry / cleanup ----

    use std::sync::{atomic::{AtomicI64, Ordering}, Arc};
    const T0: i64 = 1_700_000_000_000;
    fn clocked(dir: &Path, quota: u64) -> (Arc<OutputStore>, Arc<AtomicI64>) {
        let now = Arc::new(AtomicI64::new(T0));
        let c = now.clone();
        let store = OutputStore::open_with_clock(dir, Mode::Persistent, quota, Arc::new(move || c.load(Ordering::SeqCst))).unwrap();
        (Arc::new(store), now)
    }
    fn at(now: &AtomicI64, ms: i64) { now.store(ms, Ordering::SeqCst); }

    #[test]
    fn refs_expire_independently_and_deny_before_cleanup() {
        let dir = tmp("ret-expire");
        let (store, now) = clocked(&dir, 1 << 20);
        let m = store.publish("t", "a", "boss", b"shared", false).unwrap();
        let short = store.create_reference_for(&m.object_id, "delegator", "alice", Retention::TtlSeconds(3600), &Principal::owner()).unwrap();
        let day = store.create_reference_for(&m.object_id, "delegator", "bob", Retention::TtlSeconds(86_400), &Principal::owner()).unwrap();
        let pinned = store.create_reference_for(&m.object_id, "worker", "w1", Retention::Pinned, &Principal::owner()).unwrap();
        // 2h later: 1h ref denied immediately (before any cleanup), others live.
        at(&now, T0 + 2 * 3600_000);
        assert!(store.read_by_reference(&short.ref_id, &principal("delegator", "alice")).unwrap_err().starts_with("expired"));
        assert_eq!(store.read_by_reference(&day.ref_id, &principal("delegator", "bob")).unwrap().1, b"shared");
        assert_eq!(store.read_by_reference(&pinned.ref_id, &principal("worker", "w1")).unwrap().1, b"shared");
        // cleanup keeps bytes: two live refs remain.
        let rep = store.cleanup().unwrap();
        assert_eq!(rep.objects_deleted, 0);
        assert_eq!(store.counts(), (1, 3));
        // 25h later: day ref also expired, pin still denies neither read nor reclaim.
        at(&now, T0 + 25 * 3600_000);
        assert!(store.read_by_reference(&day.ref_id, &principal("delegator", "bob")).unwrap_err().starts_with("expired"));
        assert_eq!(store.read_by_reference(&pinned.ref_id, &principal("worker", "w1")).unwrap().1, b"shared");
        assert_eq!(store.cleanup().unwrap().objects_deleted, 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn bytes_reclaimed_only_after_all_refs_gone_and_unlink_keeps_other_copies() {
        let dir = tmp("ret-reclaim");
        let (store, now) = clocked(&dir, 1 << 20);
        let m = store.publish("t", "a", "boss", b"payload", false).unwrap();
        let a = store.create_reference_for(&m.object_id, "delegator", "alice", Retention::TtlSeconds(60), &Principal::owner()).unwrap();
        let b = store.create_reference_for(&m.object_id, "delegator", "bob", Retention::TtlSeconds(3600), &Principal::owner()).unwrap();
        // Unlinking A must not erase B's permitted copy.
        store.remove_reference(&a.ref_id, &Principal::owner()).unwrap();
        assert!(store.read_by_reference(&a.ref_id, &principal("delegator", "alice")).unwrap_err().starts_with("not_found"));
        assert_eq!(store.read_by_reference(&b.ref_id, &principal("delegator", "bob")).unwrap().1, b"payload");
        assert_eq!(store.cleanup().unwrap().objects_deleted, 0);
        // After B expires and cleanup runs, bytes are reclaimed.
        at(&now, T0 + 3600_000);
        assert!(store.read_by_reference(&b.ref_id, &principal("delegator", "bob")).unwrap_err().starts_with("expired"));
        let rep = store.cleanup().unwrap();
        assert_eq!(rep.objects_deleted, 1);
        assert_eq!(rep.bytes_reclaimed, 7);
        assert_eq!(store.counts(), (0, 0));
        assert_eq!(fs::read_dir(dir.join("outputs/objects")).unwrap().count(), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn extension_owner_only_and_never_resurrects_expired() {
        let dir = tmp("ret-extend");
        let (store, now) = clocked(&dir, 1 << 20);
        let m = store.publish("t", "a", "boss", b"data", false).unwrap();
        let r = store.create_reference_for(&m.object_id, "delegator", "alice", Retention::TtlSeconds(3600), &Principal::owner()).unwrap();
        // Non-owner cannot extend or pin.
        assert!(store.extend_reference(&r.ref_id, &principal("delegator", "alice"), 7200).unwrap_err().starts_with("forbidden"));
        assert!(store.pin_reference(&r.ref_id, &principal("delegator", "alice")).unwrap_err().starts_with("forbidden"));
        assert!(store.create_reference_for(&m.object_id, "delegator", "mallory", Retention::Pinned, &principal("delegator", "alice")).unwrap_err().starts_with("forbidden"));
        // Owner extends beyond current deadline.
        let ext = store.extend_reference(&r.ref_id, &Principal::owner(), 7200).unwrap();
        assert_eq!(ext.expires_at_ms, Some(T0 + 7200_000));
        // Shortening via extend is rejected.
        assert!(store.extend_reference(&r.ref_id, &Principal::owner(), 3600).unwrap_err().starts_with("invalid_request"));
        // Past expiry: extend and pin both fail with expired, never resurrect.
        at(&now, T0 + 7200_000);
        assert!(store.extend_reference(&r.ref_id, &Principal::owner(), 7200).unwrap_err().starts_with("expired"));
        assert!(store.pin_reference(&r.ref_id, &Principal::owner()).unwrap_err().starts_with("expired"));
        assert!(store.read_by_reference(&r.ref_id, &Principal::owner()).unwrap_err().starts_with("expired"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn unpin_gives_ttl_and_task_lifetime_revokes() {
        let dir = tmp("ret-unpin");
        let (store, now) = clocked(&dir, 1 << 20);
        let m = store.publish("t", "a", "boss", b"data", false).unwrap();
        let p = store.create_reference_for(&m.object_id, "worker", "w1", Retention::Pinned, &Principal::owner()).unwrap();
        let un = store.unpin_reference(&p.ref_id, &Principal::owner(), Some(60)).unwrap();
        assert_eq!(un.retention_kind, "ttl_seconds");
        assert_eq!(un.expires_at_ms, Some(T0 + 60_000));
        at(&now, T0 + 61_000);
        assert!(store.read_by_reference(&p.ref_id, &principal("worker", "w1")).unwrap_err().starts_with("expired"));
        let lt = store.create_reference_for(&m.object_id, "task", "t", Retention::TaskLifetime, &Principal::owner()).unwrap();
        at(&now, T0 + 30 * 86_400_000);
        assert_eq!(store.read_by_reference(&lt.ref_id, &principal("task", "t")).unwrap().1, b"data");
        assert_eq!(store.revoke_task_lifetime("t").unwrap(), 1);
        assert!(store.read_by_reference(&lt.ref_id, &principal("task", "t")).unwrap_err().starts_with("expired"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn dependency_hold_blocks_reclaim_until_released_and_grants_no_read() {
        let dir = tmp("ret-hold");
        let (store, now) = clocked(&dir, 1 << 20);
        let m = store.publish("t", "a", "boss", b"upstream", false).unwrap();
        let r = store.create_reference_for(&m.object_id, "delegator", "alice", Retention::TtlSeconds(60), &Principal::owner()).unwrap();
        let h1 = store.acquire_dependency_hold("wf-1", "down", &m.object_id).unwrap();
        let h2 = store.acquire_dependency_hold("wf-1", "down", &m.object_id).unwrap();
        assert_eq!(h1.hold_id, h2.hold_id, "hold acquisition is idempotent");
        at(&now, T0 + 120_000);
        // The original reference is expired; the hold alone grants no read.
        assert!(store.read_by_reference(&r.ref_id, &principal("delegator", "alice")).unwrap_err().starts_with("expired"));
        // But bytes survive cleanup while the downstream step is unfinished.
        assert_eq!(store.cleanup().unwrap().objects_deleted, 0);
        assert_eq!(store.read_by_object(&m.object_id, &Principal::owner()).unwrap().1, b"upstream");
        // Releasing the step's holds lets cleanup reclaim.
        assert_eq!(store.release_dependency_holds_for_step("wf-1", "down").unwrap(), 1);
        // Object-level read now follows the default deadline via the still-
        // expired ref set: cleanup reclaims.
        assert_eq!(store.cleanup().unwrap().objects_deleted, 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn concurrent_read_lease_blocks_cleanup_until_released() {
        let dir = tmp("ret-lease");
        let (store, now) = clocked(&dir, 1 << 20);
        let m = store.publish("t", "a", "boss", b"leased", false).unwrap();
        let r = store.create_reference_for(&m.object_id, "worker", "w1", Retention::TtlSeconds(3600), &Principal::owner()).unwrap();
        // Begin the read just before the reference expires; the lease then
        // outlives the reference deadline, which is its purpose.
        at(&now, T0 + 3500_000);
        let (guard, _meta, bytes) = store.begin_read(&r.ref_id, &principal("worker", "w1")).unwrap();
        assert_eq!(bytes, b"leased");
        assert_eq!(guard.object_id(), m.object_id);
        // Expire the reference and run cleanup from another thread while the
        // guard is held: bytes must survive.
        at(&now, T0 + 3700_000);
        let s2 = store.clone();
        let handle = std::thread::spawn(move || s2.cleanup().unwrap());
        let rep = handle.join().unwrap();
        assert_eq!(rep.objects_deleted, 0);
        drop(guard);
        assert_eq!(store.cleanup().unwrap().objects_deleted, 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn retention_survives_restart_and_expired_refs_stay_expired() {
        let dir = tmp("ret-restart");
        let now = Arc::new(AtomicI64::new(T0));
        let pin_id;
        let ttl_id;
        {
            let c = now.clone();
            let store = OutputStore::open_with_clock(&dir, Mode::Persistent, 1 << 20, Arc::new(move || c.load(Ordering::SeqCst))).unwrap();
            let m = store.publish("t", "a", "boss", b"durable", false).unwrap();
            ttl_id = store.create_reference_for(&m.object_id, "delegator", "alice", Retention::TtlSeconds(3600), &Principal::owner()).unwrap().ref_id;
            pin_id = store.create_reference_for(&m.object_id, "worker", "w1", Retention::Pinned, &Principal::owner()).unwrap().ref_id;
            store.acquire_dependency_hold("wf-9", "s2", &m.object_id).unwrap();
        }
        at(&now, T0 + 2 * 3600_000);
        let c = now.clone();
        let store = OutputStore::open_with_clock(&dir, Mode::Persistent, 1 << 20, Arc::new(move || c.load(Ordering::SeqCst))).unwrap();
        assert!(store.read_by_reference(&ttl_id, &principal("delegator", "alice")).unwrap_err().starts_with("expired"));
        assert_eq!(store.read_by_reference(&pin_id, &principal("worker", "w1")).unwrap().1, b"durable");
        // Hold persists across restart and blocks reclaim even after unpin+expiry.
        store.unpin_reference(&pin_id, &Principal::owner(), Some(60)).unwrap();
        at(&now, T0 + 2 * 3600_000 + 61_000);
        assert_eq!(store.cleanup().unwrap().objects_deleted, 0);
        store.release_dependency_holds_for_workflow("wf-9").unwrap();
        assert_eq!(store.cleanup().unwrap().objects_deleted, 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn quota_pressure_with_only_protected_data_fails_without_evicting() {
        let dir = tmp("ret-quota");
        let (store, _now) = clocked(&dir, 8);
        let m = store.publish("t", "a", "boss", b"12345678", false).unwrap();
        let p = store.create_reference_for(&m.object_id, "worker", "w1", Retention::Pinned, &Principal::owner()).unwrap();
        assert!(store.publish("t2", "a2", "boss", b"x", false).unwrap_err().starts_with("quota_exceeded"));
        assert_eq!(store.cleanup().unwrap().objects_deleted, 0, "pinned data is never evicted to make room");
        assert_eq!(store.read_by_reference(&p.ref_id, &principal("worker", "w1")).unwrap().1, b"12345678");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn new_attempt_creates_new_object_and_old_reference_reads_original() {
        let dir = tmp("ret-attempt");
        let (store, _now) = clocked(&dir, 1 << 20);
        let m1 = store.publish("t", "att1", "boss", b"version-one", false).unwrap();
        let r1 = store.create_reference_for(&m1.object_id, "delegator", "alice", Retention::Pinned, &Principal::owner()).unwrap();
        let m2 = store.publish("t", "att2", "boss", b"version-two", false).unwrap();
        assert_ne!(m1.object_id, m2.object_id);
        assert_eq!(store.read_by_reference(&r1.ref_id, &principal("delegator", "alice")).unwrap().1, b"version-one");
        assert_eq!(store.read_by_object(&m2.object_id, &Principal::owner()).unwrap().1, b"version-two");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_871_database_migrates_without_data_loss() {
        let dir = tmp("ret-migrate");
        let legacy_created = "2023-11-14T22:13:20+00:00";
        let legacy_ms: i64 = 1_699_999_900_000;
        {
            let c = Arc::new(AtomicI64::new(T0));
            let store = OutputStore::open_with_clock(&dir, Mode::Persistent, 1 << 20, Arc::new(move || c.load(Ordering::SeqCst))).unwrap();
            let m = store.publish("t", "a", "boss", b"legacy-bytes", false).unwrap();
            let r = store.create_reference(&m.object_id, "delegator", "alice", "owner").unwrap();
            assert_eq!(r.retention_kind, "ttl_seconds");
            assert_eq!(r.expires_at_ms, Some(T0 + 86_400_000));
            drop(store);
            // Rewrite the DB in the old #871 shape: drop new columns by
            // rebuilding tables, keeping one object + one ref.
            let db = rusqlite::Connection::open(dir.join("outputs/outputs.sqlite3")).unwrap();
            db.execute_batch(&format!(
                "PRAGMA foreign_keys=OFF; CREATE TABLE old_objects(object_id TEXT PRIMARY KEY,task_id TEXT,attempt_id TEXT,delegator TEXT,byte_len INTEGER,truncated INTEGER,sha256 TEXT,created_at TEXT,UNIQUE(task_id,attempt_id));
                 INSERT INTO old_objects SELECT object_id,task_id,attempt_id,delegator,byte_len,truncated,sha256,'{legacy_created}' FROM objects;
                 DROP TABLE objects; ALTER TABLE old_objects RENAME TO objects;
                 CREATE TABLE old_refs(ref_id TEXT PRIMARY KEY,object_id TEXT,scope_kind TEXT,scope_id TEXT,created_by TEXT,created_at TEXT);
                 INSERT INTO old_refs SELECT ref_id,object_id,scope_kind,scope_id,created_by,created_at FROM refs;
                 DROP TABLE refs; ALTER TABLE old_refs RENAME TO refs; DROP TABLE leases; DROP TABLE dependency_holds;"
            )).unwrap();
            let _ = (m, legacy_ms);
        }
        let now = Arc::new(AtomicI64::new(legacy_ms));
        let c = now.clone();
        let store = OutputStore::open_with_clock(&dir, Mode::Persistent, 1 << 20, Arc::new(move || c.load(Ordering::SeqCst))).unwrap();
        let m = store.get_by_task_attempt("t", "a").unwrap().expect("object survives migration");
        assert_eq!(store.read_by_object(&m.object_id, &Principal::owner()).unwrap().1, b"legacy-bytes");
        let refs: Vec<Reference> = {
            let inner = store.inner.lock().unwrap();
            match &*inner {
                Inner::Persistent { db, .. } => {
                    let mut stmt = db.prepare(&format!("{REF_SQL}")).unwrap();
                    let rows = stmt.query_map([], ref_row).unwrap();
                    rows.map(|r| r.unwrap()).collect()
                }
                _ => panic!("persistent expected"),
            }
        };
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].retention_kind, "ttl_seconds");
        assert!(refs[0].expires_at_ms.unwrap() > legacy_ms);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn default_retention_is_86400_from_completion_in_persistent_only() {
        let dir = tmp("ret-default");
        let (store, now) = clocked(&dir, 1 << 20);
        let m = store.publish("t", "a", "boss", b"x", false).unwrap();
        assert_eq!(m.expires_at_ms, Some(T0 + 86_400_000));
        let r = store.create_reference(&m.object_id, "delegator", "alice", "owner").unwrap();
        assert_eq!(r.expires_at_ms, Some(T0 + 86_400_000));
        at(&now, T0 + 86_400_000);
        assert!(store.read_by_reference(&r.ref_id, &principal("delegator", "alice")).unwrap_err().starts_with("expired"));
        // Transient mode never silently persists: no deadline, no files.
        let tdir = tmp("ret-default-transient");
        let tstore = OutputStore::open_with(&tdir, Mode::Transient, 1 << 20).unwrap();
        let tm = tstore.publish("t", "a", "boss", b"x", false).unwrap();
        assert_eq!(tm.expires_at_ms, None);
        let tr = tstore.create_reference(&tm.object_id, "delegator", "alice", "owner").unwrap();
        assert_eq!(tr.retention_kind, "transient");
        assert_eq!(fs::read_dir(&tdir).unwrap().count(), 0);
        let _ = fs::remove_dir_all(dir);
        let _ = fs::remove_dir_all(tdir);
    }

    #[test]
    fn multibyte_reassembly_across_small_pages_and_eof() {
        let dir = tmp("pages");
        let store = OutputStore::open_with(&dir, Mode::Persistent, 1 << 20).unwrap();
        let body = "aé€😀b".repeat(10);
        let m = store.publish_typed("t", "a", "boss", body.as_bytes(), false, "text/plain; charset=utf-8", None).unwrap();
        let r = store.create_reference(&m.object_id, "task", "parent9", "owner").unwrap();
        let who = principal("task", "parent9");
        let (rr, meta) = store.inspect(&r.ref_id, &who).unwrap();
        assert_eq!(meta.content_type, "text/plain; charset=utf-8");
        assert_eq!(rr.ref_id, r.ref_id);
        let mut got = Vec::new(); let mut off = 0u64; let mut pages = 0;
        loop {
            let page = store.read_page(&r.ref_id, &who, off, 3).unwrap();
            got.extend_from_slice(&page.bytes); pages += 1;
            if page.eof { assert_eq!(page.next_offset, None); break; }
            off = page.next_offset.unwrap(); assert!(pages < 1000);
        }
        assert_eq!(got, body.as_bytes());
        let eof = store.read_page(&r.ref_id, &who, m.byte_len, 10).unwrap();
        assert!(eof.bytes.is_empty() && eof.eof && eof.next_offset.is_none());
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn page_ranges_are_strict_and_do_not_load_whole_file() {
        let dir = tmp("ranges");
        let store = OutputStore::open_with(&dir, Mode::Persistent, 1 << 20).unwrap();
        let body = vec![b'x'; 10_000];
        let m = store.publish("t", "a", "boss", &body, false).unwrap();
        let r = store.create_reference(&m.object_id, "delegator", "alice", "owner").unwrap();
        let who = principal("delegator", "alice");
        assert!(store.read_page(&r.ref_id, &who, 0, 0).unwrap_err().starts_with("invalid_request"));
        assert!(store.read_page(&r.ref_id, &who, m.byte_len + 1, 10).unwrap_err().starts_with("invalid_request"));
        let before = store.range_bytes_read();
        let page = store.read_page(&r.ref_id, &who, 100, 16).unwrap();
        assert_eq!(page.bytes.len(), 16);
        assert_eq!(store.range_bytes_read() - before, 16);
        let big = store.read_page(&r.ref_id, &who, 0, usize::MAX).unwrap();
        assert_eq!(big.limit, MAX_PAGE); assert_eq!(big.bytes.len(), 10_000);
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn expiry_and_revocation_deny_next_page_and_newer_attempt_keeps_old_version() {
        let dir = tmp("expiry");
        let store = OutputStore::open_with(&dir, Mode::Persistent, 1 << 20).unwrap();
        let m1 = store.publish("t", "a1", "boss", b"old-version-bytes", false).unwrap();
        let r1 = store.create_reference(&m1.object_id, "task", "reader", "owner").unwrap();
        let who = principal("task", "reader");
        assert_eq!(store.read_page(&r1.ref_id, &who, 0, 3).unwrap().bytes, b"old");
        let m2 = store.publish("t", "a2", "boss", b"NEW-newer-bytes!!", false).unwrap();
        assert_ne!(m1.object_id, m2.object_id);
        let p2 = store.read_page(&r1.ref_id, &who, 3, 100).unwrap();
        assert_eq!(p2.meta.object_id, m1.object_id); assert_eq!(p2.bytes, b"-version-bytes");
        store.set_object_expiry(&m1.object_id, Some("2000-01-01T00:00:00Z")).unwrap();
        assert!(store.read_page(&r1.ref_id, &who, 3, 10).unwrap_err().starts_with("expired"));
        assert!(store.inspect(&r1.ref_id, &who).unwrap_err().starts_with("expired"));
        store.set_object_expiry(&m1.object_id, None).unwrap();
        // clearing expiry does not resurrect a ref whose deadline also cleared? ttl refs cleared too, so readable again; revocation then denies forbidden
        assert!(store.read_page(&r1.ref_id, &who, 0, 3).is_ok());
        store.revoke_reference(&r1.ref_id).unwrap();
        assert!(store.read_page(&r1.ref_id, &who, 3, 10).unwrap_err().starts_with("forbidden"));
        assert!(store.inspect(&r1.ref_id, &principal("task", "other")).is_err());
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn page_response_shape_has_no_path_and_stable_version() {
        let dir = tmp("shape");
        let store = OutputStore::open_with(&dir, Mode::Transient, 1 << 20).unwrap();
        let m = store.publish("t", "a", "boss", "héllo😀".as_bytes(), false).unwrap();
        let r = store.create_reference(&m.object_id, "worker", "w1", "owner").unwrap();
        let page = store.read_page(&r.ref_id, &principal("worker", "w1"), 0, 2).unwrap();
        let v = page.to_json();
        for k in ["objectId","version","byteLen","contentType","truncated","complete","expiresAt","expiresAtMs","sha256","offset","limit","bytesReturned","nextOffset","eof","contentBase64","text"] {
            assert!(v.get(k).is_some(), "missing {k}: {v}");
        }
        assert_eq!(v["version"], json!(m.object_id));
        assert!(!v.to_string().contains(&dir.to_string_lossy().to_string()));
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn restart_reconciliation_revokes_only_orphan_relay_grants() {
        let dir = tmp("orphan-consumer");
        let store = OutputStore::open_with(&dir, Mode::Persistent, 1 << 20).unwrap();
        let m = store.publish("producer", "a", "boss", b"report", false).unwrap();
        let orphan = store.create_consumer_reference(&m.object_id, "orphan").unwrap();
        let queued = store.create_consumer_reference(&m.object_id, "queued").unwrap();
        let transferred = store.create_consumer_reference(&m.object_id, "transferred").unwrap();
        let ambiguous = store.create_consumer_reference(&m.object_id, "ambiguous").unwrap();
        let owner = store.create_reference_for(&m.object_id, "worker", "owner-grant", Retention::TaskLifetime, &Principal::owner()).unwrap();
        store.reconcile_consumer_references(|id| Ok(["queued", "transferred", "ambiguous"].contains(&id))).unwrap();
        let refs = store.references_for_object(&m.object_id).unwrap();
        for (r, revoked) in [(&orphan, true), (&queued, false), (&transferred, false), (&ambiguous, false), (&owner, false)] {
            assert_eq!(refs.iter().find(|v| v.ref_id == r.ref_id).unwrap().revoked, revoked);
        }
        drop(store);
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn consumer_task_lifetime_ref_survives_source_expiry() {
        let dir = tmp("pinned-consumer");
        let (store, now) = clocked(&dir, 1 << 20);
        let m = store.publish("src", "a", "boss", b"report", false).unwrap();
        let src = store.create_reference_for(&m.object_id, "delegator", "alice", Retention::TtlSeconds(60), &Principal::owner()).unwrap();
        let consumer = store.create_reference_for(&m.object_id, "worker", "consumer-task", Retention::TaskLifetime, &Principal::owner()).unwrap();
        assert_ne!(src.ref_id, consumer.ref_id);
        at(&now, T0 + 120_000);
        assert!(store.inspect(&src.ref_id, &principal("delegator", "alice")).unwrap_err().starts_with("expired"));
        assert_eq!(store.read_page(&consumer.ref_id, &principal("worker", "consumer-task"), 0, 100).unwrap().bytes, b"report");
        store.revoke_references_for_scope("worker", "consumer-task").unwrap();
        assert!(store.read_page(&consumer.ref_id, &principal("worker", "consumer-task"), 0, 10).unwrap_err().starts_with("forbidden"));
        let _ = fs::remove_dir_all(dir);
    }
}
