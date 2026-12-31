use crate::engine::{Engine, TeamContext};
use rusqlite::params;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(crate) fn persist(
    state: &Path,
    run: &str,
    attempt: &str,
    task: Option<&str>,
    status: &str,
    result: Option<&Value>,
) -> Result<(), String> {
    persist_with_timeout(
        state,
        run,
        attempt,
        task,
        status,
        result,
        Duration::from_secs(10),
    )
}
pub(crate) fn persist_with_timeout(
    state: &Path,
    run: &str,
    attempt: &str,
    task: Option<&str>,
    status: &str,
    result: Option<&Value>,
    timeout: Duration,
) -> Result<(), String> {
    persist_with_generation(state, run, attempt, None, task, status, result, timeout)
}

/// Atomic compare-and-set commit for an attempt outcome. The UPDATE only
/// lands while the attempt is still authorized: not superseded, and (when a
/// generation is supplied) still at that authorization generation. A late
/// result from a superseded attempt therefore changes zero rows and emits
/// no event, inside the same IMMEDIATE transaction as the successor check.
#[allow(clippy::too_many_arguments)]
pub(crate) fn persist_with_generation(
    state: &Path,
    run: &str,
    attempt: &str,
    generation: Option<i64>,
    task: Option<&str>,
    status: &str,
    result: Option<&Value>,
    timeout: Duration,
) -> Result<(), String> {
    let mut db =
        crate::team_db::open_write(state.join("teams.sqlite3")).map_err(|e| e.to_string())?;
    db.busy_timeout(timeout).map_err(|e| e.to_string())?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let serialized = result.map(|v| {
        let s = v.to_string();
        if s.len() <= 32768 {
            s
        } else {
            json!({"truncated":true,"message":"Result exceeded 32 KiB"}).to_string()
        }
    });
    let outcome = crate::team_db::outcome_for_status(status);
    let changed = tx.execute("UPDATE attempts SET task_id=COALESCE(?1,task_id),status=?2,result=?3,updated=?4,outcome=?7 WHERE id=?5 AND run_id=?6 AND superseded_at IS NULL AND (?8 IS NULL OR authorization_generation=?8) AND NOT EXISTS(SELECT 1 FROM attempts succ WHERE succ.replaces_attempt_id=attempts.id) AND status IN ('preparing','queued','running','submission_unknown') AND NOT (status='running' AND ?2='queued') AND (status != ?2 OR (task_id IS NULL AND ?1 IS NOT NULL))", params![task,status,serialized,now,attempt,run,outcome,generation]).map_err(|e| e.to_string())?;
    if changed == 0 {
        tx.commit().map_err(|e| e.to_string())?;
        ensure_offer_for_settled_attempt(state, run, attempt, now);
        return Ok(());
    }
    let (assignment, request, actual_task): (String, String, Option<String>) = tx
        .query_row(
            "SELECT assignment_id,request_id,task_id FROM attempts WHERE id=? AND run_id=?",
            params![attempt, run],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|e| e.to_string())?;
    let event = json!({"attemptId":attempt,"assignmentId":assignment,"requestId":request,"status":status,"taskId":actual_task}).to_string();
    tx.execute(
        "INSERT INTO events(id,run_id,kind,actor,body,created) VALUES(?,?,'attempt','relay',?,?)",
        params![uuid::Uuid::new_v4().to_string(), run, event, now],
    )
    .map_err(|e| e.to_string())?;
    tx.execute("UPDATE runs SET updated=? WHERE id=?", params![now, run])
        .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    let trigger = match status {
        "completed" => "completed",
        "failed" => "failed",
        "cancelled" => "cancelled",
        "timed_out" | "interrupted" | "submission_unknown" => "uncertain",
        _ => "",
    };
    if !trigger.is_empty() {
        let mut extra = json!({});
        if let Some(result) = result {
            for key in ["outputObjectId", "resourceRefs"] {
                if let Some(value) = result.get(key) {
                    extra[key] = value.clone();
                }
            }
        }
        let _ = crate::team_checkpoint::capture_event(
            state, run, &assignment, Some(attempt), trigger, now, &extra,
        );
    }
    // #895 recovery hook: after the terminal commit above (this attempt's
    // transaction is already committed, so recording the offer cannot
    // deadlock or recurse into this CAS). Completed and CAS-rejected
    // outcomes never reach here as fresh terminal commits to hook.
    if ["failed", "cancelled", "timed_out", "submission_unknown", "interrupted"].contains(&status) {
        crate::team_recovery::on_attempt_settled(state, run, &assignment, attempt, status, now);
    }
    Ok(())
}
fn ensure_offer_for_settled_attempt(state: &Path, run: &str, attempt: &str, now: f64) {
    let Ok(db) = crate::team_db::open_read(state.join("teams.sqlite3")) else { return };
    let row: Option<(String, String, Option<f64>)> = db.query_row(
        "SELECT assignment_id,status,superseded_at FROM attempts WHERE id=? AND run_id=?",
        params![attempt, run],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).ok();
    let Some((assignment, status, superseded)) = row else { return };
    if superseded.is_some() { return; }
    let successor: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts WHERE replaces_attempt_id=?)",
        [attempt],
        |r| r.get(0),
    ).unwrap_or(true);
    if successor { return; }
    crate::team_recovery::on_attempt_settled(state, run, &assignment, attempt, &status, now);
}
fn record_provenance(state: &Path, run: &str, assignment: &str, revision: i64, after_seq: i64) -> Result<(), String> {
    let mut db = crate::team_db::open_write(state.join("teams.sqlite3")).map_err(|e| e.to_string())?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM dispatch_provenance WHERE run_id=? AND assignment_id=? AND assignment_revision=?)",
            params![run, assignment, revision],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if !exists {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        tx.execute(
            "INSERT INTO dispatch_provenance(run_id,assignment_id,assignment_revision,after_seq,created) VALUES(?,?,?,?,?)",
            params![run, assignment, revision, after_seq, now],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())
}
fn snapshot(state: &Path, run: &str) -> Result<Value, String> {
    let db = crate::team_db::open_read(state.join("teams.sqlite3")).map_err(|e| e.to_string())?;
    crate::teams::snapshot(&db, run, true)?.ok_or_else(|| "run not found".to_owned())
}

