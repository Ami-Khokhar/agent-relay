use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::PathBuf;

fn now() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64 / 1000.0
}
fn db(write: bool) -> Result<Option<Connection>, String> {
    let dir = std::env::var_os("AGENT_RELAY_STATE_DIR")
        .or_else(|| std::env::var_os("A2A_RELAY_STATE_DIR"));
    let Some(dir) = dir else { return Ok(None) };
    let path = PathBuf::from(dir).join(crate::stores::TEAMS);
    if !path.exists() {
        return Ok(None);
    }
    let mut c = if write {
        crate::teams::db::open_write(&path)
    } else {
        crate::teams::db::open_read(&path)
    }
    .map_err(|e| e.to_string())?;
    let complete = ["receipt", "lease_until", "ack_receipt"]
        .iter()
        .all(|name| {
            c.prepare("SELECT name FROM pragma_table_info('deliveries') WHERE name=?1")
                .and_then(|mut s| s.exists([name]))
                .unwrap_or(false)
        });
    if complete {
        return Ok(Some(c));
    }
    if !write {
        drop(c);
        c = crate::teams::db::open_write(&path).map_err(|e| e.to_string())?;
    }
    let tx = c
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    for name in ["receipt", "lease_until", "ack_receipt"] {
        let exists: bool = tx
            .prepare("SELECT name FROM pragma_table_info('deliveries') WHERE name=?1")
            .and_then(|mut s| s.exists([name]))
            .map_err(|e| e.to_string())?;
        if !exists {
            tx.execute(
                &format!(
                    "ALTER TABLE deliveries ADD COLUMN {name} {}",
                    if name == "lease_until" {
                        "REAL"
                    } else {
                        "TEXT"
                    }
                ),
                [],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(Some(c))
}
fn team_items(
    c: &Connection,
    handle: &str,
    limit: Option<u64>,
    claimable_at: Option<f64>,
) -> Result<Vec<Value>, String> {
    // One conclusion set for the pending rows: a correlated EXISTS scanned every event per delivery.
    let sql = match (limit.is_some(), claimable_at.is_some()) {
        (true, true) => "SELECT e.id,e.thread_id,e.actor,e.body,e.created,e.kind,e.run_id,e.assignment_id,d.receipt,d.lease_until, c.thread_id IS NOT NULL FROM deliveries d JOIN events e ON e.id=d.event_id LEFT JOIN (SELECT DISTINCT run_id, thread_id FROM events WHERE kind='conclusion' AND thread_id IS NOT NULL) c ON c.run_id=e.run_id AND c.thread_id=e.thread_id WHERE d.recipient=?1 AND d.acknowledged IS NULL AND (d.receipt IS NULL OR d.lease_until<=?2) ORDER BY e.created, e.id LIMIT ?3",
        (false, true) => "SELECT e.id,e.thread_id,e.actor,e.body,e.created,e.kind,e.run_id,e.assignment_id,d.receipt,d.lease_until, c.thread_id IS NOT NULL FROM deliveries d JOIN events e ON e.id=d.event_id LEFT JOIN (SELECT DISTINCT run_id, thread_id FROM events WHERE kind='conclusion' AND thread_id IS NOT NULL) c ON c.run_id=e.run_id AND c.thread_id=e.thread_id WHERE d.recipient=?1 AND d.acknowledged IS NULL AND (d.receipt IS NULL OR d.lease_until<=?2) ORDER BY e.seq",
        (true, false) => "SELECT e.id,e.thread_id,e.actor,e.body,e.created,e.kind,e.run_id,e.assignment_id,d.receipt,d.lease_until, c.thread_id IS NOT NULL FROM deliveries d JOIN events e ON e.id=d.event_id LEFT JOIN (SELECT DISTINCT run_id, thread_id FROM events WHERE kind='conclusion' AND thread_id IS NOT NULL) c ON c.run_id=e.run_id AND c.thread_id=e.thread_id WHERE d.recipient=?1 AND d.acknowledged IS NULL ORDER BY e.created, e.id LIMIT ?2",
        (false, false) => "SELECT e.id,e.thread_id,e.actor,e.body,e.created,e.kind,e.run_id,e.assignment_id,d.receipt,d.lease_until, c.thread_id IS NOT NULL FROM deliveries d JOIN events e ON e.id=d.event_id LEFT JOIN (SELECT DISTINCT run_id, thread_id FROM events WHERE kind='conclusion' AND thread_id IS NOT NULL) c ON c.run_id=e.run_id AND c.thread_id=e.thread_id WHERE d.recipient=?1 AND d.acknowledged IS NULL ORDER BY e.seq",
    };
    let t = claimable_at.unwrap_or_else(now);
    let mut s = c.prepare(sql).map_err(|e| e.to_string())?;
    let map_row = |r: &rusqlite::Row| {
        let id: String = r.get(0)?;
        let thread: Option<String> = r.get(1)?;
        let receipt: Option<String> = r.get(8)?;
        let until: Option<f64> = r.get(9)?;
        Ok(json!({"surface":"team","id":id,"threadId":thread,"replyTo":if thread.as_deref()==Some(&id) {None} else {thread.clone()},"author":r.get::<_,String>(2)?,"body":r.get::<_,String>(3)?,"created":r.get::<_,f64>(4)?,"recipients":[handle],"kind":r.get::<_,String>(5)?,"context":{"teamId":r.get::<_,String>(6)?,"assignmentId":r.get::<_,Option<String>>(7)?},"status":if r.get::<_,bool>(10)? {"concluded"} else {"open"},"state":if receipt.is_some() && until.unwrap_or(0.0)>t {"claimed"} else {"pending"}}))
    };
    let rows = match (limit, claimable_at) {
        (Some(limit), Some(at)) => s.query_map(params![handle, at, limit], map_row),
        (None, Some(at)) => s.query_map(params![handle, at], map_row),
        (Some(limit), None) => s.query_map(params![handle, limit], map_row),
        (None, None) => s.query_map([handle], map_row),
    }
    .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}
fn claim_at(
    c: &Connection,
    team: &str,
    id: &str,
    handle: &str,
    lease: u64,
    t: f64,
) -> Result<Option<String>, String> {
    let receipt = uuid::Uuid::new_v4().simple().to_string();
    let n = c
        .execute(
            "UPDATE deliveries SET receipt=?1,lease_until=?2,ack_receipt=NULL WHERE event_id=?3 AND recipient=?4 AND acknowledged IS NULL AND (receipt IS NULL OR lease_until<=?5) AND EXISTS(SELECT 1 FROM events WHERE id=deliveries.event_id AND run_id=?6)",
            params![receipt, t + lease as f64, id, handle, t, team],
        )
        .map_err(|e| e.to_string())?;
    Ok((n > 0).then_some(receipt))
}
#[cfg(test)]
fn claim(
    c: &Connection,
    team: &str,
    id: &str,
    handle: &str,
    lease: u64,
) -> Result<Option<String>, String> {
    claim_at(c, team, id, handle, lease, now())
}
fn finish(
    c: &Connection,
    team: &str,
    id: &str,
    handle: &str,
    receipt: &str,
    action: &str,
) -> Result<bool, String> {
    let t = now();
    if action == "ack" {
        let n=c.execute("UPDATE deliveries SET acknowledged=?1,ack_receipt=?2,receipt=NULL,lease_until=NULL WHERE event_id=?3 AND recipient=?4 AND acknowledged IS NULL AND receipt=?2 AND lease_until>?1 AND EXISTS(SELECT 1 FROM events WHERE id=deliveries.event_id AND run_id=?5)",params![t,receipt,id,handle,team]).map_err(|e|e.to_string())?;
        if n > 0 {
            return Ok(true);
        }
        return c.query_row("SELECT 1 FROM deliveries d JOIN events e ON e.id=d.event_id WHERE e.run_id=?1 AND d.event_id=?2 AND d.recipient=?3 AND d.ack_receipt=?4",params![team,id,handle,receipt], |_|Ok(())).optional().map(|x|x.is_some()).map_err(|e|e.to_string());
    }
    c.execute("UPDATE deliveries SET receipt=NULL,lease_until=NULL WHERE event_id=?1 AND recipient=?2 AND acknowledged IS NULL AND receipt=?3 AND lease_until>?4 AND EXISTS(SELECT 1 FROM events WHERE id=deliveries.event_id AND run_id=?5)",params![id,handle,receipt,t,team]).map(|n|n>0).map_err(|e|e.to_string())
}
fn sort_items(items: &mut [Value]) {
    items.sort_by(|a, b| {
        a["created"]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&b["created"].as_f64().unwrap_or(0.0))
            .then_with(|| a["surface"].as_str().cmp(&b["surface"].as_str()))
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });
}
fn claim_items_in_tx(
    c: Option<&mut Connection>,
    h: &str,
    limit: u64,
    lease: u64,
    artifact_items: Vec<Value>,
    mut claim_artifact: impl FnMut(&str, &str, u64) -> Result<Option<String>, String>,
) -> Result<Vec<Value>, String> {
    let mut tx = match c {
        Some(conn) => Some(
            conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(|e| e.to_string())?,
        ),
        None => None,
    };
    let t = now();
    let mut items = if let Some(tx) = tx.as_deref() {
        team_items(tx, h, Some(limit), Some(t))?
    } else {
        vec![]
    };
    items.extend(artifact_items);
    sort_items(&mut items);
    let mut out = Vec::new();
    for mut item in items {
        let team = item["surface"] == "team";
        let source = item["context"][if team { "teamId" } else { "slug" }]
            .as_str()
            .unwrap_or("")
            .to_string();
        let id = item["id"].as_str().unwrap_or("").to_string();
        item["sourceId"] = json!(source);
        if item["state"] != "pending" {
            continue;
        }
        let receipt = if team {
            if let Some(tx) = tx.as_deref() {
                claim_at(tx, &source, &id, h, lease, t)?
            } else {
                None
            }
        } else {
            claim_artifact(&source, &id, lease)?
        };
        if let Some(r) = receipt {
            item["receipt"] = json!(r);
            item["state"] = json!("claimed");
        } else {
            continue;
        }
        out.push(item);
        if out.len() == limit as usize {
            break;
        }
    }
    if let Some(tx) = tx.take() {
        tx.commit().map_err(|e| e.to_string())?;
    }
    Ok(out)
}
fn release_leases_that_outlive_the_rollback(recipient: &str, leased: Vec<(String, String, String)>) -> String {
    let mut still_leased = String::new();
    for (source, id, receipt) in leased {
        if let Err(error) = crate::artifacts::delivery::finish(&source, &id, recipient, &receipt, "release") {
            still_leased += &format!("; {id} could not be released and returns when its lease expires: {error}");
        }
    }
    still_leased
}

fn run(action: &str, body: &Value) -> Result<Value, String> {
    let b = body.as_object().ok_or("Expected an object")?;
    let h = b
        .get("recipient")
        .and_then(Value::as_str)
        .ok_or("Invalid recipient")?;
    let h = h.strip_prefix('@').unwrap_or(h);
    if h.is_empty() || crate::artifacts::delivery::handle(h).ok().as_deref() != Some(&format!("@{h}"))
    {
        return Err("Invalid recipient".into());
    }
    let ah = format!("@{h}");
    if action == "peek" || action == "claim" {
        if b.keys()
            .any(|k| k != "recipient" && k != "limit" && !(action == "claim" && k == "lease"))
        {
            return Err("Invalid limit or fields".into());
        }
        let limit = match b.get("limit") {
            Some(v) => v
                .as_u64()
                .filter(|n| (1..=1000).contains(n))
                .ok_or("Invalid limit or fields")?,
            None => 50,
        };
        let lease = match b.get("lease") {
            Some(v) => v
                .as_u64()
                .filter(|n| (2..=300).contains(n))
                .ok_or("Invalid lease")?,
            None => 30,
        };
        let mut c = db(action == "claim")?;
        if action == "claim" {
            let artifact_items = crate::artifacts::delivery::items(&ah)?;
            let mut leased = Vec::new();
            let claimed = claim_items_in_tx(c.as_mut(), h, limit, lease, artifact_items, |s, id, l| {
                let receipt = crate::artifacts::delivery::claim(s, id, &ah, l)?;
                if let Some(r) = &receipt {
                    leased.push((s.to_string(), id.to_string(), r.clone()));
                }
                Ok(receipt)
            });
            return claimed
                .map(|out| json!({"items": out}))
                .map_err(|error| error + &release_leases_that_outlive_the_rollback(&ah, leased));
        }
        let mut items = if let Some(c) = &c {
            team_items(c, h, Some(limit), None)?
        } else {
            vec![]
        };
        items.extend(crate::artifacts::delivery::items(&ah)?);
        sort_items(&mut items);
        let mut out = Vec::new();
        for mut item in items {
            let team = item["surface"] == "team";
            let source = item["context"][if team { "teamId" } else { "slug" }]
                .as_str()
                .unwrap_or("")
                .to_string();
            item["sourceId"] = json!(source);
            out.push(item);
            if out.len() == limit as usize {
                break;
            }
        }
        return Ok(json!({"items":out}));
    }
    if action != "ack" && action != "release" {
        return Err("Invalid action".into());
    }
    if b.len() != 5 {
        return Err("Invalid delivery".into());
    }
    let get = |k: &str| {
        b.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or("Invalid delivery")
    };
    let surface = get("surface")?;
    let source = get("sourceId")?;
    let id = get("id")?;
    let receipt = get("receipt")?;
    let ok = match surface {
        "team" => {
            if let Some(c) = db(true)? {
                finish(&c, source, id, h, receipt, action)?
            } else {
                false
            }
        }
        "artifact" => {
            if source.len() > 64
                || !source
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                || !source
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            {
                return Err("Invalid source".into());
            }
            crate::artifacts::delivery::finish(source, id, &ah, receipt, action)?
        }
        _ => return Err("Invalid delivery".into()),
    };
    Ok(json!({"ok":ok}))
}
pub fn route(action: &str, body: &Value) -> (u16, Value) {
    match run(action, body) {
        Ok(v) if v.get("ok") == Some(&json!(false)) => (409, json!({"error":"stale_receipt"})),
        Ok(v) => (200, v),
        Err(e) => (400, json!({"error":"invalid_request","message":e})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wrong_receipt_and_expiry() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE events(id TEXT,run_id TEXT); CREATE TABLE deliveries(event_id TEXT,recipient TEXT,acknowledged REAL,receipt TEXT,lease_until REAL,ack_receipt TEXT); INSERT INTO events VALUES('event','team'); INSERT INTO deliveries(event_id,recipient) VALUES('event','user');").unwrap();
        let r = claim(&c, "team", "event", "user", 30).unwrap().unwrap();
        assert!(!finish(&c, "team", "event", "user", "wrong", "ack").unwrap());
        c.execute("UPDATE deliveries SET lease_until=?1", [now() - 1.0])
            .unwrap();
        assert!(!finish(&c, "team", "event", "user", &r, "ack").unwrap());
        let r2 = claim(&c, "team", "event", "user", 30).unwrap().unwrap();
        assert_ne!(r, r2);
        assert!(finish(&c, "team", "event", "user", &r2, "ack").unwrap());
        assert!(finish(&c, "team", "event", "user", &r2, "ack").unwrap());
    }

    #[test]
    fn pending_item_status_follows_thread_conclusion() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE events(seq INTEGER PRIMARY KEY, id TEXT, thread_id TEXT, actor TEXT, body TEXT, created REAL, kind TEXT, run_id TEXT, assignment_id TEXT);
             CREATE TABLE deliveries(event_id TEXT, recipient TEXT, acknowledged REAL, receipt TEXT, lease_until REAL, ack_receipt TEXT);
             INSERT INTO events VALUES(1,'open','open','lead','Review',1.0,'message','team',NULL);
             INSERT INTO events VALUES(2,'other','other','lead','Unrelated',2.0,'message','team',NULL);
             INSERT INTO events VALUES(3,'done','open','lead','{}',3.0,'conclusion','team',NULL);
             INSERT INTO events VALUES(4,'foreign','open','lead','{}',4.0,'conclusion','other-team',NULL);
             INSERT INTO deliveries(event_id,recipient) VALUES('open','codex');
             INSERT INTO deliveries(event_id,recipient) VALUES('other','codex');",
        )
        .unwrap();
        let items = team_items(&c, "codex", None, None).unwrap();
        let status = |id: &str| {
            items
                .iter()
                .find(|item| item["id"] == id)
                .unwrap()["status"]
                .as_str()
                .unwrap()
                .to_string()
        };
        assert_eq!(status("open"), "concluded");
        assert_eq!(status("other"), "open");
        let limited = team_items(&c, "codex", Some(1), None).unwrap();
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0]["id"], "open");
    }

    #[test]
    fn claim_skips_active_leases_and_claims_expired_and_remaining_up_to_limit() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE events(seq INTEGER PRIMARY KEY, id TEXT, thread_id TEXT, actor TEXT, body TEXT, created REAL, kind TEXT, run_id TEXT, assignment_id TEXT);
             CREATE TABLE deliveries(event_id TEXT, recipient TEXT, acknowledged REAL, receipt TEXT, lease_until REAL, ack_receipt TEXT);
             INSERT INTO events VALUES(1,'e1','e1','lead','First',1.0,'message','team',NULL);
             INSERT INTO events VALUES(2,'e2','e2','lead','Second',2.0,'message','team',NULL);
             INSERT INTO events VALUES(3,'e3','e3','lead','Third',3.0,'message','team',NULL);
             INSERT INTO deliveries(event_id,recipient,receipt,lease_until) VALUES('e1','codex','live',9999999999.0);
             INSERT INTO deliveries(event_id,recipient,receipt,lease_until) VALUES('e2','codex','expired',1.0);
             INSERT INTO deliveries(event_id,recipient) VALUES('e3','codex');",
        )
        .unwrap();
        let first = claim_items_in_tx(Some(&mut c), "codex", 1, 30, vec![], |_, _, _| Ok(None)).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["id"], "e2");
        assert_eq!(first[0]["state"], "claimed");
        let second = claim_items_in_tx(Some(&mut c), "codex", 2, 30, vec![], |_, _, _| Ok(None)).unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0]["id"], "e3");
        let third = claim_items_in_tx(Some(&mut c), "codex", 5, 30, vec![], |_, _, _| Ok(None)).unwrap();
        assert!(third.is_empty());
    }
}
