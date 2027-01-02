//! Read the private Python lab doorway without modifying its state.
use clap::{Args, Subcommand};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Args)]
pub(crate) struct Doorway {
    #[arg(long, help = "The doorway's state folder; without it, ~/.agent-relay/doorway")]
    state: Option<PathBuf>,
    #[arg(long, default_value_t = crate::development_build::port(43124), help = "Port of your relay")]
    relay_port: u16,
    #[arg(long, help = "Port of the doorway's inbox, for jobs that came from it")]
    inbox_port: Option<u16>,
    #[command(subcommand)]
    action: Action,
}
#[derive(Subcommand)]
enum Action {
    #[command(about = "List the jobs that wait for your yes")]
    Pending,
    #[command(about = "Show one job and the digest that approve needs")]
    Inspect {
        #[arg(help = "ID of the job")]
        job: String,
    },
    #[command(about = "Start a job, exactly as you read it")]
    Approve {
        #[arg(help = "ID of the job")]
        job: String,
        #[arg(help = "The approvalDigest that inspect printed")]
        digest: String,
    },
    #[command(about = "Refuse a job that waits")]
    Deny {
        #[arg(help = "ID of the job")]
        job: String,
    },
    #[command(about = "Read from the relay how far a job is")]
    Refresh {
        #[arg(help = "ID of the job")]
        job: String,
    },
    #[command(about = "Close a job whose start got no clear answer, without starting it again")]
    ResolveUnknown {
        #[arg(help = "ID of the job")]
        job: String,
    },
    #[command(about = "Make a key for a connected app; it is shown once")]
    KeyAdd {
        #[arg(help = "Name for the key")]
        name: String,
        #[arg(help = "What the app may ask for, by profile name")]
        profiles: Vec<String>,
    },
    #[command(about = "Make a key stop working")]
    KeyRevoke {
        #[arg(help = "Name of the key")]
        name: String,
    },
    #[command(about = "Make the key that connects this computer to an inbox")]
    InitRunnerKey,
    #[command(about = "Fetch new jobs from the inbox and tell it how the others are doing")]
    SyncOnce,
    #[command(about = "Make a key for an app that connects to the inbox; it is shown once")]
    InboxKeyAdd {
        #[arg(help = "Name for the key")]
        name: String,
        #[arg(help = "What the app may ask for, by profile name")]
        profiles: Vec<String>,
    },
    #[command(about = "Serve the inbox to connected apps, on this computer only")]
    ServeInbox {
        #[arg(long, default_value_t = 43129, help = "Port to serve on")]
        port: u16,
    },
    #[command(about = "Serve the doorway to connected apps, on this computer only")]
    Serve {
        #[arg(long, default_value_t = 43128, help = "Port to serve on")]
        port: u16,
    },
}

