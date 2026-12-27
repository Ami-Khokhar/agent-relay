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
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Mutex,
};

pub const POLICY_ENV: &str = "AGENT_RELAY_OUTPUT_STORE";
pub const QUOTA_ENV: &str = "AGENT_RELAY_OUTPUT_STORE_MAX_BYTES";
pub const DEFAULT_QUOTA: u64 = 64 * 1024 * 1024;
pub const KINDS: [&str; 4] = ["owner", "delegator", "task", "worker"];
pub const MAX_PAGE: usize = 1024 * 1024;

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
}
impl ObjectMeta {
    pub fn to_json(&self, ref_id: Option<&str>) -> Value {
        json!({"objectId":self.object_id,"refId":ref_id,"taskId":self.task_id,
          "attemptId":self.attempt_id,"delegator":self.delegator,"byteLen":self.byte_len,
          "truncated":self.truncated,"sha256":self.sha256,"createdAt":self.created_at})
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
    })
}
const META_SQL: &str = "SELECT object_id,task_id,attempt_id,delegator,byte_len,truncated,sha256,created_at FROM objects";
const REF_SQL: &str = "SELECT ref_id,object_id,scope_kind,scope_id,created_by,created_at FROM refs";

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
        reconcile(&db, &objects_dir)?;
        Ok(Self { inner: Mutex::new(Inner::Persistent { objects_dir, db }), mode, quota })
    }
    pub fn is_persistent(&self) -> bool {
        self.mode == Mode::Persistent
    }
    /// Publish `bytes` once for (task, attempt). A retry with identical bytes
    /// returns the existing object; different bytes are a conflict, never an overwrite.
    pub fn publish(&self, task_id: &str, attempt_id: &str, delegator: &str, bytes: &[u8], truncated: bool) -> Result<ObjectMeta, String> {
        self.publish_with(task_id, attempt_id, delegator, bytes, truncated, FailPoint::None)
    }
    pub fn publish_with(&self, task_id: &str, attempt_id: &str, delegator: &str, bytes: &[u8], truncated: bool, fail: FailPoint) -> Result<ObjectMeta, String> {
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
                let r = Reference { ref_id: uuid::Uuid::new_v4().to_string(), object_id: object_id.into(), scope_kind: scope_kind.into(), scope_id: scope_id.into(), created_by: created_by.into(), created_at: now() };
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
                let r = Reference { ref_id: uuid::Uuid::new_v4().to_string(), object_id: object_id.into(), scope_kind: scope_kind.into(), scope_id: scope_id.into(), created_by: created_by.into(), created_at: now() };
                db.execute("INSERT INTO refs VALUES(?1,?2,?3,?4,?5,?6)", params![r.ref_id, r.object_id, r.scope_kind, r.scope_id, r.created_by, r.created_at])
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
        Ok((r, m))
    }
    pub fn read_by_reference(&self, ref_id: &str, principal: &Principal) -> Result<(ObjectMeta, Vec<u8>), String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let r = get_ref(&inner, ref_id)?.ok_or("not_found: reference")?;
        if !principal.allows_ref(&r.scope_kind, &r.scope_id) {
            return Err("forbidden: reference scope".into());
        }
        let m = get_meta_inner(&inner, &r.object_id)?.ok_or("not_found: object")?;
        Ok((m.clone(), read_object_bytes(&inner, &m)?))
    }
    /// Bounded page read for #873. `max_len` is clamped to MAX_PAGE.
    pub fn read_range(&self, ref_id: &str, principal: &Principal, offset: u64, max_len: usize) -> Result<(ObjectMeta, Vec<u8>), String> {
        let (m, bytes) = self.read_by_reference(ref_id, principal)?;
        let start = (offset.min(m.byte_len)) as usize;
        let end = start.saturating_add(max_len.min(MAX_PAGE)).min(bytes.len());
        Ok((m, bytes[start..end].to_vec()))
    }
    pub fn read_by_object(&self, object_id: &str, principal: &Principal) -> Result<(ObjectMeta, Vec<u8>), String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let m = get_meta_inner(&inner, object_id)?.ok_or("not_found: object")?;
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
    Ok(Reference { ref_id: row.get(0)?, object_id: row.get(1)?, scope_kind: row.get(2)?, scope_id: row.get(3)?, created_by: row.get(4)?, created_at: row.get(5)? })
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
        "INSERT INTO objects VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![m.object_id, m.task_id, m.attempt_id, m.delegator, m.byte_len as i64, m.truncated as i64, m.sha256, m.created_at],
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
}