fn rollback(
    state: &Path,
    run: &str,
    assignment: &str,
    id: &str,
    revision: i64,
    resume: &crate::team_attempt::Resume<'_>,
) -> Result<(), (u16, Value)> {
    match crate::team_attempt::abort_resume(state, run, assignment, id, revision, resume) {
        Ok(true) => Ok(()),
        Ok(false) => Err((
            500,
            json!({"error":"resume_rollback_incomplete","message":"Resume changed during admission; inspect the attempt before retrying"}),
        )),
        Err(e) => Err((
            500,
            json!({"error":"resume_rollback_incomplete","message":e}),
        )),
    }
}

fn rollback_refused_handoff(state: &Path, run: &str, id: &str, result: &Value) -> Result<(), String> {
    let mut db = crate::team_db::open_write(state.join("teams.sqlite3")).map_err(|e| e.to_string())?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    let prior: String = tx.query_row("SELECT h.prior_id FROM team_handoff_requests h JOIN attempts a ON a.id=h.successor_id WHERE h.run_id=? AND h.successor_id=? AND h.state='successor_created' AND a.status='preparing' AND a.task_id IS NULL AND a.replaces_attempt_id=h.prior_id AND NOT EXISTS(SELECT 1 FROM attempts x WHERE x.replaces_attempt_id=a.id) AND EXISTS(SELECT 1 FROM runs r WHERE r.id=h.run_id AND r.closed=0) AND EXISTS(SELECT 1 FROM team_recovery_offers o WHERE o.attempt_id=h.prior_id AND o.state='successor_created' AND o.side_effect_status IN ('none','reconciled_not_performed'))", params![run,id], |r| r.get(0)).map_err(|e| e.to_string())?;
    if tx.execute("UPDATE attempts SET status='failed',outcome='confirmed_failure',result=?,replaces_attempt_id=NULL,superseded_at=strftime('%s','now') WHERE id=? AND status='preparing' AND task_id IS NULL", params![result.to_string(),id]).map_err(|e| e.to_string())? != 1 { return Err("refused successor changed".into()); }
    if tx.execute("UPDATE attempts SET superseded_at=NULL WHERE id=? AND run_id=? AND superseded_at IS NOT NULL AND status NOT IN ('cancelled','completed') AND NOT EXISTS(SELECT 1 FROM attempts s WHERE s.replaces_attempt_id=attempts.id)", params![prior,run]).map_err(|e| e.to_string())? != 1 { return Err("prior attempt changed".into()); }
    tx.execute("UPDATE team_recovery_offers SET state='paused',pause_reason='admission_refused',successor_attempt_id=NULL WHERE attempt_id=? AND state='successor_created'", [&prior]).map_err(|e| e.to_string())?;
    tx.execute("UPDATE team_handoff_requests SET state='admission_refused' WHERE successor_id=? AND run_id=?", params![id,run]).map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())
}

