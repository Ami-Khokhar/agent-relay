//! Point-in-time snapshot of application data for incompatible upgrades.
//!
//! A snapshot is taken when the candidate does not both read and write the
//! current data schema (`release_schema::requires_snapshot`), after quiescence
//! and before the executable or schema is touched. SQLite databases are copied
//! with the backup API and integrity-checked; affected configuration and user
//! artifacts are copied with their modes. Updater-owned state (the intake
//! queue, notices, consent, device id, locks, and the `update/` journal
//! itself) is excluded so a rollback never resurrects or drops queued work.
#![allow(dead_code)]
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(crate) const SNAPSHOT_SCHEMA: &str = "agent-relay.release-snapshot/v1";
const MANIFEST_NAME: &str = "manifest.json";
const SPACE_SLACK_BYTES: u64 = 16 * 1024 * 1024;
const DB_NAMES: [&str; 2] = ["executions.sqlite3", "teams.sqlite3"];
const EXCLUDED_PREFIXES: [&str; 5] = [
    "intake-queue.sqlite3",
    "release-notices.sqlite3",
    "release-notices",
    "consent",
    "mcp/",
];

fn valid_transaction(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.~-".contains(&b))
}

pub(crate) fn snapshot_dir(state: &Path, transaction_id: &str) -> PathBuf {
    state
        .join("update")
        .join(transaction_id)
        .join("snapshot")
}

fn excluded(name: &str) -> bool {
    name == "device-id"
        || name == "update"
        || name.ends_with(".lock")
        || name.ends_with(".lock-journal")
        || EXCLUDED_PREFIXES.iter().any(|p| name.starts_with(p))
}

fn sha256_file(path: &Path) -> Result<(String, u64, u32), String> {
    let mut file = fs::File::open(path).map_err(|_| format!("cannot read {}", path.display()))?;
    let meta = file.metadata().map_err(|_| "cannot inspect snapshot source".to_string())?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    use std::io::Read;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    let mut size = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|_| "cannot read snapshot source".to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok((
        format!("{:x}", hasher.finalize()),
        size,
        meta.mode() & 0o777,
    ))
}

/// Free bytes on the filesystem holding `path`, via `statvfs`.
pub(crate) fn free_space(path: &Path) -> Result<u64, String> {
    let cpath = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| "state path contains a NUL byte".to_string())?;
    let mut stat = unsafe { std::mem::zeroed::<libc::statvfs>() };
    if unsafe { libc::statvfs(cpath.as_ptr(), &mut stat) } != 0 {
        return Err("cannot determine free disk space for snapshot; refusing activation".into());
    }
    Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

struct Planned {
    entry_path: String,
    kind: &'static str,
    source: PathBuf,
}

fn plan(journal: &Path, data: &Path, agents_json: Option<&Path>, prior_executable: Option<&Path>) -> Result<Vec<Planned>, String> {
    if !data.join(DB_NAMES[0]).exists() {
        return Err(format!("{} not found in {}; refusing activation without a database backup", DB_NAMES[0], data.display()));
    }
    let mut planned = Vec::new();
    for name in DB_NAMES {
        let source = data.join(name);
        if source.exists() {
            planned.push(Planned { entry_path: name.into(), kind: "sqlite", source });
        }
    }
    if let Some(agents) = agents_json {
        if agents.exists() {
            planned.push(Planned { entry_path: "agents.json".into(), kind: "config", source: agents.to_path_buf() });
        }
    }
    let schema_path = data.join("app-schema.json");
    if schema_path.exists() {
        planned.push(Planned { entry_path: "app-schema.json".into(), kind: "config", source: schema_path });
    }
    // The daemon keeps artifacts in its XDG state root, beside the updater's files.
    let artifacts = journal.join("artifacts");
    if artifacts.exists() {
        collect_artifacts(&artifacts, &artifacts, &mut planned)?;
    }
    if let Some(prior) = prior_executable {
        if prior.exists() {
            planned.push(Planned { entry_path: "prior-executable".into(), kind: "prior-executable", source: prior.to_path_buf() });
        }
    }
    planned.sort_by(|a, b| a.entry_path.cmp(&b.entry_path));
    Ok(planned)
}

