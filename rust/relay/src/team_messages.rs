use rusqlite::{params, types::ValueRef, OptionalExtension};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

fn err(status: u16, code: &str, message: &str) -> (u16, Value) {
    (status, json!({"error":code,"message":message}))
}
struct ReplyTarget {
    actor: String,
    recipient: Option<String>,
    thread_id: Option<String>,
    assignment_id: Option<String>,
    request_kind: Option<String>,
}

const DISCUSSION_KINDS: &[&str] = &[
    "message",
    "question",
    "proposal",
    "challenge",
    "request",
    "advice",
    "blocker",
    "review_request",
];

fn event_rows(
    db: &rusqlite::Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    let mut stmt = db.prepare(sql)?;
    let names: Vec<String> = stmt.column_names().iter().map(|x| x.to_string()).collect();
    let mut rows = stmt.query(params)?;
    let mut events = vec![];
    while let Some(row) = rows.next()? {
        let mut obj = Map::new();
        for (i, n) in names.iter().enumerate() {
            let v = match row.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(v) => json!(v),
                ValueRef::Real(v) => json!(v),
                ValueRef::Text(v) => json!(String::from_utf8_lossy(v)),
                ValueRef::Blob(_) => Value::Null,
            };
            obj.insert(n.clone(), v);
        }
        obj.entry("visibility".to_string()).or_insert_with(|| json!("direct"));
        events.push(Value::Object(obj));
    }
    Ok(events)
}

fn check_limits(
    db: &rusqlite::Connection,
    id: &str,
    closed: i64,
    limits: &str,
    created: f64,
    window: Option<f64>,
) -> Result<Option<(u16, Value)>, Box<dyn std::error::Error>> {
    if closed != 0 {
        return Ok(Some(err(409, "run_closed", "Closed team runs cannot be changed")));
    }
    let limits: Value = serde_json::from_str(limits)?;
    if limits["max_elapsed_seconds"]
        .as_f64()
        .is_some_and(|v| now() - window.unwrap_or(created) >= v)
    {
        return Ok(Some(err(409, "time_limit", "Team run elapsed-time limit has been reached")));
    }
    let count: i64 = db.query_row("SELECT count(*) FROM events WHERE run_id=? AND kind IN ('message','question','proposal','challenge','request','advice','blocker','review_request')", [id], |r| r.get(0))?;
    if limits["max_messages"].as_i64().is_some_and(|v| count >= v) {
        return Ok(Some(err(
            409,
            "message_limit",
            "Team run message limit has been reached",
        )));
    }
    Ok(None)
}

/// The canonical thread for a team-visible target event, or None when the
/// target is missing, direct, or its root is not team-visible (#947).
fn canonical_team_thread(
    db: &rusqlite::Connection,
    id: &str,
    thread_id: &str,
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let target: Option<(Option<String>, String)> = db
        .query_row("SELECT thread_id, visibility FROM events WHERE run_id=? AND id=?", params![id, thread_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((target_thread, target_visibility)) = target else {
        return Ok(None);
    };
    if target_visibility != "team" {
        return Ok(None);
    }
    let canonical = target_thread
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| thread_id.to_string());
    let root_visibility: Option<String> = db.query_row("SELECT visibility FROM events WHERE run_id=? AND id=?", params![id, canonical], |r| r.get(0)).optional()?;
    if root_visibility.as_deref() != Some("team") {
        return Ok(None);
    }
    Ok(Some(canonical))
}

/// Explicit mentions resolved within this run only; the author is excluded
/// so a post never notifies its own author (#949).
fn parse_mentions(
    db: &rusqlite::Connection,
    id: &str,
    actor: &str,
    body: &Value,
) -> Result<Vec<String>, (u16, Value)> {
    let invalid = || err(400, "invalid_recipient", "Mentioned IDs must be participants in this run");
    let Some(raw) = body.get("mentions").filter(|v| !v.is_null()) else {
        return Ok(vec![]);
    };
    let Some(list) = raw.as_array() else { return Err(invalid()) };
    let mut seen = BTreeSet::new();
    let mut mentions = vec![];
    for item in list {
        let Some(pid) = item.as_str().filter(|s| !s.trim().is_empty()) else {
            return Err(invalid());
        };
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM participants WHERE run_id=? AND id=?)",
            params![id, pid],
            |r| r.get(0),
        ).map_err(|_| invalid())?;
        if !exists {
            return Err(invalid());
        }
        if pid != actor && seen.insert(pid.to_string()) {
            mentions.push(pid.to_string());
        }
    }
    Ok(mentions)
}

