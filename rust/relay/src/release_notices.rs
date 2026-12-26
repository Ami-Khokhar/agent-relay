//! Persistent release notice store and metadata checker (Lane B, #722).
//!
//! One private SQLite record per installation+release identity is shared
//! across restarts, CLI and console. Only signed metadata candidates are
//! accepted (`Candidate`, the A-lane `VerifiedRelease` shape); package
//! bytes are never fetched here. All timestamps are epoch seconds (UTC).
#![allow(dead_code)]

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::Read,
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) const SCHEMA: &str = "agent-relay.release-notices/v1";
const DAY: i64 = 86_400;
const CLAIM_STALE_AFTER: i64 = 60;
/// Release asset carrying Lane A's signed metadata envelope. Only this
/// asset's bytes are fetched before consent; package artifacts never are.
pub(crate) const METADATA_ASSET_NAME: &str = "agent-relay-release-metadata.json";

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Controlled-clock/feed hooks (test-only, #722 F1 gap): honored only when
/// an explicit fixture trust file is configured and no worker/team/task
/// environment is present. Production defaults (canonical GitHub HTTPS,
/// compiled trust, system clock) are unchanged otherwise. The feed hook
/// never enables arbitrary remote HTTP: it reads a private local directory.
pub(crate) const FEED_DIR_ENV: &str = "AGENT_RELAY_RELEASE_FEED_DIR";
pub(crate) const FEED_NOW_ENV: &str = "AGENT_RELAY_RELEASE_NOW";
pub(crate) const FEED_DELAY_ENV: &str = "AGENT_RELAY_RELEASE_FEED_DELAY_MS";

fn controlled_context() -> bool {
    std::env::var_os(crate::release_metadata::TRUST_FILE_ENV).is_some()
        && std::env::var_os("AGENT_RELAY_WORKER_TOKEN").is_none()
        && std::env::var_os("AGENT_RELAY_TEAM_TOKEN").is_none()
        && std::env::var_os("AGENT_RELAY_PARENT_TASK_ID").is_none()
}

/// Injected clock for owner CLI/console processes, else the system clock.
pub(crate) fn release_now() -> i64 {
    if controlled_context() {
        if let Some(raw) = std::env::var_os(FEED_NOW_ENV) {
            let text = raw.to_string_lossy();
            if let Ok(secs) = text.trim().parse::<i64>() {
                if secs >= 0 { return secs; }
            } else if let Ok(secs) = crate::release_metadata::parse_rfc3339_utc(text.trim()) {
                return secs;
            }
        }
    }
    now_secs()
}

/// Validated controlled feed directory. `Err` when the env var is set but
/// the directory is unsafe or the context is not owner+fixture-trust;
/// `Ok(None)` when no feed is configured (production path).
pub(crate) fn controlled_feed_dir() -> Result<Option<PathBuf>, String> {
    let Some(raw) = std::env::var_os(FEED_DIR_ENV) else { return Ok(None) };
    if !controlled_context() {
        return Err("controlled release feed requires fixture trust and owner context".into());
    }
    let dir = PathBuf::from(raw);
    if !dir.is_absolute() {
        return Err("controlled release feed directory must be absolute".into());
    }
    let meta = std::fs::symlink_metadata(&dir).map_err(|e| format!("controlled release feed: {e}"))?;
    use std::os::unix::fs::MetadataExt;
    if meta.file_type().is_symlink() || !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err("controlled release feed directory must be a private owner-only directory".into());
    }
    let canon = std::fs::canonicalize(&dir).map_err(|e| format!("controlled release feed: {e}"))?;
    if canon != dir {
        return Err("controlled release feed directory must be canonical".into());
    }
    Ok(Some(dir))
}

fn feed_delay() {
    if let Ok(raw) = std::env::var(FEED_DELAY_ENV) {
        if let Ok(ms) = raw.trim().parse::<u64>() {
            std::thread::sleep(std::time::Duration::from_millis(ms.min(10_000)));
        }
    }
}

fn feed_read(dir: &Path, name: &str, max: u64) -> Result<Vec<u8>, String> {
    if name.is_empty() || name.contains(['/', '\\', '\0']) || name == "." || name == ".." {
        return Err("controlled release feed entry name is unsafe".into());
    }
    use std::os::unix::fs::MetadataExt;
    let path = dir.join(name);
    let meta = std::fs::symlink_metadata(&path).map_err(|e| format!("controlled release feed {name}: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.len() > max {
        return Err(format!("controlled release feed {name} is unsafe or oversized"));
    }
    let f = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&path)
        .map_err(|e| format!("controlled release feed {name}: {e}"))?;
    let mut bytes = Vec::new();
    use std::io::Read as _;
    f.take(max + 1).read_to_end(&mut bytes).map_err(|e| format!("controlled release feed {name}: {e}"))?;
    if bytes.len() as u64 > max { return Err(format!("controlled release feed {name} is oversized")); }
    Ok(bytes)
}

/// The release list from the controlled feed. `Ok(None)` = no feed configured.
pub(crate) fn controlled_releases() -> Result<Option<Value>, String> {
    let Some(dir) = controlled_feed_dir()? else { return Ok(None) };
    feed_log(&dir, "lookup releases.json");
    let bytes = feed_read(&dir, "releases.json", 512 * 1024)?;
    crate::release_discovery::read_releases(std::io::Cursor::new(bytes)).map(Some)
}

/// Artifact bytes from the controlled feed, for post-approval staging
/// verification only. Logs `artifact <name>` so tests can prove no
/// artifact was read before consent. `Ok(None)` = no feed configured.
pub(crate) fn controlled_artifact_bytes(name: &str) -> Result<Option<Vec<u8>>, String> {
    let Some(dir) = controlled_feed_dir()? else { return Ok(None) };
    let bytes = feed_read(&dir, name, 512 * 1024 * 1024)?;
    feed_log(&dir, &format!("artifact {name}"));
    feed_delay(); // lets a test change the approval while a download is running
    Ok(Some(bytes))
}

/// Debug builds only: the answers `prepare-native` resolves a release from,
/// read from the controlled feed. They pass the same checks as GitHub's.
#[cfg(debug_assertions)]
pub(crate) fn controlled_lookup(url: &str) -> Result<Option<Vec<u8>>, String> {
    let Some(dir) = controlled_feed_dir()? else { return Ok(None) };
    let name = if url.contains("/releases/tags/") {
        "release.json"
    } else if url.contains("/git/ref/tags/") {
        "ref.json"
    } else {
        "agent-relay-manifest.json"
    };
    feed_read(&dir, name, 512 * 1024).map(Some)
}

fn feed_log(dir: &Path, line: &str) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).mode(0o600)
        .custom_flags(libc::O_NOFOLLOW).open(dir.join("access.log")) {
        use std::io::Write as _;
        let _ = writeln!(f, "{line}");
    }
}

/// A verified release candidate. Field-for-field the contract's
/// `VerifiedRelease` (Lane A); E adapts Lane A's type into this at merge.
#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub repository: String,
    pub version: String,
    pub tag: String,
    pub commit: String,
    pub platform: String,
    pub severity: String,
    pub category: String,
    pub sequence: u64,
    pub metadata_digest: String,
    pub identity_digest: String,
    pub artifact_sha256: String,
    pub manifest_digest: String,
    pub notes: String,
    pub expires_at: i64,
    pub affected_versions: Vec<String>,
    pub data_schema: u32,
    pub reads_data_schemas: Vec<u32>,
    pub artifact_name: String,
    pub artifact_size: u64,
}

impl Candidate {
    /// Parse Lane A's signed `payload` object at the A/B boundary.
    pub(crate) fn from_payload(payload: &Value) -> Result<Self, String> {
        let get = |k: &str| payload.get(k).ok_or_else(|| format!("release payload is missing {k}"));
        let s = |k: &str| get(k)?.as_str().map(str::to_owned).ok_or_else(|| format!("release payload {k} is not a string"));
        let canonical = serde_json::to_string(payload).map_err(|e| e.to_string())?;
        let digest = format!("{:x}", Sha256::digest(canonical.as_bytes()));
        let expires = parse_rfc3339(get("expiresAt")?.as_str().ok_or("release payload expiresAt is not a string")?)?;
        let arr = |k: &str| -> Result<Vec<String>, String> {
            get(k)?.as_array().ok_or_else(|| format!("release payload {k} is not an array"))?
                .iter().map(|v| v.as_str().map(str::to_owned).ok_or_else(|| "release payload array entry is not a string".to_string())).collect()
        };
        Ok(Self {
            repository: s("repository")?,
            version: s("version")?,
            tag: s("tag")?,
            commit: s("commit")?,
            platform: s("platform")?,
            severity: s("severity")?,
            category: s("category")?,
            sequence: get("sequence")?.as_u64().ok_or("release payload sequence is invalid")?,
            metadata_digest: get("metadataDigest").ok().and_then(Value::as_str).unwrap_or(&digest).to_owned(),
            identity_digest: get("identityDigest").ok().and_then(Value::as_str).unwrap_or(&digest).to_owned(),
            artifact_sha256: get("artifact")?.get("sha256").and_then(Value::as_str).ok_or("release payload artifact.sha256 is missing")?.to_owned(),
            manifest_digest: get("manifest")?.get("sha256").and_then(Value::as_str).ok_or("release payload manifest.sha256 is missing")?.to_owned(),
            notes: s("notes")?,
            expires_at: expires,
            affected_versions: arr("affectedVersions")?,
            data_schema: u32::try_from(get("dataSchema")?.as_u64().ok_or("release payload dataSchema is invalid")?).map_err(|_| "release payload dataSchema is invalid".to_string())?,
            reads_data_schemas: get("readsDataSchemas")?.as_array().ok_or("release payload readsDataSchemas is not an array")?
                .iter().map(|v| u32::try_from(v.as_u64().ok_or("readsDataSchemas entry is invalid")?).map_err(|_| "readsDataSchemas entry is invalid".to_string())).collect::<Result<_, _>>()?,
            artifact_name: get("artifact")?.get("name").and_then(Value::as_str).ok_or("release payload artifact.name is missing")?.to_owned(),
            artifact_size: get("artifact")?.get("size").and_then(Value::as_u64).ok_or("release payload artifact.size is missing")?,
        })
    }
    /// Lane A boundary: digests come from `VerifiedRelease`, never recomputed here.
    pub(crate) fn from_payload_with_digests(payload: &Value, identity_digest: &str, metadata_digest: &str) -> Result<Self, String> {
        let mut cand = Self::from_payload(payload)?;
        cand.identity_digest = identity_digest.to_string();
        cand.metadata_digest = metadata_digest.to_string();
        Ok(cand)
    }
    /// Adapt Lane A's verified release into a stored candidate.
    pub(crate) fn from_verified(verified: &crate::release_verify::VerifiedRelease) -> Result<Self, String> {
        Self::from_payload_with_digests(&verified.payload_json, &verified.identity_digest, &verified.metadata_digest)
    }
    /// Parse the flat stored `identity_json` written by `to_json`.
    pub(crate) fn from_stored_json(value: &Value) -> Result<Self, String> {
        let s = |k: &str| value.get(k).and_then(Value::as_str).map(str::to_owned).ok_or_else(|| format!("stored release {k} is missing"));
        Ok(Self {
            repository: s("repository")?,
            version: s("version")?,
            tag: s("tag")?,
            commit: s("commit")?,
            platform: s("platform")?,
            severity: s("severity")?,
            category: s("category")?,
            sequence: value.get("sequence").and_then(Value::as_u64).ok_or("stored release sequence is invalid")?,
            metadata_digest: s("metadataDigest")?,
            identity_digest: s("identityDigest")?,
            artifact_sha256: s("artifactSha256")?,
            manifest_digest: s("manifestDigest")?,
            notes: s("notes")?,
            expires_at: value.get("expiresAt").and_then(Value::as_i64).ok_or("stored release expiresAt is invalid")?,
            affected_versions: value.get("affectedVersions").and_then(Value::as_array).ok_or("stored release affectedVersions is invalid")?
                .iter().filter_map(Value::as_str).map(str::to_owned).collect(),
            data_schema: u32::try_from(value.get("dataSchema").and_then(Value::as_u64).ok_or("stored release dataSchema is invalid")?).map_err(|_| "stored release dataSchema is invalid".to_string())?,
            reads_data_schemas: value.get("readsDataSchemas").and_then(Value::as_array).ok_or("stored release readsDataSchemas is invalid")?
                .iter().filter_map(Value::as_u64).map(|v| u32::try_from(v).unwrap_or(0)).collect(),
            artifact_name: s("artifactName")?,
            artifact_size: value.get("artifactSize").and_then(Value::as_u64).ok_or("stored release artifactSize is invalid")?,
        })
    }
    /// Severe releases surface promptly: any important/critical severity,
    /// which includes severe bug fixes (bugfix + important|critical).
    pub(crate) fn is_prompt_surface(&self) -> bool {
        matches!(self.severity.as_str(), "important" | "critical")
            || (self.category == "bugfix" && matches!(self.severity.as_str(), "important" | "critical"))
    }
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "repository": self.repository, "version": self.version, "tag": self.tag,
            "commit": self.commit, "platform": self.platform, "severity": self.severity,
            "category": self.category, "sequence": self.sequence,
            "metadataDigest": self.metadata_digest, "identityDigest": self.identity_digest,
            "artifactSha256": self.artifact_sha256, "manifestDigest": self.manifest_digest,
            "notes": self.notes, "expiresAt": self.expires_at,
            "affectedVersions": self.affected_versions, "dataSchema": self.data_schema,
            "readsDataSchemas": self.reads_data_schemas,
            "artifactName": self.artifact_name, "artifactSize": self.artifact_size,
        })
    }
    fn is_critical_security_affecting(&self, versions: &[&str]) -> bool {
        self.severity == "critical" && self.category == "security"
            && versions.iter().any(|v| self.affected_versions.iter().any(|a| a == *v))
    }
}

