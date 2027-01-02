//! Scoped, transactional MCP doorway tools. They never submit Relay tasks.
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

fn hex_id(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |x, (a, b)| x | (a ^ b)) == 0
}
pub(crate) fn authenticate(
    db: &mut Connection,
    auth: &str,
    now: i64,
) -> Result<String, &'static str> {
    let (id, secret) = auth
        .strip_prefix("Bearer relay_")
        .and_then(|s| s.split_once('.'))
        .ok_or("unauthorized")?;
    if !hex_id(id)
        || secret.len() != 43
        || !secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        return Err("unauthorized");
    }
    let digest = format!("{:x}", Sha256::digest(secret.as_bytes()));
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| "unavailable")?;
    let row:Option<(Option<String>,i64,i64)>=tx.query_row("SELECT digest,window,count FROM keys LEFT JOIN key_expiry USING(id) WHERE id=? AND active=1 AND (expires IS NULL OR expires>?)",params![id,now],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|_| "unavailable")?;
    let (saved, window, count) = row.ok_or("unauthorized")?;
    if !saved.as_deref().is_some_and(|s| same(s, &digest)) {
        return Err("unauthorized");
    }
    let slot = now / 60;
    let count = if slot == window { count } else { 0 };
    if count >= 30 {
        return Err("rate_limited");
    }
    tx.execute(
        "UPDATE keys SET window=?,count=? WHERE id=?",
        params![slot, count + 1, id],
    )
    .map_err(|_| "unavailable")?;
    tx.commit().map_err(|_| "unavailable")?;
    Ok(id.into())
}
pub(crate) fn call(
    db: &mut Connection,
    root: &Path,
    principal: &str,
    name: &str,
    args: &Value,
    now: i64,
    inbox: bool,
) -> Result<Value, &'static str> {
    crate::doorway::read::state(root).map_err(|_| "unavailable")?;
    let profiles = if inbox {
        crate::doorway::authority::advertised(root)
    } else {
        crate::doorway::read::profiles(root)
    }
    .map_err(|_| "unavailable")?;
    let obj = args.as_object().ok_or("invalid_arguments")?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| "unavailable")?;
    let scope:Option<String>=tx.query_row("SELECT scopes FROM keys LEFT JOIN key_expiry USING(id) WHERE id=? AND active=1 AND (expires IS NULL OR expires>?)",params![principal,now],|r|r.get(0)).optional().map_err(|_| "unavailable")?;
    let scopes: Vec<String> =
        serde_json::from_str(&scope.ok_or("unauthorized")?).map_err(|_| "unavailable")?;
    let permitted = |s: &str| scopes.iter().any(|x| x == s) && profiles.get(s).is_some();
    let result = match name {
        "list_profiles" if obj.is_empty() => {
            let mut p: Vec<_> = scopes.iter().filter(|s| permitted(s)).cloned().collect();
            p.sort();
            p.dedup();
            json!({"profiles":p})
        }
        "submit_job"
            if obj.len() == 2 && obj.contains_key("profile") && obj.contains_key("requestId") =>
        {
            let profile = obj["profile"]
                .as_str()
                .filter(|s| permitted(s))
                .ok_or("profile_not_allowed")?;
            let rid = obj["requestId"]
                .as_str()
                .filter(|s| crate::doorway::read::name(s))
                .ok_or("invalid_request_id")?;
            let hash =
                crate::doorway::read::fingerprint(&profiles[profile]).map_err(|_| "unavailable")?;
            let old:Option<(String,String,String,String,i64)>=tx.query_row("SELECT id,profile,config_hash,status,expires FROM jobs WHERE principal=? AND request_id=?",params![principal,rid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(|_| "unavailable")?;
            if let Some((id, p, h, status, expires)) = old {
                if p != profile || h != hash {
                    return Err("request_id_conflict");
                }
                json!({"jobId":id,"status":if status=="pending" && expires<=now {"expired"} else {&status}})
            } else {
                let history: i64 = tx
                    .query_row(
                        "SELECT count(*) FROM jobs WHERE principal=?",
                        [principal],
                        |r| r.get(0),
                    )
                    .map_err(|_| "unavailable")?;
                if history >= 4096 {
                    return Err("history_limit");
                }
                let count:i64=tx.query_row("SELECT count(*) FROM jobs WHERE principal=? AND ((status='pending' AND expires>?) OR status IN ('claimed','submitted','queued','running'))",params![principal,now],|r|r.get(0)).map_err(|_| "unavailable")?;
                if count >= 3 {
                    return Err("job_limit");
                }
                let expiry: Option<i64> = tx
                    .query_row(
                        "SELECT expires FROM key_expiry WHERE id=?",
                        [principal],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|_| "unavailable")?;
                let id = crate::doorway::lifecycle::random::<16>()
                    .map_err(|_| "unavailable")?
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>();
                tx.execute(
                    "INSERT INTO jobs VALUES(?,?,?,?,?,?,?,'pending',NULL)",
                    params![
                        id,
                        principal,
                        profile,
                        rid,
                        hash,
                        now,
                        expiry.unwrap_or(now + 900).min(now + 900)
                    ],
                )
                .map_err(|_| "unavailable")?;
                json!({"jobId":id,"status":"pending"})
            }
        }
        "job_status" if obj.len() == 1 && obj.get("jobId").and_then(Value::as_str).is_some() => {
            let row: Option<(String, String, i64)> = tx
                .query_row(
                    "SELECT profile,status,expires FROM jobs WHERE id=? AND principal=?",
                    params![obj["jobId"].as_str().unwrap(), principal],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(|_| "unavailable")?;
            let (profile, status, expires) =
                row.filter(|(p, _, _)| permitted(p)).ok_or("unknown_job")?;
            let _ = profile;
            json!({"jobId":obj["jobId"],"status":if status=="pending" && expires<=now {"expired"} else {&status}})
        }
        "list_profiles" | "submit_job" | "job_status" => return Err("invalid_arguments"),
        _ => return Err("tool_not_allowed"),
    };
    tx.commit().map_err(|_| "unavailable")?;
    Ok(result)
}