/// One compact pointer per recipient per post, even when a participant is
/// both mentioned and following. Pointers carry references only and never
/// the message body, and they wake nobody (#949).
fn fan_out_pointers(
    db: &rusqlite::Connection,
    id: &str,
    canonical: &str,
    event_id: &str,
    actor: &str,
    kind: &str,
    mentions: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    let mut recipients: BTreeSet<String> = mentions.iter().cloned().collect();
    let mut stmt = db.prepare(
        "SELECT f.participant_id FROM thread_followers f JOIN participants p ON p.run_id=f.run_id AND p.id=f.participant_id WHERE f.run_id=? AND f.thread_id=?",
    )?;
    let followers = stmt.query_map(params![id, canonical], |r| r.get::<_, String>(0))?;
    for follower in followers {
        recipients.insert(follower?);
    }
    drop(stmt);
    recipients.remove(actor);
    let seq: i64 = db.query_row("SELECT seq FROM events WHERE run_id=? AND id=?", params![id, event_id], |r| r.get(0))?;
    let time = now();
    for recipient in recipients {
        let pointer_id = uuid::Uuid::new_v4().simple().to_string();
        let pointer = json!({"threadId":canonical,"eventId":event_id,"seq":seq,"actor":actor,"kind":kind,"created":time}).to_string();
        db.execute("INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created,request_kind,reply_to,visibility) VALUES(?,?,?,?,?,NULL,NULL,?,?,NULL,NULL,'direct')", params![pointer_id,id,"thread_pointer","relay",recipient,pointer,time])?;
        db.execute("INSERT INTO deliveries(event_id,recipient) VALUES(?,?)", params![pointer_id, recipient])?;
    }
    Ok(())
}