fn collect_artifacts(root: &Path, dir: &Path, planned: &mut Vec<Planned>) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|_| "cannot read artifacts directory".to_string())? {
        let entry = entry.map_err(|_| "cannot read artifacts directory".to_string())?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|_| "cannot inspect artifact".to_string())?;
        if meta.file_type().is_symlink() {
            return Err(format!("artifact {} is a symlink; refusing snapshot", path.display()));
        }
        let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
        if excluded(&rel) {
            continue;
        }
        if meta.is_dir() {
            collect_artifacts(root, &path, planned)?;
        } else if meta.is_file() {
            planned.push(Planned { entry_path: format!("artifacts/{rel}"), kind: "artifact", source: path });
        } else {
            return Err(format!("artifact {} is not a regular file or directory", path.display()));
        }
    }
    Ok(())
}

fn backup_sqlite(source: &Path, dest: &Path) -> Result<(), String> {
    let src = rusqlite::Connection::open_with_flags(
        source,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|_| format!("cannot open {} for snapshot backup", source.display()))?;
    let mut dst = rusqlite::Connection::open(dest)
        .map_err(|_| "cannot create snapshot database".to_string())?;
    {
        let backup = rusqlite::backup::Backup::new(&src, &mut dst)
            .map_err(|_| "cannot start snapshot backup".to_string())?;
        backup
            .run_to_completion(10, Duration::from_millis(5), None)
            .map_err(|_| "snapshot backup did not complete; refusing activation".to_string())?;
    }
    integrity_ok(&dst)?;
    fs::set_permissions(dest, fs::Permissions::from_mode(0o600))
        .map_err(|_| "cannot secure snapshot database".to_string())?;
    Ok(())
}

fn integrity_ok(conn: &rusqlite::Connection) -> Result<(), String> {
    let result: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(|_| "snapshot integrity check failed".to_string())?;
    if result != "ok" {
        return Err("snapshot integrity check failed; refusing activation".into());
    }
    Ok(())
}

/// Create the snapshot for a transaction, or report `skipped` when the
/// candidate both reads and writes the current schema. Refuses before writing
/// anything when free disk space cannot cover the snapshot.
pub(crate) fn create_snapshot(
    state: &Path,
    transaction_id: &str,
    revision: &str,
    identity_digest: &str,
    candidate_data_schema: u32,
    candidate_reads: &[u32],
    agents_json: Option<&Path>,
    prior_executable: Option<&Path>,
) -> Result<Value, String> {
    create_snapshot_at(state, state, transaction_id, revision, identity_digest, candidate_data_schema, candidate_reads, agents_json, prior_executable)
}

pub(crate) fn create_snapshot_at(
    journal: &Path,
    data: &Path,
    transaction_id: &str,
    revision: &str,
    identity_digest: &str,
    candidate_data_schema: u32,
    candidate_reads: &[u32],
    agents_json: Option<&Path>,
    prior_executable: Option<&Path>,
) -> Result<Value, String> {
    create_snapshot_with_space(journal, data, transaction_id, revision, identity_digest, candidate_data_schema, candidate_reads, agents_json, prior_executable, |p| free_space(p))
}

