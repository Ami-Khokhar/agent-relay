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
    if parts.len() < 2 || parts.len() > 3 {
        return (404, json!({"error":"not_found"}));
    }
    let (id, action) = (parts[0], parts[1]);
    let answer = action == "questions" && parts.len() == 3;
    if parts.len() != 2 && !answer {
        return (404, json!({"error":"not_found"}));
    }
    if id.trim().is_empty() || (answer && parts[2].trim().is_empty()) {
        return error(
            400,
            "invalid_id",
            "Run, actor, participant, assignment, and thread IDs must be nonempty strings",
        );
    }
    if method != "POST"
        && !(method == "GET" && !answer && ["summary", "artifacts", "questions"].contains(&action))
    {
        return (405, json!({"error":"method_not_allowed"}));
    }
    let path = state.join("teams.sqlite3");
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
        let fields: &[&str] = if answer {
            &["answer"]
        } else {
            match action {
                "summary" => &["summary"],
                "questions" => &["question"],
                "artifacts" => &["kind", "title", "uri"],
                "conclusions" => &["threadId", "summary", "rationale"],
                _ => return Ok((404, json!({"error":"not_found"}))),
            }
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
            let (c, m) = if answer {
                ("invalid_answer", "Question answer is required")
            } else {
                match action {
                    "summary" => ("invalid_summary", "Lead summary is required"),
                    "questions" => ("invalid_question", "Question is required"),
                    "artifacts" => (
                        "invalid_artifact",
                        "Artifact kind, title, and URI are required",
                    ),
                    _ => (
                        "invalid_conclusion",
                        "Conclusion summary and rationale are required",
                    ),
                }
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
        if !answer
            && limits["max_elapsed_seconds"]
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
        if ["summary", "questions"].contains(&action) && lead != "lead" {
            return Ok(error(
                403,
                "lead_required",
                if answer {
                    "Only the lead may record a user answer"
                } else if action == "questions" {
                    "Only the lead may route a question to the user"
                } else {
                    "Only the lead may update the run summary"
                },
            ));
        }
        let eid = uuid::Uuid::new_v4().simple().to_string();
        let t = now();
        let mut thread: Option<&str> = None;
        let mut recipient: Option<String> = None;
        let (kind, text) = if answer {
            let q = parts[2];
            let row: Option<(Option<String>, String)> = db
                .query_row(
                    "SELECT q.answer_event_id,e.actor FROM user_questions q JOIN events e ON e.id=q.event_id WHERE q.event_id=? AND e.run_id=?",
                    params![q, id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match row {
                None => {
                    return Ok(error(
                        404,
                        "question_not_found",
                        "User question was not found",
                    ))
                }
                Some((Some(_), _)) => {
                    return Ok(error(
                        409,
                        "question_resolved",
                        "User question already has an answer",
                    ))
                }
                Some((None, asker)) => recipient = Some(asker),
            };
            thread = Some(q);
            ("user_answer", get("answer").to_owned())
        } else {
            match action {
                "summary" => ("summary", get("summary").trim().to_owned()),
                "questions" => ("user_question", get("question").to_owned()),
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
                        recipient = Some(lead);
                    }
                    ("conclusion",json!({"summary":get("summary"),"rationale":get("rationale"),"action":body.get("action"),"needs_lead":body["needsLead"].as_bool().unwrap_or(false)}).to_string())
                }
            }
        };
        db.execute("INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created) VALUES(?,?,?,'lead',?,?,NULL,?,?)",params![eid,id,kind,recipient,thread,text,t])?;
        if let Some(r) = recipient {
            db.execute(
                "INSERT INTO deliveries(event_id,recipient) VALUES(?,?)",
                params![eid, r],
            )?;
        }
        if kind == "user_question" {
            db.execute("INSERT INTO user_questions(event_id) VALUES(?)", [&eid])?;
        }
        if answer {
            db.execute(
                "UPDATE user_questions SET answer_event_id=? WHERE event_id=?",
                params![eid, parts[2]],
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
