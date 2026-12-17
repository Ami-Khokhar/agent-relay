use rusqlite::{params, types::ValueRef, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Map, Value};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

fn err(status: u16, code: &str, message: &str) -> (u16, Value) {
    (status, json!({"error":code,"message":message}))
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
    if parts.len() != 2 {
        return (404, json!({"error":"not_found"}));
    }
    let (id, action) = (parts[0], parts[1]);
    if id.trim().is_empty() {
        return err(
            400,
            "invalid_id",
            "Run, actor, participant, assignment, and thread IDs must be nonempty strings",
        );
    }
    if (action == "inbox" && method != "GET") || (action != "inbox" && method != "POST") {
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
    let db = match Connection::open_with_flags(
        state.join("teams.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    ) {
        Ok(d) => d,
        Err(_) => return err(404, "run_not_found", "Team run was not found"),
    };
    let result = (|| -> Result<(u16, Value), Box<dyn std::error::Error>> {
        db.busy_timeout(std::time::Duration::from_secs(10))?;
        db.execute_batch(if action == "inbox" {
            "BEGIN"
        } else {
            "BEGIN IMMEDIATE"
        })?;
        let run: Option<(i64, String, f64, Option<f64>)> = db
            .query_row(
                "SELECT closed,limits,created,window_started FROM runs WHERE id=?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((closed, limits, created, window)) = run else {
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
        let (Some(recipient), Some(text)) = (
            body.get("recipientId").and_then(Value::as_str),
            body.get("body").and_then(Value::as_str),
        ) else {
            return Ok((400, json!({"error":"invalid_request"})));
        };
        for k in ["threadId", "assignmentId"] {
            if body.get(k).is_some_and(|v| !v.is_null() && !v.is_string()) {
                return Ok((400, json!({"error":"invalid_request"})));
            }
        }
        let thread = body.get("threadId").and_then(Value::as_str);
        let assignment = body.get("assignmentId").and_then(Value::as_str);
        if recipient.trim().is_empty()
            || thread.is_some_and(|v| v.trim().is_empty())
            || assignment.is_some_and(|v| v.trim().is_empty())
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
            ]
            .contains(&kind)
        {
            return Ok(err(
                400,
                "invalid_message",
                "Message body and supported kind are required",
            ));
        }
        if closed != 0 {
            return Ok(err(409, "run_closed", "Closed team runs cannot be changed"));
        }
        let limits: Value = serde_json::from_str(&limits)?;
        if limits["max_elapsed_seconds"]
            .as_f64()
            .is_some_and(|v| now() - window.unwrap_or(created) >= v)
        {
            return Ok(err(
                409,
                "time_limit",
                "Team run elapsed-time limit has been reached",
            ));
        }
        let count:i64=db.query_row("SELECT count(*) FROM events WHERE run_id=? AND kind IN ('message','question','proposal','challenge','request','advice')",[id],|r|r.get(0))?;
        if limits["max_messages"].as_i64().is_some_and(|v| count >= v) {
            return Ok(err(
                409,
                "message_limit",
                "Team run message limit has been reached",
            ));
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
        let lead: String = db.query_row("SELECT lead FROM runs WHERE id=?", [id], |r| r.get(0))?;
        if actor != lead {
            if let Some(t) = thread {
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
                if own.is_none() || own.as_deref() != assignment {
                    return Ok(err(
                        403,
                        "assignment_required",
                        "Workers must start a thread tied to their assignment",
                    ));
                }
            }
        }
        if let Some(t) = thread {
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
        if limits["auto_resume"].as_bool() == Some(true) {
            return Ok(err(
                503,
                "executor_unavailable",
                "Team wake executor is unavailable",
            ));
        }
        let eid = uuid::Uuid::new_v4().simple().to_string();
        let time = now();
        db.execute("INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created) VALUES(?,?,?,?,?,?,?,?,?)",params![eid,id,kind,actor,recipient,thread.unwrap_or(&eid),assignment,text.trim(),time])?;
        db.execute(
            "INSERT INTO deliveries(event_id,recipient) VALUES(?,?)",
            params![eid, recipient],
        )?;
        db.execute("UPDATE runs SET updated=? WHERE id=?", params![time, id])?;
        let mut team = crate::teams::snapshot(&db, id, true)?.unwrap_or(Value::Null);
        if actor != "lead" {
            crate::team_auth::filter_view(&mut team, actor);
        }
        db.execute_batch("COMMIT")?;
        Ok((200, json!({"ok":true,"wake":[],"team":team})))
    })();
    result.unwrap_or_else(|_| (500, json!({"error":"internal_error"})))
}
