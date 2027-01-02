//! Pull sanitized job envelopes and report local states; never dispatch work.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{
    de::{MapAccess, SeqAccess, Visitor},
    Deserialize,
};
use serde_json::{json, Value};
use std::{
    collections::HashSet, fs::OpenOptions, io::Write, os::unix::fs::OpenOptionsExt, path::Path,
};

// Reject duplicate members at every depth, rather than silently keeping the last.
pub(crate) struct Strict(pub(crate) Value);
impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Strict;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON without duplicate members")
            }
            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Strict, E> {
                Ok(Strict(json!(v)))
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Strict, E> {
                Ok(Strict(json!(v)))
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Strict, E> {
                Ok(Strict(json!(v)))
            }
            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Strict, E> {
                Ok(Strict(json!(v)))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Strict, E> {
                Ok(Strict(json!(v)))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Strict, E> {
                Ok(Strict(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Strict, A::Error> {
                let mut out = Vec::new();
                while let Some(v) = a.next_element::<Strict>()? {
                    out.push(v.0);
                }
                Ok(Strict(Value::Array(out)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Strict, A::Error> {
                use serde::de::Error;
                let mut out = serde_json::Map::new();
                let mut seen = HashSet::new();
                while let Some(k) = a.next_key::<String>()? {
                    if !seen.insert(k.clone()) {
                        return Err(A::Error::custom("duplicate member"));
                    }
                    out.insert(k, a.next_value::<Strict>()?.0);
                }
                Ok(Strict(Value::Object(out)))
            }
        }
        d.deserialize_any(V)
    }
}
fn request(root: &Path, port: u16, body: &Value) -> Result<Value, String> {
    let bytes = crate::doorway::inbox::call(root, port, body)
        .map_err(|_| "inbox unavailable or invalid response")?;
    serde_json::from_slice::<Strict>(&bytes)
        .map(|v| v.0)
        .map_err(|_| "invalid inbox response".into())
}
fn id(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub(crate) fn init(root: &Path) -> Result<(), String> {
    let key = format!(
        "runner_{}\n",
        URL_SAFE_NO_PAD.encode(crate::doorway::lifecycle::random::<32>()?)
    );
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root.join("runner.key"))
        .map_err(|_| "cannot create runner key")?;
    file.write_all(key.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|_| "cannot write runner key".to_string())
}
pub(crate) fn sync(root: &Path, port: u16, now: i64) -> Result<usize, String> {
    let profiles = crate::doorway::read::profiles(root)?;
    let names = profiles
        .as_object()
        .ok_or("invalid profiles")?
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    let mut db = crate::doorway::lifecycle::db(root, true)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS poll_tracking (id TEXT PRIMARY KEY, reported TEXT)",
    )
    .map_err(|_| "cannot initialize tracking")?;
    let reply = request(root, port, &json!({"operation":"pull", "profiles":names}))?;
    let jobs = reply
        .as_object()
        .filter(|o| o.len() == 1)
        .and_then(|o| o.get("jobs"))
        .and_then(Value::as_array)
        .filter(|a| a.len() <= 24)
        .ok_or("invalid inbox response")?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| "cannot lock doorway database")?;
    let mut accepted = 0;
    for job in jobs {
        let obj = job
            .as_object()
            .filter(|o| o.len() == 5)
            .ok_or("invalid job envelope")?;
        let get = |k: &str| {
            obj.get(k)
                .and_then(Value::as_str)
                .ok_or("invalid job envelope")
        };
        let jid = get("jobId")?;
        let principal = get("connectorId")?;
        let profile = get("profile")?;
        let rid = get("requestId")?;
        let expires = obj
            .get("expires")
            .and_then(Value::as_i64)
            .ok_or("invalid job envelope")?;
        if !id(jid)
            || !id(principal)
            || !crate::doorway::read::name(profile)
            || !crate::doorway::read::name(rid)
        {
            return Err("invalid job envelope".into());
        }
        let Some(config) = profiles.get(profile) else {
            continue;
        };
        if !(now < expires && expires <= now + 900) {
            continue;
        }
        let existing: Option<(String, String, String, i64)> = tx
            .query_row(
                "SELECT principal,profile,request_id,expires FROM jobs WHERE id=?",
                [jid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(|_| "invalid doorway database")?;
        if let Some(existing) = existing {
            let tracked: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM poll_tracking WHERE id=?)",
                    [jid],
                    |r| r.get(0),
                )
                .map_err(|_| "invalid tracking")?;
            if !tracked || existing != (principal.into(), profile.into(), rid.into(), expires) {
                return Err("inbox job ID conflict".into());
            }
            continue;
        }
        let scopes = serde_json::to_string(&names).map_err(|_| "invalid profiles")?;
        tx.execute(
            "INSERT INTO keys(id,scopes) VALUES(?,?) ON CONFLICT(id) DO NOTHING",
            params![principal, scopes],
        )
        .map_err(|_| "cannot import connector")?;
        let (digest, active): (Option<String>, bool) = tx
            .query_row(
                "SELECT digest,active FROM keys WHERE id=?",
                [principal],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| "invalid connector")?;
        if digest.is_some() {
            return Err("connector ID conflicts with a local connector".into());
        }
        if !active {
            continue;
        }
        let total: i64 = tx
            .query_row("SELECT count(*) FROM poll_tracking", [], |r| r.get(0))
            .map_err(|_| "invalid tracking")?;
        let active: i64 = tx.query_row("SELECT count(*) FROM jobs j JOIN poll_tracking t ON t.id=j.id WHERE (j.status='pending' AND j.expires>?) OR j.status IN ('claimed','submitted','queued','running')", [now], |r| r.get(0)).map_err(|_| "invalid tracking")?;
        if total >= 4096 || active >= 24 {
            continue;
        }
        let hash = crate::doorway::read::fingerprint(config)?;
        tx.execute(
            "INSERT INTO jobs VALUES(?,?,?,?,?,?,?,'pending',NULL)",
            params![jid, principal, profile, rid, hash, now, expires],
        )
        .map_err(|_| "cannot import job")?;
        tx.execute("INSERT INTO poll_tracking(id) VALUES(?)", [jid])
            .map_err(|_| "cannot track job")?;
        accepted += 1;
    }
    tx.commit().map_err(|_| "cannot commit imports")?;
    let reports = {
        let mut stmt = db.prepare("SELECT j.id,j.status FROM poll_tracking t JOIN jobs j ON j.id=t.id WHERE j.status<>'pending' AND (t.reported IS NULL OR t.reported<>j.status) ORDER BY j.created,j.id LIMIT 24").map_err(|_| "cannot read reports")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|_| "cannot read reports")?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|_| "invalid report")?
    };
    for (jid, state) in reports {
        if !id(&jid)
            || ![
                "claimed",
                "submitted",
                "queued",
                "running",
                "completed",
                "failed",
                "cancelled",
                "timed_out",
                "denied",
                "refused",
                "dispatch_unknown",
            ]
            .contains(&state.as_str())
        {
            return Err("invalid local report".into());
        }
        if request(
            root,
            port,
            &json!({"operation":"report","jobId":jid,"status":state}),
        )? != json!({"accepted":true})
        {
            return Err("invalid status acknowledgement".into());
        }
        db.execute(
            "UPDATE poll_tracking SET reported=? WHERE id=?",
            params![state, jid],
        )
        .map_err(|_| "cannot record report")?;
    }
    Ok(accepted)
}

#[cfg(test)]
mod tests {
    use super::Strict;
    #[test]
    fn rejects_duplicate_json_members_at_any_depth() {
        for body in [r#"{"jobs":[],"jobs":[]}"#, r#"{"jobs":[{"id":1,"id":2}]}"#] {
            assert!(serde_json::from_str::<Strict>(body).is_err());
        }
    }
}