/// Freshness bounds persisted per installation, consumed by Lane A verify.
#[derive(Clone, Debug, Default)]
pub(crate) struct Freshness {
    pub highest_sequence: Option<u64>,
    pub highest_metadata_digest: Option<String>,
    pub highest_version: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Surface {
    Cli,
    Console,
}
impl Surface {
    pub(crate) fn as_str(self) -> &'static str {
        match self { Surface::Cli => "cli", Surface::Console => "console" }
    }
}

#[derive(Debug)]
pub(crate) enum Claim {
    Acquired(i64),
    InProgress,
    NotDue,
    Disabled,
    Backoff,
}

pub(crate) fn store_path(state: &Path) -> PathBuf {
    state.join("release-notices.sqlite3")
}

/// Owner-specific persistent notice/consent root. Native installs use the
/// service definition under HOME so a shell with another working directory
/// or XDG_STATE_HOME still opens the store the owner service writes.
/// Without a native definition, the absolute XDG/HOME consent root is used.
pub(crate) fn owner_state_dir() -> Result<PathBuf, String> {
    let resolved = resolve_owner_state_dir()?;
    retain_legacy_notice_store(&resolved)?;
    Ok(resolved)
}

fn resolve_owner_state_dir() -> Result<PathBuf, String> {
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        if home.is_absolute() {
            if let Some(state) = crate::release_native_service::configured_notice_state(&home)? {
                return Ok(state);
            }
        } else if !home.as_os_str().is_empty() {
            return Err("HOME must be an absolute owner path".into());
        }
    }
    crate::release_consent::state_dir()
}

fn retain_legacy_notice_store(resolved: &Path) -> Result<(), String> {
    let Ok(legacy) = crate::release_consent::state_dir() else { return Ok(()); };
    if legacy == resolved {
        return Ok(());
    }
    let dest = store_path(resolved);
    if dest.exists() {
        return Ok(());
    }
    let source = store_path(&legacy);
    if !source.exists() {
        return Ok(());
    }
    crate::release_consent::prepare_state(resolved)?;
    std::fs::copy(&source, &dest).map_err(|e| format!("cannot retain existing notice store: {e}"))?;
    std::fs::set_permissions(&dest, std::os::unix::fs::PermissionsExt::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    let device = legacy.join("device-id");
    let dest_device = resolved.join("device-id");
    if device.exists() && !dest_device.exists() {
        std::fs::copy(&device, &dest_device).map_err(|e| format!("cannot retain device id: {e}"))?;
        std::fs::set_permissions(&dest_device, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Canonical install identity for an installation path.
pub(crate) fn installation_id(path: &Path) -> Result<String, String> {
    let canon = std::fs::canonicalize(path).map_err(|e| format!("cannot resolve installation: {e}"))?;
    canon.to_str().map(str::to_owned).ok_or_else(|| "installation path is not UTF-8".to_string())
}

/// Default installation: the directory containing the running binary.
pub(crate) fn default_installation() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // macOS reports the path the CLI was started by, which may be a symlink.
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let dir = exe.parent().ok_or("cannot determine installation directory")?;
    installation_id(dir).or_else(|_| Ok(dir.to_string_lossy().into_owned()))
}

struct Lock(File);
fn lock(state: &Path) -> Result<Lock, String> {
    crate::release_consent::prepare_state(state)?;
    let f = OpenOptions::new().read(true).write(true).create(true).mode(0o600)
        .custom_flags(libc::O_NOFOLLOW).open(state.join("release-notices.lock"))
        .map_err(|e| e.to_string())?;
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err("cannot lock release notice store".into());
    }
    Ok(Lock(f))
}

fn schema(db: &Connection) -> Result<(), String> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS installations(
           installation TEXT PRIMARY KEY, device TEXT NOT NULL, jitter_seconds INTEGER NOT NULL,
           enabled INTEGER NOT NULL DEFAULT 1, last_check_at INTEGER, last_attempt_at INTEGER,
           next_check_at INTEGER, failure_count INTEGER NOT NULL DEFAULT 0, backoff_until INTEGER,
           last_error TEXT, highest_sequence INTEGER, highest_metadata_digest TEXT,
           highest_version TEXT, claim_started_at INTEGER, updated_at INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS notices(
           installation TEXT NOT NULL, identity_digest TEXT NOT NULL, version TEXT NOT NULL,
           tag TEXT NOT NULL, commit_sha TEXT NOT NULL, platform TEXT NOT NULL, severity TEXT NOT NULL,
           category TEXT NOT NULL, metadata_sequence INTEGER NOT NULL, metadata_digest TEXT NOT NULL,
           artifact_sha256 TEXT NOT NULL, manifest_digest TEXT NOT NULL, notes TEXT NOT NULL,
           state TEXT NOT NULL, first_noticed_at INTEGER, last_notified_at INTEGER,
           snooze_until INTEGER, skipped_at INTEGER, decided_at INTEGER, cancelled_at INTEGER,
           hold_reason TEXT, identity_json TEXT NOT NULL,
           PRIMARY KEY(installation, identity_digest));
         CREATE TABLE IF NOT EXISTS decisions(
           id INTEGER PRIMARY KEY, installation TEXT NOT NULL, identity_digest TEXT,
           action TEXT NOT NULL, decided_at INTEGER NOT NULL, surface TEXT NOT NULL,
           nonce TEXT NOT NULL, detail_json TEXT);
         CREATE TABLE IF NOT EXISTS checks(
           id INTEGER PRIMARY KEY, installation TEXT NOT NULL, trigger TEXT NOT NULL,
           started_at INTEGER NOT NULL, finished_at INTEGER, outcome TEXT, releases_seen INTEGER, error TEXT);
         CREATE TABLE IF NOT EXISTS approvals(
           installation TEXT NOT NULL, identity_digest TEXT NOT NULL, version TEXT NOT NULL,
           tag TEXT NOT NULL, commit_sha TEXT NOT NULL, platform TEXT NOT NULL,
           artifact_sha256 TEXT NOT NULL, manifest_digest TEXT NOT NULL, metadata_digest TEXT NOT NULL,
           device TEXT NOT NULL, nonce TEXT NOT NULL, approved_at INTEGER NOT NULL,
           surface TEXT NOT NULL, state TEXT NOT NULL, detail_json TEXT,
           PRIMARY KEY(installation, identity_digest));
         CREATE TABLE IF NOT EXISTS skipped_versions(
           installation TEXT NOT NULL, version TEXT NOT NULL, skipped_at INTEGER NOT NULL,
           PRIMARY KEY(installation, version));",
    ).map_err(|e| e.to_string())?;
    db.execute("INSERT OR IGNORE INTO meta VALUES('schema',?)", [SCHEMA]).map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) fn open_store(state: &Path) -> Result<Connection, String> {
    crate::release_consent::prepare_state(state)?;
    let path = store_path(state);
    let db = Connection::open(&path).map_err(|e| format!("cannot open release notice store: {e}"))?;
    db.busy_timeout(std::time::Duration::from_secs(5)).map_err(|e| e.to_string())?;
    db.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL;").map_err(|e| e.to_string())?;
    schema(&db)?;
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).map_err(|e| e.to_string())?;
    Ok(db)
}

fn open_existing(state: &Path) -> Result<Option<Connection>, String> {
    let path = store_path(state);
    if !path.exists() { return Ok(None); }
    let db = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| e.to_string())?;
    db.busy_timeout(std::time::Duration::from_secs(5)).map_err(|e| e.to_string())?;
    Ok(Some(db))
}

fn random_jitter() -> Result<i64, String> {
    let mut b = [0u8; 2];
    File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).map_err(|e| e.to_string())?;
    Ok((u16::from_be_bytes(b) % 3601) as i64)
}

