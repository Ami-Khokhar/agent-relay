//! Claim a locally originated doorway job before a single owner Relay request.
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::de::{MapAccess, Visitor};
use serde::Deserialize;
use serde_json::Value;
use std::{
    fmt,
    fs::{File, OpenOptions},
    io::Read,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    },
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn now() -> Result<i64, String> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "invalid clock")?
        .as_secs() as i64)
}
pub(crate) fn lock(root: &Path) -> Result<File, String> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root.join("owner-dispatch.lock"))
        .map_err(|_| "cannot open owner dispatch lock")?;
    let m = f
        .metadata()
        .map_err(|_| "cannot inspect owner dispatch lock")?;
    if !m.is_file() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
        return Err("owner dispatch lock must be a private user-owned file".into());
    }
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("owner dispatch is active; try again after it finishes".into());
    }
    Ok(f)
}
fn origin(db: &Connection, job: &str, principal: &str) -> Result<bool, String> {
    let digest: Option<Option<String>> = db
        .query_row("SELECT digest FROM keys WHERE id=?", [principal], |r| {
            r.get(0)
        })
        .optional()
        .map_err(|_| "approval_origin_unresolved")?;
    let exists: bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='poll_tracking')",[],|r|r.get(0)).map_err(|_| "approval_origin_unresolved")?;
    let tracked = if exists {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM poll_tracking WHERE id=?)",
            [job],
            |r| r.get::<_, bool>(0),
        )
        .map_err(|_| "approval_origin_unresolved")?
    } else {
        false
    };
    match digest {
        Some(Some(_)) if !tracked => Ok(false),
        Some(None) if tracked => Ok(true),
        _ => Err("approval_origin_unresolved".into()),
    }
}
fn equal(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

// Exact error object: duplicate, nested, or extra fields are not proof of refusal.
struct Refusal {
    error: String,
}
impl<'de> Deserialize<'de> for Refusal {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Refusal;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a refusal object")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Refusal, M::Error> {
                use serde::de::Error;
                let mut error = None;
                let mut message = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "error" if error.is_none() => error = Some(map.next_value::<String>()?),
                        "message" if message.is_none() => {
                            message = Some(map.next_value::<String>()?)
                        }
                        _ => return Err(M::Error::custom("duplicate or unexpected refusal field")),
                    }
                }
                Ok(Refusal {
                    error: error.ok_or_else(|| M::Error::custom("missing error"))?,
                })
            }
        }
        d.deserialize_map(V)
    }
}
fn known_refusal(code: u16, response: ureq::Response) -> bool {
    if response.all("Transfer-Encoding").len() != 0 {
        return false;
    }
    let lengths = response.all("Content-Length");
    let types = response.all("Content-Type");
    if lengths.len() != 1
        || types.len() != 1
        || !types[0]
            .split(';')
            .next()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
    {
        return false;
    }
    let value = lengths[0];
    if value.is_empty() || value.len() > 4 || !value.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(len) = value.parse::<usize>() else {
        return false;
    };
    if len == 0 || len > 8192 {
        return false;
    }
    let mut bytes = Vec::new();
    if response
        .into_reader()
        .take((len + 1) as u64)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() != len
    {
        return false;
    }
    let Ok(reply) = serde_json::from_slice::<Refusal>(&bytes) else {
        return false;
    };
    matches!(
        (code, reply.error.as_str()),
        (
            400,
            "cwd_not_allowed"
                | "cwd_required"
                | "input_required"
                | "invalid_cwd"
                | "invalid_input"
                | "read_only_unsupported"
        ) | (401, "unauthorized")
            | (404, "unknown_agent")
            | (413, "command_input_too_large")
    )
}
enum Reply {
    Success(Value),
    Refused,
    Unknown,
}
fn submit(port: u16, token: &str, payload: &Value) -> Reply {
    let agent = ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .redirects(0)
        .timeout(Duration::from_secs(5))
        .max_idle_connections(0)
        .build();
    let response = agent
        .post(&format!("http://127.0.0.1:{port}/v1/tasks"))
        .set("Authorization", &format!("Bearer {token}"))
        .set("Content-Type", "application/json")
        .send_json(payload);
    match response {
        Ok(r) => {
            if !(200..300).contains(&r.status()) {
                return Reply::Unknown;
            }
            let mut bytes = Vec::new();
            if r.into_reader()
                .take(1024 * 1024 + 1)
                .read_to_end(&mut bytes)
                .is_err()
                || bytes.len() > 1024 * 1024
            {
                return Reply::Unknown;
            }
            match serde_json::from_slice::<Value>(&bytes) {
                Ok(v) if v.is_object() => Reply::Success(v),
                _ => Reply::Unknown,
            }
        }
        Err(ureq::Error::Status(code, r)) => {
            if known_refusal(code, r) {
                Reply::Refused
            } else {
                Reply::Unknown
            }
        }
        Err(_) => Reply::Unknown,
    }
}
pub(crate) fn approve(
    root: &Path,
    job: &str,
    digest: &str,
    port: u16,
    inbox_port: Option<u16>,
) -> Result<(), String> {
    if port == 0 {
        return Err("invalid relay port".into());
    }
    if inbox_port == Some(0) {
        return Err("invalid loopback inbox port".into());
    }
    let token = std::env::var("AGENT_RELAY_TOKEN")
        .ok()
        .filter(|v| !v.is_empty() && !v.chars().any(char::is_control))
        .ok_or("set AGENT_RELAY_TOKEN in the local operator environment")?;
    unsafe { libc::umask(0o077) };
    let _lock = lock(root)?;
    let mut db = crate::doorway_read::database(root, true)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| "cannot lock doorway database")?;
    let inspected = crate::doorway_read::inspect_locked(&tx, root, job, now()?)?;
    if !equal(
        digest,
        inspected["approvalDigest"]
            .as_str()
            .ok_or("invalid approval")?,
    ) {
        return Err("approval_code_mismatch".into());
    }
    let principal = inspected["connectorId"]
        .as_str()
        .ok_or("invalid connector")?;
    let imported = origin(&tx, job, principal)?;
    if imported && !inbox_port.is_some_and(|p| p != 0) {
        return Err("imported job requires the configured inbox (--inbox-port)".into());
    }
    let request_id: String = tx
        .query_row("SELECT request_id FROM jobs WHERE id=?", [job], |r| {
            r.get(0)
        })
        .map_err(|_| "invalid job")?;
    if tx
        .execute(
            "UPDATE jobs SET status='claimed' WHERE id=? AND status='pending'",
            [job],
        )
        .map_err(|_| "cannot claim job")?
        != 1
    {
        return Err("job_not_pending".into());
    }
    tx.commit().map_err(|_| "cannot durably claim job")?;
    if imported {
        match crate::doorway_inbox::authorize(root, inbox_port.unwrap(), &inspected, &request_id) {
            Ok(true) => (),
            Ok(false) => {
                if db
                    .execute(
                        "UPDATE jobs SET status='refused' WHERE id=? AND status='claimed'",
                        [job],
                    )
                    .map_err(|_| "claim retained")?
                    != 1
                {
                    return Err("claim state changed; inspect the job manually".into());
                }
                return Err("inbox did not authorize this job; no task was submitted".into());
            }
            Err(_) => {
                return Err(
                    "inbox unavailable or invalid; no task submitted; claim retained".into(),
                )
            }
        }
    }
    match submit(port, &token, &inspected["effective"]) {
        Reply::Refused => {
            if db
                .execute(
                    "UPDATE jobs SET status='refused' WHERE id=? AND status='claimed'",
                    [job],
                )
                .map_err(|_| "claim retained; could not record refusal")?
                != 1
            {
                return Err("claim state changed; inspect the job manually".into());
            }
            Err("local Relay explicitly refused the job".into())
        }
        Reply::Unknown => {
            Err("Relay call did not return a usable result; do not replay a claimed job".into())
        }
        Reply::Success(value) => {
            let id = value
                .get("taskId")
                .filter(|v| !v.is_null() && *v != "")
                .or_else(|| value.get("id"))
                .and_then(Value::as_str)
                .filter(|v| crate::doorway_read::name(v))
                .ok_or("unknown_dispatch_result; claim retained")?;
            let status = value["status"]
                .as_str()
                .filter(|v| {
                    [
                        "queued",
                        "running",
                        "completed",
                        "failed",
                        "cancelled",
                        "timed_out",
                    ]
                    .contains(v)
                })
                .unwrap_or("submitted");
            if db
                .execute(
                    "UPDATE jobs SET status=?, relay_id=? WHERE id=? AND status='claimed'",
                    params![status, id, job],
                )
                .map_err(|_| "dispatch result could not be recorded; claim retained")?
                != 1
            {
                return Err("dispatch state changed; inspect the job manually".into());
            }
            Ok(())
        }
    }
}
pub(crate) fn deny(root: &Path, job: &str) -> Result<(), String> {
    unsafe { libc::umask(0o077) };
    let mut db = crate::doorway_read::database(root, true)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| "cannot lock doorway database")?;
    let _profiles = crate::doorway_read::profiles(root)?;
    let current = tx
        .query_row(
            "SELECT principal, status, expires FROM jobs WHERE id=?",
            [job],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()
        .map_err(|_| "invalid doorway database")?
        .ok_or("job_not_pending")?;
    if current.1 != "pending" || current.2 <= now()? {
        return Err("job_not_pending".into());
    }
    if origin(&tx, job, &current.0)? {
        return Err("imported job requires inbox authorization".into());
    }
    if tx
        .execute(
            "UPDATE jobs SET status='denied' WHERE id=? AND status='pending'",
            [job],
        )
        .map_err(|_| "cannot deny job")?
        != 1
    {
        return Err("job_not_pending".into());
    }
    tx.commit().map_err(|_| "cannot durably deny job")?;
    Ok(())
}