pub(crate) fn create_snapshot_with_space<F: Fn(&Path) -> Result<u64, String>>(
    state: &Path,
    data: &Path,
    transaction_id: &str,
    revision: &str,
    identity_digest: &str,
    candidate_data_schema: u32,
    candidate_reads: &[u32],
    agents_json: Option<&Path>,
    prior_executable: Option<&Path>,
    space: F,
) -> Result<Value, String> {
    if !valid_transaction(transaction_id) {
        return Err("invalid transaction ID for snapshot".into());
    }
    if revision.len() != 40 || !revision.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err("invalid revision for snapshot".into());
    }
    let current = crate::release_schema::CURRENT_DATA_SCHEMA;
    if !crate::release_schema::requires_snapshot(candidate_data_schema, candidate_reads, current) {
        return Ok(json!({"skipped": true, "reason": "backward_compatible", "dataSchema": current, "candidateDataSchema": candidate_data_schema}));
    }
    let dir = snapshot_dir(state, transaction_id);
    let manifest_path = dir.join(MANIFEST_NAME);
    // Nothing has changed yet, and the relay may have written since an earlier attempt.
    remove_snapshot(state, transaction_id)?;
    let planned = plan(state, data, agents_json, prior_executable)?;
    let mut required: u64 = 0;
    for item in &planned {
        let meta = fs::metadata(&item.source).map_err(|_| "cannot inspect snapshot source".to_string())?;
        required = required.saturating_add(meta.len());
    }
    let needed = required.saturating_mul(11) / 10 + SPACE_SLACK_BYTES;
    let free = space(state)?;
    if free < needed {
        return Err(format!(
            "insufficient_space_for_snapshot: need {needed} free bytes, have {free}; refusing activation"
        ));
    }
    let parent = state.join("update").join(transaction_id);
    fs::create_dir_all(&dir).map_err(|_| "cannot create snapshot directory".to_string())?;
    for p in [&parent, &dir] {
        fs::set_permissions(p, fs::Permissions::from_mode(0o700)).map_err(|_| "cannot secure snapshot directory".to_string())?;
    }
    crate::release_checkout::private_dir(&parent)?;
    let dir = crate::release_checkout::private_dir(&dir)?;
    let mut entries = Vec::new();
    let mut dirs = BTreeSet::from([state.join("update"), parent]);
    for item in &planned {
        let dest = dir.join(&item.entry_path);
        if let Some(parent) = dest.parent() {
            if parent != dir {
                fs::create_dir_all(parent).map_err(|_| "cannot create snapshot subdirectory".to_string())?;
                fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(|_| "cannot secure snapshot subdirectory".to_string())?;
                crate::release_checkout::private_dir(parent)?;
            }
        }
        if item.kind == "sqlite" {
            backup_sqlite(&item.source, &dest)?;
        } else {
            fs::copy(&item.source, &dest).map_err(|_| "cannot copy snapshot file".to_string())?;
            let mode = fs::metadata(&item.source).map_err(|_| "cannot inspect snapshot source".to_string())?.mode() & 0o7777;
            fs::set_permissions(&dest, fs::Permissions::from_mode(mode & 0o777))
                .map_err(|_| "cannot preserve snapshot file permissions".to_string())?;
        }
        sync(&dest)?;
        dirs.extend(dest.ancestors().skip(1).take_while(|d| d.starts_with(&dir)).map(PathBuf::from));
        let (sha256, size, mode) = sha256_file(&dest)?;
        entries.push(json!({"path": item.entry_path, "kind": item.kind, "sha256": sha256, "size": size, "mode": mode}));
    }
    for dir in &dirs { sync(dir)?; }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| "invalid clock".to_string())?.as_secs_f64();
    let manifest = json!({
        "schema": SNAPSHOT_SCHEMA,
        "transactionId": transaction_id,
        "revision": revision,
        "identityDigest": identity_digest,
        "dataSchema": current,
        "candidateDataSchema": candidate_data_schema,
        "createdAt": now,
        "entries": entries,
    });
    crate::release_consent::atomic_write(&manifest_path, manifest.to_string().as_bytes())?;
    Ok(manifest)
}

/// Verify a snapshot manifest and every entry's digest, size, and mode.
/// SQLite entries must also pass `integrity_check`.
pub(crate) fn verify_snapshot(state: &Path, transaction_id: &str) -> Result<Value, String> {
    if !valid_transaction(transaction_id) {
        return Err("invalid transaction ID for snapshot".into());
    }
    let dir = snapshot_dir(state, transaction_id);
    let bytes = crate::release_status::read(&dir.join(MANIFEST_NAME), 16 * 1024 * 1024)?
        .ok_or("snapshot manifest is missing; refusing restore")?;
    let manifest: Value = serde_json::from_slice(&bytes).map_err(|_| "snapshot manifest is not valid JSON".to_string())?;
    if manifest["schema"] != SNAPSHOT_SCHEMA || manifest["transactionId"] != transaction_id {
        return Err("snapshot manifest belongs to another transaction".into());
    }
    let entries = manifest["entries"].as_array().ok_or("snapshot manifest has no entries")?;
    if entries.is_empty() {
        return Err("snapshot manifest has no entries".into());
    }
    for entry in entries {
        let rel = entry["path"].as_str().ok_or("snapshot entry has no path")?;
        if rel.starts_with('/') || rel.contains("..") {
            return Err("snapshot entry path is unsafe".into());
        }
        let path = dir.join(rel);
        let (sha256, size, mode) = sha256_file(&path)?;
        if sha256 != entry["sha256"].as_str().unwrap_or("") || size != entry["size"].as_u64().unwrap_or(u64::MAX) {
            return Err(format!("snapshot entry {rel} digest mismatch; refusing restore"));
        }
        if entry["mode"].as_u64().is_some_and(|m| m != mode as u64) {
            return Err(format!("snapshot entry {rel} mode mismatch; refusing restore"));
        }
        if entry["kind"] == "sqlite" {
            let conn = rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|_| "snapshot database does not open".to_string())?;
            integrity_ok(&conn)?;
        }
    }
    Ok(manifest)
}

