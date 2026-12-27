//! Immutable task-output storage (#871). See rust/relay/README.md
//! "Immutable task outputs" for the schema, permissions and HTTP API.
//!
//! Invariants: content is durable (fsynced, renamed) before metadata commits;
//! a (task, attempt) pair binds to exactly one object ID and bytes; reference
//! IDs are separate from object IDs; neither grants access — every read checks
//! the caller's principal against the reference scope (owner, or exact match).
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
pub const DEFAULT_CONTENT_TYPE: &str = "application/octet-stream";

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
    pub content_type: String,
    pub expires_at: Option<String>,
}
impl ObjectMeta {
    pub fn to_json(&self, ref_id: Option<&str>) -> Value {
        json!({"objectId":self.object_id,"version":self.object_id,"refId":ref_id,"taskId":self.task_id,
          "attemptId":self.attempt_id,"delegator":self.delegator,"byteLen":self.byte_len,
          "truncated":self.truncated,"complete":!self.truncated,"sha256":self.sha256,
          "createdAt":self.created_at,"contentType":self.content_type,"type":self.content_type,
          "expiresAt":self.expires_at})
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
    pub revoked: bool,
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
        // Decoded text only when this exact slice is valid UTF-8; a page may
        // end mid-sequence, so clients must concatenate bytes and decode then.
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
fn check_live(m: &ObjectMeta, r: &Reference) -> Result<(), String> {
    if r.revoked {
        return Err("forbidden: reference revoked".into());
    }
    if let Some(exp) = &m.expires_at {
        let expired = chrono::DateTime::parse_from_rfc3339(exp)
            .map(|t| t <= chrono::Utc::now().fixed_offset())
            .unwrap_or(true);
        if expired {
            return Err("expired: output expired".into());
        }
    }
    Ok(())
}
impl Reference {
    pub fn to_json(&self, m: &ObjectMeta) -> Value {
        let mut v = m.to_json(Some(&self.ref_id));
        v["scopeKind"] = json!(self.scope_kind);
        v["scopeId"] = json!(self.scope_id);
        v["createdBy"] = json!(self.created_by);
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
enum Inner {
    Transient { objects: HashMap<String, MemObject>, refs: HashMap<String, Reference> },
    Persistent { objects_dir: PathBuf, db: Connection },
}

pub struct OutputStore {
    inner: Mutex<Inner>,
    mode: Mode,
    quota: u64,
    range_bytes_read: AtomicU64,
}

fn ensure_column(db: &Connection, table: &str, column: &str, decl: &str) -> Result<(), String> {
    let mut stmt = db
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(|e| e.to_string())?;
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    drop(stmt);
    if !cols.iter().any(|c| c == column) {
        db.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"),
            [],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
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
        content_type: row.get(8)?,
        expires_at: row.get(9)?,
    })
}
const META_SQL: &str = "SELECT object_id,task_id,attempt_id,delegator,byte_len,truncated,sha256,created_at,content_type,expires_at FROM objects";
const REF_SQL: &str =
    "SELECT ref_id,object_id,scope_kind,scope_id,created_by,created_at,revoked FROM refs";

#[allow(dead_code)]
impl OutputStore {
    pub fn open(state_dir: &Path) -> Result<Self, String> {
        Self::open_with(state_dir, policy_from_env(), quota_from_env())
    }
    pub fn open_with(state_dir: &Path, mode: Mode, quota: u64) -> Result<Self, String> {
        if mode == Mode::Transient {
            return Ok(Self {
                inner: Mutex::new(Inner::Transient { objects: HashMap::new(), refs: HashMap::new() }),
                mode,
                quota,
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
            "CREATE TABLE IF NOT EXISTS objects(object_id TEXT PRIMARY KEY,task_id TEXT NOT NULL,attempt_id TEXT NOT NULL,delegator TEXT NOT NULL,byte_len INTEGER NOT NULL,truncated INTEGER NOT NULL DEFAULT 0,sha256 TEXT NOT NULL,created_at TEXT NOT NULL,UNIQUE(task_id,attempt_id));
             CREATE TABLE IF NOT EXISTS refs(ref_id TEXT PRIMARY KEY,object_id TEXT NOT NULL REFERENCES objects(object_id),scope_kind TEXT NOT NULL,scope_id TEXT NOT NULL,created_by TEXT NOT NULL,created_at TEXT NOT NULL,UNIQUE(object_id,scope_kind,scope_id));",
        )
        .map_err(|e| e.to_string())?;
        ensure_column(&db, "objects", "content_type", "TEXT NOT NULL DEFAULT 'application/octet-stream'")?;
        ensure_column(&db, "objects", "expires_at", "TEXT")?;
        ensure_column(&db, "refs", "revoked", "INTEGER NOT NULL DEFAULT 0")?;
        reconcile(&db, &objects_dir)?;
        Ok(Self { inner: Mutex::new(Inner::Persistent { objects_dir, db }), mode, quota, range_bytes_read: AtomicU64::new(0) })
    }
    pub fn is_persistent(&self) -> bool {
        self.mode == Mode::Persistent
    }
    /// Publish `bytes` once for (task, attempt). A retry with identical bytes
    /// returns the existing object; different bytes are a conflict, never an overwrite.
    pub fn publish(&self, task_id: &str, attempt_id: &str, delegator: &str, bytes: &[u8], truncated: bool) -> Result<ObjectMeta, String> {
        self.publish_with(task_id, attempt_id, delegator, bytes, truncated, FailPoint::None)
    }
    pub fn publish_typed(&self, task_id: &str, attempt_id: &str, delegator: &str, bytes: &[u8], truncated: bool, content_type: &str, expires_at: Option<&str>) -> Result<ObjectMeta, String> {
        self.publish_inner(task_id, attempt_id, delegator, bytes, truncated, FailPoint::None, content_type, expires_at)
    }
    pub fn publish_with(&self, task_id: &str, attempt_id: &str, delegator: &str, bytes: &[u8], truncated: bool, fail: FailPoint) -> Result<ObjectMeta, String> {
        self.publish_inner(task_id, attempt_id, delegator, bytes, truncated, fail, DEFAULT_CONTENT_TYPE, None)
    }
    fn publish_inner(&self, task_id: &str, attempt_id: &str, delegator: &str, bytes: &[u8], truncated: bool, fail: FailPoint, content_type: &str, expires_at: Option<&str>) -> Result<ObjectMeta, String> {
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
        let meta = ObjectMeta {
            object_id: uuid::Uuid::new_v4().to_string(),
            task_id: task_id.into(),
            attempt_id: attempt_id.into(),
            delegator: delegator.into(),
            byte_len: bytes.len() as u64,
            truncated,
            sha256: sha(bytes),
            created_at: now(),
            content_type: if content_type.is_empty() {
                DEFAULT_CONTENT_TYPE.into()
            } else {
                content_type.into()
            },
            expires_at: expires_at.map(str::to_owned),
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
    pub fn create_reference(&self, object_id: &str, scope_kind: &str, scope_id: &str, created_by: &str) -> Result<Reference, String> {
        valid(scope_kind, scope_id)?;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *inner {
            Inner::Transient { objects, refs } => {
                if !objects.contains_key(object_id) {
                    return Err("not_found: object".into());
                }
                if let Some(r) = refs.values().find(|r| r.object_id == object_id && r.scope_kind == scope_kind && r.scope_id == scope_id) {
                    return Ok(r.clone());
                }
                let r = Reference { ref_id: uuid::Uuid::new_v4().to_string(), object_id: object_id.into(), scope_kind: scope_kind.into(), scope_id: scope_id.into(), created_by: created_by.into(), created_at: now(), revoked: false };
                refs.insert(r.ref_id.clone(), r.clone());
                Ok(r)
            }
            Inner::Persistent { db, .. } => {
                if get_meta(db, object_id)?.is_none() {
                    return Err("not_found: object".into());
                }
                let existing: Option<Reference> = db
                    .query_row(&format!("{REF_SQL} WHERE object_id=?1 AND scope_kind=?2 AND scope_id=?3"), params![object_id, scope_kind, scope_id], ref_row)
                    .optional()
                    .map_err(|e| e.to_string())?;
                if let Some(r) = existing {
                    return Ok(r);
                }
                let r = Reference { ref_id: uuid::Uuid::new_v4().to_string(), object_id: object_id.into(), scope_kind: scope_kind.into(), scope_id: scope_id.into(), created_by: created_by.into(), created_at: now(), revoked: false };
                db.execute("INSERT INTO refs(ref_id,object_id,scope_kind,scope_id,created_by,created_at,revoked) VALUES(?1,?2,?3,?4,?5,?6,0)", params![r.ref_id, r.object_id, r.scope_kind, r.scope_id, r.created_by, r.created_at])
                    .map_err(|e| e.to_string())?;
                Ok(r)
            }
        }
    }
    pub fn resolve(&self, ref_id: &str, principal: &Principal) -> Result<(Reference, ObjectMeta), String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let r = get_ref(&inner, ref_id)?.ok_or("not_found: reference")?;
        if !principal.allows_ref(&r.scope_kind, &r.scope_id) {
            return Err("forbidden: reference scope".into());
        }
        let m = get_meta_inner(&inner, &r.object_id)?.ok_or("not_found: object")?;
        check_live(&m, &r)?;
        Ok((r, m))
    }
    /// Inspect metadata on demand. Checks scope, revocation and expiry.
    pub fn inspect(
        &self,
        ref_id: &str,
        principal: &Principal,
    ) -> Result<(Reference, ObjectMeta), String> {
        self.resolve(ref_id, principal)
    }
    /// Revoke a reference immediately; the next inspect/page is denied.
    pub fn revoke_reference(&self, ref_id: &str) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *inner {
            Inner::Transient { refs, .. } => {
                let r = refs.get_mut(ref_id).ok_or("not_found: reference")?;
                r.revoked = true;
            }
            Inner::Persistent { db, .. } => {
                if db
                    .execute("UPDATE refs SET revoked=1 WHERE ref_id=?1", params![ref_id])
                    .map_err(|e| e.to_string())?
                    == 0
                {
                    return Err("not_found: reference".into());
                }
            }
        }
        Ok(())
    }
    /// Set/clear object expiry (minimal #872 placeholder; #874 will merge
    /// lifecycle columns). Checked on every inspect/read/page, fail-closed.
    pub fn set_object_expiry(
        &self,
        object_id: &str,
        expires_at: Option<&str>,
    ) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *inner {
            Inner::Transient { objects, .. } => {
                let o = objects.get_mut(object_id).ok_or("not_found: object")?;
                o.meta.expires_at = expires_at.map(str::to_owned);
            }
            Inner::Persistent { db, .. } => {
                if db
                    .execute(
                        "UPDATE objects SET expires_at=?2 WHERE object_id=?1",
                        params![object_id, expires_at],
                    )
                    .map_err(|e| e.to_string())?
                    == 0
                {
                    return Err("not_found: object".into());
                }
            }
        }
        Ok(())
    }
    pub fn read_by_reference(&self, ref_id: &str, principal: &Principal) -> Result<(ObjectMeta, Vec<u8>), String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let r = get_ref(&inner, ref_id)?.ok_or("not_found: reference")?;
        if !principal.allows_ref(&r.scope_kind, &r.scope_id) {
            return Err("forbidden: reference scope".into());
        }
        let m = get_meta_inner(&inner, &r.object_id)?.ok_or("not_found: object")?;
        check_live(&m, &r)?;
        Ok((m.clone(), read_object_bytes(&inner, &m)?))
    }
    /// Bounded page read for #873. `max_len` is clamped to MAX_PAGE.
    /// Legacy helper: offset past EOF clamps to an empty tail.
    pub fn read_range(&self, ref_id: &str, principal: &Principal, offset: u64, max_len: usize) -> Result<(ObjectMeta, Vec<u8>), String> {
        let page = self.read_page_clamped(ref_id, principal, offset, max_len)?;
        Ok((page.meta, page.bytes))
    }
    fn read_page_clamped(
        &self,
        ref_id: &str,
        principal: &Principal,
        offset: u64,
        max_len: usize,
    ) -> Result<Page, String> {
        let (r, m) = self.resolve(ref_id, principal)?;
        let start = offset.min(m.byte_len);
        let eff = max_len.min(MAX_PAGE);
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = read_slice(&inner, &m, start, eff)?;
        self.range_bytes_read
            .fetch_add(bytes.len() as u64, Ordering::SeqCst);
        Ok(make_page(r, m, start, eff, bytes))
    }
    /// Strict bounded page: zero limit and offset > byteLen are
    /// `invalid_request`; offset == byteLen is an empty EOF page.
    /// Every call re-checks scope, revocation and expiry, and reads only
    /// the requested slice (seek + bounded read, never a full load).
    pub fn read_page(
        &self,
        ref_id: &str,
        principal: &Principal,
        offset: u64,
        limit: usize,
    ) -> Result<Page, String> {
        if limit == 0 {
            return Err("invalid_request: limit must be positive".into());
        }
        let (r, m) = self.resolve(ref_id, principal)?;
        if offset > m.byte_len {
            return Err("invalid_request: offset out of bounds".into());
        }
        let eff = limit.min(MAX_PAGE);
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = read_slice(&inner, &m, offset, eff)?;
        self.range_bytes_read
            .fetch_add(bytes.len() as u64, Ordering::SeqCst);
        Ok(make_page(r, m, offset, eff, bytes))
    }
    /// Total bytes read by paged reads (test instrumentation proving a
    /// small page does not load the whole object).
    pub fn range_bytes_read(&self) -> u64 {
        self.range_bytes_read.load(Ordering::SeqCst)
    }
    pub fn read_by_object(&self, object_id: &str, principal: &Principal) -> Result<(ObjectMeta, Vec<u8>), String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let m = get_meta_inner(&inner, object_id)?.ok_or("not_found: object")?;
        if let Some(exp) = &m.expires_at {
            let dead = chrono::DateTime::parse_from_rfc3339(exp)
                .map(|t| t <= chrono::Utc::now().fixed_offset())
                .unwrap_or(true);
            if dead {
                return Err("expired: output expired".into());
            }
        }
        if !principal.allows_object(&m) {
            return Err("forbidden: object access".into());
        }
        Ok((m.clone(), read_object_bytes(&inner, &m)?))
    }
    pub(crate) fn counts(&self) -> (usize, usize) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &*inner {
            Inner::Transient { objects, refs } => (objects.len(), refs.len()),
            Inner::Persistent { db, .. } => {
                let o: i64 = db.query_row("SELECT count(*) FROM objects", [], |r| r.get(0)).unwrap_or(0);
                let r: i64 = db.query_row("SELECT count(*) FROM refs", [], |r| r.get(0)).unwrap_or(0);
                (o as usize, r as usize)
            }
        }
    }
}

fn ref_row(row: &rusqlite::Row) -> rusqlite::Result<Reference> {
    Ok(Reference { ref_id: row.get(0)?, object_id: row.get(1)?, scope_kind: row.get(2)?, scope_id: row.get(3)?, created_by: row.get(4)?, created_at: row.get(5)?, revoked: row.get::<_, i64>(6)? != 0 })
}
fn make_page(r: Reference, m: ObjectMeta, offset: u64, limit: usize, bytes: Vec<u8>) -> Page {
    let next = offset.saturating_add(bytes.len() as u64);
    let eof = next >= m.byte_len;
    Page {
        reference: r,
        meta: m,
        offset,
        limit,
        bytes,
        next_offset: if eof { None } else { Some(next) },
        eof,
    }
}
/// Seek + bounded read of only `limit` bytes; never reads the whole object.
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
            let mut buf = Vec::with_capacity(limit.min(m.byte_len.saturating_sub(offset) as usize));
            (&mut f)
                .take(limit as u64)
                .read_to_end(&mut buf)
                .map_err(|e| e.to_string())?;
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
        "INSERT INTO objects(object_id,task_id,attempt_id,delegator,byte_len,truncated,sha256,created_at,content_type,expires_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![m.object_id, m.task_id, m.attempt_id, m.delegator, m.byte_len as i64, m.truncated as i64, m.sha256, m.created_at, m.content_type, m.expires_at],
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
            db.execute("DELETE FROM objects WHERE object_id=?1", params![id]).map_err(|e| e.to_string())?;
        }
    }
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
    #[test]
    fn multibyte_reassembly_across_small_pages_and_eof() {
        let dir = tmp("pages");
        let store = OutputStore::open_with(&dir, Mode::Persistent, 1 << 20).unwrap();
        let body = "aé€😀b".repeat(10);
        let m = store
            .publish_typed(
                "t",
                "a",
                "boss",
                body.as_bytes(),
                false,
                "text/plain; charset=utf-8",
                None,
            )
            .unwrap();
        let r = store
            .create_reference(&m.object_id, "task", "parent9", "owner")
            .unwrap();
        let who = principal("task", "parent9");
        let (rr, meta) = store.inspect(&r.ref_id, &who).unwrap();
        assert_eq!(meta.object_id, m.object_id);
        assert_eq!(meta.content_type, "text/plain; charset=utf-8");
        assert_eq!(rr.ref_id, r.ref_id);
        let mut got = Vec::new();
        let mut off = 0u64;
        let mut pages = 0;
        loop {
            let page = store.read_page(&r.ref_id, &who, off, 3).unwrap();
            assert_eq!(page.meta.object_id, m.object_id);
            assert_eq!(page.offset, off);
            got.extend_from_slice(&page.bytes);
            pages += 1;
            if page.eof {
                assert_eq!(page.next_offset, None);
                break;
            }
            off = page.next_offset.unwrap();
            assert!(pages < 1000);
        }
        assert_eq!(
            got,
            body.as_bytes(),
            "bytes reassemble exactly, no missing/repeated"
        );
        // offset == byteLen: empty EOF page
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
        let r = store
            .create_reference(&m.object_id, "delegator", "alice", "owner")
            .unwrap();
        let who = principal("delegator", "alice");
        assert!(store
            .read_page(&r.ref_id, &who, 0, 0)
            .unwrap_err()
            .starts_with("invalid_request"));
        assert!(store
            .read_page(&r.ref_id, &who, m.byte_len + 1, 10)
            .unwrap_err()
            .starts_with("invalid_request"));
        let before = store.range_bytes_read();
        let page = store.read_page(&r.ref_id, &who, 100, 16).unwrap();
        assert_eq!(page.bytes.len(), 16);
        assert_eq!(
            store.range_bytes_read() - before,
            16,
            "only the slice was read"
        );
        // limit clamped to cap and reported effective
        let big = store.read_page(&r.ref_id, &who, 0, usize::MAX).unwrap();
        assert_eq!(big.limit, MAX_PAGE);
        assert_eq!(big.bytes.len(), 10_000);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn expiry_and_revocation_deny_next_page_and_newer_attempt_keeps_old_version() {
        let dir = tmp("expiry");
        let store = OutputStore::open_with(&dir, Mode::Persistent, 1 << 20).unwrap();
        let m1 = store
            .publish("t", "a1", "boss", b"old-version-bytes", false)
            .unwrap();
        let r1 = store
            .create_reference(&m1.object_id, "task", "reader", "owner")
            .unwrap();
        let who = principal("task", "reader");
        let p1 = store.read_page(&r1.ref_id, &who, 0, 3).unwrap();
        assert_eq!(p1.bytes, b"old");
        // concurrent newer attempt does not mutate the old reference
        let m2 = store
            .publish("t", "a2", "boss", b"NEW-newer-bytes!!", false)
            .unwrap();
        assert_ne!(m1.object_id, m2.object_id);
        let p2 = store.read_page(&r1.ref_id, &who, 3, 100).unwrap();
        assert_eq!(p2.meta.object_id, m1.object_id);
        assert_eq!(p2.bytes, b"-version-bytes");
        // expiry mid-read denies next page
        store
            .set_object_expiry(&m1.object_id, Some("2000-01-01T00:00:00Z"))
            .unwrap();
        assert!(store
            .read_page(&r1.ref_id, &who, 3, 10)
            .unwrap_err()
            .starts_with("expired"));
        assert!(store
            .inspect(&r1.ref_id, &who)
            .unwrap_err()
            .starts_with("expired"));
        store.set_object_expiry(&m1.object_id, None).unwrap();
        // revocation mid-read denies next page
        assert!(store.read_page(&r1.ref_id, &who, 0, 3).is_ok());
        store.revoke_reference(&r1.ref_id).unwrap();
        assert!(store
            .read_page(&r1.ref_id, &who, 3, 10)
            .unwrap_err()
            .starts_with("forbidden"));
        // unrelated task denied throughout
        assert!(store
            .inspect(&r1.ref_id, &principal("task", "other"))
            .is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn page_response_shape_has_no_path_and_stable_version() {
        let dir = tmp("shape");
        let store = OutputStore::open_with(&dir, Mode::Transient, 1 << 20).unwrap();
        let m = store
            .publish("t", "a", "boss", "héllo😀".as_bytes(), false)
            .unwrap();
        let r = store
            .create_reference(&m.object_id, "worker", "w1", "owner")
            .unwrap();
        let page = store
            .read_page(&r.ref_id, &principal("worker", "w1"), 0, 2)
            .unwrap();
        let v = page.to_json();
        for k in [
            "objectId",
            "version",
            "byteLen",
            "contentType",
            "truncated",
            "expiresAt",
            "offset",
            "limit",
            "bytesReturned",
            "nextOffset",
            "eof",
            "contentBase64",
        ] {
            assert!(v.get(k).is_some(), "missing {k}: {v}");
        }
        assert_eq!(v["version"], json!(m.object_id));
        assert_eq!(v["eof"], json!(false));
        assert!(
            !v.to_string().contains(&dir.to_string_lossy().to_string()),
            "no raw path leaked"
        );
        let _ = fs::remove_dir_all(dir);
    }
}
