use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

fn error(status: u16, code: &str, message: &str) -> (u16, Value) {
    (status, json!({"error":code,"message":message}))
}
fn reaches(
    n: &str,
    target: &str,
    g: &HashMap<String, Vec<String>>,
    seen: &mut HashSet<String>,
) -> bool {
    if n == target {
        return true;
    }
    if !seen.insert(n.to_owned()) {
        return false;
    }
    g.get(n)
        .is_some_and(|v| v.iter().any(|d| reaches(d, target, g, seen)))
}
pub fn assign(id: &str, body: &Value, state: &Path) -> (u16, Value) {
    let path = state.join(crate::stores::TEAMS);
    if !path.exists() {
        return error(404, "run_not_found", "Team run was not found");
    }
    let result = (|| -> Result<(u16, Value), String> {
        let mut db = crate::teams::db::open_write(path).map_err(|e| e.to_string())?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let run: Option<(String, i64, String, f64)> = tx
            .query_row(
                "SELECT lead,closed,limits,coalesce(window_started,created) FROM runs WHERE id=?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((lead, closed, limits, started)) = run else {
            return Ok(error(404, "run_not_found", "Team run was not found"));
        };
        let participant = body.get("participantId").and_then(Value::as_str);
        let text = body.get("assignment").and_then(Value::as_str);
        let purpose = body
            .get("purpose")
            .unwrap_or(&json!("implementation"))
            .as_str()
            .unwrap_or("")
            .to_owned();
        let deps = body.get("dependencies").cloned().unwrap_or(json!([]));
        let independent_completion = body
            .get("independentCompletion")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let exists = if let Some(p) = participant {
            tx.query_row(
                "SELECT 1 FROM participants WHERE run_id=? AND id=?",
                params![id, p],
                |_| Ok(()),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .is_some()
        } else {
            false
        };
        if !exists
            || text.is_none()
            || !matches!(
                purpose.as_str(),
                "research" | "prototype" | "implementation" | "review"
            )
            || !deps
                .as_array()
                .is_some_and(|a| a.iter().all(Value::is_string))
            || body
                .get("independentCompletion")
                .is_some_and(|v| !v.is_boolean())
            || body.get("leadGeneration").is_some_and(|v| v.as_i64().is_none())
        {
            return Ok((400, json!({"error":"invalid_request"})));
        }
        let participant = participant.unwrap();
        let text = text.unwrap().trim();
        let deps: Vec<String> = deps
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        if participant.trim().is_empty() || id.trim().is_empty() {
            return Ok(error(
                400,
                "invalid_id",
                "Run, actor, participant, assignment, and thread IDs must be nonempty strings",
            ));
        }
        if text.is_empty() {
            return Ok(error(
                400,
                "invalid_assignment",
                "Assignment text is required",
            ));
        }
        if closed != 0 {
            return Ok(error(
                409,
                "run_closed",
                "Closed team runs cannot be changed",
            ));
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_secs_f64();
        let limits: Value = serde_json::from_str(&limits).map_err(|e| e.to_string())?;
        if limits
            .get("max_elapsed_seconds")
            .and_then(Value::as_f64)
            .is_some_and(|v| now - started >= v)
        {
            return Ok(error(
                409,
                "time_limit",
                "Team run elapsed-time limit has been reached",
            ));
        }
        let actor_exists = tx
            .query_row(
                "SELECT 1 FROM participants WHERE run_id=? AND id='lead'",
                [id],
                |_| Ok(()),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .is_some();
        if !actor_exists {
            return Ok(error(
                403,
                "not_participant",
                "Actor is not a participant in this run",
            ));
        }
        if lead != "lead" {
            return Ok(error(
                403,
                "lead_required",
                "Only the stored lead may change assignments",
            ));
        }
        if let Err(response) = crate::teams::lead_loss::check_new_work(
            &tx,
            id,
            body.get("leadGeneration").and_then(Value::as_i64),
            None,
            now,
        ) {
            return Ok(response);
        }
        if participant == lead {
            return Ok(error(
                400,
                "invalid_assignee",
                "Assignee must be a worker in this run",
            ));
        }
        let old: Option<(String, i64)> = tx
            .query_row(
                "SELECT id,revision FROM assignments WHERE run_id=? AND participant_id=?",
                params![id, participant],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let (aid, revision) = old
            .map(|(a, r)| (a, r + 1))
            .unwrap_or_else(|| (uuid::Uuid::new_v4().simple().to_string(), 1));
        if deps.contains(&aid) {
            return Ok(error(
                400,
                "invalid_dependencies",
                "An assignment cannot depend on itself",
            ));
        }
        let mut graph = HashMap::new();
        let mut revisions = HashMap::new();
        {
            let mut stmt = tx
                .prepare("SELECT id,dependencies,revision FROM assignments WHERE run_id=?")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                let (a, d, r) = row.map_err(|e| e.to_string())?;
                graph.insert(
                    a.clone(),
                    serde_json::from_str::<Vec<String>>(&d).map_err(|e| e.to_string())?,
                );
                revisions.insert(a, r);
            }
        }
        if deps.iter().any(|d| !revisions.contains_key(d)) {
            return Ok(error(
                400,
                "invalid_dependencies",
                "Dependencies must refer to assignments in this run",
            ));
        }
        graph.insert(aid.clone(), deps.clone());
        if deps
            .iter()
            .any(|d| reaches(d, &aid, &graph, &mut HashSet::new()))
        {
            return Ok(error(
                400,
                "invalid_dependencies",
                "Assignment dependencies cannot contain a cycle",
            ));
        }
        let dep_revs: HashMap<_, _> = deps.iter().map(|d| (d.clone(), revisions[d])).collect();
        tx.execute("INSERT OR REPLACE INTO assignments(id,run_id,participant_id,text,dependencies,updated,purpose,revision,dependency_revisions) VALUES(?,?,?,?,?,?,?,?,?)",params![aid,id,participant,text,json!(deps).to_string(),now,purpose,revision,json!(dep_revs).to_string()]).map_err(|e|e.to_string())?;
        crate::teams::lead_loss::record_assignment_authority(&tx, id, &aid, independent_completion, now).map_err(|e|e.to_string())?;
        let eid = uuid::Uuid::new_v4().simple().to_string();
        let event = json!({"text":text,"purpose":purpose,"revision":revision,"dependencies":deps,"independentCompletion":independent_completion})
            .to_string();
        tx.execute("INSERT INTO events(id,run_id,kind,actor,recipient,assignment_id,body,created) VALUES(?,?,'assignment','lead',?,?,?,?)",params![eid,id,participant,aid,event,now]).map_err(|e|e.to_string())?;
        tx.execute(
            "INSERT INTO deliveries(event_id,recipient) VALUES(?,?)",
            params![eid, participant],
        )
        .map_err(|e| e.to_string())?;
        tx.execute("UPDATE runs SET updated=? WHERE id=?", params![now, id])
            .map_err(|e| e.to_string())?;
        let view = crate::teams::snapshot(&tx, id, true)?.ok_or("missing run")?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok((200, json!({"ok":true,"team":view})))
    })();
    result.unwrap_or_else(|_| (500, json!({"error":"internal_error"})))
}