/// Restore verified snapshot data files into `state`. The prior executable
/// is restored by the existing package swap, not here; its snapshot copy is
/// verified above but left in place. Excluded updater state is untouched.
pub(crate) fn restore_snapshot(state: &Path, transaction_id: &str, agents_json: Option<&Path>) -> Result<Value, String> {
    restore_snapshot_at(state, state, transaction_id, agents_json)
}

fn sync(path: &Path) -> Result<(), String> {
    fs::File::open(path).and_then(|f| f.sync_all()).map_err(|_| format!("cannot flush {} to disk", path.display()))
}

/// Delete a transaction's snapshot, which holds a copy of every database.
pub(crate) fn remove_snapshot(journal: &Path, transaction_id: &str) -> Result<(), String> {
    if !valid_transaction(transaction_id) {
        return Err("invalid transaction ID for snapshot".into());
    }
    match fs::remove_dir_all(journal.join("update").join(transaction_id)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err("cannot delete the update's snapshot".into()),
        _ => Ok(()),
    }
}

/// Restore verified snapshot data into the live runtime root. No process may
/// have the databases open. Snapshot manifests stay under the updater journal;
/// `intake-queue.sqlite3*` is never copied back.
pub(crate) fn restore_snapshot_at(journal: &Path, data: &Path, transaction_id: &str, agents_json: Option<&Path>) -> Result<Value, String> {
    let manifest = verify_snapshot(journal, transaction_id)?;
    let dir = snapshot_dir(journal, transaction_id);
    // The swap that follows ends any retry, so everything must be on disk by then.
    let mut dirs = BTreeSet::from([data.to_path_buf()]);
    for name in DB_NAMES {
        // A killed build's logs would be replayed onto the restored file, and a
        // database the snapshot lacks was created by the candidate.
        let saved = manifest["entries"].as_array().unwrap().iter().any(|e| e["path"] == name);
        for suffix in ["-journal", "-wal", "-shm", ""] {
            if saved && suffix.is_empty() { continue; }
            match fs::remove_file(data.join(format!("{name}{suffix}"))) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("cannot remove {name}{suffix}; refusing restore")),
                _ => {}
            }
        }
    }
    for entry in manifest["entries"].as_array().unwrap() {
        let rel = entry["path"].as_str().unwrap();
        let kind = entry["kind"].as_str().unwrap_or("");
        if kind == "prior-executable" {
            continue;
        }
        if rel.starts_with("intake-queue.sqlite3") {
            continue;
        }
        let dest = if rel == "agents.json" {
            match agents_json {
                Some(p) => p.to_path_buf(),
                None => continue,
            }
        } else if rel.starts_with("artifacts/") {
            journal.join(rel)
        } else {
            data.join(rel)
        };
        let parent = dest.parent().ok_or("invalid restore path")?;
        fs::create_dir_all(parent).map_err(|_| "cannot create restore directory".to_string())?;
        let tmp = dest.with_extension("restore-tmp");
        let _ = fs::remove_file(&tmp); // an interrupted restore may have left it read-only
        fs::copy(dir.join(rel), &tmp).map_err(|_| "cannot copy snapshot file back".to_string())?;
        sync(&tmp)?;
        fs::rename(&tmp, &dest).map_err(|_| "cannot install restored snapshot file".to_string())?;
        dirs.insert(parent.to_path_buf());
        dirs.extend(parent.ancestors().take_while(|d| d.starts_with(journal)).map(PathBuf::from));
    }
    for dir in &dirs { sync(dir)?; }
    Ok(json!({"restored": true, "transactionId": transaction_id, "entries": manifest["entries"].as_array().unwrap().len()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Fixture {
        root: PathBuf,
        state: PathBuf,
        agents: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().canonicalize().unwrap().join(format!("snapshot-{}", uuid::Uuid::new_v4().simple()));
            let state = root.join("state");
            fs::create_dir_all(state.join("artifacts/sub")).unwrap();
            fs::create_dir_all(state.join("update")).unwrap();
            for d in [&root, &state, &state.join("update"), &state.join("artifacts"), &state.join("artifacts/sub")] {
                fs::set_permissions(d, fs::Permissions::from_mode(0o700)).unwrap();
            }
            let db = rusqlite::Connection::open(state.join("executions.sqlite3")).unwrap();
            db.execute_batch("CREATE TABLE t(id TEXT PRIMARY KEY, v TEXT); INSERT INTO t VALUES ('id-1','before');").unwrap();
            drop(db);
            let agents = root.join("agents.json");
            fs::write(&agents, b"{agents}\n").unwrap();
            fs::set_permissions(&agents, fs::Permissions::from_mode(0o600)).unwrap();
            fs::write(state.join("app-schema.json"), b"{\"schema\":1}\n").unwrap();
            fs::write(state.join("artifacts/a.txt"), b"artifact-a\n").unwrap();
            fs::write(state.join("artifacts/sub/b.bin"), b"artifact-b").unwrap();
            fs::set_permissions(state.join("artifacts/a.txt"), fs::Permissions::from_mode(0o640)).unwrap();
            // Excluded updater state that must never enter a snapshot.
            fs::write(state.join("intake-queue.sqlite3"), b"queue").unwrap();
            fs::write(state.join("device-id"), b"d".repeat(32)).unwrap();
            fs::write(state.join("release-notices.sqlite3"), b"notices").unwrap();
            fs::write(state.join("executions.lock"), b"").unwrap();
            Self { root, state, agents }
        }
        fn create(&self, candidate_schema: u32, reads: &[u32]) -> Result<Value, String> {
            create_snapshot_with_space(&self.state, &self.state, "tx-1", &"a".repeat(40), "digest-1", candidate_schema, reads, Some(&self.agents), None, |_| Ok(u64::MAX))
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.root); }
    }

    #[test]
    fn compatible_candidate_skips_snapshot() {
        let f = Fixture::new();
        let out = f.create(1, &[1]).unwrap();
        assert_eq!(out["skipped"], true);
        assert!(!snapshot_dir(&f.state, "tx-1").exists());
        // Default build is schema 1; a new write schema is incompatible even
        // when the candidate can still read schema 1.
        let out = f.create(2, &[1, 2]).unwrap();
        assert_eq!(out["schema"], SNAPSHOT_SCHEMA);
        assert!(snapshot_dir(&f.state, "tx-1").join("manifest.json").exists());
    }

    #[test]
    fn snapshot_copies_data_and_excludes_updater_state() {
        let f = Fixture::new();
        let manifest = f.create(2, &[2]).unwrap();
        let paths: Vec<&str> = manifest["entries"].as_array().unwrap().iter().map(|e| e["path"].as_str().unwrap()).collect();
        assert!(paths.contains(&"executions.sqlite3"));
        assert!(paths.contains(&"agents.json"));
        assert!(paths.contains(&"app-schema.json"));
        assert!(paths.contains(&"artifacts/a.txt"));
        assert!(paths.contains(&"artifacts/sub/b.bin"));
        for excluded_name in ["intake-queue.sqlite3", "device-id", "release-notices.sqlite3", "executions.lock"] {
            assert!(!paths.contains(&excluded_name), "{excluded_name}");
        }
        assert_eq!(manifest["transactionId"], "tx-1");
        assert_eq!(manifest["revision"], "a".repeat(40));
        assert!(verify_snapshot(&f.state, "tx-1").is_ok());
    }

    #[test]
    fn a_later_attempt_snapshots_what_the_relay_wrote_since() {
        let f = Fixture::new();
        f.create(2, &[2]).unwrap();
        let db = rusqlite::Connection::open(f.state.join("executions.sqlite3")).unwrap();
        db.execute("UPDATE t SET v='written after the first attempt' WHERE id='id-1'", []).unwrap();
        f.create(2, &[2]).unwrap();
        db.execute("UPDATE t SET v='migrated' WHERE id='id-1'", []).unwrap();
        drop(db);
        restore_snapshot(&f.state, "tx-1", None).unwrap();
        let db = rusqlite::Connection::open(f.state.join("executions.sqlite3")).unwrap();
        assert_eq!(db.query_row("SELECT v FROM t WHERE id='id-1'", [], |r| r.get::<_, String>(0)).unwrap(), "written after the first attempt");
    }

    #[test]
    fn restore_succeeds_over_a_read_only_leftover_of_an_interrupted_one() {
        let f = Fixture::new();
        f.create(2, &[2]).unwrap();
        let saved = fs::read(&f.agents).unwrap();
        fs::write(&f.agents, b"changed by the candidate").unwrap();
        let leftover = f.agents.with_extension("restore-tmp");
        fs::write(&leftover, b"half").unwrap();
        fs::set_permissions(&leftover, fs::Permissions::from_mode(0o400)).unwrap();
        restore_snapshot(&f.state, "tx-1", Some(&f.agents)).unwrap();
        assert_eq!(fs::read(&f.agents).unwrap(), saved);
    }

    #[test]
    fn restore_returns_prior_data_and_tampering_is_refused() {
        let f = Fixture::new();
        f.create(2, &[2]).unwrap();
        // Mutate live data as a failed migrated build would.
        let db = rusqlite::Connection::open(f.state.join("executions.sqlite3")).unwrap();
        db.execute("UPDATE t SET v='after' WHERE id='id-1'", []).unwrap();
        drop(db);
        fs::write(f.state.join("artifacts/a.txt"), b"changed\n").unwrap();
        fs::write(&f.agents, b"{changed}\n").unwrap();
        restore_snapshot(&f.state, "tx-1", Some(&f.agents)).unwrap();
        let db = rusqlite::Connection::open(f.state.join("executions.sqlite3")).unwrap();
        let v: String = db.query_row("SELECT v FROM t WHERE id='id-1'", [], |r| r.get(0)).unwrap();
        assert_eq!(v, "before");
        assert_eq!(fs::read(f.state.join("artifacts/a.txt")).unwrap(), b"artifact-a\n");
        assert_eq!(fs::read(&f.agents).unwrap(), b"{agents}\n");
        // Tamper with the snapshot itself: restore must refuse.
        fs::write(snapshot_dir(&f.state, "tx-1").join("artifacts/a.txt"), b"evil\n").unwrap();
        let err = restore_snapshot(&f.state, "tx-1", Some(&f.agents)).unwrap_err();
        assert!(err.contains("digest mismatch"), "{err}");
    }

    #[test]
    fn restore_discards_what_a_killed_build_left_beside_the_database() {
        // Each script leaves an unfinished transaction whose log SQLite replays on the next open.
        for (log, script) in [
            ("-journal", "CREATE TABLE big(v); INSERT INTO big SELECT zeroblob(2000) FROM (WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<200) SELECT i FROM n); PRAGMA cache_size=1; BEGIN; UPDATE big SET v=randomblob(2000);"),
            ("-wal", "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; UPDATE t SET v='migrated';"),
        ] {
            let f = Fixture::new();
            f.create(2, &[2]).unwrap();
            let (path, log) = (f.state.join("executions.sqlite3"), f.state.join(format!("executions.sqlite3{log}")));
            let db = rusqlite::Connection::open(&path).unwrap();
            db.execute_batch(script).unwrap();
            let killed = (fs::read(&path).unwrap(), fs::read(&log).unwrap());
            drop(db);
            fs::write(&path, killed.0).unwrap();
            fs::write(&log, killed.1).unwrap();
            restore_snapshot(&f.state, "tx-1", None).unwrap();
            let db = rusqlite::Connection::open(&path).unwrap();
            assert_eq!(db.query_row("SELECT v FROM t WHERE id='id-1'", [], |r| r.get::<_, String>(0)).unwrap(), "before");
            drop(db);
            assert!(fs::read(&path).unwrap() == fs::read(snapshot_dir(&f.state, "tx-1").join("executions.sqlite3")).unwrap(), "{log:?} was replayed");
        }
    }

    #[test]
    fn restore_removes_a_database_the_prior_release_never_had() {
        let f = Fixture::new();
        f.create(2, &[2]).unwrap();
        fs::write(f.state.join("teams.sqlite3"), b"written by the candidate").unwrap();
        restore_snapshot(&f.state, "tx-1", None).unwrap();
        assert!(!f.state.join("teams.sqlite3").exists());
        assert!(f.state.join("intake-queue.sqlite3").exists(), "queued work is not the candidate's");
    }

    #[test]
    fn a_required_snapshot_without_the_task_database_is_refused() {
        let f = Fixture::new();
        fs::remove_file(f.state.join("executions.sqlite3")).unwrap();
        let err = f.create(2, &[2]).unwrap_err();
        assert!(err.contains("executions.sqlite3"), "{err}");
        assert!(!snapshot_dir(&f.state, "tx-1").exists());
    }

    #[test]
    fn insufficient_space_refuses_before_writing() {
        let f = Fixture::new();
        let err = create_snapshot_with_space(&f.state, &f.state, "tx-1", &"a".repeat(40), "digest-1", 2, &[2], Some(&f.agents), None, |_| Ok(0)).unwrap_err();
        assert!(err.contains("insufficient_space_for_snapshot"), "{err}");
        assert!(!snapshot_dir(&f.state, "tx-1").join("manifest.json").exists());
    }

    #[test]
    fn symlink_artifact_refuses_snapshot() {
        let f = Fixture::new();
        #[allow(unused_imports)]
        use std::os::unix::fs::symlink;
        symlink("/etc/hosts", f.state.join("artifacts/link")).unwrap();
        let err = f.create(2, &[2]).unwrap_err();
        assert!(err.contains("symlink"), "{err}");
    }

    #[test]
    fn forced_migration_failure_restores_ids_settings_relationships_and_deliveries() {
        // Two-build simulation: snapshot at schema 1, a migrated build
        // rewrites both databases, restore must return the exact prior
        // task IDs, settings, relationships, artifacts, and pending
        // deliveries.
        let f = Fixture::new();
        {
            let db = rusqlite::Connection::open(f.state.join("teams.sqlite3")).unwrap();
            db.execute_batch("CREATE TABLE settings(k TEXT PRIMARY KEY, v TEXT); INSERT INTO settings VALUES ('model','m1'); CREATE TABLE rel(a TEXT, b TEXT); INSERT INTO rel VALUES ('team-1','agent-1');").unwrap();
            let exec = rusqlite::Connection::open(f.state.join("executions.sqlite3")).unwrap();
            exec.execute_batch("CREATE TABLE deliveries(task_id TEXT PRIMARY KEY, state TEXT); INSERT INTO deliveries VALUES ('task-9','pending');").unwrap();
        }
        f.create(2, &[2]).unwrap();
        // Migrated (schema 2) build rewrites data in place.
        {
            let db = rusqlite::Connection::open(f.state.join("teams.sqlite3")).unwrap();
            db.execute_batch("DROP TABLE rel; CREATE TABLE rel(a TEXT, b TEXT); INSERT INTO rel VALUES ('team-1','agent-2'); UPDATE settings SET v='m2';").unwrap();
            let exec = rusqlite::Connection::open(f.state.join("executions.sqlite3")).unwrap();
            exec.execute_batch("UPDATE t SET v='schema2'; DELETE FROM deliveries;").unwrap();
        }
        fs::write(f.state.join("artifacts/a.txt"), b"migrated\n").unwrap();
        restore_snapshot(&f.state, "tx-1", Some(&f.agents)).unwrap();
        let teams = rusqlite::Connection::open(f.state.join("teams.sqlite3")).unwrap();
        assert_eq!(teams.query_row("SELECT v FROM settings WHERE k='model'", [], |r| r.get::<_, String>(0)).unwrap(), "m1");
        assert_eq!(teams.query_row("SELECT b FROM rel WHERE a='team-1'", [], |r| r.get::<_, String>(0)).unwrap(), "agent-1");
        let exec = rusqlite::Connection::open(f.state.join("executions.sqlite3")).unwrap();
        assert_eq!(exec.query_row("SELECT v FROM t WHERE id='id-1'", [], |r| r.get::<_, String>(0)).unwrap(), "before");
        assert_eq!(exec.query_row("SELECT state FROM deliveries WHERE task_id='task-9'", [], |r| r.get::<_, String>(0)).unwrap(), "pending");
        assert_eq!(fs::read(f.state.join("artifacts/a.txt")).unwrap(), b"artifact-a\n");
        assert_eq!(fs::read(f.state.join("artifacts/sub/b.bin")).unwrap(), b"artifact-b");
    }
    #[test]
    fn queued_intake_survives_snapshot_and_restore() {
        // Combined seam: a real durable intake entry queued during an
        // update must not enter the snapshot, and must still be queued
        // after a rollback restore so it can drain once on the prior
        // (or new) healthy version.
        let f = Fixture::new();
        fs::remove_file(f.state.join("intake-queue.sqlite3")).unwrap();
        let request = serde_json::json!({"agentId":"echo","input":"queued during update"});
        let fp = crate::intake_queue::fingerprint(&request);
        {
            let q = crate::intake_queue::IntakeQueue::open(&f.state).unwrap();
            q.enqueue("owner", "", "req-1", &fp, &request.to_string(), "task-queued", "2026-01-01T00:00:00+00:00").unwrap();
        }
        let manifest = f.create(2, &[2]).unwrap();
        let paths: Vec<&str> = manifest["entries"].as_array().unwrap().iter().map(|e| e["path"].as_str().unwrap()).collect();
        assert!(!paths.iter().any(|p| p.contains("intake-queue")), "snapshot excludes the intake queue: {paths:?}");
        let snap_files: Vec<String> = fs::read_dir(snapshot_dir(&f.state, "tx-1")).unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(!snap_files.iter().any(|n| n.contains("intake-queue")), "{snap_files:?}");
        // Failed activation mutates live data; restore returns prior data.
        let db = rusqlite::Connection::open(f.state.join("executions.sqlite3")).unwrap();
        db.execute("UPDATE t SET v='after' WHERE id='id-1'", []).unwrap();
        drop(db);
        restore_snapshot(&f.state, "tx-1", Some(&f.agents)).unwrap();
        let q = crate::intake_queue::IntakeQueue::open(&f.state).unwrap();
        assert_eq!(q.queued_count().unwrap(), 1, "queued work survives rollback");
        let entry = q.get_entry("task-queued").unwrap().expect("entry preserved");
        assert_eq!(entry.status, "queued");
        assert_eq!(entry.receipt_at, "2026-01-01T00:00:00+00:00");
    }
    #[test]
    fn free_space_reports_positive_on_real_state() {
        let f = Fixture::new();
        assert!(free_space(&f.state).unwrap() > 0);
    }

    #[test]
    fn snapshot_reads_runtime_root_and_restores_there() {
        let f = Fixture::new();
        let runtime = f.root.join("runtime");
        fs::create_dir(&runtime).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        fs::rename(f.state.join("executions.sqlite3"), runtime.join("executions.sqlite3")).unwrap();
        fs::write(runtime.join("app-schema.json"), b"{\"schema\":1}\n").unwrap();
        fs::write(runtime.join("intake-queue.sqlite3"), b"queued").unwrap();
        create_snapshot_at(&f.state, &runtime, "tx-runtime", &"a".repeat(40), "digest-1", 2, &[2], Some(&f.agents), None).unwrap();
        let manifest = verify_snapshot(&f.state, "tx-runtime").unwrap();
        let paths: Vec<&str> = manifest["entries"].as_array().unwrap().iter().map(|e| e["path"].as_str().unwrap()).collect();
        assert!(paths.contains(&"executions.sqlite3"));
        assert!(!paths.iter().any(|p| p.contains("intake-queue")));
        // The installed relay's artifacts are beside the updater's files, not its databases.
        let artifact = f.state.join("artifacts/a.txt");
        let saved = fs::read(&artifact).unwrap();
        fs::write(&artifact, b"rewritten by the candidate").unwrap();
        {
            let db = rusqlite::Connection::open(runtime.join("executions.sqlite3")).unwrap();
            db.execute("UPDATE t SET v='migrated' WHERE id='id-1'", []).unwrap();
        }
        restore_snapshot_at(&f.state, &runtime, "tx-runtime", Some(&f.agents)).unwrap();
        let db = rusqlite::Connection::open(runtime.join("executions.sqlite3")).unwrap();
        assert_eq!(db.query_row("SELECT v FROM t WHERE id='id-1'", [], |r| r.get::<_, String>(0)).unwrap(), "before");
        assert_eq!(fs::read(runtime.join("intake-queue.sqlite3")).unwrap(), b"queued");
        assert!(!f.state.join("executions.sqlite3").exists());
        assert_eq!(fs::read(&artifact).unwrap(), saved);
    }
}