fn discussion_kind(body: &Value) -> Result<&str, (u16, Value)> {
    let kind = match body.get("kind") {
        None | Some(Value::Null) => "message",
        Some(Value::String(s)) => s.as_str(),
        Some(_) => "",
    };
    if DISCUSSION_KINDS.contains(&kind) { Ok(kind) } else { Err(err(400, "invalid_message", "Message body and supported kind are required")) }
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
pub fn route(
    method: &str,
    path: &str,
    query: &BTreeMap<String, String>,
    body: &Value,
    state: &Path,
) -> (u16, Value) {
    route_as(method, path, query, body, state, "lead")
}
pub fn route_as(
    method: &str,
    path: &str,
    query: &BTreeMap<String, String>,
    body: &Value,
    state: &Path,
    actor: &str,
) -> (u16, Value) {
    let parts: Vec<_> = path.trim_start_matches("/v1/teams/").split('/').collect();
    let (id, action, thread_param): (&str, &str, Option<String>) = match parts.as_slice() {
        [id, action] => (id, action, None),
        [id, "threads", thread, "messages"] => (id, "thread-messages", Some((*thread).to_string())),
        [id, "threads", thread, "follow"] => (id, "thread-follow", Some((*thread).to_string())),
        [id, "threads", thread, "unfollow"] => (id, "thread-unfollow", Some((*thread).to_string())),
        _ => return (404, json!({"error":"not_found"})),
    };
    if id.trim().is_empty()
        || thread_param.as_deref().is_some_and(|t| t.trim().is_empty())
    {
        return err(
            400,
            "invalid_id",
            "Run, actor, participant, assignment, and thread IDs must be nonempty strings",
        );
    }
    let method_ok = match action {
        "inbox" | "requests" => method == "GET",
        "thread-messages" => matches!(method, "GET" | "POST"),
        "thread-follow" | "thread-unfollow" => method == "POST",
        _ => method == "POST",
    };
    if !method_ok {
        return (405, json!({"error":"method_not_allowed"}));
    }
    if action == "inbox"
        && !matches!(
            query.get("unreadOnly").map(String::as_str),
            None | Some("true") | Some("false")
        )
    {
        return (400, json!({"error":"invalid_unread_only"}));
    }
    let path = state.join("teams.sqlite3");
    let db = match if action == "inbox" {
        crate::team_db::open_read(&path)
    } else {
        crate::team_db::open_write(&path)
    } {
        Ok(d) => d,
        Err(e) if path.exists() => return err(500, "team_persistence_error", &e.to_string()),
        Err(_) => return err(404, "run_not_found", "Team run was not found"),
    };
    let result = (|| -> Result<(u16, Value), Box<dyn std::error::Error>> {
        db.execute_batch(
            if action == "inbox"
                || action == "requests"
                || (action == "thread-messages" && method == "GET")
            {
                "BEGIN"
            } else {
                "BEGIN IMMEDIATE"
            },
        )?;
        let run: Option<(String, i64, String, f64, Option<f64>)> = db
            .query_row(
                "SELECT lead,closed,limits,created,window_started FROM runs WHERE id=?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((lead, closed, limits, created, window)) = run else {
            return Ok(err(404, "run_not_found", "Team run was not found"));
        };
        let participant: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM participants WHERE run_id=? AND id=?)",
            params![id, actor],
            |r| r.get(0),
        )?;
        if !participant {
            return Ok(err(
                403,
                "not_participant",
                "Actor is not a participant in this run",
            ));
        }
        if action == "thread-messages" {
            let thread_id = thread_param.as_deref().unwrap_or("");
            let visible = if actor == lead {
                "(?3 IS NOT NULL)".to_string()
            } else {
                "(e.visibility='team' OR e.actor=?3 OR e.recipient=?3)".to_string()
            };
            if method == "GET" {
                let page = |raw: Option<&String>, lo: i64, hi: i64| raw.and_then(|v| v.parse::<i64>().ok()).filter(|v| *v >= lo && *v <= hi);
                let after = match query.get("after") {
                    None => 0,
                    raw => match page(raw, 0, i64::MAX) {
                        Some(v) => v,
                        None => return Ok(err(400, "invalid_pagination", "after must be an integer >= 0 and limit an integer 1..200")),
                    },
                };
                let limit = match query.get("limit") {
                    None => 50,
                    raw => match page(raw, 1, 200) {
                        Some(v) => v,
                        None => return Ok(err(400, "invalid_pagination", "after must be an integer >= 0 and limit an integer 1..200")),
                    },
                };
                let count_sql = format!("SELECT count(*) FROM events e WHERE e.run_id=?1 AND (e.id=?2 OR e.thread_id=?2) AND {visible}");
                let visible_count: i64 = db.query_row(&count_sql, params![id, thread_id, actor], |r| r.get(0))?;
                if visible_count == 0 {
                    return Ok(err(404, "thread_not_found", "Thread was not found in this run"));
                }
                let sql = format!("SELECT e.* FROM events e WHERE e.run_id=?1 AND (e.id=?2 OR e.thread_id=?2) AND e.seq>?4 AND {visible} ORDER BY e.seq ASC LIMIT ?5");
                let fetched = event_rows(&db, &sql, params![id, thread_id, actor, after, limit + 1])?;
                let has_more = fetched.len() as i64 > limit;
                let messages: Vec<Value> = fetched.into_iter().take(limit as usize).collect();
                let next_after = messages.last().and_then(|m| m["seq"].as_i64());
                return Ok((
                    200,
                    json!({"threadId":thread_id,"messages":messages,"nextAfter":next_after,"hasMore":has_more}),
                ));
            }
            for k in ["actor", "author", "recipientId", "visibility", "requestKind", "replyTo"] {
                if body.get(k).is_some_and(|v| !v.is_null()) {
                    return Ok(err(400, "invalid_request", "Thread replies are team-visible discussion only"));
                }
            }
            let Some(text) = body.get("body").and_then(Value::as_str) else {
                return Ok((400, json!({"error":"invalid_request"})));
            };
            if text.trim().is_empty() {
                return Ok(err(400, "invalid_message", "Message body and supported kind are required"));
            }
            let kind = match discussion_kind(body) {
                Ok(k) => k,
                Err(e) => return Ok(e),
            };
            if let Some(limited) = check_limits(&db, id, closed, &limits, created, window)? {
                return Ok(limited);
            }
            let Some(canonical) = canonical_team_thread(&db, id, thread_id)? else {
                return Ok(err(404, "thread_not_found", "Thread was not found in this run"));
            };
            let mentions = match parse_mentions(&db, id, actor, body) {
                Ok(m) => m,
                Err(e) => return Ok(e),
            };
            let eid = uuid::Uuid::new_v4().simple().to_string();
            let time = now();
            db.execute("INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created,request_kind,reply_to,visibility) VALUES(?,?,?,?,NULL,?,NULL,?,?,NULL,NULL,'team')", params![eid,id,kind,actor,canonical,text.trim(),time])?;
            fan_out_pointers(&db, id, &canonical, &eid, actor, kind, &mentions)?;
            db.execute("UPDATE runs SET updated=? WHERE id=?", params![time, id])?;
            let message = event_rows(&db, "SELECT * FROM events WHERE run_id=? AND id=?", params![id, eid])?.pop().unwrap_or(Value::Null);
            db.execute_batch("COMMIT")?;
            return Ok((200, json!({"ok":true,"wake":[],"message":message})));
        }
        if action == "thread-follow" || action == "thread-unfollow" {
            for k in ["actor", "participantId"] {
                if body.get(k).is_some_and(|v| !v.is_null()) {
                    return Ok(err(400, "invalid_request", "Follow actor is derived from the credential"));
                }
            }
            if closed != 0 {
                return Ok(err(409, "run_closed", "Closed team runs cannot be changed"));
            }
            let thread_id = thread_param.as_deref().unwrap_or("");
            let Some(canonical) = canonical_team_thread(&db, id, thread_id)? else {
                return Ok(err(404, "thread_not_found", "Thread was not found in this run"));
            };
            let following = action == "thread-follow";
            if following {
                db.execute("INSERT OR IGNORE INTO thread_followers(run_id,thread_id,participant_id,created) VALUES(?,?,?,?)", params![id,canonical,actor,now()])?;
            } else {
                db.execute("DELETE FROM thread_followers WHERE run_id=? AND thread_id=? AND participant_id=?", params![id,canonical,actor])?;
            }
            db.execute_batch("COMMIT")?;
            return Ok((200, json!({"ok":true,"threadId":canonical,"following":following})));
        }
        if action == "requests" {
            let visible = if actor == lead {
                "1=1"
            } else {
                "(e.actor=?2 OR e.recipient=?2)"
            };
            let sql = format!(
                "SELECT e.* FROM events e WHERE e.run_id=?1 AND e.request_kind IS NOT NULL \
                 AND e.actor<>'relay' AND NOT EXISTS(SELECT 1 FROM events r WHERE r.run_id=?1 \
                 AND r.reply_to=e.id) AND {visible} ORDER BY e.seq"
            );
            let mut stmt = db.prepare(&sql)?;
            let names: Vec<String> = stmt.column_names().iter().map(|x| x.to_string()).collect();
            let bind_actor = actor == lead;
            let mut rows = if bind_actor {
                stmt.query(params![id])
            } else {
                stmt.query(params![id, actor])
            }?;
            let mut events = vec![];
            while let Some(row) = rows.next()? {
                let mut obj = Map::new();
                for (i, n) in names.iter().enumerate() {
                    let v = match row.get_ref(i)? {
                        ValueRef::Null => Value::Null,
                        ValueRef::Integer(v) => json!(v),
                        ValueRef::Real(v) => json!(v),
                        ValueRef::Text(v) => json!(String::from_utf8_lossy(v)),
                        ValueRef::Blob(_) => Value::Null,
                    };
                    obj.insert(n.clone(), v);
                }
                events.push(Value::Object(obj));
            }
            return Ok((200, json!({"requests":events})));
        }
        if action == "inbox" {
            let sql = if query.get("unreadOnly").map(String::as_str) == Some("true") {
                "SELECT e.*,d.acknowledged FROM deliveries d JOIN events e ON e.id=d.event_id WHERE e.run_id=? AND d.recipient=? AND d.acknowledged IS NULL ORDER BY e.seq"
            } else {
                "SELECT e.*,d.acknowledged FROM deliveries d JOIN events e ON e.id=d.event_id WHERE e.run_id=? AND d.recipient=? ORDER BY e.seq"
            };
            let mut stmt = db.prepare(sql)?;
            let names: Vec<String> = stmt.column_names().iter().map(|x| x.to_string()).collect();
            let mut rows = stmt.query(params![id, actor])?;
            let mut events = vec![];
            while let Some(row) = rows.next()? {
                let mut obj = Map::new();
                for (i, n) in names.iter().enumerate() {
                    let v = match row.get_ref(i)? {
                        ValueRef::Null => Value::Null,
                        ValueRef::Integer(v) => json!(v),
                        ValueRef::Real(v) => json!(v),
                        ValueRef::Text(v) => json!(String::from_utf8_lossy(v)),
                        ValueRef::Blob(_) => Value::Null,
                    };
                    obj.insert(n.clone(), v);
                }
                events.push(Value::Object(obj));
            }
            return Ok((200, json!({"events":events})));
        }
        if action == "ack" {
            let Some(e) = body.get("eventId").and_then(Value::as_str) else {
                return Ok((400, json!({"error":"invalid_request"})));
            };
            if e.trim().is_empty() {
                return Ok(err(
                    400,
                    "invalid_id",
                    "Run, actor, participant, assignment, and thread IDs must be nonempty strings",
                ));
            }
            let n=db.execute("UPDATE deliveries SET acknowledged=COALESCE(acknowledged,?),receipt=NULL,lease_until=NULL,ack_receipt=NULL WHERE event_id=? AND recipient=? AND event_id IN (SELECT id FROM events WHERE run_id=?)",params![now(),e,actor,id])?;
            if n == 0 {
                return Ok(err(
                    404,
                    "delivery_not_found",
                    "Recipient delivery was not found",
                ));
            }
            let t: f64 = db.query_row(
                "SELECT acknowledged FROM deliveries WHERE event_id=? AND recipient=?",
                params![e, actor],
                |r| r.get(0),
            )?;
            db.execute_batch("COMMIT")?;
            return Ok((200, json!({"eventId":e,"acknowledged":t})));
        }
        if action != "messages" {
            return Ok((404, json!({"error":"not_found"})));
        }
        let visibility = match body.get("visibility") {
            None | Some(Value::Null) => "direct",
            Some(Value::String(s)) if s == "direct" => "direct",
            Some(Value::String(s)) if s == "team" => "team",
            _ => return Ok(err(400, "invalid_visibility", "Visibility must be direct or team")),
        };
        if visibility == "team" {
            for k in ["recipientId", "requestKind", "replyTo"] {
                if body.get(k).is_some_and(|v| !v.is_null()) {
                    return Ok(err(400, "invalid_request", "Team-visible messages take no recipient, request kind, or reply target"));
                }
            }
            let Some(text) = body.get("body").and_then(Value::as_str) else {
                return Ok((400, json!({"error":"invalid_request"})));
            };
            for k in ["threadId", "assignmentId"] {
                if body.get(k).is_some_and(|v| !v.is_null() && !v.is_string()) {
                    return Ok((400, json!({"error":"invalid_request"})));
                }
            }
            let thread = body.get("threadId").and_then(Value::as_str);
            let assignment = body.get("assignmentId").and_then(Value::as_str);
            if text.trim().is_empty()
                || thread.is_some_and(|v| v.trim().is_empty())
                || assignment.is_some_and(|v| v.trim().is_empty())
            {
                return Ok(err(400, "invalid_id", "Run, actor, participant, assignment, and thread IDs must be nonempty strings"));
            }
            let kind = match discussion_kind(body) {
                Ok(k) => k,
                Err(e) => return Ok(e),
            };
            if let Some(limited) = check_limits(&db, id, closed, &limits, created, window)? {
                return Ok(limited);
            }
            if let Some(a) = assignment {
                let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM assignments WHERE run_id=? AND id=?)", params![id, a], |r| r.get(0))?;
                if !exists {
                    return Ok(err(404, "assignment_not_found", "Assignment was not found in this run"));
                }
            }
            let effective_thread: Option<String> = match thread {
                None => None,
                Some(t) => match canonical_team_thread(&db, id, t)? {
                    Some(c) => Some(c),
                    None => return Ok(err(404, "thread_not_found", "Thread was not found in this run")),
                },
            };
            let mentions = match parse_mentions(&db, id, actor, body) {
                Ok(m) => m,
                Err(e) => return Ok(e),
            };
            let eid = uuid::Uuid::new_v4().simple().to_string();
            let time = now();
            let thread_value = effective_thread.as_deref().unwrap_or(&eid);
            db.execute("INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created,request_kind,reply_to,visibility) VALUES(?,?,?,?,NULL,?,?,?,?,NULL,NULL,'team')", params![eid,id,kind,actor,thread_value,assignment,text.trim(),time])?;
            fan_out_pointers(&db, id, thread_value, &eid, actor, kind, &mentions)?;
            db.execute("UPDATE runs SET updated=? WHERE id=?", params![time, id])?;
            let mut team = crate::teams::snapshot(&db, id, true)?.unwrap_or(Value::Null);
            if actor != lead {
                crate::team_auth::filter_view(&mut team, actor);
            }
            db.execute_batch("COMMIT")?;
            return Ok((200, json!({"ok":true,"wake":[],"team":team})));
        }
        if body.get("mentions").is_some_and(|v| !v.is_null()) {
            return Ok(err(400, "invalid_request", "Mentions apply only to team-visible messages"));
        }
        let (Some(recipient), Some(text)) = (
            body.get("recipientId").and_then(Value::as_str),
            body.get("body").and_then(Value::as_str),
        ) else {
            return Ok((400, json!({"error":"invalid_request"})));
        };
        for k in ["threadId", "assignmentId", "replyTo"] {
            if body.get(k).is_some_and(|v| !v.is_null() && !v.is_string()) {
                return Ok((400, json!({"error":"invalid_request"})));
            }
        }
        let thread = body.get("threadId").and_then(Value::as_str);
        let assignment = body.get("assignmentId").and_then(Value::as_str);
        let reply_to = body.get("replyTo").and_then(Value::as_str);
        if recipient.trim().is_empty()
            || thread.is_some_and(|v| v.trim().is_empty())
            || assignment.is_some_and(|v| v.trim().is_empty())
            || reply_to.is_some_and(|v| v.trim().is_empty())
        {
            return Ok(err(
                400,
                "invalid_id",
                "Run, actor, participant, assignment, and thread IDs must be nonempty strings",
            ));
        }
        let kind = body.get("kind").and_then(Value::as_str).unwrap_or("");
        let kind = if body.get("kind").is_none() {
            "message"
        } else {
            kind
        };
        if text.trim().is_empty()
            || ![
                "message",
                "question",
                "proposal",
                "challenge",
                "request",
                "advice",
                "blocker",
                "review_request",
            ]
            .contains(&kind)
        {
            return Ok(err(
                400,
                "invalid_message",
                "Message body and supported kind are required",
            ));
        }
        let request_kind_in = match body.get("requestKind") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => {
                return Ok(err(
                    400,
                    "invalid_request_kind",
                    "Request kind must be question, blocker, review_request, or request",
                ))
            }
        };
        if request_kind_in
            .is_some_and(|k| !["question", "blocker", "review_request", "request"].contains(&k))
        {
            return Ok(err(
                400,
                "invalid_request_kind",
                "Request kind must be question, blocker, review_request, or request",
            ));
        }
        let request_kind: Option<&str> = request_kind_in.or(match kind {
            "question" | "request" | "blocker" | "review_request" => Some(kind),
            _ => None,
        });
        if let Some(limited) = check_limits(&db, id, closed, &limits, created, window)? {
            return Ok(limited);
        }
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM participants WHERE run_id=? AND id=?)",
            params![id, recipient],
            |r| r.get(0),
        )?;
        if !exists {
            return Ok(err(
                400,
                "invalid_recipient",
                "Recipient must be a participant in this run",
            ));
        }
        if let Some(a) = assignment {
            let exists: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM assignments WHERE run_id=? AND id=?)",
                params![id, a],
                |r| r.get(0),
            )?;
            if !exists {
                return Ok(err(
                    404,
                    "assignment_not_found",
                    "Assignment was not found in this run",
                ));
            }
        }
        let mut effective_thread: Option<String> = thread.map(str::to_owned);
        let mut effective_assignment: Option<String> = assignment.map(str::to_owned);
        if let Some(target_id) = reply_to {
            let target: Option<ReplyTarget> = db
                .query_row(
                    "SELECT actor,recipient,thread_id,assignment_id,request_kind FROM events WHERE run_id=? AND id=?",
                    params![id, target_id],
                    |r| {
                        Ok(ReplyTarget {
                            actor: r.get(0)?,
                            recipient: r.get(1)?,
                            thread_id: r.get(2)?,
                            assignment_id: r.get(3)?,
                            request_kind: r.get(4)?,
                        })
                    },
                )
                .optional()?;
            let Some(ReplyTarget {
                actor: t_actor,
                recipient: t_recipient,
                thread_id: t_thread,
                assignment_id: t_assignment,
                request_kind: t_request_kind,
            }) = target
            else {
                return Ok(err(
                    404,
                    "reply_not_found",
                    "Reply target was not found in this run",
                ));
            };
            if t_request_kind.is_none() {
                return Ok(err(400, "not_a_request", "Reply target is not a request"));
            }
            let target_thread = t_thread
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| target_id.to_string());
            if thread.is_some_and(|t| t != target_thread) {
                return Ok(err(
                    400,
                    "thread_mismatch",
                    "Reply thread must match the request thread",
                ));
            }
            let resolved: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM events WHERE run_id=? AND reply_to=?)",
                params![id, target_id],
                |r| r.get(0),
            )?;
            if resolved {
                return Ok(err(409, "request_resolved", "Request already has a reply"));
            }
            if recipient != t_actor {
                return Ok(err(
                    400,
                    "reply_recipient_mismatch",
                    "Reply recipient must be the request author",
                ));
            }
            if actor == t_actor || (actor != lead && Some(actor) != t_recipient.as_deref()) {
                return Ok(err(
                    403,
                    "not_reply_recipient",
                    "Only the addressed recipient or the lead may reply to a request",
                ));
            }
            effective_thread = Some(target_thread);
            if effective_assignment.is_none() {
                effective_assignment = t_assignment;
            }
        }
        if actor != lead {
            if let Some(t) = &effective_thread {
                let allowed: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM events WHERE run_id=? AND thread_id=? AND (actor=? OR recipient=?))", params![id,t,actor,actor], |r| r.get(0))?;
                if !allowed {
                    return Ok(err(
                        403,
                        "not_in_thread",
                        "Workers may reply only in threads they started or were addressed in",
                    ));
                }
            } else {
                let own: Option<String> = db
                    .query_row(
                        "SELECT id FROM assignments WHERE run_id=? AND participant_id=?",
                        params![id, actor],
                        |r| r.get(0),
                    )
                    .optional()?;
                if own.is_none() || own.as_deref() != effective_assignment.as_deref() {
                    return Ok(err(
                        403,
                        "assignment_required",
                        "Workers must start a thread tied to their assignment",
                    ));
                }
            }
        }
        if let Some(t) = &effective_thread {
            let exists: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM events WHERE run_id=? AND (id=? OR thread_id=?))",
                params![id, t, t],
                |r| r.get(0),
            )?;
            if !exists {
                return Ok(err(
                    404,
                    "thread_not_found",
                    "Thread was not found in this run",
                ));
            }
        }
        let eid = uuid::Uuid::new_v4().simple().to_string();
        let time = now();
        db.execute("INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created,request_kind,reply_to,visibility) VALUES(?,?,?,?,?,?,?,?,?,?,?,'direct')",params![eid,id,kind,actor,recipient,effective_thread.as_deref().unwrap_or(&eid),effective_assignment.as_deref(),text.trim(),time,request_kind,reply_to])?;
        db.execute(
            "INSERT INTO deliveries(event_id,recipient) VALUES(?,?)",
            params![eid, recipient],
        )?;
        db.execute("UPDATE runs SET updated=? WHERE id=?", params![time, id])?;
        let mut team = crate::teams::snapshot(&db, id, true)?.unwrap_or(Value::Null);
        if actor != lead {
            crate::team_auth::filter_view(&mut team, actor);
        }
        db.execute_batch("COMMIT")?;
        Ok((200, json!({"ok":true,"wake":[],"team":team})))
    })();
    result.unwrap_or_else(|_| (500, json!({"error":"internal_error"})))
}
