use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

fn err(status: u16, code: &str, message: &str) -> (u16, Value) {
    (status, json!({"error":code,"message":message}))
}
type Run = (String, i64, i64, Option<String>, String, f64, Option<f64>);

pub fn route(method: &str, id: &str, action: &str, body: &Value, state: &Path) -> (u16, Value) {
    if method != "POST" {
        return (405, json!({"error":"method_not_allowed"}));
    }
    let phase = body.get("phase").and_then(Value::as_str);
    let spec = body
        .get("spec")
        .filter(|v| !v.is_null())
        .and_then(Value::as_str);
    let summary = body
        .get("summary")
        .filter(|v| !v.is_null())
        .and_then(Value::as_str);
    if (action != "close" && phase.is_none())
        || (action == "phase"
            && (body
                .get("spec")
                .is_some_and(|v| !v.is_null() && !v.is_string())
                || body.get("approved").is_some_and(|v| !v.is_boolean())))
        || (action != "phase"
            && body
                .get("summary")
                .is_some_and(|v| !v.is_null() && !v.is_string()))
    {
        return (400, json!({"error":"invalid_request"}));
    }
    if action != "close"
        && ![
            "exploration",
            "prototype",
            "specification",
            "build",
            "review",
        ]
        .contains(&phase.unwrap_or(""))
    {
        return err(
            400,
            "invalid_phase",
            if action == "phase" {
                "Unsupported team phase"
            } else {
                "Reopen requires a supported working phase"
            },
        );
    }
    let db = match crate::teams::db::open_write(state.join(crate::stores::TEAMS)) {
        Ok(db) => db,
        Err(_) => return err(404, "run_not_found", "Team run was not found"),
    };
    let result = (|| -> Result<(u16, Value), Box<dyn std::error::Error>> {
        db.execute_batch("BEGIN IMMEDIATE")?;
        let run: Option<Run> = db.query_row("SELECT lead,closed,approved,spec,limits,created,window_started FROM runs WHERE id=?", [id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?))).optional()?;
        let Some((lead, closed, approved, old_spec, limits, created, window)) = run else {
            return Ok(err(404, "run_not_found", "Team run was not found"));
        };
        if let Some(generation) = body.get("leadGeneration") {
            match generation.as_i64() {
                Some(g) => {
                    if let Err(response) = crate::teams::lead_loss::check_generation(&db, id, Some(g)) {
                        return Ok(response);
                    }
                }
                None => return Ok(err(400, "invalid_request", "leadGeneration must be an integer")),
            }
        }
        if action != "reopen" && closed != 0 {
            return Ok(err(409, "run_closed", "Closed team runs cannot be changed"));
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
        if action == "phase"
            && serde_json::from_str::<Value>(&limits)?["max_elapsed_seconds"]
                .as_f64()
                .is_some_and(|v| now - window.unwrap_or(created) >= v)
        {
            return Ok(err(
                409,
                "time_limit",
                "Team run elapsed-time limit has been reached",
            ));
        }
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM participants WHERE run_id=? AND id='lead')",
            [id],
            |r| r.get(0),
        )?;
        if !exists {
            return Ok(err(
                403,
                "not_participant",
                "Actor is not a participant in this run",
            ));
        }
        if lead != "lead" {
            return Ok(err(
                403,
                "lead_required",
                "Only the stored lead may change the run",
            ));
        }
        if action == "reopen" && closed == 0 {
            return Ok(err(409, "run_open", "Only a closed run can be reopened"));
        }
        if phase == Some("build")
            && (approved == 0
                || (action == "phase" && spec.is_some() && spec != old_spec.as_deref()))
        {
            return Ok(err(
                409,
                "spec_not_approved",
                "Build requires an approved specification",
            ));
        }
        let approving = body
            .get("approved")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if action == "phase"
            && approving
            && (phase != Some("specification") || spec.is_none_or(|s| s.trim().is_empty()))
        {
            return Ok(err(
                400,
                "invalid_approval",
                "Approval requires a nonempty specification phase",
            ));
        }
        let (kind, event) = match action {
            "phase" => {
                db.execute("UPDATE runs SET phase=?,spec=COALESCE(?,spec),approved=CASE WHEN ? THEN 1 WHEN ? THEN 0 ELSE approved END,updated=? WHERE id=?", params![phase,spec,approving,spec.is_some() && spec != old_spec.as_deref(),now,id])?;
                (
                    "phase",
                    json!({"phase":phase,"spec":spec,"approved":approving}).to_string(),
                )
            }
            "close" => {
                db.execute(
                    "UPDATE runs SET closed=1,phase='complete',updated=? WHERE id=?",
                    params![now, id],
                )?;
                ("closed", summary.unwrap_or("").to_string())
            }
            _ => {
                db.execute(
                    "UPDATE runs SET closed=0,phase=?,window_started=?,updated=? WHERE id=?",
                    params![phase, now, now, id],
                )?;
                (
                    "reopened",
                    json!({"phase":phase,"summary":summary}).to_string(),
                )
            }
        };
        db.execute(
            "INSERT INTO events(id,run_id,kind,actor,body,created) VALUES(?,?,?,'lead',?,?)",
            params![
                uuid::Uuid::new_v4().simple().to_string(),
                id,
                kind,
                event,
                now
            ],
        )?;
        let team = crate::teams::snapshot(&db, id, true)?.unwrap_or(Value::Null);
        db.execute_batch("COMMIT")?;
        Ok((200, json!({"ok":true,"team":team})))
    })();
    result.unwrap_or_else(|_| (500, json!({"error":"internal_error"})))
}
