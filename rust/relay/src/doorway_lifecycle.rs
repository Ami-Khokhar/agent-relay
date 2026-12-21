//! Private owner lifecycle operations for Python-compatible doorway state.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::Duration,
};

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS keys (
 id TEXT PRIMARY KEY, name TEXT UNIQUE, digest TEXT UNIQUE, scopes TEXT NOT NULL,
 active INTEGER NOT NULL DEFAULT 1, window INTEGER NOT NULL DEFAULT 0, count INTEGER NOT NULL DEFAULT 0);
 CREATE TABLE IF NOT EXISTS key_expiry (id TEXT PRIMARY KEY, expires INTEGER NOT NULL);
 CREATE TABLE IF NOT EXISTS jobs (id TEXT PRIMARY KEY, principal TEXT NOT NULL, profile TEXT NOT NULL,
 request_id TEXT NOT NULL, config_hash TEXT NOT NULL, created INTEGER NOT NULL,
 expires INTEGER NOT NULL, status TEXT NOT NULL, relay_id TEXT, UNIQUE(principal, request_id));";

pub(crate) fn db(root: &Path, create: bool) -> Result<Connection, String> {
    if create {
        crate::doorway_read::check_sidecars(root)?;
        let path = root.join("lab.sqlite3");
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => {
                let original = file
                    .metadata()
                    .map_err(|_| "cannot inspect doorway database")?;
                let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                    | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW;
                let db = Connection::open_with_flags(&path, flags)
                    .map_err(|_| "cannot initialize doorway database")?;
                let current =
                    std::fs::symlink_metadata(&path).map_err(|_| "doorway database changed")?;
                if !current.is_file()
                    || current.dev() != original.dev()
                    || current.ino() != original.ino()
                {
                    return Err("doorway database changed during open".into());
                }
                db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL;")
                    .map_err(|_| "cannot initialize doorway database")?;
                db.execute_batch(&format!("BEGIN IMMEDIATE; {SCHEMA} COMMIT;"))
                    .map_err(|_| "cannot initialize doorway database")?;
                return Ok(db);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(_) => return Err("cannot create doorway database".into()),
        }
    }
    crate::doorway_read::database(root, true)
}
pub(crate) fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| "cannot generate credential")?;
    Ok(bytes)
}
pub(crate) fn add(root: &Path, name: &str, scopes: &[String]) -> Result<String, String> {
    let profiles = crate::doorway_read::profiles(root)?;
    add_with_profiles(root, name, scopes, &profiles)
}
pub(crate) fn add_with_profiles(
    root: &Path,
    name: &str,
    scopes: &[String],
    profiles: &serde_json::Value,
) -> Result<String, String> {
    if !crate::doorway_read::name(name)
        || scopes.is_empty()
        || scopes.iter().any(|s| profiles.get(s).is_none())
    {
        return Err("invalid connector name or profile scope".into());
    }
    let mut scopes = scopes.to_vec();
    scopes.sort();
    scopes.dedup();
    let scopes = serde_json::to_string(&scopes).map_err(|_| "invalid scopes")?;
    let id = random::<16>()?
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let secret = URL_SAFE_NO_PAD.encode(random::<32>()?);
    let digest = format!("{:x}", Sha256::digest(secret.as_bytes()));
    unsafe { libc::umask(0o077) };
    let db = db(root, true)?;
    db.execute(
        "INSERT INTO keys(id,name,digest,scopes) VALUES(?,?,?,?)",
        params![id, name, digest, scopes],
    )
    .map_err(|_| "cannot add connector")?;
    Ok(format!("relay_{id}.{secret}"))
}
pub(crate) fn revoke(root: &Path, name: &str) -> Result<(), String> {
    let db = db(root, false)?;
    if db
        .execute(
            "UPDATE keys SET active=0, name=NULL WHERE name=? AND active=1",
            [name],
        )
        .map_err(|_| "cannot revoke connector")?
        != 1
    {
        return Err("unknown connector".into());
    }
    Ok(())
}
pub(crate) fn resolve(root: &Path, job: &str) -> Result<(), String> {
    unsafe { libc::umask(0o077) };
    let _lock = crate::doorway_dispatch::lock(root)?;
    let db = db(root, false)?;
    if db
        .execute(
            "UPDATE jobs SET status='dispatch_unknown' WHERE id=? AND status='claimed'",
            [job],
        )
        .map_err(|_| "cannot resolve claim")?
        != 1
    {
        return Err("job is not an unresolved claim".into());
    }
    Ok(())
}
pub(crate) fn refresh(root: &Path, job: &str, port: u16) -> Result<(), String> {
    if port == 0 {
        return Err("invalid relay port".into());
    }
    let token = std::env::var("AGENT_RELAY_TOKEN")
        .ok()
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .ok_or("set AGENT_RELAY_TOKEN in the local operator environment")?;
    let db = db(root, false)?;
    let row: Option<(Option<String>, String)> = db
        .query_row("SELECT relay_id,status FROM jobs WHERE id=?", [job], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()
        .map_err(|_| "invalid doorway database")?;
    let (id, old) = row.ok_or("job has no Relay task id")?;
    let id = id
        .filter(|s| crate::doorway_read::name(s))
        .ok_or("job has no valid Relay task id")?;
    if ["completed", "failed", "cancelled", "timed_out"].contains(&old.as_str()) {
        return Ok(());
    }
    let agent = ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .redirects(0)
        .timeout(Duration::from_secs(5))
        .max_idle_connections(0)
        .build();
    let response = agent
        .get(&format!("http://127.0.0.1:{port}/v1/tasks/{id}"))
        .set("Authorization", &format!("Bearer {token}"))
        .call()
        .map_err(|_| "Relay status unavailable")?;
    if !(200..300).contains(&response.status()) {
        return Err("Relay status unavailable".into());
    }
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Relay status unavailable")?;
    if bytes.len() > 1024 * 1024 {
        return Err("Relay status unavailable".into());
    }
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| "invalid Relay status")?;
    let next = value
        .get("status")
        .and_then(|v| v.as_str())
        .ok_or("invalid Relay status")?;
    let predecessors: [Option<&str>; 3] = match next {
        "queued" => [Some("submitted"), None, None],
        "running" => [Some("submitted"), Some("queued"), None],
        "completed" | "failed" | "cancelled" | "timed_out" => {
            [Some("submitted"), Some("queued"), Some("running")]
        }
        _ => return Err("invalid Relay status".into()),
    };
    // One compare-and-swap after HTTP preserves concurrent newer states.
    db.execute(
        "UPDATE jobs SET status=?1 WHERE id=?2 AND relay_id=?3 AND status IN (?4,?5,?6)",
        params![
            next,
            job,
            id,
            predecessors[0],
            predecessors[1],
            predecessors[2]
        ],
    )
    .map_err(|_| "cannot update job status")?;
    Ok(())
}
