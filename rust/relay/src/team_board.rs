use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

fn error(status: u16, code: &str, message: &str) -> (u16, Value) {
    (status, json!({"error":code,"message":message}))
}
fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
pub fn route(method: &str, path: &str, body: &Value, state: &Path) -> (u16, Value) {
    let parts: Vec<_> = path.trim_start_matches("/v1/teams/").split('/').collect();
    let (id, action, question) = match parts.as_slice() {
        [id, action] => (*id, *action, None),
        [id, "questions", question] => (*id, "questions", Some(*question)),
        _ => return (404, json!({"error":"not_found"})),
    };
    if id.trim().is_empty() || question.is_some_and(|question| question.trim().is_empty()) {
        return error(
            400,
            "invalid_id",
            "Run, actor, participant, assignment, and thread IDs must be nonempty strings",
        );
    }
    if method != "POST"
        && !(method == "GET" && question.is_none() && ["summary", "artifacts", "questions"].contains(&action))
    {
        return (405, json!({"error":"method_not_allowed"}));
    }
    if method == "POST" && action == "questions" {
        let recorded = match question {
            Some(question) => crate::decisions::settle(state, question, Some(id), "lead", body).map(|_| ()),
            None => crate::decisions::ask_as_lead(state, id, "lead", body),
        };
        return recorded.map_or_else(|refusal| refusal, |()| recorded_team(state, id));
    }
    let path = state.join(crate::stores::TEAMS);
    let db = match if method == "GET" {
        crate::team_db::open_read(path)
    } else {
        crate::team_db::open_write(path)
    } {
        Ok(v) => v,
        Err(_) => return error(404, "run_not_found", "Team run was not found"),
    };
    let result = (|| -> Result<(u16, Value), Box<dyn std::error::Error>> {
        db.execute_batch(if method == "GET" {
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
            return Ok(error(404, "run_not_found", "Team run was not found"));
        };
        if method == "GET" {
            let team = crate::teams::snapshot(&db, id, true)?
                .ok_or("run disappeared during transaction")?;
            return Ok((200, json!({action:team[action].clone()})));
        }
        let fields: &[&str] = match action {
            "summary" => &["summary"],
            "artifacts" => &["kind", "title", "uri"],
            "conclusions" => &["threadId", "summary", "rationale"],
            _ => return Ok((404, json!({"error":"not_found"}))),
        };
        if fields
            .iter()
            .any(|k| !body.get(*k).is_some_and(Value::is_string))
            || (action == "conclusions"
                && (body
                    .get("action")
                    .is_some_and(|v| !v.is_null() && !v.is_string())
                    || body.get("needsLead").is_some_and(|v| !v.is_boolean())))
        {
            return Ok((400, json!({"error":"invalid_request"})));
        }
        let get = |k: &str| body[k].as_str().unwrap_or("");
        if action == "conclusions" && get("threadId").trim().is_empty() {
            return Ok(error(
                400,
                "invalid_id",
                "Run, actor, participant, assignment, and thread IDs must be nonempty strings",
            ));
        }
        if fields.iter().any(|k| get(k).trim().is_empty()) {
            let (c, m) = match action {
                "summary" => ("invalid_summary", "Lead summary is required"),
                "artifacts" => (
                    "invalid_artifact",
                    "Artifact kind, title, and URI are required",
                ),
                _ => (
                    "invalid_conclusion",
                    "Conclusion summary and rationale are required",
                ),
            };
            return Ok(error(400, c, m));
        }
        if closed != 0 {
            return Ok(error(
                409,
                "run_closed",
                "Closed team runs cannot be changed",
            ));
        }
        let limits: Value = serde_json::from_str(&limits)?;
        if limits["max_elapsed_seconds"]
            .as_f64()
            .is_some_and(|v| now() - window.unwrap_or(created) >= v)
        {
            return Ok(error(
                409,
                "time_limit",
                "Team run elapsed-time limit has been reached",
            ));
        }
        let actor_exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM participants WHERE run_id=? AND id='lead')",
            [id],
            |r| r.get(0),
        )?;
        if !actor_exists {
            return Ok(error(
                403,
                "not_participant",
                "Actor is not a participant in this run",
            ));
        }
        if action == "summary" && lead != "lead" {
            return Ok(error(
                403,
                "lead_required",
                "Only the lead may update the run summary",
            ));
        }
        let eid = uuid::Uuid::new_v4().simple().to_string();
        let t = now();
        let mut thread: Option<&str> = None;
        let mut recipient: Option<&str> = None;
        let (kind, text) = match action {
            "summary" => ("summary", get("summary").trim().to_owned()),
            "artifacts" => {
                let artifact = json!({"id":uuid::Uuid::new_v4().simple().to_string(),"run_id":id,"actor":"lead","kind":get("kind").trim(),"title":get("title").trim(),"uri":get("uri").trim(),"created":t});
                db.execute(
                    "INSERT INTO artifacts VALUES(?,?,?,?,?,?,?)",
                    params![
                        artifact["id"].as_str(),
                        id,
                        "lead",
                        artifact["kind"].as_str(),
                        artifact["title"].as_str(),
                        artifact["uri"].as_str(),
                        t
                    ],
                )?;
                ("artifact", artifact.to_string())
            }
            _ => {
                let th = get("threadId");
                let exists:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM events WHERE run_id=? AND (id=? OR thread_id=?))",params![id,th,th],|r|r.get(0))?;
                if !exists {
                    return Ok(error(
                        404,
                        "thread_not_found",
                        "Thread was not found in this run",
                    ));
                }
                thread = Some(th);
                if body["needsLead"].as_bool() == Some(true) {
                    recipient = Some(&lead);
                }
                ("conclusion",json!({"summary":get("summary"),"rationale":get("rationale"),"action":body.get("action"),"needs_lead":body["needsLead"].as_bool().unwrap_or(false)}).to_string())
            }
        };
        db.execute("INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created) VALUES(?,?,?,'lead',?,?,NULL,?,?)",params![eid,id,kind,recipient,thread,text,t])?;
        if let Some(r) = recipient {
            db.execute(
                "INSERT INTO deliveries(event_id,recipient) VALUES(?,?)",
                params![eid, r],
            )?;
        }
        db.execute("UPDATE runs SET updated=? WHERE id=?", params![t, id])?;
        let team =
            crate::teams::snapshot(&db, id, true)?.ok_or("run disappeared during transaction")?;
        db.execute_batch("COMMIT")?;
        Ok((200, json!({"ok":true,"team":team})))
    })();
    result.unwrap_or_else(|_| (500, json!({"error":"internal_error"})))
}
fn recorded_team(state: &Path, id: &str) -> (u16, Value) {
    let team = crate::team_db::open_read(state.join(crate::stores::TEAMS))
        .map_err(|e| e.to_string())
        .and_then(|db| crate::teams::snapshot(&db, id, true));
    match team {
        Ok(Some(team)) => (200, json!({"ok":true,"team":team})),
        _ => (500, json!({"error":"internal_error"})),
    }
}