fn ensure_installation(db: &Connection, state: &Path, installation: &str, now: i64, jitter: Option<i64>) -> Result<i64, String> {
    let row: Option<i64> = db.query_row("SELECT jitter_seconds FROM installations WHERE installation=?", [installation], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
    if let Some(j) = row { return Ok(j); }
    let jitter = jitter.unwrap_or_else(|| random_jitter().unwrap_or(0));
    if !(0..=3600).contains(&jitter) { return Err("jitter_seconds must be between 0 and 3600".into()); }
    let device = crate::release_consent::device(state)?;
    db.execute("INSERT INTO installations(installation,device,jitter_seconds,enabled,failure_count,updated_at) VALUES(?,?,?,1,0,?)",
        params![installation, device, jitter, now]).map_err(|e| e.to_string())?;
    Ok(jitter)
}

fn decision(db: &Connection, installation: &str, identity: Option<&str>, action: &str, now: i64, surface: Surface, detail: &Value) -> Result<(), String> {
    db.execute("INSERT INTO decisions(installation,identity_digest,action,decided_at,surface,nonce,detail_json) VALUES(?,?,?,?,?,?,?)",
        params![installation, identity, action, now, surface.as_str(), crate::release_consent::random_hex()?, detail.to_string()])
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) fn set_enabled(state: &Path, installation: &str, enabled: bool, now: i64, jitter: Option<i64>) -> Result<(), String> {
    let _lock = lock(state)?;
    let db = open_store(state)?;
    let _ = ensure_installation(&db, state, installation, now, jitter)?;
    db.execute("UPDATE installations SET enabled=?,updated_at=? WHERE installation=?",
        params![enabled as i32, now, installation]).map_err(|e| e.to_string())?;
    Ok(())
}

/// Atomically claim one check for this installation. A second concurrent
/// caller sees `InProgress` and must not fetch.
pub(crate) fn claim_check(state: &Path, installation: &str, trigger: &str, now: i64, jitter: Option<i64>) -> Result<Claim, String> {
    let _lock = lock(state)?;
    let mut db = open_store(state)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    ensure_installation(&tx, state, installation, now, jitter)?;
    let row: (i32, Option<i64>, Option<i64>, Option<i64>, Option<i64>) = tx.query_row(
        "SELECT enabled,next_check_at,backoff_until,claim_started_at,last_attempt_at FROM installations WHERE installation=?",
        [installation], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).map_err(|e| e.to_string())?;
    let (enabled, next_check_at, backoff_until, claim_started_at, _) = row;
    if enabled == 0 { return Ok(Claim::Disabled); }
    if let Some(started) = claim_started_at {
        if now - started < CLAIM_STALE_AFTER { return Ok(Claim::InProgress); }
        // Stale claim (crashed checker): recover by reclaiming below.
    }
    let manual = trigger != "scheduled";
    if !manual {
        if backoff_until.is_some_and(|b| now < b) { return Ok(Claim::Backoff); }
        if next_check_at.is_some_and(|n| now < n) { return Ok(Claim::NotDue); }
    }
    tx.execute("INSERT INTO checks(installation,trigger,started_at,outcome) VALUES(?,?,?,'in_progress')",
        params![installation, trigger, now]).map_err(|e| e.to_string())?;
    let check_id = tx.last_insert_rowid();
    tx.execute("UPDATE installations SET claim_started_at=?,last_attempt_at=?,updated_at=? WHERE installation=?",
        params![now, now, now, installation]).map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(Claim::Acquired(check_id))
}

pub(crate) fn finish_check(state: &Path, installation: &str, check_id: i64, now: i64, success: bool, error: Option<&str>, releases_seen: i64) -> Result<(), String> {
    let _lock = lock(state)?;
    let db = open_store(state)?;
    let jitter: i64 = db.query_row("SELECT jitter_seconds FROM installations WHERE installation=?", [installation], |r| r.get(0)).map_err(|e| e.to_string())?;
    let failures: i64 = db.query_row("SELECT failure_count FROM installations WHERE installation=?", [installation], |r| r.get(0)).map_err(|e| e.to_string())?;
    db.execute("UPDATE checks SET finished_at=?,outcome=?,releases_seen=?,error=? WHERE id=? AND installation=?",
        params![now, if success { "success" } else { "failure" }, releases_seen, error, check_id, installation]).map_err(|e| e.to_string())?;
    if success {
        db.execute("UPDATE installations SET claim_started_at=NULL,last_check_at=?,failure_count=0,backoff_until=NULL,last_error=NULL,next_check_at=?,updated_at=? WHERE installation=?",
            params![now, now + DAY + jitter, now, installation]).map_err(|e| e.to_string())?;
    } else {
        let count = failures + 1;
        let (next_failures, backoff, next_check) = if count >= 3 {
            (0, None, Some(now + DAY + jitter))
        } else {
            (count, Some(now + (3600i64 << (count - 1))), None)
        };
        db.execute("UPDATE installations SET claim_started_at=NULL,failure_count=?,backoff_until=?,next_check_at=COALESCE(?,next_check_at),last_error=?,updated_at=? WHERE installation=?",
            params![next_failures, backoff, next_check, error, now, installation]).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn notice_json(row: &rusqlite::Row) -> rusqlite::Result<Value> {
    let snooze_until: Option<i64> = row.get(13)?;
    let state: String = row.get(12)?;
    Ok(json!({
        "identityDigest": row.get::<_, String>(0)?, "version": row.get::<_, String>(1)?,
        "tag": row.get::<_, String>(2)?, "commit": row.get::<_, String>(3)?,
        "platform": row.get::<_, String>(4)?, "severity": row.get::<_, String>(5)?,
        "category": row.get::<_, String>(6)?, "metadataSequence": row.get::<_, i64>(7)?,
        "metadataDigest": row.get::<_, String>(8)?, "artifactSha256": row.get::<_, String>(9)?,
        "manifestDigest": row.get::<_, String>(10)?, "notes": row.get::<_, String>(11)?,
        "state": state, "firstNoticedAt": row.get::<_, Option<i64>>(14)?,
        "lastNotifiedAt": row.get::<_, Option<i64>>(15)?, "snoozeUntil": snooze_until,
        "holdReason": row.get::<_, Option<String>>(16)?,
        "majorChange": false,
    }))
}
const NOTICE_COLS: &str = "identity_digest,version,tag,commit_sha,platform,severity,category,metadata_sequence,metadata_digest,artifact_sha256,manifest_digest,notes,state,snooze_until,first_noticed_at,last_notified_at,hold_reason";

fn is_newer(version: &str, installed_version: &str) -> bool {
    matches!(crate::release_discovery::version_cmp(version, installed_version), Ok(std::cmp::Ordering::Greater))
}

/// Refuse consent for a release that is already installed or older.
pub(crate) fn require_newer(state: &Path, installation: &str, identity_digest: &str, installed_version: &str) -> Result<(), String> {
    let version = pending_candidate(state, installation, identity_digest)?.version;
    if is_newer(&version, installed_version) { return Ok(()); }
    Err(format!("release {version} is not newer than the installed version {installed_version}; nothing to approve"))
}

/// An ended approval no longer defers the releases stored behind it.
fn surface_deferred(db: &Connection, installation: &str) -> Result<(), String> {
    db.execute("UPDATE notices SET state='noticed',snooze_until=NULL WHERE installation=? AND state='newer_available'",
        [installation]).map_err(|e| e.to_string())?;
    Ok(())
}

/// Record how the approved release's update ended: `activated` once the new
/// revision is proven healthy, `failed` after a rollback. Without a notice
/// store or a matching approval there is nothing to record.
pub(crate) fn record_outcome(state: &Path, installation: &str, manifest_digest: &str, commit: &str, outcome: &str, now: i64) -> Result<(), String> {
    if !store_path(state).exists() { return Ok(()); }
    let _lock = lock(state)?;
    let mut db = open_store(state)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    let mut approved: Vec<(String, String)> = {
        let mut stmt = tx.prepare("SELECT installation,identity_digest FROM approvals WHERE manifest_digest=? AND commit_sha=? AND state='approved'")
            .map_err(|e| e.to_string())?;
        let rows = stmt.query_map(params![manifest_digest, commit], |r| Ok((r.get(0)?, r.get(1)?))).map_err(|e| e.to_string())?;
        rows.collect::<Result<_, _>>().map_err(|e| e.to_string())?
    };
    // With none under this id, one under another (an older build stored the
    // folder of a symlink) is this update's approval and must end too.
    if approved.iter().any(|(owner, _)| owner == installation) {
        approved.retain(|(owner, _)| owner == installation);
    }
    for (installation, digest) in &approved {
        tx.execute("UPDATE approvals SET state=? WHERE installation=? AND identity_digest=?",
            params![outcome, installation, digest]).map_err(|e| e.to_string())?;
        tx.execute("UPDATE notices SET state=?,hold_reason=NULL,decided_at=? WHERE installation=? AND identity_digest=?",
            params![outcome, now, installation, digest]).map_err(|e| e.to_string())?;
        surface_deferred(&tx, installation)?;
        decision(&tx, installation, Some(digest), outcome, now, Surface::Cli, &json!(null))?;
    }
    tx.commit().map_err(|e| e.to_string())
}

/// Store a verified candidate after freshness validation.
/// Severity side effects: a critical-security candidate affecting the
/// installed or approved version holds the approved row; a newer routine
/// candidate while an approval is pending is deferred (`newer_available`).
pub(crate) fn store_candidate(state: &Path, installation: &str, installed_version: &str, cand: &Candidate, now: i64) -> Result<Value, String> {
    use std::cmp::Ordering;
    if cand.identity_digest.is_empty() || cand.metadata_digest.is_empty() {
        return Err("candidate identity digest is missing".into());
    }
    match crate::release_discovery::version_cmp(&cand.version, installed_version)? {
        Ordering::Greater => {}
        _ => return Err("candidate is not newer than the installed version".into()),
    }
    if cand.expires_at <= now { return Err("candidate metadata is expired".into()); }
    let _lock = lock(state)?;
    let mut db = open_store(state)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    ensure_installation(&tx, state, installation, now, None)?;
    let fr: (Option<i64>, Option<String>, Option<String>) = tx.query_row(
        "SELECT highest_sequence,highest_metadata_digest,highest_version FROM installations WHERE installation=?",
        [installation], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(|e| e.to_string())?;
    if let Some(highest) = fr.0 {
        if (cand.sequence as i64) < highest { return Err("stale_sequence".into()); }
        if (cand.sequence as i64) == highest && fr.1.as_deref() != Some(cand.metadata_digest.as_str()) {
            return Err("sequence_digest_conflict".into());
        }
    }
    if let Some(hv) = &fr.2 {
        if crate::release_discovery::version_cmp(&cand.version, hv)? == Ordering::Less {
            return Err("stale_version".into());
        }
    }
    // An approval for a release installed some other way is over. Not while an
    // update is recorded: it is the one installing it, and records the outcome.
    let updating = state.join("update/transaction.json").exists();
    let approved: Option<(String, String)> = tx.query_row(
        "SELECT identity_digest,version FROM notices WHERE installation=? AND state IN ('approved','held') ORDER BY decided_at DESC LIMIT 1",
        [installation], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(|e| e.to_string())?;
    if let Some((digest, _)) = approved.filter(|(_, v)| !updating && !is_newer(v, installed_version)) {
        tx.execute("UPDATE approvals SET state='superseded' WHERE installation=? AND identity_digest=? AND state='approved'",
            params![installation, digest]).map_err(|e| e.to_string())?;
        tx.execute("UPDATE notices SET state='superseded',hold_reason=NULL WHERE installation=? AND identity_digest=?",
            params![installation, digest]).map_err(|e| e.to_string())?;
        surface_deferred(&tx, installation)?;
    }
    // Idempotent re-store of the same identity.
    let existing: Option<String> = tx.query_row("SELECT state FROM notices WHERE installation=? AND identity_digest=?",
        params![installation, cand.identity_digest], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
    if existing.is_some() {
        tx.commit().map_err(|e| e.to_string())?;
        return get_notice(state, installation, &cand.identity_digest);
    }
    let approved: Option<(String, String)> = tx.query_row(
        "SELECT identity_digest,version FROM notices WHERE installation=? AND state='approved' ORDER BY decided_at DESC LIMIT 1",
        [installation], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(|e| e.to_string())?;
    let skipped: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM skipped_versions WHERE installation=? AND version=?)",
        params![installation, cand.version], |r| r.get::<_, i32>(0)).map_err(|e| e.to_string())? == 1;
    let critical_hold = cand.is_critical_security_affecting(&[installed_version])
        || approved.as_ref().is_some_and(|(_, v)| cand.is_critical_security_affecting(&[v]));
    let (notice_state, snooze_until): (&str, Option<i64>) = if skipped {
        ("skipped", None)
    } else if approved.is_some() && critical_hold {
        ("noticed", None)
    } else if approved.is_some() && cand.severity == "routine" {
        ("newer_available", Some(now + DAY))
    } else {
        ("noticed", None)
    };
    if approved.is_some() && critical_hold && !skipped {
        let (digest, _) = approved.as_ref().unwrap();
        tx.execute("UPDATE notices SET state='held',hold_reason='critical_security_affected' WHERE installation=? AND identity_digest=?",
            params![installation, digest]).map_err(|e| e.to_string())?;
    }
    tx.execute(
        "INSERT INTO notices(installation,identity_digest,version,tag,commit_sha,platform,severity,category,metadata_sequence,metadata_digest,artifact_sha256,manifest_digest,notes,state,first_noticed_at,snooze_until,identity_json) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![installation, cand.identity_digest, cand.version, cand.tag, cand.commit, cand.platform,
            cand.severity, cand.category, cand.sequence as i64, cand.metadata_digest, cand.artifact_sha256,
            cand.manifest_digest, cand.notes, notice_state, now, snooze_until, cand.to_json().to_string()])
        .map_err(|e| e.to_string())?;
    tx.execute("UPDATE installations SET highest_sequence=?,highest_metadata_digest=?,highest_version=?,updated_at=? WHERE installation=?",
        params![cand.sequence as i64, cand.metadata_digest, cand.version, now, installation]).map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    let mut notice = get_notice(state, installation, &cand.identity_digest)?;
    let major = crate::release_discovery::version_major(&cand.version).unwrap_or(0);
    let installed_major = crate::release_discovery::version_major(installed_version).unwrap_or(0);
    notice["majorChange"] = json!(major > installed_major);
    Ok(notice)
}

pub(crate) fn get_notice(state: &Path, installation: &str, identity_digest: &str) -> Result<Value, String> {
    let db = open_existing(state)?.ok_or("not_approved")?;
    db.query_row(&format!("SELECT {NOTICE_COLS} FROM notices WHERE installation=? AND identity_digest=?"),
        params![installation, identity_digest], notice_json).map_err(|_| "notice_not_found".to_string())
}

/// Run one claimed check. `fetch` returns metadata candidates only and is
/// called at most once, only after a successful claim.
pub(crate) fn run_check<F: FnOnce() -> Result<Vec<Candidate>, String>>(
    state: &Path, installation: &str, installed_version: &str, trigger: &str, now: i64,
    jitter: Option<i64>, fetch: F,
) -> Result<Value, String> {
    match claim_check(state, installation, trigger, now, jitter)? {
        Claim::Acquired(check_id) => {
            match fetch() {
                Ok(cands) => {
                    let mut stored = Vec::new();
                    let mut errors = Vec::new();
                    for cand in &cands {
                        match store_candidate(state, installation, installed_version, cand, now) {
                            Ok(v) => stored.push(v),
                            Err(e) => errors.push(json!({"version": cand.version, "error": e})),
                        }
                    }
                    let seen = cands.len() as i64;
                    finish_check(state, installation, check_id, now, true, None, seen)?;
                    Ok(json!({"outcome":"success","releasesSeen":seen,"stored":stored,"errors":errors}))
                }
                Err(e) => {
                    finish_check(state, installation, check_id, now, false, Some(&e), 0)?;
                    Ok(json!({"outcome":"failure","error":e}))
                }
            }
        }
        Claim::InProgress => Ok(json!({"outcome":"in_progress"})),
        Claim::NotDue => Ok(json!({"outcome":"not_due"})),
        Claim::Disabled => Ok(json!({"outcome":"disabled"})),
        Claim::Backoff => Ok(json!({"outcome":"backoff"})),
    }
}

pub(crate) fn freshness(state: &Path, installation: &str) -> Result<Freshness, String> {
    let Some(db) = open_existing(state)? else { return Ok(Freshness::default()); };
    let row: Option<(Option<i64>, Option<String>, Option<String>)> = db.query_row(
        "SELECT highest_sequence,highest_metadata_digest,highest_version FROM installations WHERE installation=?",
        [installation], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional().map_err(|e| e.to_string())?;
    Ok(match row {
        Some((seq, digest, version)) => Freshness {
            highest_sequence: seq.map(|v| v.max(0) as u64), highest_metadata_digest: digest, highest_version: version,
        },
        None => Freshness::default(),
    })
}

fn a_freshness(state: &Path, installation: &str) -> Result<crate::release_verify::Freshness, String> {
    let f = freshness(state, installation)?;
    Ok(crate::release_verify::Freshness {
        highest_sequence: f.highest_sequence,
        highest_metadata_digest: f.highest_metadata_digest,
        highest_version: f.highest_version,
    })
}

/// Verify one signed metadata envelope with Lane A and store the resulting
/// candidate. Trust comes from the compiled production store or the
/// fixture override file, never from the download. Returns the stored
/// notice JSON.
pub(crate) fn verify_and_store_candidate(
    state: &Path, installation: &str, installed_version: &str, raw_envelope: &[u8],
    trust: &crate::release_metadata::TrustStore, now: i64,
) -> Result<Value, String> {
    let fresh = a_freshness(state, installation)?;
    let now_time = UNIX_EPOCH + std::time::Duration::from_secs(now.max(0) as u64);
    let verified = crate::release_verify::verify_envelope(raw_envelope, trust, now_time, &fresh, installed_version)?;
    let cand = Candidate::from_verified(&verified)?;
    store_candidate(state, installation, installed_version, &cand, now)
}

fn host_platform() -> Option<String> {
    let platform = if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        return None;
    };
    Some(format!("{}-{}", platform, std::env::consts::ARCH))
}

/// Verify each `(release tag, envelope)` and split host-platform candidates
/// from releases no longer on offer, which are reported with their reason. Any
/// other rejection, or nothing but skipped releases, is an error.
pub(crate) fn select_candidates(
    envelopes: &[(String, Vec<u8>)], trust: &crate::release_metadata::TrustStore, now: i64,
    fresh: &crate::release_verify::Freshness, installed_version: &str,
) -> Result<(Vec<Candidate>, Vec<Value>), String> {
    let now_time = UNIX_EPOCH + std::time::Duration::from_secs(now.max(0) as u64);
    let host = host_platform();
    let (mut out, mut skipped, mut current) = (Vec::new(), Vec::new(), false);
    let mut first_skip = None;
    for (tag, raw) in envelopes {
        match crate::release_verify::verify_envelope(raw, trust, now_time, fresh, installed_version) {
            Ok(verified) => {
                current = true;
                if host.as_deref() == Some(verified.payload.platform.as_str()) {
                    out.push(Candidate::from_verified(&verified)?);
                }
            }
            // Authentic and unexpired, so the feed is live and this install is up to date.
            Err(e) if e == crate::release_verify::NOT_NEWER => current = true,
            Err(e) if crate::release_verify::no_longer_offered(&e) => {
                skipped.push(json!({"tag": tag, "error": e}));
                first_skip.get_or_insert(e);
            }
            Err(e) => return Err(e),
        }
    }
    match first_skip {
        Some(e) if !current => Err(e),
        _ => Ok((out, skipped)),
    }
}

/// Fetch signed metadata envelopes from published releases, verify each with
/// Lane A, and return candidates for this host platform and the skipped
/// releases. Unsigned release listings alone never create a candidate; a
/// forged or malformed envelope fails the whole fetch closed. No package bytes
/// are downloaded.
pub(crate) fn fetch_signed_candidates(
    state: &Path, installation: &str, installed_version: &str, now: i64,
) -> Result<(Vec<Candidate>, Vec<Value>), String> {
    let trust = crate::release_metadata::TrustStore::from_env()?;
    if trust.is_empty() { return Err("release trust contains no keys".into()); }
    let (_, envelopes) = fetch_signed_envelopes()?;
    select_candidates(&envelopes, &trust, now, &a_freshness(state, installation)?, installed_version)
}

/// The release list and each `(release tag, signed metadata envelope)`.
/// Nothing here is verified yet.
pub(crate) fn fetch_signed_envelopes() -> Result<(Value, Vec<(String, Vec<u8>)>), String> {
    // Controlled local feed (tests/acceptance only): same signed
    // verification path, private directory instead of GitHub HTTPS.
    // Every lookup/read is appended to `<feed>/access.log` so tests can
    // prove one lookup and zero artifact reads before consent.
    let feed = controlled_feed_dir()?;
    let releases = match &feed {
        Some(dir) => {
            feed_delay();
            feed_log(dir, "lookup releases.json");
            let raw_list = feed_read(dir, "releases.json", 512 * 1024)?;
            crate::release_discovery::read_releases(std::io::Cursor::new(raw_list))?
        }
        None => crate::release_discovery::fetch_releases()?,
    };
    let mut envelopes = Vec::new();
    for release in releases.as_array().into_iter().flatten() {
        let tag = release["tag_name"].as_str().unwrap_or("unknown");
        for asset in release["assets"].as_array().into_iter().flatten() {
            if asset["name"].as_str() != Some(METADATA_ASSET_NAME) { continue; }
            let raw = match &feed {
                Some(dir) => {
                    let raw = feed_read(dir, METADATA_ASSET_NAME, 64 * 1024)?;
                    feed_log(dir, &format!("metadata {METADATA_ASSET_NAME}"));
                    raw
                }
                None => {
                    let id = asset["id"].as_u64().ok_or("release metadata asset has no id")?;
                    crate::release_identity::fetch_asset(id)?
                }
            };
            envelopes.push((tag.to_owned(), raw));
        }
    }
    Ok((releases, envelopes))
}

/// One claimed signed-metadata check shared by the CLI and the console:
/// claim once, fetch+verify signed envelopes only, store candidates, and
/// finish the check exactly once. Mirrors `run_check` outcome shapes.
pub(crate) fn run_signed_check(
    state: &Path, installation: &str, installed_version: &str, trigger: &str, now: i64,
) -> Result<Value, String> {
    match claim_check(state, installation, trigger, now, None)? {
        Claim::Acquired(check_id) => {
            match fetch_signed_candidates(state, installation, installed_version, now) {
                Ok((cands, skipped)) => {
                    let mut stored = Vec::new();
                    let mut errors = Vec::new();
                    for cand in &cands {
                        match store_candidate(state, installation, installed_version, cand, now) {
                            Ok(v) => stored.push(v),
                            Err(e) => errors.push(json!({"version": cand.version, "error": e})),
                        }
                    }
                    let seen = cands.len() as i64;
                    finish_check(state, installation, check_id, now, true, None, seen)?;
                    Ok(json!({"outcome":"success","releasesSeen":seen,"stored":stored,"errors":errors,"skipped":skipped}))
                }
                Err(e) => {
                    finish_check(state, installation, check_id, now, false, Some(&e), 0)?;
                    Ok(json!({"outcome":"failure","error":e}))
                }
            }
        }
        Claim::InProgress => Ok(json!({"outcome":"in_progress"})),
        Claim::NotDue => Ok(json!({"outcome":"not_due"})),
        Claim::Disabled => Ok(json!({"outcome":"disabled"})),
        Claim::Backoff => Ok(json!({"outcome":"backoff"})),
    }
}

/// Start one quiet background checker for the lifetime of the owner service.
/// Claiming in the persistent store coordinates this worker with manual checks
/// and with other service processes for the same installation.
pub(crate) fn start_scheduled_checks() {
    let _ = std::thread::Builder::new().name("release-checks".into()).spawn(|| loop {
        if crate::release_metadata::TrustStore::from_env().is_ok_and(|trust| !trust.is_empty()) {
            if let (Ok(state), Ok(installation), Ok(installed)) = (
                owner_state_dir(), default_installation(), crate::owner_tools::installed_version(),
            ) {
                let _ = run_signed_check(&state, &installation, installed, "scheduled", release_now());
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(60));
    });
}

/// Human-facing summary for CLI/console. Pure read: creates nothing.
pub(crate) fn list_notice(state: &Path, installation: &str, installed_version: &str, now: i64) -> Result<Value, String> {
    let base = json!({
        "currentVersion": installed_version, "installedVersion": installed_version,
        "enabled": true, "jitterSeconds": 0, "lastCheckAt": null, "nextCheckAt": null,
        "failureCount": 0, "backoffUntil": null, "pending": [], "approved": null,
        "skippedVersions": [], "available": false, "lastUpdate": null,
    });
    let Some(db) = open_existing(state)? else { return Ok(base); };
    let inst: Option<(i32, i64, Option<i64>, Option<i64>, i64, Option<i64>)> = db.query_row(
        "SELECT enabled,jitter_seconds,last_check_at,next_check_at,failure_count,backoff_until FROM installations WHERE installation=?",
        [installation], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
        .optional().map_err(|e| e.to_string())?;
    let Some((enabled, jitter, last_check, next_check, failures, backoff)) = inst else { return Ok(base); };
    let mut stmt = db.prepare(&format!(
        "SELECT {NOTICE_COLS} FROM notices WHERE installation=? AND state IN ('noticed','snoozed','newer_available','held') ORDER BY first_noticed_at"
    )).map_err(|e| e.to_string())?;
    let rows = stmt.query_map([installation], notice_json).map_err(|e| e.to_string())?;
    let mut pending = Vec::new();
    let installed_major = crate::release_discovery::version_major(installed_version).unwrap_or(0);
    for row in rows {
        let mut v = row.map_err(|e| e.to_string())?;
        if !is_newer(v["version"].as_str().unwrap_or(""), installed_version) { continue; }
        let due = v["state"] == "noticed" || v["state"] == "held"
            || (v["state"] == "snoozed" && v["snoozeUntil"].as_i64().is_some_and(|u| now >= u));
        let major = crate::release_discovery::version_major(v["version"].as_str().unwrap_or("0.0.0")).unwrap_or(0);
        v["visible"] = json!(due);
        v["reminderDeferred"] = json!(!due);
        v["majorChange"] = json!(major > installed_major);
        pending.push(v);
    }
    let approved: Option<Value> = db.query_row(&format!(
        "SELECT {NOTICE_COLS} FROM notices WHERE installation=? AND state='approved' ORDER BY decided_at DESC LIMIT 1"),
        [installation], notice_json).optional().map_err(|e| e.to_string())?;
    let approved = approved.filter(|v| is_newer(v["version"].as_str().unwrap_or(""), installed_version));
    let last_update: Option<Value> = db.query_row(&format!(
        "SELECT {NOTICE_COLS} FROM notices WHERE installation=? AND state IN ('activated','failed') ORDER BY decided_at DESC LIMIT 1"),
        [installation], notice_json).optional().map_err(|e| e.to_string())?;
    // A failure stops mattering once that version is installed anyway.
    let mut last_update = last_update.filter(|v| v["state"] == "activated" || is_newer(v["version"].as_str().unwrap_or(""), installed_version));
    if let Some(last) = last_update.as_mut().filter(|v| v["state"] == "failed") {
        // Offered again while its metadata is valid and nothing newer replaces it.
        let version = last["version"].as_str().unwrap_or("");
        let replaced = pending.iter().chain(&approved).any(|n| is_newer(n["version"].as_str().unwrap_or(""), version));
        let expires = pending_candidate(state, installation, last["identityDigest"].as_str().unwrap_or(""))?.expires_at;
        last["retryable"] = json!(!replaced && expires > now);
    }
    let mut stmt = db.prepare("SELECT version FROM skipped_versions WHERE installation=? ORDER BY version").map_err(|e| e.to_string())?;
    let skipped: Vec<String> = stmt.query_map([installation], |r| r.get(0)).map_err(|e| e.to_string())?
        .collect::<Result<_, _>>().map_err(|e| e.to_string())?;
    Ok(json!({
        "currentVersion": installed_version, "installedVersion": installed_version,
        "enabled": enabled == 1, "jitterSeconds": jitter, "lastCheckAt": last_check,
        "nextCheckAt": next_check, "failureCount": failures, "backoffUntil": backoff,
        "pending": pending, "approved": approved, "skippedVersions": skipped, "available": true,
        "lastUpdate": last_update,
    }))
}

/// Atomically claim a human display. A snoozed notice becomes eligible again
/// when its deadline passes; only one concurrent caller can claim each display.
pub(crate) fn mark_notified(state: &Path, installation: &str, identity_digest: &str, now: i64) -> Result<bool, String> {
    let _lock = lock(state)?;
    let db = open_store(state)?;
    let changed = db.execute("UPDATE notices SET last_notified_at=?, state=CASE WHEN state='snoozed' THEN 'noticed' ELSE state END WHERE installation=? AND identity_digest=? AND state IN ('noticed','held','snoozed') AND (state!='snoozed' OR snooze_until<=?) AND (state='snoozed' OR last_notified_at IS NULL) AND EXISTS (SELECT 1 FROM installations WHERE installation=? AND enabled=1)",
        params![now, installation, identity_digest, now, installation]).map_err(|e| e.to_string())?;
    Ok(changed == 1)
}

pub(crate) fn snooze(state: &Path, installation: &str, identity_digest: &str, now: i64, surface: Surface) -> Result<Value, String> {
    let _lock = lock(state)?;
    let mut db = open_store(state)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    let changed = tx.execute("UPDATE notices SET state='snoozed',snooze_until=?,decided_at=?,last_notified_at=NULL WHERE installation=? AND identity_digest=? AND state IN ('noticed','snoozed','newer_available')",
        params![now + DAY, now, installation, identity_digest]).map_err(|e| e.to_string())?;
    if changed != 1 { return Err("notice_not_snoozable".into()); }
    decision(&tx, installation, Some(identity_digest), "snooze", now, surface, &json!({"snoozeUntil": now + DAY}))?;
    tx.commit().map_err(|e| e.to_string())?;
    get_notice(state, installation, identity_digest)
}

pub(crate) fn skip_version(state: &Path, installation: &str, identity_digest: &str, now: i64, surface: Surface) -> Result<Value, String> {
    let _lock = lock(state)?;
    let mut db = open_store(state)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    let version: String = tx.query_row("SELECT version FROM notices WHERE installation=? AND identity_digest=?",
        params![installation, identity_digest], |r| r.get(0)).optional().map_err(|e| e.to_string())?
        .ok_or("notice_not_found")?;
    tx.execute("INSERT OR IGNORE INTO skipped_versions VALUES(?,?,?)", params![installation, version, now]).map_err(|e| e.to_string())?;
    tx.execute("UPDATE notices SET state='skipped',skipped_at=?,decided_at=? WHERE installation=? AND identity_digest=?",
        params![now, now, installation, identity_digest]).map_err(|e| e.to_string())?;
    decision(&tx, installation, Some(identity_digest), "skip", now, surface, &json!({"version": version}))?;
    tx.commit().map_err(|e| e.to_string())?;
    get_notice(state, installation, identity_digest)
}

/// Cancel a release before activation. Survives restart; Lane B2 approval
/// revocation rides on the same notice state.
pub(crate) fn cancel_release(state: &Path, installation: &str, identity_digest: &str, now: i64, surface: Surface) -> Result<Value, String> {
    let _lock = lock(state)?;
    let mut db = open_store(state)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    let changed = tx.execute("UPDATE notices SET state='cancelled',cancelled_at=?,decided_at=? WHERE installation=? AND identity_digest=? AND state NOT IN ('activated')",
        params![now, now, installation, identity_digest]).map_err(|e| e.to_string())?;
    if changed != 1 { return Err("notice_not_cancellable".into()); }
    tx.execute("UPDATE approvals SET state='cancelled',detail_json=? WHERE installation=? AND identity_digest=? AND state='approved'",
        params![json!({"reason":"cancelled"}).to_string(), installation, identity_digest]).map_err(|e| e.to_string())?;
    decision(&tx, installation, Some(identity_digest), "cancel", now, surface, &json!(null))?;
    tx.commit().map_err(|e| e.to_string())?;
    get_notice(state, installation, identity_digest)
}


/// Console mutation entry point. Actions: check|snooze|skip|cancel.
/// Returns short error codes (`invalid_request`, `notice_not_found`) or a
/// descriptive store error; the server maps codes, never leaking details.
pub(crate) fn console_action(
    state: &Path, installation: &str, installed_version: &str, action: &str, data: &Value, now: i64,
) -> Result<Value, String> {
    let obj = data.as_object().ok_or("invalid_request")?;
    match action {
        "check" => {
            if !obj.is_empty() { return Err("invalid_request".into()); }
            // Signed-metadata-only check (Lane A verification in
            // `run_signed_check`); unsigned listings never create notices
            // and no package bytes are fetched before consent.
            let outcome = run_signed_check(state, installation, installed_version, "console", now)?;
            if outcome["outcome"] == "success" {
                let mut out = list_notice(state, installation, installed_version, now)?;
                out["checkOutcome"] = json!("success");
                out["releasesSeen"] = outcome["releasesSeen"].clone();
                out["skipped"] = outcome["skipped"].clone();
                Ok(out)
            } else {
                Ok(outcome)
            }
        }
        "snooze" | "skip" | "cancel" => {
            if obj.len() != 1 { return Err("invalid_request".into()); }
            let digest = obj.get("identityDigest").and_then(Value::as_str)
                .filter(|d| !d.is_empty() && d.len() <= 128).ok_or("invalid_request")?;
            match action {
                "snooze" => snooze(state, installation, digest, now, Surface::Console),
                "skip" => skip_version(state, installation, digest, now, Surface::Console),
                _ => cancel_release(state, installation, digest, now, Surface::Console),
            }
        }
        "approve" | "switch" => {
            if obj.len() != 3 { return Err("invalid_request".into()); }
            let digest = obj.get("identityDigest").and_then(Value::as_str)
                .filter(|d| !d.is_empty() && d.len() <= 128).ok_or("invalid_request")?;
            let version = obj.get("version").and_then(Value::as_str)
                .filter(|v| !v.is_empty() && v.len() <= 64).ok_or("invalid_request")?;
            if obj.get("confirm").and_then(Value::as_bool) != Some(true) { return Err("invalid_request".into()); }
            require_newer(state, installation, digest, installed_version).map_err(|_| "invalid_request")?;
            let approval = if action == "approve" {
                approve_console(state, installation, digest, version, true, now)?
            } else {
                switch_console(state, installation, digest, version, true, now)?
            };
            Ok(approval.to_json())
        }
        "keep" => {
            if obj.len() != 1 { return Err("invalid_request".into()); }
            let digest = obj.get("identityDigest").and_then(Value::as_str)
                .filter(|d| !d.is_empty() && d.len() <= 128).ok_or("invalid_request")?;
            Ok(keep_approval(state, installation, digest, now, Surface::Console)?)
        }
        _ => Err("invalid_request".into()),
    }
}


/// One verified-release approval bound to installation, device and the
/// exact identity digest. Created only through `approve_verified`.
#[derive(Clone, Debug)]
pub(crate) struct Approval {
    pub installation: String,
    pub identity_digest: String,
    pub version: String,
    pub tag: String,
    pub commit: String,
    pub platform: String,
    pub artifact_sha256: String,
    pub manifest_digest: String,
    pub metadata_digest: String,
    pub device: String,
    pub nonce: String,
    pub approved_at: i64,
    pub surface: String,
    pub state: String,
}
impl Approval {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "installation": self.installation, "identityDigest": self.identity_digest,
            "version": self.version, "tag": self.tag, "commit": self.commit,
            "platform": self.platform, "artifactSha256": self.artifact_sha256,
            "manifestDigest": self.manifest_digest, "metadataDigest": self.metadata_digest,
            "device": self.device, "nonce": self.nonce, "approvedAt": self.approved_at,
            "surface": self.surface, "state": self.state,
        })
    }
}

fn approval_from_row(row: &rusqlite::Row) -> rusqlite::Result<Approval> {
    Ok(Approval {
        installation: row.get(0)?, identity_digest: row.get(1)?, version: row.get(2)?,
        tag: row.get(3)?, commit: row.get(4)?, platform: row.get(5)?,
        artifact_sha256: row.get(6)?, manifest_digest: row.get(7)?, metadata_digest: row.get(8)?,
        device: row.get(9)?, nonce: row.get(10)?, approved_at: row.get(11)?,
        surface: row.get(12)?, state: row.get(13)?,
    })
}
const APPROVAL_COLS: &str = "installation,identity_digest,version,tag,commit_sha,platform,artifact_sha256,manifest_digest,metadata_digest,device,nonce,approved_at,surface,state";

pub(crate) fn pending_candidate(state: &Path, installation: &str, identity_digest: &str) -> Result<Candidate, String> {
    let db = open_existing(state)?.ok_or("notice_not_found")?;
    let raw: String = db.query_row("SELECT identity_json FROM notices WHERE installation=? AND identity_digest=?",
        params![installation, identity_digest], |r| r.get(0)).optional().map_err(|e| e.to_string())?
        .ok_or("notice_not_found")?;
    let value: Value = serde_json::from_str(&raw).map_err(|_| "identity_changed".to_string())?;
    Candidate::from_stored_json(&value)
}

fn notice_row(tx: &Connection, installation: &str, identity_digest: &str) -> Result<(String, Option<String>, String), String> {
    tx.query_row("SELECT state,hold_reason,identity_json FROM notices WHERE installation=? AND identity_digest=?",
        params![installation, identity_digest], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional().map_err(|e| e.to_string())?
        .ok_or_else(|| "notice_not_found".to_string())
}

fn check_identity(stored_json: &str, cand: &Candidate) -> Result<(), String> {
    let stored: Value = serde_json::from_str(stored_json).map_err(|_| "identity_changed".to_string())?;
    let same = stored["identityDigest"].as_str() == Some(cand.identity_digest.as_str())
        && stored["version"].as_str() == Some(cand.version.as_str())
        && stored["commit"].as_str() == Some(cand.commit.as_str())
        && stored["artifactSha256"].as_str() == Some(cand.artifact_sha256.as_str())
        && stored["manifestDigest"].as_str() == Some(cand.manifest_digest.as_str())
        && stored["metadataDigest"].as_str() == Some(cand.metadata_digest.as_str());
    if same { Ok(()) } else { Err("identity_changed".into()) }
}

/// Insert the approval and mark the notice approved. Caller holds the tx
/// and has already resolved any prior approval (supersede/switch).
fn approve_inner(tx: &Connection, state: &Path, installation: &str, cand: &Candidate, surface: Surface, now: i64, detail: &Value) -> Result<Approval, String> {
    let device: String = tx.query_row("SELECT device FROM installations WHERE installation=?",
        [installation], |r| r.get(0)).map_err(|e| e.to_string())?;
    let nonce = crate::release_consent::random_hex()?;
    // One approval row per release: a failed one moves into the audit history.
    let mut detail = detail.clone();
    if let Some(failed) = tx.query_row(&format!("SELECT {APPROVAL_COLS} FROM approvals WHERE installation=? AND identity_digest=? AND state='failed'"),
        params![installation, cand.identity_digest], approval_from_row).optional().map_err(|e| e.to_string())? {
        detail["previousApproval"] = failed.to_json();
        tx.execute("DELETE FROM approvals WHERE installation=? AND identity_digest=?",
            params![installation, cand.identity_digest]).map_err(|e| e.to_string())?;
    }
    tx.execute("INSERT INTO approvals VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![installation, cand.identity_digest, cand.version, cand.tag, cand.commit, cand.platform,
            cand.artifact_sha256, cand.manifest_digest, cand.metadata_digest, device.clone(), nonce.clone(),
            now, surface.as_str(), "approved", detail.to_string()]).map_err(|e| e.to_string())?;
    tx.execute("UPDATE notices SET state='approved',hold_reason=NULL,snooze_until=NULL,decided_at=? WHERE installation=? AND identity_digest=?",
        params![now, installation, cand.identity_digest]).map_err(|e| e.to_string())?;
    decision(tx, installation, Some(&cand.identity_digest), "approve", now, surface, &detail)?;
    let _ = state;
    Ok(Approval {
        installation: installation.to_string(), identity_digest: cand.identity_digest.clone(),
        version: cand.version.clone(), tag: cand.tag.clone(), commit: cand.commit.clone(),
        platform: cand.platform.clone(), artifact_sha256: cand.artifact_sha256.clone(),
        manifest_digest: cand.manifest_digest.clone(), metadata_digest: cand.metadata_digest.clone(),
        device, nonce, approved_at: now, surface: surface.as_str().to_string(), state: "approved".into(),
    })
}

fn active_approval(tx: &Connection, installation: &str) -> Result<Option<(String, String, Option<String>)>, String> {
    // (identity_digest, state_of_notice, hold_reason) for notices in approved/held state.
    tx.query_row("SELECT identity_digest,state,hold_reason FROM notices WHERE installation=? AND state IN ('approved','held') ORDER BY decided_at DESC LIMIT 1",
        [installation], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional().map_err(|e| e.to_string())
}

/// Record a verified-release approval after the caller has collected the
/// surface-specific confirmation (typed answers in `release_consent`, or
/// session+CSRF+confirm in the console). Never accepts agent assertions:
/// there is no approval field on any task/MCP/HTTP request path.
pub(crate) fn approve_verified(state: &Path, installation: &str, cand: &Candidate, surface: Surface, now: i64) -> Result<Approval, String> {
    if cand.expires_at <= now { return Err("expired".into()); }
    let _lock = lock(state)?;
    let mut db = open_store(state)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    ensure_installation(&tx, state, installation, now, None)?;
    let (notice_state, hold_reason, stored) = notice_row(&tx, installation, &cand.identity_digest)?;
    check_identity(&stored, cand)?;
    match notice_state.as_str() {
        "cancelled" => return Err("cancelled".into()),
        // A rolled-back release may be approved again, by the same confirmation.
        "skipped" | "superseded" | "activated" => return Err("not_approved".into()),
        _ => {}
    }
    if let Some((existing, existing_state, existing_hold)) = active_approval(&tx, installation)? {
        if existing == cand.identity_digest && existing_state == "approved" {
            let approval = tx.query_row(&format!("SELECT {APPROVAL_COLS} FROM approvals WHERE installation=? AND identity_digest=? AND state='approved'"),
                params![installation, existing], approval_from_row).optional().map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
            return approval.ok_or_else(|| "not_approved".to_string());
        }
        if existing_state == "held" && existing_hold.as_deref() == Some("critical_security_affected") {
            tx.execute("UPDATE approvals SET state='superseded',detail_json=? WHERE installation=? AND identity_digest=? AND state='approved'",
                params![json!({"reason":"superseded_by_critical_security"}).to_string(), installation, existing]).map_err(|e| e.to_string())?;
            tx.execute("UPDATE notices SET state='superseded',hold_reason=NULL,decided_at=? WHERE installation=? AND identity_digest=?",
                params![now, installation, existing]).map_err(|e| e.to_string())?;
        } else {
            return Err("another_approval_pending".into());
        }
    }
    let _ = (notice_state, hold_reason);
    let approval = approve_inner(&tx, state, installation, cand, surface, now, &json!(null))?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(approval)
}

/// Switch an existing approval to a newer release. The old approval is
/// cancelled with reason `switched`; silence before this call keeps it intact.
pub(crate) fn switch_approval(state: &Path, installation: &str, cand: &Candidate, surface: Surface, now: i64) -> Result<Approval, String> {
    if cand.expires_at <= now { return Err("expired".into()); }
    let _lock = lock(state)?;
    let mut db = open_store(state)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    ensure_installation(&tx, state, installation, now, None)?;
    let (notice_state, _, stored) = notice_row(&tx, installation, &cand.identity_digest)?;
    check_identity(&stored, cand)?;
    if matches!(notice_state.as_str(), "cancelled" | "skipped" | "superseded" | "activated") {
        return Err("not_approved".into());
    }
    if let Some((existing, _, _)) = active_approval(&tx, installation)? {
        if existing != cand.identity_digest {
            tx.execute("UPDATE approvals SET state='cancelled',detail_json=? WHERE installation=? AND identity_digest=? AND state='approved'",
                params![json!({"reason":"switched"}).to_string(), installation, existing]).map_err(|e| e.to_string())?;
            tx.execute("UPDATE notices SET state='superseded',decided_at=? WHERE installation=? AND identity_digest=?",
                params![now, installation, existing]).map_err(|e| e.to_string())?;
            decision(&tx, installation, Some(&existing), "switch", now, surface, &json!({"to": cand.identity_digest}))?;
        }
    }
    let approval = approve_inner(&tx, state, installation, cand, surface, now, &json!({"switched": true}))?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(approval)
}

/// Keep the current approval and record the newer candidate as kept.
/// The approved update is never blocked by this decision.
pub(crate) fn keep_approval(state: &Path, installation: &str, identity_digest: &str, now: i64, surface: Surface) -> Result<Value, String> {
    let _lock = lock(state)?;
    let mut db = open_store(state)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    if active_approval(&tx, installation)?.is_none() { return Err("not_approved".into()); }
    let changed = tx.execute("UPDATE notices SET state='kept_current',decided_at=? WHERE installation=? AND identity_digest=? AND state IN ('newer_available','noticed','snoozed')",
        params![now, installation, identity_digest]).map_err(|e| e.to_string())?;
    if changed != 1 { return Err("notice_not_found".into()); }
    decision(&tx, installation, Some(identity_digest), "keep", now, surface, &json!(null))?;
    tx.commit().map_err(|e| e.to_string())?;
    get_notice(state, installation, identity_digest)
}

pub(crate) fn approve_console(state: &Path, installation: &str, identity_digest: &str, version: &str, confirm: bool, now: i64) -> Result<Approval, String> {
    if !confirm { return Err("invalid_request".into()); }
    let cand = pending_candidate(state, installation, identity_digest)?;
    if cand.version != version { return Err("invalid_request".into()); }
    approve_verified(state, installation, &cand, Surface::Console, now)
}

pub(crate) fn switch_console(state: &Path, installation: &str, identity_digest: &str, version: &str, confirm: bool, now: i64) -> Result<Approval, String> {
    if !confirm { return Err("invalid_request".into()); }
    let cand = pending_candidate(state, installation, identity_digest)?;
    if cand.version != version { return Err("invalid_request".into()); }
    switch_approval(state, installation, &cand, Surface::Console, now)
}

/// Re-read under lock and authorize activation of one exact identity.
/// Error codes: `not_approved`, `cancelled`, `superseded`,
/// `hold_critical_security`, `identity_changed`, `expired`,
/// `foreign_installation`. Lane C calls this before closing admission and
/// again immediately before activation.
pub(crate) fn approval_for_activation(state: &Path, installation: &str, identity_digest: &str, now: i64) -> Result<Approval, String> {
    let _lock = lock(state)?;
    let db = open_store(state)?;
    let foreign: Option<String> = db.query_row("SELECT installation FROM approvals WHERE identity_digest=? ORDER BY installation=? DESC LIMIT 1",
        params![identity_digest, installation], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
    if let Some(owner) = foreign {
        if owner != installation { return Err("foreign_installation".into()); }
    }
    let (notice_state, hold_reason, stored) = match notice_row(&db, installation, identity_digest) {
        Ok(row) => row,
        Err(e) if e == "notice_not_found" => return Err("not_approved".into()),
        Err(e) => return Err(e),
    };
    let approval = db.query_row(&format!("SELECT {APPROVAL_COLS} FROM approvals WHERE installation=? AND identity_digest=?"),
        params![installation, identity_digest], approval_from_row).optional().map_err(|e| e.to_string())?
        .ok_or("not_approved")?;
    match approval.state.as_str() {
        "approved" => {}
        "cancelled" => return Err("cancelled".into()),
        "superseded" => return Err("superseded".into()),
        _ => return Err("not_approved".into()),
    }
    if notice_state == "held" || (notice_state == "approved" && hold_reason.as_deref() == Some("critical_security_affected")) {
        return Err("hold_critical_security".into());
    }
    if notice_state == "cancelled" { return Err("cancelled".into()); }
    if notice_state == "superseded" { return Err("superseded".into()); }
    if notice_state != "approved" { return Err("not_approved".into()); }
    // Download, prepare and apply all pass here: none of them may downgrade.
    let installed = crate::owner_tools::installed_version()?;
    if !is_newer(&approval.version, installed) {
        return Err(format!("not_newer: approved release {} is not newer than the installed version {installed}", approval.version));
    }
    let stored_value: Value = serde_json::from_str(&stored).map_err(|_| "identity_changed".to_string())?;
    if stored_value["identityDigest"].as_str() != Some(identity_digest)
        || stored_value["artifactSha256"].as_str() != Some(approval.artifact_sha256.as_str())
        || stored_value["manifestDigest"].as_str() != Some(approval.manifest_digest.as_str())
        || stored_value["metadataDigest"].as_str() != Some(approval.metadata_digest.as_str()) {
        return Err("identity_changed".into());
    }
    if stored_value["expiresAt"].as_i64().is_none_or(|e| e <= now) { return Err("expired".into()); }
    let device: String = db.query_row("SELECT device FROM installations WHERE installation=?",
        [installation], |r| r.get(0)).map_err(|e| e.to_string())?;
    if device != approval.device { return Err("foreign_installation".into()); }
    Ok(approval)
}

/// Resolve an approval by its manifest digest + commit (the join Lane C's
/// native binding carries) and authorize activation by exact identity.
/// Same named errors as `approval_for_activation`.
pub(crate) fn approval_for_activation_by_manifest(
    state: &Path, installation: &str, manifest_digest: &str, commit: &str, now: i64,
) -> Result<Approval, String> {
    let digest: Option<String> = {
        let db = open_existing(state)?.ok_or("not_approved")?;
        db.query_row(
            "SELECT identity_digest FROM approvals WHERE installation=? AND manifest_digest=? AND commit_sha=? ORDER BY approved_at DESC LIMIT 1",
            params![installation, manifest_digest, commit],
            |r| r.get(0),
        ).optional().map_err(|e| e.to_string())?
    };
    let digest = digest.ok_or("not_approved")?;
    approval_for_activation(state, installation, &digest, now)
}

/// The approved signed candidate joined by manifest digest + commit.
pub(crate) fn approved_candidate_by_manifest(
    state: &Path, installation: &str, manifest_digest: &str, commit: &str, now: i64,
) -> Result<(Approval, Candidate), String> {
    let approval = approval_for_activation_by_manifest(state, installation, manifest_digest, commit, now)?;
    let cand = pending_candidate(state, installation, &approval.identity_digest)?;
    Ok((approval, cand))
}

pub(crate) const HOW_TO_APPROVE: &str = "approve this exact release first: run `agent-relay release updates --check`, `agent-relay release approve-release`, then `agent-relay release install`";

/// Refuse a release nobody approved before anything looks it up. The exact
/// manifest and commit are still checked against the approval afterwards.
pub(crate) fn require_approved_tag(state: &Path, installation: &str, tag: &str) -> Result<(), String> {
    let approved = match open_existing(state)? {
        Some(db) => db.query_row("SELECT EXISTS(SELECT 1 FROM approvals WHERE installation=? AND tag=? AND state='approved')",
            params![installation, tag], |r| r.get::<_, bool>(0)).map_err(|e| e.to_string())?,
        None => false,
    };
    if approved { Ok(()) } else { Err(format!("not_approved: {HOW_TO_APPROVE}")) }
}

/// Human-surface gate: a hint may be shown only on an interactive TTY with
/// no pending release hidden by JSON/script/MCP/worker context.
pub(crate) fn should_hint(stdin_tty: bool, stderr_tty: bool, explicit_json: bool, is_mcp: bool, worker_context: bool, pending_visible: bool) -> bool {
    stdin_tty && stderr_tty && !explicit_json && !is_mcp && !worker_context && pending_visible
}

fn parse_rfc3339(text: &str) -> Result<i64, String> {
    // Accept YYYY-MM-DDTHH:MM:SSZ and fractional seconds before Z/+00:00.
    let err = || "release payload expiresAt is not RFC3339 UTC".to_string();
    let t = text.strip_suffix('Z').or_else(|| text.strip_suffix("+00:00")).ok_or_else(err)?;
    let (date, time) = t.split_once('T').ok_or_else(err)?;
    let time = time.split('.').next().ok_or_else(err)?;
    let num = |s: &str, len: usize| -> Result<i64, String> {
        if s.len() != len || !s.bytes().all(|b| b.is_ascii_digit()) { return Err(err()); }
        s.parse::<i64>().map_err(|_| err())
    };
    let mut dp = date.split('-');
    let (y, mo, d) = (num(dp.next().ok_or_else(err)?, 4)?, num(dp.next().ok_or_else(err)?, 2)?, num(dp.next().ok_or_else(err)?, 2)?);
    if dp.next().is_some() || !(1..=12).contains(&mo) || !(1..=31).contains(&d) { return Err(err()); }
    let mut tp = time.split(':');
    let (h, mi, sec) = (num(tp.next().ok_or_else(err)?, 2)?, num(tp.next().ok_or_else(err)?, 2)?, num(tp.next().ok_or_else(err)?, 2)?);
    if tp.next().is_some() || h > 23 || mi > 59 || sec > 60 { return Err(err()); }
    // Days since epoch (Howard Hinnant civil algorithm).
    let y_adj = if mo <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Ok(days * DAY + h * 3600 + mi * 60 + sec)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(version: &str, sequence: u64, severity: &str, category: &str) -> Candidate {
        Candidate {
            repository: "Ami-Khokhar/agent-relay".into(), version: version.into(),
            tag: format!("v{version}"), commit: "a".repeat(40), platform: "linux-x86_64".into(),
            severity: severity.into(), category: category.into(), sequence,
            metadata_digest: format!("{sequence:064x}"), identity_digest: format!("id-{version}"),
            artifact_sha256: "b".repeat(64), manifest_digest: "c".repeat(64),
            notes: "notes".into(), expires_at: 4_000_000_000,
            affected_versions: vec![], data_schema: 1, reads_data_schemas: vec![1],
            artifact_name: "agent-relay-native-linux-x86_64.tar.gz".into(), artifact_size: 10,
        }
    }
    fn state_dir(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("relay-notices-{tag}-{}", crate::release_consent::random_hex().unwrap()));
        std::fs::create_dir_all(&base).unwrap();
        let canon = std::fs::canonicalize(&base).unwrap();
        std::fs::remove_dir_all(&base).unwrap();
        canon
    }

    #[test]
    fn an_approval_that_is_no_longer_newer_authorizes_nothing() {
        let state = state_dir("downgrade");
        let now = 1_700_000_000;
        // Newer than the crate's 0.1.0, older than the installed release.
        let c = cand("0.2.0", 1, "routine", "feature");
        store_candidate(&state, "/inst", "0.1.0", &c, now).unwrap();
        approve_verified(&state, "/inst", &c, Surface::Cli, now).unwrap();
        let error = approval_for_activation(&state, "/inst", &c.identity_digest, now).unwrap_err();
        assert!(error.starts_with("not_newer"), "{error}");
    }

    #[test]
    fn an_outcome_ends_an_approval_stored_under_another_installation_id() {
        let state = state_dir("otherid");
        let now = 1_700_000_000;
        let c = cand("1.3.0", 1, "routine", "feature");
        for installation in ["/link", "/inst"] {
            store_candidate(&state, installation, "1.2.0", &c, now).unwrap();
        }
        approve_verified(&state, "/link", &c, Surface::Cli, now).unwrap();
        record_outcome(&state, "/inst", &c.manifest_digest, &c.commit, "failed", now).unwrap();
        assert_eq!(approval_for_activation(&state, "/link", &c.identity_digest, now).unwrap_err(), "not_approved");
        // The stray record does not stop a new approval under the right id.
        let again = cand("1.4.0", 2, "routine", "feature");
        for installation in ["/link", "/inst"] {
            store_candidate(&state, installation, "1.2.0", &again, now).unwrap();
            approve_verified(&state, installation, &again, Surface::Cli, now).unwrap();
        }
        approval_for_activation(&state, "/inst", &again.identity_digest, now).unwrap();
    }

    #[test]
    fn a_check_during_an_update_leaves_its_approval_to_the_outcome() {
        let state = state_dir("duringupdate");
        let now = 1_700_000_000;
        let c = cand("1.3.0", 1, "routine", "feature");
        store_candidate(&state, "/inst", "1.2.0", &c, now).unwrap();
        approve_verified(&state, "/inst", &c, Surface::Cli, now).unwrap();
        std::fs::create_dir(state.join("update")).unwrap();
        std::fs::write(state.join("update/transaction.json"), "{}").unwrap();
        // The new relay is already running while its health is being proven.
        store_candidate(&state, "/inst", "1.3.0", &cand("1.4.0", 2, "routine", "feature"), now).unwrap();
        record_outcome(&state, "/inst", &c.manifest_digest, &c.commit, "activated", now).unwrap();
        let list = list_notice(&state, "/inst", "1.3.0", now).unwrap();
        assert_eq!(list["lastUpdate"]["state"], "activated", "{list}");
    }

    #[test]
    fn jitter_persisted_and_daily_schedule() {
        let state = state_dir("jitter");
        let now = 1_700_000_000;
        assert!(matches!(claim_check(&state, "/inst", "scheduled", now, Some(600)).unwrap(), Claim::Acquired(_)));
        // Concurrent second claim does not fetch: in progress.
        assert!(matches!(claim_check(&state, "/inst", "manual", now, Some(999)).unwrap(), Claim::InProgress));
        finish_check(&state, "/inst", 1, now, true, None, 0).unwrap();
        let list = list_notice(&state, "/inst", "1.0.0", now).unwrap();
        assert_eq!(list["jitterSeconds"], 600);
        assert_eq!(list["nextCheckAt"], now + DAY + 600);
        // Scheduled before due: not due. Manual always allowed.
        assert!(matches!(claim_check(&state, "/inst", "scheduled", now + 10, None).unwrap(), Claim::NotDue));
        assert!(matches!(claim_check(&state, "/inst", "manual", now + 10, None).unwrap(), Claim::Acquired(_)));
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn failures_backoff_then_stop_until_next_day() {
        let state = state_dir("backoff");
        let now = 1_700_000_000;
        for (i, fail_at) in [now, now + 3600, now + 3600 + 7200].iter().enumerate() {
            let id = match claim_check(&state, "/inst", "scheduled", *fail_at, Some(0)).unwrap() {
                Claim::Acquired(id) => id, other => panic!("attempt {i} not acquired: {other:?}"),
            };
            finish_check(&state, "/inst", id, *fail_at, false, Some("offline"), 0).unwrap();
            if i == 0 { assert!(matches!(claim_check(&state, "/inst", "scheduled", fail_at + 10, None).unwrap(), Claim::Backoff)); }
        }
        let list = list_notice(&state, "/inst", "1.0.0", now).unwrap();
        assert_eq!(list["failureCount"], 0);
        assert_eq!(list["nextCheckAt"], now + 3600 + 7200 + DAY);
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn store_freshness_and_version_ordering() {
        let state = state_dir("fresh");
        let now = 1_700_000_000;
        store_candidate(&state, "/inst", "1.9.0", &cand("1.10.0", 12, "routine", "feature"), now).unwrap();
        let fr = freshness(&state, "/inst").unwrap();
        assert_eq!(fr.highest_sequence, Some(12));
        assert_eq!(fr.highest_version.as_deref(), Some("1.10.0"));
        // Stale sequence, downgrade, and equal-seq different digest rejected.
        assert!(store_candidate(&state, "/inst", "1.9.0", &cand("1.11.0", 11, "routine", "feature"), now).unwrap_err().contains("stale_sequence"));
        assert!(store_candidate(&state, "/inst", "1.10.0", &cand("1.10.0", 13, "routine", "feature"), now).is_err());
        let mut clash = cand("1.11.0", 12, "routine", "feature");
        clash.metadata_digest = "f".repeat(64);
        assert!(store_candidate(&state, "/inst", "1.9.0", &clash, now).unwrap_err().contains("sequence_digest_conflict"));
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn snooze_skip_disable_and_restart() {
        let state = state_dir("life");
        let now = 1_700_000_000;
        let c = cand("1.2.0", 5, "routine", "bugfix");
        store_candidate(&state, "/inst", "1.0.0", &c, now).unwrap();
        snooze(&state, "/inst", &c.identity_digest, now, Surface::Cli).unwrap();
        let list = list_notice(&state, "/inst", "1.0.0", now).unwrap();
        assert_eq!(list["pending"][0]["visible"], false);
        assert_eq!(list["pending"][0]["snoozeUntil"], now + DAY);
        // After expiry it shows again.
        let list = list_notice(&state, "/inst", "1.0.0", now + DAY).unwrap();
        assert_eq!(list["pending"][0]["visible"], true);
        assert!(mark_notified(&state, "/inst", &c.identity_digest, now + DAY).unwrap());
        assert!(!mark_notified(&state, "/inst", &c.identity_digest, now + DAY).unwrap());
        snooze(&state, "/inst", &c.identity_digest, now + DAY, Surface::Cli).unwrap();
        assert!(!mark_notified(&state, "/inst", &c.identity_digest, now + DAY + 1).unwrap());
        assert!(mark_notified(&state, "/inst", &c.identity_digest, now + 2 * DAY).unwrap());
        skip_version(&state, "/inst", &c.identity_digest, now, Surface::Console).unwrap();
        // Skipped version never prompts again, even as a new identity.
        let mut c2 = cand("1.2.0", 6, "routine", "bugfix");
        c2.identity_digest = "id-1.2.0-b".into();
        c2.metadata_digest = format!("{:064x}", 6);
        let stored = store_candidate(&state, "/inst", "1.0.0", &c2, now).unwrap();
        assert_eq!(stored["state"], "skipped");
        set_enabled(&state, "/inst", false, now, None).unwrap();
        assert!(matches!(claim_check(&state, "/inst", "manual", now, None).unwrap(), Claim::Disabled));
        // Store survives reopen (restart).
        let list = list_notice(&state, "/inst", "1.0.0", now).unwrap();
        assert_eq!(list["enabled"], false);
        assert_eq!(list["skippedVersions"], json!(["1.2.0"]));
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn scheduled_checks_respect_due_time_and_disable_without_fetching() {
        let state = state_dir("scheduled-disabled");
        let now = 1_700_000_000;
        let calls = std::cell::Cell::new(0);
        let check = |at| run_check(&state, "/inst", "1.0.0", "scheduled", at, Some(600), || {
            calls.set(calls.get() + 1);
            Ok(vec![])
        }).unwrap();
        assert_eq!(check(now)["outcome"], "success");
        assert_eq!(check(now + DAY + 599)["outcome"], "not_due");
        assert_eq!(calls.get(), 1);
        set_enabled(&state, "/inst", false, now + DAY + 600, None).unwrap();
        assert_eq!(check(now + DAY + 600)["outcome"], "disabled");
        assert_eq!(calls.get(), 1);
        set_enabled(&state, "/inst", true, now + DAY + 601, None).unwrap();
        assert_eq!(check(now + DAY + 601)["outcome"], "success");
        assert_eq!(calls.get(), 2);
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn run_check_fetches_once_and_never_on_in_progress() {
        let state = state_dir("once");
        let now = 1_700_000_000;
        assert!(matches!(claim_check(&state, "/inst", "scheduled", now, Some(0)).unwrap(), Claim::Acquired(_)));
        let calls = std::cell::Cell::new(0);
        let out = run_check(&state, "/inst", "1.0.0", "manual", now, None, || {
            calls.set(calls.get() + 1);
            Ok(vec![])
        }).unwrap();
        assert_eq!(out["outcome"], "in_progress");
        assert_eq!(calls.get(), 0);
        finish_check(&state, "/inst", 1, now, true, None, 0).unwrap();
        let out = run_check(&state, "/inst", "1.0.0", "manual", now, None, || {
            calls.set(calls.get() + 1);
            Ok(vec![cand("2.0.0", 9, "important", "security")])
        }).unwrap();
        assert_eq!(calls.get(), 1);
        assert_eq!(out["stored"][0]["majorChange"], true);
        std::fs::remove_dir_all(&state).ok();
    }


    #[test]
    fn console_actions_validate_payload_and_persist() {
        let state = state_dir("console");
        let now = 1_700_000_100;
        let c = cand("1.3.0", 7, "routine", "feature");
        store_candidate(&state, "/inst", "1.0.0", &c, now).unwrap();
        assert_eq!(console_action(&state, "/inst", "1.0.0", "snooze", &json!({"identityDigest": c.identity_digest, "x": 1}), now).unwrap_err(), "invalid_request");
        assert_eq!(console_action(&state, "/inst", "1.0.0", "bogus", &json!({}), now).unwrap_err(), "invalid_request");
        let out = console_action(&state, "/inst", "1.0.0", "snooze", &json!({"identityDigest": c.identity_digest}), now).unwrap();
        assert_eq!(out["state"], "snoozed");
        set_enabled(&state, "/inst", false, now, None).unwrap();
        let out = console_action(&state, "/inst", "1.0.0", "check", &json!({}), now).unwrap();
        assert_eq!(out["outcome"], "disabled");
        let out = console_action(&state, "/inst", "1.0.0", "cancel", &json!({"identityDigest": c.identity_digest}), now).unwrap();
        assert_eq!(out["state"], "cancelled");
        std::fs::remove_dir_all(&state).ok();
    }


    #[test]
    fn approval_binds_identity_and_survives_restart() {
        let state = state_dir("approve");
        let now = 1_700_000_200;
        let c = cand("1.2.0", 21, "routine", "feature");
        store_candidate(&state, "/inst", "1.0.0", &c, now).unwrap();
        let approval = approve_verified(&state, "/inst", &c, Surface::Cli, now).unwrap();
        assert_eq!(approval.identity_digest, c.identity_digest);
        assert_eq!(approval.version, "1.2.0");
        assert_eq!(approval.artifact_sha256, c.artifact_sha256);
        // Re-read after reopening the store (restart): still authorized.
        let again = approval_for_activation(&state, "/inst", &c.identity_digest, now).unwrap();
        assert_eq!(again.nonce, approval.nonce);
        // Foreign installation and unknown identity are refused by name.
        assert_eq!(approval_for_activation(&state, "/other", &c.identity_digest, now).unwrap_err(), "foreign_installation");
        assert_eq!(approval_for_activation(&state, "/inst", "nope", now).unwrap_err(), "not_approved");
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn cancel_survives_restart_and_blocks_activation() {
        let state = state_dir("cancel");
        let now = 1_700_000_300;
        let c = cand("1.2.0", 22, "routine", "feature");
        store_candidate(&state, "/inst", "1.0.0", &c, now).unwrap();
        approve_verified(&state, "/inst", &c, Surface::Cli, now).unwrap();
        cancel_release(&state, "/inst", &c.identity_digest, now + 1, Surface::Console).unwrap();
        assert_eq!(approval_for_activation(&state, "/inst", &c.identity_digest, now + 2).unwrap_err(), "cancelled");
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn critical_security_holds_approved_then_new_decision_supersedes() {
        let state = state_dir("crit");
        let now = 1_700_000_400;
        let approved_cand = cand("1.2.0", 31, "routine", "feature");
        store_candidate(&state, "/inst", "1.1.0", &approved_cand, now).unwrap();
        approve_verified(&state, "/inst", &approved_cand, Surface::Cli, now).unwrap();
        let mut crit = cand("1.3.0", 32, "critical", "security");
        crit.affected_versions = vec!["1.2.0".into()];
        store_candidate(&state, "/inst", "1.1.0", &crit, now).unwrap();
        // Unsafe pending activation is held; cancel/keep of the critical
        // notice must not unlock it (checked via hold reason persistence).
        assert_eq!(approval_for_activation(&state, "/inst", &approved_cand.identity_digest, now).unwrap_err(), "hold_critical_security");
        // A fresh explicit approval of the safe candidate supersedes the held one.
        approve_verified(&state, "/inst", &crit, Surface::Cli, now + 5).unwrap();
        assert_eq!(approval_for_activation(&state, "/inst", &approved_cand.identity_digest, now + 6).unwrap_err(), "superseded");
        approval_for_activation(&state, "/inst", &crit.identity_digest, now + 6).unwrap();
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn routine_newer_keep_switch_and_silence() {
        let state = state_dir("newer");
        let now = 1_700_000_500;
        let base = cand("1.2.0", 41, "routine", "feature");
        store_candidate(&state, "/inst", "1.0.0", &base, now).unwrap();
        approve_verified(&state, "/inst", &base, Surface::Cli, now).unwrap();
        let newer = cand("1.3.0", 42, "routine", "feature");
        let stored = store_candidate(&state, "/inst", "1.0.0", &newer, now).unwrap();
        assert_eq!(stored["state"], "newer_available");
        assert_eq!(stored["snoozeUntil"], now + DAY);
        // Silence keeps the original approval.
        approval_for_activation(&state, "/inst", &base.identity_digest, now).unwrap();
        // Keep: candidate recorded, approval intact.
        keep_approval(&state, "/inst", &newer.identity_digest, now + 1, Surface::Cli).unwrap();
        approval_for_activation(&state, "/inst", &base.identity_digest, now + 2).unwrap();
        // Switch path on a second newer release.
        let newer2 = cand("1.4.0", 43, "routine", "feature");
        store_candidate(&state, "/inst", "1.0.0", &newer2, now).unwrap();
        switch_approval(&state, "/inst", &newer2, Surface::Console, now + 3).unwrap();
        assert_eq!(approval_for_activation(&state, "/inst", &base.identity_digest, now + 4).unwrap_err(), "cancelled");
        approval_for_activation(&state, "/inst", &newer2.identity_digest, now + 4).unwrap();
        // A second pending approval without switch is refused.
        let third = cand("1.5.0", 44, "important", "bugfix");
        store_candidate(&state, "/inst", "1.0.0", &third, now).unwrap();
        assert_eq!(approve_verified(&state, "/inst", &third, Surface::Cli, now + 5).unwrap_err(), "another_approval_pending");
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn signed_envelope_verifies_and_stores_candidate() {
        use crate::release_metadata::{
            encode_hex, payload_digest, sign_payload, ArtifactRef, ManifestRef, ReleasePayload,
            TrustStore, ENVELOPE_SCHEMA,
        };
        use ed25519_dalek::SigningKey;
        let state = state_dir("signed");
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let trust = TrustStore::from_entries(vec![("fixture-1".into(), encode_hex(&key.verifying_key().to_bytes()))]).unwrap();
        let payload = ReleasePayload {
            sequence: 12, issued_at: "2026-12-24T00:00:00Z".into(), expires_at: "2026-12-31T00:00:00Z".into(),
            version: "1.3.0".into(), tag: "v1.3.0".into(), commit: "a".repeat(40), platform: "macos-aarch64".into(),
            artifact: ArtifactRef { name: "agent-relay-native-macos-arm64.tar.gz".into(), sha256: "b".repeat(64), size: 5 },
            manifest: ManifestRef { name: "agent-relay-manifest.json".into(), sha256: "c".repeat(64) },
            severity: "routine".into(), category: "feature".into(), affected_versions: vec!["1.2.0".into()],
            notes: "hi".into(), data_schema: 2, reads_data_schemas: vec![1, 2],
        };
        let payload_json = payload.to_json();
        let envelope = json!({"schema": ENVELOPE_SCHEMA, "payload": payload_json.clone(),
            "signatures": [{"keyId": "fixture-1", "algorithm": "ed25519", "signature": sign_payload(&payload_json, &key)}]});
        let now = crate::release_metadata::parse_rfc3339_utc("2026-12-25T00:00:00Z").unwrap();
        let stored = verify_and_store_candidate(&state, "/inst", "1.2.0", envelope.to_string().as_bytes(), &trust, now).unwrap();
        assert_eq!(stored["version"], "1.3.0");
        assert_eq!(stored["identityDigest"], payload_digest(&payload_json));
        let pending = pending_candidate(&state, "/inst", stored["identityDigest"].as_str().unwrap()).unwrap();
        assert_eq!(pending.data_schema, 2);
        assert_eq!(pending.reads_data_schemas, vec![1, 2]);
        // Tampered payload fails signature verification and stores nothing new.
        let mut tampered = envelope.clone();
        tampered["payload"]["notes"] = json!("changed");
        assert!(verify_and_store_candidate(&state, "/inst", "1.2.0", tampered.to_string().as_bytes(), &trust, now).is_err());
        // Empty trust store fails closed.
        assert!(verify_and_store_candidate(&state, "/inst2", "1.2.0", envelope.to_string().as_bytes(), &TrustStore::default(), now).is_err());
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn an_old_release_is_skipped_but_a_forged_one_fails_the_check() {
        use crate::release_metadata::{encode_hex, sign_payload, TrustStore, ENVELOPE_SCHEMA};
        let key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let trust = TrustStore::from_entries(vec![("fixture-1".into(), encode_hex(&key.verifying_key().to_bytes()))]).unwrap();
        let platform = host_platform().unwrap();
        let envelope = |version: &str, sequence: u64, expires: &str| {
            let payload = json!({
                "schema": crate::release_metadata::PAYLOAD_SCHEMA, "repository": crate::release_metadata::REPOSITORY,
                "sequence": sequence, "issuedAt": "2026-12-01T00:00:00Z", "expiresAt": expires,
                "version": version, "tag": format!("v{version}"), "commit": "a".repeat(40), "platform": platform,
                "artifact": {"name": crate::release_metadata::artifact_name_for_platform(&platform), "sha256": "b".repeat(64), "size": 5},
                "manifest": {"name": "agent-relay-manifest.json", "sha256": "c".repeat(64)},
                "severity": "routine", "category": "feature", "affectedVersions": [], "notes": "",
                "dataSchema": 1, "readsDataSchemas": [1],
            });
            let signature = sign_payload(&payload, &key);
            (format!("v{version}"), json!({"schema": ENVELOPE_SCHEMA, "payload": payload,
                "signatures": [{"keyId": "fixture-1", "algorithm": "ed25519", "signature": signature}]}))
        };
        let now = crate::release_metadata::parse_rfc3339_utc("2026-12-25T00:00:00Z").unwrap();
        let select = |feed: &[&(String, Value)]| {
            let feed: Vec<_> = feed.iter().map(|(tag, e)| (tag.clone(), e.to_string().into_bytes())).collect();
            select_candidates(&feed, &trust, now, &Default::default(), "1.2.0")
        };
        let good = envelope("1.3.0", 12, "2026-12-31T00:00:00Z");
        let expired = envelope("1.2.5", 11, "2026-12-02T00:00:00Z");
        let installed = envelope("1.2.0", 10, "2026-12-31T00:00:00Z");
        let (found, skipped) = select(&[&expired, &good, &installed]).unwrap();
        assert_eq!(found.iter().map(|c| c.version.as_str()).collect::<Vec<_>>(), ["1.3.0"]);
        assert_eq!(skipped, [json!({"tag": "v1.2.5", "error": "release metadata has expired"})]);
        assert!(select(&[&installed]).unwrap().0.is_empty(), "an up-to-date install is not a failed check");
        assert_eq!(select(&[&expired]).unwrap_err(), "release metadata has expired");
        let mut forged = expired.clone();
        forged.1["payload"]["notes"] = json!("changed");
        assert_eq!(select(&[&good, &forged]).unwrap_err(), "release metadata signature verification failed");
    }

    #[test]
    fn expired_approval_and_prompt_surface_rules() {
        let state = state_dir("expired");
        let now = 1_700_000_600;
        let mut c = cand("1.2.0", 51, "important", "bugfix");
        c.expires_at = now + 100;
        assert!(c.is_prompt_surface());
        assert!(cand("9.0.0", 99, "critical", "maintenance").is_prompt_surface());
        assert!(!cand("9.0.0", 99, "routine", "bugfix").is_prompt_surface());
        store_candidate(&state, "/inst", "1.0.0", &c, now).unwrap();
        approve_verified(&state, "/inst", &c, Surface::Cli, now).unwrap();
        assert_eq!(approval_for_activation(&state, "/inst", &c.identity_digest, now + 100).unwrap_err(), "expired");
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn hint_gate_and_rfc3339() {
        assert!(should_hint(true, true, false, false, false, true));
        assert!(!should_hint(true, true, true, false, false, true));
        assert!(!should_hint(true, true, false, true, false, true));
        assert!(!should_hint(true, true, false, false, true, true));
        assert!(!should_hint(false, true, false, false, false, true));
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z").unwrap(), 0);
        assert_eq!(parse_rfc3339("2026-12-24T00:00:00Z").unwrap(), 1_798_070_400);
        assert!(parse_rfc3339("2026-12-24 00:00:00").is_err());
    }
}
