//! Inbox authority: alias-only job metadata, grants and monotone status reports.
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::{collections::HashSet, path::Path};

pub(crate) fn advertised(root: &Path) -> Result<Value, String> {
    crate::doorway::read::state(root)?;
    let bytes = crate::doorway::read::private_file(&root.join("inbox-profiles.json"), 8192)?;
    let value = serde_json::from_slice::<crate::doorway::sync::Strict>(&bytes)
        .map_err(|_| "invalid inbox profile IDs")?
        .0;
    let aliases = value
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 20)
        .ok_or("invalid inbox profile IDs")?;
    let mut result = serde_json::Map::new();
    for alias in aliases {
        let name = alias
            .as_str()
            .filter(|s| crate::doorway::read::name(s))
            .ok_or("invalid inbox profile IDs")?;
        if result.insert(name.into(), Value::Null).is_some() {
            return Err("invalid inbox profile IDs".into());
        }
    }
    Ok(Value::Object(result))
}
fn hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn scoped(
    db: &Connection,
    id: &str,
    profile: &str,
    now: i64,
    profiles: &Value,
) -> Result<bool, i32> {
    let scope:Option<String>=db.query_row("SELECT scopes FROM keys LEFT JOIN key_expiry USING(id) WHERE id=? AND active=1 AND (expires IS NULL OR expires>?)",params![id,now],|r|r.get(0)).optional().map_err(|_|503)?;
    let Some(scope) = scope else { return Ok(false) };
    let scopes: Vec<String> = serde_json::from_str(&scope).map_err(|_| 503)?;
    Ok(profiles.get(profile).is_some() && scopes.iter().any(|s| s == profile))
}
pub(crate) fn handle(
    db: &mut Connection,
    root: &Path,
    body: &Value,
    now: i64,
) -> Result<Value, i32> {
    let obj = body.as_object().ok_or(400)?;
    match obj.get("operation").and_then(Value::as_str) {
        Some("pull") if obj.len() == 2 => {
            let aliases = obj
                .get("profiles")
                .and_then(Value::as_array)
                .filter(|a| a.len() <= 100)
                .ok_or(400)?;
            let mut requested = HashSet::new();
            for alias in aliases {
                let s = alias
                    .as_str()
                    .filter(|s| crate::doorway::read::name(s))
                    .ok_or(400)?;
                if !requested.insert(s) {
                    return Err(400);
                }
            }
            let profiles = advertised(root).map_err(|_| 503)?;
            let mut statement=db.prepare("SELECT j.id,j.profile,j.principal,j.request_id,j.expires FROM jobs j JOIN keys k ON j.principal=k.id LEFT JOIN key_expiry e ON k.id=e.id WHERE j.status='pending' AND j.expires>? AND k.active=1 AND (e.expires IS NULL OR e.expires>?) ORDER BY j.created,j.id").map_err(|_|503)?;
            let rows = statement
                .query_map(params![now, now], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                })
                .map_err(|_| 503)?;
            let mut jobs = Vec::new();
            for row in rows {
                let (id, profile, principal, rid, expires) = row.map_err(|_| 503)?;
                if requested.contains(profile.as_str())
                    && scoped(db, &principal, &profile, now, &profiles)?
                {
                    jobs.push(json!({"jobId":id,"connectorId":principal,"profile":profile,"requestId":rid,"expires":expires}));
                    if jobs.len() == 24 {
                        break;
                    }
                }
            }
            Ok(json!({"jobs":jobs}))
        }
        Some("authorize") if obj.len() == 7 => {
            let field = |k: &str| obj.get(k).and_then(Value::as_str).ok_or(400);
            let id = field("jobId")?;
            let principal = field("connectorId")?;
            let profile = field("profile")?;
            let rid = field("requestId")?;
            let binding = field("binding")?;
            let expiry = obj.get("expires").and_then(Value::as_i64).ok_or(400)?;
            if !hex(id, 32)
                || !hex(principal, 32)
                || !hex(binding, 64)
                || !crate::doorway::read::name(profile)
                || !crate::doorway::read::name(rid)
            {
                return Err(400);
            }
            let profiles = advertised(root).map_err(|_| 503)?;
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| 503)?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| 503)?
                .as_secs() as i64;
            let row: Option<(String, String, String, i64, String)> = tx
                .query_row(
                    "SELECT principal,profile,request_id,expires,status FROM jobs WHERE id=?",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()
                .map_err(|_| 503)?;
            let allowed = row.is_some_and(|r| {
                r == (
                    principal.into(),
                    profile.into(),
                    rid.into(),
                    expiry,
                    "pending".into(),
                )
            }) && expiry > now
                && scoped(&tx, principal, profile, now, &profiles)?;
            if !allowed {
                return Ok(json!({"authorized":false}));
            }
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS inbox_authorizations (job_id TEXT PRIMARY KEY)",
            )
            .map_err(|_| 503)?;
            let inserted = tx
                .execute("INSERT OR IGNORE INTO inbox_authorizations VALUES(?)", [id])
                .map_err(|_| 503)?;
            tx.commit().map_err(|_| 503)?;
            if inserted == 0 {
                return Ok(json!({"authorized":false}));
            }
            Ok(json!({"authorized":true,"binding":binding,"validUntil":expiry.min(now+5)}))
        }
        Some("report") if obj.len() == 3 => {
            let id = obj
                .get("jobId")
                .and_then(Value::as_str)
                .filter(|s| hex(s, 32))
                .ok_or(400)?;
            let status = obj
                .get("status")
                .and_then(Value::as_str)
                .filter(|s| rank(s).is_some() && *s != "pending")
                .ok_or(400)?;
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| 503)?;
            let old: Option<String> = tx
                .query_row("SELECT status FROM jobs WHERE id=?", [id], |r| r.get(0))
                .optional()
                .map_err(|_| 503)?;
            let old = old.ok_or(404)?;
            let current = rank(&old).ok_or(503)?;
            let next = rank(status).ok_or(400)?;
            if current < 5 && (next >= 5 || next > current) {
                tx.execute("UPDATE jobs SET status=? WHERE id=?", params![status, id])
                    .map_err(|_| 503)?;
            }
            tx.commit().map_err(|_| 503)?;
            Ok(json!({"accepted":true}))
        }
        _ => Err(400),
    }
}
fn rank(s: &str) -> Option<u8> {
    match s {
        "pending" => Some(0),
        "claimed" => Some(1),
        "submitted" => Some(2),
        "queued" => Some(3),
        "running" => Some(4),
        "completed" | "failed" | "cancelled" | "timed_out" | "denied" | "refused"
        | "dispatch_unknown" => Some(5),
        _ => None,
    }
}