fn record_submission_unknown(
    state: &Path,
    run: &str,
    id: &str,
    task_id: Option<&str>,
    task: &Value,
) -> (u16, Value) {
    if let Err(e) = persist(state, run, id, task_id, "submission_unknown", Some(task)) {
        return (500, json!({"error":"submission_unknown","message":e}));
    }
    (
        502,
        json!({"error":"submission_unknown","message":"Task submission returned an unexpected response"}),
    )
}

#[derive(Debug, PartialEq, Eq)]
enum SubmissionResponse {
    Accepted,
    Unknown,
    Refused,
}

fn classify_submission(code: u16, task_id: Option<&str>) -> SubmissionResponse {
    if (code == 200 || code == 202) && task_id.is_some() {
        SubmissionResponse::Accepted
    } else if task_id.is_some() || code < 400 {
        SubmissionResponse::Unknown
    } else {
        SubmissionResponse::Refused
    }
}
pub fn dispatch(
    engine: &Arc<Engine>,
    state: &Path,
    registry: &[Value],
    run: &str,
    body: &Value,
) -> (u16, Value) {
    dispatch_inner(engine, state, registry, run, body, None)
}

pub fn dispatch_inner(
    engine: &Arc<Engine>,
    state: &Path,
    registry: &[Value],
    run: &str,
    body: &Value,
    resume: Option<&crate::team_attempt::Resume<'_>>,
) -> (u16, Value) {
    if !body.is_object() {
        return (400, json!({"error":"invalid_request"}));
    }
    // Stale/cancelled/unavailable lead and expired parent authority refuse
    // new dispatch before any attempt is prepared (#882).
    let lead_now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    if let Err(response) = crate::team_lead_loss::check_dispatch_allowed(state, run, body, lead_now) {
        return response;
    }
    let Some(assignment) = body
        .get("assignmentId")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    else {
        return (400, json!({"error":"invalid_assignment_id"}));
    };
    let generated = uuid::Uuid::new_v4().to_string();
    let request = match body.get("requestId") {
        None => generated.as_str(),
        Some(Value::String(s)) if !s.trim().is_empty() => s.as_str(),
        _ => return (400, json!({"error":"invalid_request_id"})),
    };
    let source = match body.get("sourceRepo") {
        None => None,
        Some(Value::String(s)) => Some(s.as_str()),
        _ => return (400, json!({"error":"invalid_request"})),
    };
    let base = match body.get("baseCommit") {
        None => None,
        Some(Value::String(s)) => Some(s.as_str()),
        _ => return (400, json!({"error":"invalid_request"})),
    };
    let after_seq = snapshot(state, run)
        .ok()
        .and_then(|view| {
            view["events"]
                .as_array()
                .and_then(|events| events.iter().filter_map(|e| e["seq"].as_i64()).max())
        })
        .unwrap_or(0);
    let prepared = if resume.is_some() {
        crate::team_attempt::prepare_inner(
            state, run, assignment, request, registry, source, base, resume,
        )
    } else {
        crate::team_attempt::prepare(state, run, assignment, request, registry, source, base)
    };
    let (attempt, new) = match prepared {
        Ok(v) => v,
        Err(e) => return e,
    };
    if !new {
        return (200, json!({"attempt":attempt}));
    }
    submit_prepared(engine, state, registry, run, assignment, request, attempt, resume, after_seq)
}

