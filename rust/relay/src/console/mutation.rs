//! Opt-in owner mutations, committed atomically and guarded by revisions.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug)]
pub(crate) enum Error {
    Invalid,
    Conflict,
    Unavailable,
}
fn equal(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |x, (a, b)| x | (a ^ b)) == 0
}
fn time() -> Result<i64, Error> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Unavailable)?
        .as_secs() as i64)
}
pub(crate) fn mutate(inbox: &Path, local: &Path, path: &str, data: &Value) -> Result<Value, Error> {
    let obj = data.as_object().ok_or(Error::Invalid)?;
    if path == "/jobs/deny" {
        if obj.len() != 1 {
            return Err(Error::Invalid);
        }
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| crate::doorway::read::name(s))
            .ok_or(Error::Invalid)?;
        crate::doorway::read::state(local).map_err(|_| Error::Unavailable)?;
        let db = crate::doorway::read::database(local, true).map_err(|_| Error::Unavailable)?;
        let changed = db
            .execute(
                "UPDATE jobs SET status='denied' WHERE id=? AND status='pending' AND expires>?",
                params![id, time()?],
            )
            .map_err(|_| Error::Unavailable)?;
        return if changed == 1 {
            Ok(json!({"ok":true}))
        } else {
            Err(Error::Conflict)
        };
    }
    let expected = match path {
        "/keys" => 3,
        "/keys/replace" => 3,
        "/keys/revoke" => 2,
        _ => return Err(Error::Invalid),
    };
    if obj.len() != expected {
        return Err(Error::Invalid);
    }
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| crate::doorway::read::name(s))
        .ok_or(Error::Invalid)?;
    crate::doorway::read::state(inbox).map_err(|_| Error::Unavailable)?;
    let mut db = crate::doorway::read::database(inbox, true).map_err(|_| Error::Unavailable)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Error::Unavailable)?;
    let row: Option<(String, String)> = tx
        .query_row(
            "SELECT id,scopes FROM keys WHERE name=? AND active=1",
            [name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|_| Error::Unavailable)?;
    if path != "/keys" {
        let revision = obj
            .get("revision")
            .and_then(Value::as_str)
            .filter(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            .ok_or(Error::Invalid)?;
        let current = row.as_ref().ok_or(Error::Conflict)?;
        if !equal(
            &crate::doorway::read::fingerprint(&json!(current.0)).map_err(|_| Error::Unavailable)?,
            revision,
        ) {
            return Err(Error::Conflict);
        }
    } else if row.is_some() {
        return Err(Error::Conflict);
    }
    if path == "/keys/revoke" {
        tx.execute(
            "UPDATE keys SET active=0,name=NULL WHERE name=? AND active=1",
            [name],
        )
        .map_err(|_| Error::Unavailable)?;
        tx.commit().map_err(|_| Error::Unavailable)?;
        return Ok(json!({"ok":true}));
    }
    let ttl = obj
        .get("ttlSeconds")
        .and_then(Value::as_i64)
        .filter(|n| (300..=3600).contains(n))
        .ok_or(Error::Invalid)?;
    let visible = crate::doorway::authority::advertised(inbox).map_err(|_| Error::Unavailable)?;
    let values = if path == "/keys/replace" {
        serde_json::from_str::<Value>(&row.as_ref().ok_or(Error::Conflict)?.1)
            .map_err(|_| Error::Unavailable)?
    } else {
        obj.get("profiles").cloned().ok_or(Error::Invalid)?
    };
    let profiles = values
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= visible.as_object().map_or(0, |o| o.len()))
        .ok_or(Error::Invalid)?;
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    for p in profiles {
        let p = p
            .as_str()
            .filter(|s| crate::doorway::read::name(s) && visible.get(s).is_some())
            .ok_or(Error::Invalid)?;
        if !seen.insert(p) {
            return Err(Error::Invalid);
        }
        names.push(p.to_owned());
    }
    names.sort();
    let id = crate::doorway::lifecycle::random::<16>()
        .map_err(|_| Error::Unavailable)?
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let secret = URL_SAFE_NO_PAD
        .encode(crate::doorway::lifecycle::random::<32>().map_err(|_| Error::Unavailable)?);
    let digest = format!("{:x}", Sha256::digest(secret.as_bytes()));
    let expiry = time()?.checked_add(ttl).ok_or(Error::Unavailable)?;
    if path == "/keys/replace" {
        tx.execute(
            "UPDATE keys SET active=0,name=NULL WHERE name=? AND active=1",
            [name],
        )
        .map_err(|_| Error::Unavailable)?;
    }
    tx.execute(
        "INSERT INTO keys(id,name,digest,scopes) VALUES(?,?,?,?)",
        params![
            id,
            name,
            digest,
            serde_json::to_string(&names).map_err(|_| Error::Unavailable)?
        ],
    )
    .map_err(|_| Error::Unavailable)?;
    tx.execute("INSERT INTO key_expiry VALUES(?,?)", params![id, expiry])
        .map_err(|_| Error::Unavailable)?;
    let revision = crate::doorway::read::fingerprint(&json!(id)).map_err(|_| Error::Unavailable)?;
    tx.commit().map_err(|_| Error::Unavailable)?;
    Ok(
        json!({"name":name,"key":format!("relay_{id}.{secret}"),"profiles":names,"expiresAt":expiry,"revision":revision}),
    )
}