fn plain_path(path: &Path) -> Result<PathBuf, String> {
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()
            .map_err(|_| "cannot resolve state")?
            .join(path)
    };
    let mut current = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                current.pop();
            }
            Component::CurDir => (),
            _ => {
                current.push(part);
                if fs::symlink_metadata(&current)
                    .map_err(|_| "state path is inaccessible")?
                    .file_type()
                    .is_symlink()
                {
                    return Err("state path contains a symlink".into());
                }
            }
        }
    }
    Ok(current)
}
pub(crate) fn private_file(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| "cannot open private doorway file")?;
    let meta = file.metadata().map_err(|_| "cannot inspect doorway file")?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err("doorway file must be private and user-owned".into());
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read doorway file")?;
    if bytes.len() as u64 > limit {
        return Err("doorway file is too large".into());
    }
    Ok(bytes)
}
pub(crate) fn name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}
pub(crate) fn profiles(root: &Path) -> Result<Value, String> {
    let path = root.join("lab-profiles.json");
    if !path.exists() && fs::symlink_metadata(&path).is_err() {
        return Ok(json!({}));
    }
    let value: Value = serde_json::from_slice(&private_file(&path, 65536)?)
        .map_err(|_| "invalid private lab-profiles.json")?;
    let obj = value
        .as_object()
        .filter(|v| v.len() <= 100)
        .ok_or("invalid private lab-profiles.json")?;
    for (key, p) in obj {
        let item = p
            .as_object()
            .filter(|v| {
                v.len() == 3
                    && ["agentId", "cwd", "input"]
                        .iter()
                        .all(|k| v.contains_key(*k))
            })
            .ok_or("invalid private lab-profiles.json")?;
        if !name(key)
            || item
                .values()
                .any(|v| !v.as_str().is_some_and(|s| !s.trim().is_empty()))
        {
            return Err("invalid private lab-profiles.json".into());
        }
        let agent = p["agentId"].as_str().unwrap();
        let cwd = p["cwd"].as_str().unwrap();
        let input = p["input"].as_str().unwrap();
        if !name(agent)
            || !Path::new(cwd).is_absolute()
            || cwd.chars().count() > 1024
            || input.chars().count() > 4096
        {
            return Err("invalid private lab-profiles.json".into());
        }
    }
    Ok(value)
}
// Python json.dumps(..., ensure_ascii=True, sort_keys=True, separators=(",", ":"))
pub(crate) fn fingerprint(value: &Value) -> Result<String, String> {
    let encoded = serde_json::to_string(value).map_err(|_| "cannot encode approval")?;
    let mut ascii = String::new();
    for c in encoded.chars() {
        if (c as u32) >= 0x7f {
            let mut buf = [0u16; 2];
            for unit in c.encode_utf16(&mut buf) {
                ascii.push_str(&format!("\\u{unit:04x}"));
            }
        } else {
            ascii.push(c);
        }
    }
    Ok(format!("{:x}", Sha256::digest(ascii.as_bytes())))
}
pub(crate) fn check_sidecars(root: &Path) -> Result<(), String> {
    for suffix in ["-wal", "-shm", "-journal"] {
        match fs::symlink_metadata(root.join(format!("lab.sqlite3{suffix}"))) {
            Ok(_) => return Err("doorway database has active or unsafe sidecar state".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err("cannot inspect database sidecar".into()),
        }
    }
    Ok(())
}
pub(crate) fn database(root: &Path, writable: bool) -> Result<Connection, String> {
    let path = root.join("lab.sqlite3");
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|_| "cannot open doorway database")?;
    let meta = file
        .metadata()
        .map_err(|_| "cannot inspect doorway database")?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err("doorway database must be private and user-owned".into());
    }
    check_sidecars(root)?;
    // A WAL-mode database can create sidecars even on a read-only connection.
    let mut header = [0u8; 20];
    file.read_exact(&mut header)
        .map_err(|_| "invalid doorway database header")?;
    if &header[..16] != b"SQLite format 3\0" || header[18] != 1 || header[19] != 1 {
        return Err("doorway database must use checkpointed rollback-journal mode".into());
    }
    let db = Connection::open_with_flags(
        &path,
        (if writable {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        }) | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| "cannot read doorway database")?;
    db.busy_timeout(std::time::Duration::from_millis(250))
        .map_err(|_| "cannot configure doorway database")?;
    db.execute_batch(if writable {
        "PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL;"
    } else {
        "PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; BEGIN;"
    })
    .map_err(|_| "cannot secure doorway database")?;
    let after = fs::symlink_metadata(&path).map_err(|_| "doorway database changed")?;
    if !after.is_file() || after.ino() != meta.ino() || after.dev() != meta.dev() {
        return Err("doorway database changed during open".into());
    }
    Ok(db)
}
struct Job {
    id: String,
    principal: String,
    profile: String,
    request_id: String,
    config_hash: String,
    expires: i64,
    status: String,
}
pub(crate) fn state(root: &Path) -> Result<PathBuf, String> {
    let root = plain_path(root)?;
    let meta = fs::metadata(&root).map_err(|_| "cannot inspect doorway state")?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err("doorway state must be private and user-owned".into());
    }
    for name in ["doorway.sqlite3", "profiles.json"] {
        match fs::symlink_metadata(root.join(name)) {
            Ok(_) => return Err("use a separate lab directory".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err("cannot inspect doorway state".into()),
        }
    }
    Ok(root)
}
fn read(root: &Path, action: &Action, now: i64) -> Result<Value, String> {
    let root = state(root)?;
    let profiles = profiles(&root)?;
    let db = database(&root, false)?;
    let result = query(&db, &profiles, action, now);
    check_sidecars(&root)?;
    result
}
fn query(db: &Connection, profiles: &Value, action: &Action, now: i64) -> Result<Value, String> {
    let result: Result<Value, String> = match action {
        Action::Pending => {
            let mut stmt=db.prepare("SELECT id, profile, principal, expires FROM jobs WHERE status='pending' AND expires>? ORDER BY created").map_err(|_| "invalid doorway database")?;
            let rows=stmt.query_map([now],|r|Ok(json!({"id":r.get::<_,String>(0)?,"profile":r.get::<_,String>(1)?,"principal":r.get::<_,String>(2)?,"expires":r.get::<_,i64>(3)?}))).map_err(|_| "cannot read pending jobs")?;
            rows.collect::<Result<Vec<_>, _>>()
                .map(Value::Array)
                .map_err(|_| "invalid pending jobs".into())
        }
        Action::Approve { .. }
        | Action::Deny { .. }
        | Action::Refresh { .. }
        | Action::ResolveUnknown { .. }
        | Action::KeyAdd { .. }
        | Action::KeyRevoke { .. }
        | Action::InitRunnerKey
        | Action::SyncOnce
        | Action::Serve { .. }
        | Action::ServeInbox { .. }
        | Action::InboxKeyAdd { .. } => return Err("invalid read action".into()),
        Action::Inspect { job } => {
            let row = db
                .query_row(
                    "SELECT id, principal, profile, request_id, config_hash, expires, status \
                 FROM jobs WHERE id=?",
                    [job],
                    |r| {
                        Ok(Job {
                            id: r.get(0)?,
                            principal: r.get(1)?,
                            profile: r.get(2)?,
                            request_id: r.get(3)?,
                            config_hash: r.get(4)?,
                            expires: r.get(5)?,
                            status: r.get(6)?,
                        })
                    },
                )
                .optional()
                .map_err(|_| "invalid doorway database")?
                .ok_or("unknown_job")?;
            let Job {
                id,
                principal,
                profile,
                request_id,
                config_hash,
                expires,
                status,
            } = row;
            if status != "pending" || expires <= now {
                return Err("job_not_pending".into());
            }
            let scopes: Option<String> = db
                .query_row(
                    "SELECT scopes FROM keys LEFT JOIN key_expiry USING(id) \
                 WHERE id=? AND active=1 AND (expires IS NULL OR expires>?)",
                    params![principal, now],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|_| "invalid doorway database")?;
            let scopes: Vec<String> = serde_json::from_str(&scopes.ok_or("unauthorized")?)
                .map_err(|_| "invalid connector scopes")?;
            let profile_data = profiles
                .get(&profile)
                .filter(|_| scopes.contains(&profile))
                .ok_or("profile_not_allowed")?;
            if fingerprint(profile_data)? != config_hash {
                return Err("profile_changed".into());
            }
            let effective = json!({"agentId":profile_data["agentId"],"cwd":profile_data["cwd"],"input":profile_data["input"],"readOnly":true,"requestId":format!("doorway-{id}")});
            let digest = fingerprint(&json!([id, principal, profile, request_id, effective]))?;
            Ok(
                json!({"job":id,"connectorId":principal,"expires":expires,"profile":profile,"effective":effective,"approvalDigest":digest}),
            )
        }
    };
    result
}
pub(crate) fn inspect_locked(
    db: &Connection,
    root: &Path,
    job: &str,
    now: i64,
) -> Result<Value, String> {
    query(
        db,
        &profiles(root)?,
        &Action::Inspect {
            job: job.to_owned(),
        },
        now,
    )
}
pub(crate) fn run(args: Doorway) -> Result<Option<Value>, String> {
    let root = args
        .state
        .or_else(|| std::env::var_os("HOME").map(|v| PathBuf::from(v).join(".agent-relay/doorway")))
        .ok_or("cannot determine doorway state")?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "invalid clock")?
        .as_secs() as i64;
    let root = state(&root)?;
    match &args.action {
        Action::Pending | Action::Inspect { .. } => read(&root, &args.action, now).map(Some),
        Action::InboxKeyAdd { name, profiles } => {
            let advertised = crate::doorway_authority::advertised(&root)?;
            println!(
                "{}",
                crate::doorway_lifecycle::add_with_profiles(&root, name, profiles, &advertised)?
            );
            Ok(None)
        }
        Action::ServeInbox { port } => {
            crate::doorway_server::serve(&root, *port, true)?;
            Ok(None)
        }
        Action::Serve { port } => {
            crate::doorway_server::serve(&root, *port, false)?;
            Ok(None)
        }
        Action::InitRunnerKey => {
            crate::doorway_sync::init(&root)?;
            Ok(None)
        }
        Action::SyncOnce => {
            let port = args
                .inbox_port
                .filter(|p| *p != 0)
                .ok_or("sync requires --inbox-port")?;
            println!(
                "Imported {} pending approval(s).",
                crate::doorway_sync::sync(&root, port, now)?
            );
            Ok(None)
        }
        Action::Approve { job, digest } => {
            crate::doorway_dispatch::approve(&root, job, digest, args.relay_port, args.inbox_port)?;
            Ok(None)
        }
        Action::Refresh { job } => {
            crate::doorway_lifecycle::refresh(&root, job, args.relay_port)?;
            Ok(None)
        }
        Action::ResolveUnknown { job } => {
            crate::doorway_lifecycle::resolve(&root, job)?;
            Ok(None)
        }
        Action::KeyAdd { name, profiles } => {
            println!("{}", crate::doorway_lifecycle::add(&root, name, profiles)?);
            Ok(None)
        }
        Action::KeyRevoke { name } => {
            crate::doorway_lifecycle::revoke(&root, name)?;
            Ok(None)
        }
        Action::Deny { job } => {
            crate::doorway_dispatch::deny(&root, job)?;
            Ok(None)
        }
    }
}