pub fn submit_prepared(engine: &Arc<Engine>, state: &Path, registry: &[Value], run: &str, assignment: &str, request: &str, attempt: Value, resume: Option<&crate::team_attempt::Resume<'_>>, after_seq: i64) -> (u16, Value) {
    let Some(id) = attempt["id"].as_str() else {
        return (
            500,
            json!({"error":"internal_error","message":"Attempt ID missing"}),
        );
    };
    let fail = |status: u16, error: &str, message: &str| {
        let result = json!({"error":error,"message":message});
        if let Err(e) = persist(state, run, id, None, "failed", Some(&result)) {
            return (500, json!({"error":"internal_error","message":e}));
        }
        if let Some(resume) = resume {
            if let Err(response) = rollback(
                state,
                run,
                assignment,
                id,
                attempt["assignment_revision"].as_i64().unwrap_or(0),
                resume,
            ) {
                return response;
            }
        }
        (status, result)
    };
    let view = match snapshot(state, run) {
        Ok(v) => v,
        Err(_) => return fail(500, "internal_error", "Could not read prepared assignment"),
    };
    let Some(a) = view["assignments"]
        .as_array()
        .and_then(|v| v.iter().find(|a| a["id"] == assignment))
    else {
        return fail(
            409,
            "assignment_changed",
            "Assignment missing after preparation",
        );
    };
    if a["revision"] != attempt["assignment_revision"] || a["purpose"] != attempt["purpose"] {
        return fail(
            409,
            "assignment_changed",
            "Assignment changed after preparation",
        );
    }
    let Some(participant) = attempt["worker"].as_str().or_else(|| a["participant_id"].as_str()) else {
        return fail(500, "internal_error", "Assignment participant missing");
    };
    let Some(p) = view["participants"]
        .as_array()
        .and_then(|v| v.iter().find(|p| p["id"] == participant))
    else {
        return fail(
            500,
            "internal_error",
            "Participant missing after preparation",
        );
    };
    let hash = Sha256::digest(format!("{run}\0{request}").as_bytes());
    let request_id = format!("team:{hash:x}");
    let (worktree, source_repo) =
        if ["prototype", "implementation"].contains(&attempt["purpose"].as_str().unwrap_or("")) {
            let provenance = view["provenance"].as_array().and_then(|entries| {
                entries.iter().find(|v| {
                    v["assignment_id"] == assignment
                        && v["assignment_revision"] == attempt["assignment_revision"]
                })
            });
            let handoff_workspace: Option<(String, String, String, String)> = crate::team_db::open_read(state.join("teams.sqlite3")).ok().and_then(|db| db.query_row(
                "SELECT w.worktree,w.source_repo,w.branch,h.prior_id FROM team_handoff_workspaces w JOIN team_handoff_requests h ON h.successor_id=w.attempt_id AND h.snapshot_id=w.snapshot_id JOIN attempts a ON a.id=w.attempt_id AND a.run_id=h.run_id AND a.assignment_id=h.assignment_id AND a.replaces_attempt_id=h.prior_id WHERE w.attempt_id=? AND h.state='successor_created' AND a.status='preparing' AND EXISTS(SELECT 1 FROM attempts prior JOIN team_recovery_offers o ON o.attempt_id=prior.id WHERE prior.id=h.prior_id AND prior.status NOT IN ('cancelled','completed') AND o.state='successor_created' AND o.side_effect_status IN ('none','reconciled_not_performed'))", [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            ).ok());
            if request.starts_with("handoff:") {
                let Some((tree, source, branch, prior_id)) = handoff_workspace.as_ref() else {
                    return fail(409, "handoff_workspace_missing", "The authorized handoff workspace is unavailable");
                };
                let managed = std::fs::canonicalize(state.join("worktrees"));
                let canonical_tree = std::fs::canonicalize(tree);
                let canonical_source = std::fs::canonicalize(source);
                let prior_workspace = crate::team_db::open_read(state.join("teams.sqlite3")).ok().and_then(|db| crate::team_snapshot::attempt_workspace(&db, run, assignment, prior_id).ok());
                let original_source = prior_workspace.as_ref().and_then(|v| std::fs::canonicalize(&v.1).ok());
                let original_tree = prior_workspace.as_ref().and_then(|v| std::fs::canonicalize(&v.0).ok());
                let branch_ok = std::process::Command::new("git").args(["-C", tree, "symbolic-ref", "--quiet", "--short", "HEAD"]).output().ok().is_some_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == branch);
                if !branch_ok || !matches!((&managed, &canonical_tree, &canonical_source), (Ok(root), Ok(tree), Ok(source)) if tree.starts_with(root) && tree != source && Some(tree) != original_tree.as_ref() && Some(source) == original_source.as_ref() && tree.is_dir() && source.is_dir()) {
                    return fail(409, "handoff_workspace_invalid", "The authorized handoff workspace is invalid");
                }
            }
            let tree = handoff_workspace.as_ref().map(|v| v.0.as_str()).or_else(|| provenance
                .and_then(|v| v["worktree"].as_str()))
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            match tree {
                Some(tree) if tree.is_absolute() && tree.is_dir() => {
                    let source = handoff_workspace.as_ref().map(|v| v.1.as_str()).or_else(|| provenance
                        .and_then(|v| v["source_repo"].as_str()))
                        .map(PathBuf::from)
                        .filter(|p| p.is_absolute())
                        .and_then(|p| std::fs::canonicalize(p).ok())
                        .filter(|p| p.is_dir() && p.to_str().is_some());
                    match source {
                        Some(source) => (Some(tree), Some(source)),
                        None => {
                            return fail(
                                409,
                                "worktree_required",
                                "Prepared source repository is missing or invalid",
                            )
                        }
                    }
                }
                _ => return fail(409, "worktree_required", "Prepared worktree is missing"),
            }
        } else {
            (None, None)
        };
    let read_only = ["research", "review"].contains(&attempt["purpose"].as_str().unwrap_or(""));
    let is_handoff = request.starts_with("handoff:");
    let mut request = json!({"agentId":p["agentId"],"input":attempt["prompt"],"requestId":request_id,"sessionId":run});
    if read_only {
        request["readOnly"] = json!(true);
    }
    // Preparation refused a role this agent cannot take; this only fetches the instructions.
    let role = registry
        .iter()
        .find(|a| a["id"] == p["agentId"])
        .and_then(|a| crate::team_create::role_for(a, p["role"].as_str().unwrap_or(""), true).ok())
        .flatten();
    let (code, task) = engine.submit_team(
        request,
        TeamContext {
            run,
            participant,
            assignment,
            attempt: id,
            cwd: worktree.as_deref(),
            source_repo: source_repo.as_deref(),
            role,
        },
    );
    let task_id = task["id"].as_str();
    match classify_submission(code, task_id) {
        SubmissionResponse::Accepted => {}
        SubmissionResponse::Unknown => {
            return record_submission_unknown(state, run, id, task_id, &task);
        }
        SubmissionResponse::Refused => {
            if is_handoff {
                if let Err(e) = rollback_refused_handoff(state, run, id, &task) {
                    return (500, json!({"error":"handoff_rollback_incomplete","message":e}));
                }
            } else if let Err(e) = persist(state, run, id, None, "failed", Some(&task)) {
                return (500, json!({"error":"team_persistence_error","message":e}));
            }
            if let Some(resume) = resume {
                if let Err(response) = rollback(
                    state,
                    run,
                    assignment,
                    id,
                    attempt["assignment_revision"].as_i64().unwrap_or(0),
                    resume,
                ) {
                    return response;
                }
            }
            return (code, task);
        }
    }
    if let Err(e) = engine.flush_team(id) {
        return (500, json!({"error":"team_persistence_error","message":e}));
    }
    if let Err(e) = record_provenance(state, run, assignment, attempt["assignment_revision"].as_i64().unwrap_or(1), after_seq) {
        return (500, json!({"error":"team_persistence_error","message":e}));
    }
    match snapshot(state, run) {
        Ok(v) => (
            202,
            json!({"attempt":v["attempts"].as_array().and_then(|items| items.iter().find(|a| a["id"] == id)).cloned().unwrap_or(attempt)}),
        ),
        Err(e) => (500, json!({"error":"internal_error","message":e})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn state() -> (PathBuf, Connection) {
        let dir = std::env::temp_dir().join(format!("team-dispatch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("team_schema.sql")).unwrap();
        db.execute_batch("INSERT INTO runs VALUES('run','objective','lead','build',NULL,1,0,'{}',0,0,NULL); INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated) VALUES('attempt','run','assignment',1,'request','prompt','research','preparing',0,0);").unwrap();
        (dir, db)
    }

    #[test]
    fn refused_handoff_restores_prior_and_allows_new_successor() {
        let (dir, db) = state();
        crate::team_recovery::ensure_schema_tx(&db).unwrap();
        db.execute_batch("CREATE TABLE team_handoff_requests(id TEXT PRIMARY KEY,run_id TEXT,prior_id TEXT,successor_id TEXT,state TEXT); INSERT INTO team_handoff_requests VALUES('request','run','attempt','successor','successor_created'); UPDATE attempts SET superseded_at=1 WHERE id='attempt'; INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated,replaces_attempt_id) VALUES('successor','run','assignment',1,'handoff:request','prompt','research','preparing',0,0,'attempt'); INSERT INTO team_recovery_offers(attempt_id,run_id,assignment_id,state,stop_status,side_effect_status,retries_used,created,updated) VALUES('attempt','run','assignment','successor_created','unknown','none',0,0,0);").unwrap();
        rollback_refused_handoff(&dir, "run", "successor", &json!({"error":"queue_full"})).unwrap();
        let superseded: Option<f64> = db.query_row("SELECT superseded_at FROM attempts WHERE id='attempt'", [], |r| r.get(0)).unwrap();
        assert!(superseded.is_none());
        let count: i64 = db.query_row("SELECT count(*) FROM attempts WHERE replaces_attempt_id='attempt'", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 0);
        let state: String = db.query_row("SELECT state FROM team_handoff_requests WHERE id='request'", [], |r| r.get(0)).unwrap();
        assert_eq!(state, "admission_refused");
        db.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated,replaces_attempt_id) VALUES('retry','run','assignment',1,'retry','prompt','research','preparing',0,0,'attempt')", []).unwrap();
        assert!(rollback_refused_handoff(&dir, "run", "successor", &json!({"error":"queue_full"})).is_err());
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn ambiguous_submission_responses_remain_unknown() {
        for (code, task_id, response) in [
            (200, None, json!({"message":"unexpected success body"})),
            (
                409,
                Some("task-1"),
                json!({"id":"task-1","error":"unexpected refusal"}),
            ),
        ] {
            let (dir, db) = state();
            assert_eq!(
                classify_submission(code, task_id),
                SubmissionResponse::Unknown
            );
            let result = record_submission_unknown(&dir, "run", "attempt", task_id, &response);
            assert_eq!(result.0, 502);
            let (status, actual_task, stored_result): (String, Option<String>, String) = db
                .query_row(
                    "SELECT status,task_id,result FROM attempts WHERE id='attempt'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
            assert_eq!(status, "submission_unknown");
            assert_eq!(actual_task.as_deref(), task_id);
            assert_eq!(
                serde_json::from_str::<Value>(&stored_result).unwrap(),
                response
            );
            drop(db);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn terminal_persist_records_offer_once_completed_and_cas_reject_do_not() {
        let (dir, db) = state();
        // Terminal failure commit records one offer and one notice.
        persist(&dir, "run", "attempt", None, "failed", Some(&json!({"output":"x"}))).unwrap();
        let offer: Value = db.query_row("SELECT state,failure_reason FROM team_recovery_offers WHERE attempt_id='attempt'", [], |r| Ok(json!({"state":r.get::<_,String>(0)?,"failureReason":r.get::<_,String>(1)?}))).unwrap();
        assert_eq!(offer["state"], "needs_owner");
        assert_eq!(offer["failureReason"], "confirmed_failure");
        let notices: i64 = db.query_row("SELECT count(*) FROM team_recovery_notices WHERE attempt_id='attempt'", [], |r| r.get(0)).unwrap();
        assert_eq!(notices, 1);
        // Re-persisting the settled attempt changes nothing and hooks nothing.
        persist(&dir, "run", "attempt", None, "failed", Some(&json!({"output":"y"}))).unwrap();
        let notices: i64 = db.query_row("SELECT count(*) FROM team_recovery_notices WHERE attempt_id='attempt'", [], |r| r.get(0)).unwrap();
        assert_eq!(notices, 1);
        // Completed commits record no offer.
        db.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated) VALUES('done','run','assignment',1,'request-done','prompt','research','preparing',0,0)", []).unwrap();
        persist(&dir, "run", "done", None, "completed", Some(&json!({"output":"ok"}))).unwrap();
        let done_offers: i64 = db.query_row("SELECT count(*) FROM team_recovery_offers WHERE attempt_id='done'", [], |r| r.get(0)).unwrap();
        assert_eq!(done_offers, 0);
        // A CAS-rejected late write (successor already exists) hooks nothing.
        db.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated) VALUES('old','run','assignment',1,'request-old','prompt','research','preparing',0,0)", []).unwrap();
        db.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated,replaces_attempt_id) VALUES('succ','run','assignment',1,'request-succ','prompt','research','preparing',0,0,'old')", []).unwrap();
        persist(&dir, "run", "old", None, "failed", Some(&json!({"output":"late"}))).unwrap();
        let old_offers: i64 = db.query_row("SELECT count(*) FROM team_recovery_offers WHERE attempt_id='old'", [], |r| r.get(0)).unwrap();
        assert_eq!(old_offers, 0);
        // A retry after a missed hook recreates the offer for an already-failed attempt.
        persist(&dir, "run", "attempt", None, "failed", Some(&json!({"output":"retry"}))).unwrap();
        db.execute("DELETE FROM team_recovery_notices WHERE attempt_id='attempt'", []).unwrap();
        db.execute("DELETE FROM team_recovery_offers WHERE attempt_id='attempt'", []).unwrap();
        persist(&dir, "run", "attempt", None, "failed", Some(&json!({"output":"retry"}))).unwrap();
        let restored: i64 = db.query_row("SELECT count(*) FROM team_recovery_offers WHERE attempt_id='attempt'", [], |r| r.get(0)).unwrap();
        assert_eq!(restored, 1, "persist retry must restore a missing offer");
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
