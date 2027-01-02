use rusqlite::{params, types::ValueRef, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) const MESSAGE_KINDS: &[&str] = &[
    "message",
    "question",
    "proposal",
    "challenge",
    "request",
    "advice",
    "blocker",
    "review_request",
];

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

fn acknowledge(
    db: &Connection,
    run: &str,
    event: &str,
    recipient: &str,
    time: f64,
) -> rusqlite::Result<usize> {
    db.execute(
        "UPDATE deliveries SET acknowledged=COALESCE(acknowledged,?),ack_receipt=COALESCE(receipt,ack_receipt),receipt=NULL,lease_until=NULL WHERE event_id=? AND recipient=? AND event_id IN (SELECT id FROM events WHERE run_id=?)",
        params![time, event, recipient, run],
    )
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
    if (matches!(action, "inbox" | "requests") && method != "GET")
        || (!matches!(action, "inbox" | "requests") && method != "POST")
    {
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
    let path = state.join(crate::stores::TEAMS);
    let db = match if action == "inbox" {
        crate::teams::db::open_read(&path)
    } else {
        crate::teams::db::open_write(&path)
    } {
        Ok(d) => d,
        Err(e) if path.exists() => return err(500, "team_persistence_error", &e.to_string()),
        Err(_) => return err(404, "run_not_found", "Team run was not found"),
    };
    let result = (|| -> Result<(u16, Value), Box<dyn std::error::Error>> {
        db.execute_batch(if matches!(action, "inbox" | "requests") {
            "BEGIN"
        } else {
            "BEGIN IMMEDIATE"
        })?;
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
            if acknowledge(&db, id, e, actor, now())? == 0 {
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
        if text.trim().is_empty() || !MESSAGE_KINDS.contains(&kind)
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
        if closed != 0 {
            return Ok(err(409, "run_closed", "Closed team runs cannot be changed"));
        }
        let limits: Value = serde_json::from_str(&limits)?;
        let answers_request = actor == lead && reply_to.is_some() && request_kind.is_none();
        if !answers_request
            && limits["max_elapsed_seconds"]
                .as_f64()
                .is_some_and(|v| now() - window.unwrap_or(created) >= v)
        {
            return Ok(err(
                409,
                "time_limit",
                "Team run elapsed-time limit has been reached",
            ));
        }
        let count:i64=db.query_row("SELECT count(*) FROM events WHERE run_id=? AND kind IN ('message','question','proposal','challenge','request','advice','blocker','review_request')",[id],|r|r.get(0))?;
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
        let mut effective_thread: Option<String> = thread.map(str::to_owned);
        let mut effective_assignment: Option<String> = assignment.map(str::to_owned);
        let mut asked: Option<String> = None;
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
            asked = t_recipient;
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
        db.execute("INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created,request_kind,reply_to) VALUES(?,?,?,?,?,?,?,?,?,?,?)",params![eid,id,kind,actor,recipient,effective_thread.as_deref().unwrap_or(&eid),effective_assignment.as_deref(),text,time,request_kind,reply_to])?;
        db.execute(
            "INSERT INTO deliveries(event_id,recipient) VALUES(?,?)",
            params![eid, recipient],
        )?;
        if let (Some(request), Some(asked)) = (reply_to, asked) {
            acknowledge(&db, id, request, &asked, time)?;
        }
        db.execute("UPDATE runs SET updated=? WHERE id=?", params![time, id])?;
        let mut team = crate::teams::snapshot(&db, id, true)?.unwrap_or(Value::Null);
        if actor != lead {
            crate::teams::auth::filter_view(&mut team, actor);
        }
        db.execute_batch("COMMIT")?;
        Ok((200, json!({"ok":true,"wake":[],"team":team})))
    })();
    result.unwrap_or_else(|error| err(500, "team_persistence_error", &error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::MESSAGE_KINDS;

    #[test]
    fn post_team_message_schema_kind_enum_matches_validator() {
        let tools = crate::teams::tools::tools();
        let post = tools
            .iter()
            .find(|t| t["name"] == "post_team_message")
            .expect("post_team_message tool schema");
        let advertised: Vec<&str> = post["inputSchema"]["properties"]["kind"]["enum"]
            .as_array()
            .expect("kind enum array")
            .iter()
            .map(|v| v.as_str().expect("kind enum string"))
            .collect();
        assert_eq!(advertised, MESSAGE_KINDS);
    }
}
