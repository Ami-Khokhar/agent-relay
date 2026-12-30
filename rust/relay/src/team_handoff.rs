use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::Arc};

fn error(code: u16, kind: &str, message: &str) -> (u16, Value) {
    (code, json!({"error":kind,"message":message}))
}
fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn schema(db: &rusqlite::Connection) -> Result<(), String> {
    crate::team_recovery::ensure_schema_tx(db)?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS team_handoff_requests(id TEXT PRIMARY KEY,run_id TEXT NOT NULL,assignment_id TEXT NOT NULL,prior_id TEXT NOT NULL,participant_id TEXT NOT NULL,agent_id TEXT NOT NULL,snapshot_id TEXT NOT NULL,target_json TEXT NOT NULL,scope_json TEXT NOT NULL,snapshot_commit TEXT NOT NULL,state TEXT NOT NULL,successor_id TEXT,created REAL NOT NULL); CREATE UNIQUE INDEX IF NOT EXISTS team_handoff_active ON team_handoff_requests(run_id,assignment_id,prior_id) WHERE state IN ('needs_owner','paused','successor_created'); CREATE TABLE IF NOT EXISTS team_handoff_workspaces(attempt_id TEXT PRIMARY KEY,snapshot_id TEXT NOT NULL,worktree TEXT NOT NULL,source_repo TEXT NOT NULL,branch TEXT NOT NULL)").map_err(|e| e.to_string())
}
fn internal(e: impl ToString) -> (u16, Value) {
    (
        500,
        json!({"error":"internal_error","message":e.to_string()}),
    )
}
struct RestoredWorktree<'a> {
    source: &'a str,
    tree: &'a str,
    branch: &'a str,
    committed: bool,
}
impl Drop for RestoredWorktree<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let removed = std::process::Command::new("git")
                .args([
                    "-C",
                    self.source,
                    "worktree",
                    "remove",
                    "--force",
                    self.tree,
                ])
                .status();
            if removed.is_ok_and(|s| s.success()) {
                let _ = std::process::Command::new("git")
                    .args(["-C", self.source, "branch", "-D", self.branch])
                    .status();
            }
        }
    }
}
fn run_request(
    state: &Path,
    registry: &[Value],
    run: &str,
    body: &Value,
) -> Result<(u16, Value), (u16, Value)> {
    crate::team_lead_loss::check_dispatch_allowed(state, run, body, now())?;
    let assignment = body["assignmentId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| error(400, "invalid_request", "assignmentId is required"))?;
    let agent = body["agentId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| error(400, "invalid_request", "agentId is required"))?;
    let mut db = crate::team_db::open_write(state.join("teams.sqlite3")).map_err(internal)?;
    schema(&db).map_err(internal)?;
    let view = crate::teams::snapshot(&db, run, true)
        .map_err(internal)?
        .ok_or_else(|| error(404, "run_not_found", "Team not found"))?;
    if view["closed"] == true {
        return Err(error(409, "run_closed", "Team is closed"));
    }
    let a = view["assignments"]
        .as_array()
        .and_then(|v| v.iter().find(|a| a["id"] == assignment))
        .ok_or_else(|| error(404, "assignment_not_found", "Assignment not found"))?;
    if !["prototype", "implementation"].contains(&a["purpose"].as_str().unwrap_or("")) {
        return Err(error(
            409,
            "handoff_not_editing",
            "Snapshot handoff requires editing work",
        ));
    }
    let prior = view["attempts"]
        .as_array()
        .and_then(|v| v.iter().rev().find(|a| a["assignment_id"] == assignment && a["superseded_at"].is_null()))
        .ok_or_else(|| error(404, "attempt_not_found", "Attempt not found"))?;
    let prior_id = prior["id"].as_str().unwrap_or("");
    let native: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='native_attempt_owners')", [], |r| r.get(0)).map_err(internal)?;
    if !native
        || !db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM native_attempt_owners WHERE attempt_id=?)",
                [prior_id],
                |r| r.get::<_, bool>(0),
            )
            .map_err(internal)?
    {
        return Err(error(
            409,
            "handoff_not_native",
            "Only native attempts can be handed off",
        ));
    }
    if ["cancelled", "completed"].contains(&prior["status"].as_str().unwrap_or(""))
        || prior["superseded_at"].is_number()
    {
        return Err(error(409, "handoff_stale", "Attempt cannot be handed off"));
    }
    let p = view["participants"]
        .as_array()
        .and_then(|v| v.iter().find(|p| p["agentId"] == agent))
        .ok_or_else(|| {
            error(
                409,
                "handoff_target_not_authorized",
                "Agent is not a team participant",
            )
        })?;
    let pid = p["id"].as_str().unwrap_or("");
    let (prior_tree, prior_source, prior_branch) =
        crate::team_snapshot::attempt_workspace(&db, run, assignment, prior_id)?;
    let (target_entry, _, _, provider, model) = crate::team_recovery::validate_target(
        &view,
        registry,
        p,
        a["purpose"].as_str().unwrap_or(""),
        None,
        None,
        Some(&prior_tree),
        Some(&prior_source),
    )?;
    if !body["checkpointId"].is_null()
        && body["checkpointId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .is_none()
    {
        return Err(error(
            400,
            "invalid_request",
            "checkpointId must be a nonempty string",
        ));
    }
    let point = crate::team_snapshot::resolve_for_attempt(
        state,
        run,
        assignment,
        prior_id,
        body["checkpointId"].as_str(),
    )?;
    let snapshot = point["id"].as_str().unwrap_or("");
    let snapshot_commit = point["snapshotCommit"]
        .as_str()
        .ok_or_else(|| error(409, "checkpoint_missing", "Snapshot commit missing"))?;
    let source_agent = view["participants"]
        .as_array()
        .and_then(|ps| {
            ps.iter().find(|p| {
                p["id"] == prior["worker"]
                    || (prior["worker"].is_null() && p["id"] == a["participant_id"])
            })
        })
        .and_then(|p| p["agentId"].as_str())
        .unwrap_or("");
    let target_json = format!(
        "{:x}",
        Sha256::digest(
            json!({"entry":target_entry,"provider":provider,"model":model})
                .to_string()
                .as_bytes()
        )
    );
    let harness = p["harness"]
        .as_str()
        .or_else(|| target_entry["harness"].as_str())
        .or_else(|| target_entry["type"].as_str())
        .unwrap_or("command");
    let scope = json!({"sourceAgent":source_agent,"replacementAgent":agent,"harness":harness,"provider":provider,"model":model,"reason":"handoff","location":"isolated_snapshot","sourceRepo":prior_source,"worktree":prior_tree,"branch":prior_branch,"targetFingerprint":target_json});
    let t = now();
    crate::team_recovery::record_offer(state, run, assignment, prior_id, t)
        .map_err(internal)?
        .ok_or_else(|| error(409, "handoff_stale", "Attempt cannot be handed off"))?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(internal)?;
    let existing: Option<(String,String,String,String)> = tx.query_row("SELECT id,participant_id,snapshot_id,state FROM team_handoff_requests WHERE run_id=? AND assignment_id=? AND prior_id=? AND state IN ('needs_owner','paused','successor_created')",params![run,assignment,prior_id],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(internal)?;
    if let Some((id, target, saved, status)) = existing {
        if target != pid || saved != snapshot {
            return Err(error(
                409,
                "handoff_request_exists",
                "A different handoff is already pending for this attempt",
            ));
        }
        return Ok((
            200,
            json!({"requestId":id,"state":status,"checkpoint":point,"duplicate":true}),
        ));
    }
    let id = uuid::Uuid::new_v4().to_string();
    tx.execute("INSERT INTO team_handoff_requests(id,run_id,assignment_id,prior_id,participant_id,agent_id,snapshot_id,target_json,scope_json,snapshot_commit,state,created) VALUES(?,?,?,?,?,?,?,?,?,?,'needs_owner',?)",params![id,run,assignment,prior_id,pid,agent,snapshot,target_json,scope.to_string(),snapshot_commit,t]).map_err(internal)?;
    let notice = json!({"kind":"handoff_request","requestId":id,"assignmentId":assignment,"attemptId":prior_id,"agentId":agent,"checkpointId":snapshot,"snapshotCommit":snapshot_commit,"location":"isolated_snapshot","originalWorktree":prior_tree,"warning":"Later edits may exist in the original workspace.","options":["continue_once","remember_fallback","pause"]}).to_string();
    let event_id = uuid::Uuid::new_v4().to_string();
    tx.execute("INSERT INTO events(id,run_id,kind,actor,recipient,assignment_id,body,created) VALUES(?,?,'owner_notice','relay','owner',?,?,?)",params![event_id,run,assignment,notice,t]).map_err(internal)?;
    tx.execute(
        "INSERT INTO deliveries(event_id,recipient) VALUES(?,'owner')",
        [event_id],
    )
    .map_err(internal)?;
    tx.commit().map_err(internal)?;
    Ok((
        202,
        json!({"requestId":id,"state":"needs_owner","assignmentId":assignment,"attemptId":prior_id,"agentId":agent,"checkpoint":point,"warning":"Later edits may exist in the original workspace; the saved snapshot will be restored separately."}),
    ))
}
pub fn request(
    engine: &Arc<crate::engine::Engine>,
    state: &Path,
    registry: &[Value],
    run: &str,
    body: &Value,
) -> (u16, Value) {
    let result = run_request(state, registry, run, body).unwrap_or_else(|e| e);
    if result.0 == 202 {
        let id = result.1["requestId"].as_str().unwrap_or("");
        if let Ok(db) = crate::team_db::open_read(state.join("teams.sqlite3")) {
            let scope: Option<String> = db.query_row("SELECT scope_json FROM team_handoff_requests WHERE id=? AND state='needs_owner'", [id], |r| r.get(0)).ok();
            if let Some(scope) = scope.and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
                if crate::team_handoff_rules::matches(&db, &scope).unwrap_or(false) {
                    return run_decide(
                        engine,
                        state,
                        registry,
                        run,
                        &json!({"requestId":id,"action":"continue_once"}),
                        true,
                    )
                    .unwrap_or_else(|e| e);
                }
            }
        }
    }
    result
}
pub fn list(state: &Path, run: &str) -> (u16, Value) {
    let result = (|| -> Result<Value, (u16, Value)> {
        let db = crate::team_db::open_write(state.join("teams.sqlite3")).map_err(internal)?;
        schema(&db).map_err(internal)?;
        let mut stmt = db.prepare("SELECT id,assignment_id,prior_id,agent_id,snapshot_id,state,successor_id,scope_json,snapshot_commit FROM team_handoff_requests WHERE run_id=? ORDER BY created").map_err(internal)?;
        let rows = stmt.query_map([run],|r| Ok(json!({"requestId":r.get::<_,String>(0)?,"assignmentId":r.get::<_,String>(1)?,"attemptId":r.get::<_,String>(2)?,"agentId":r.get::<_,String>(3)?,"checkpointId":r.get::<_,String>(4)?,"state":r.get::<_,String>(5)?,"successorId":r.get::<_,Option<String>>(6)?,"scope":serde_json::from_str::<Value>(&r.get::<_,String>(7)?).unwrap_or(Value::Null),"snapshotCommit":r.get::<_,String>(8)?,"warning":"Later edits may exist in the original workspace."}))).map_err(internal)?;
        Ok(json!({"requests":rows.collect::<Result<Vec<_>,_>>().map_err(internal)?}))
    })();
    match result {
        Ok(v) => (200, v),
        Err(e) => e,
    }
}
fn run_decide(
    engine: &Arc<crate::engine::Engine>,
    state: &Path,
    registry: &[Value],
    run: &str,
    body: &Value,
    automatic: bool,
) -> Result<(u16, Value), (u16, Value)> {
    let id = body["requestId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| error(400, "invalid_request", "requestId is required"))?;
    let action = body["action"].as_str().unwrap_or("");
    if !["continue_once", "pause", "cancel", "remember_fallback"].contains(&action) {
        return Err(error(
            400,
            "invalid_action",
            "Action must be continue_once, remember_fallback, pause, or cancel",
        ));
    }
    let mut db = crate::team_db::open_write(state.join("teams.sqlite3")).map_err(internal)?;
    schema(&db).map_err(internal)?;
    let row: Option<(String,String,String,String,String,String,String,String,String,Option<String>)> = db.query_row("SELECT assignment_id,prior_id,participant_id,agent_id,snapshot_id,target_json,scope_json,snapshot_commit,state,successor_id FROM team_handoff_requests WHERE id=? AND run_id=?",params![id,run],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?,r.get(9)?))).optional().map_err(internal)?;
    let (
        assignment,
        prior_id,
        pid,
        agent,
        snapshot,
        target_json,
        scope_json,
        snapshot_commit,
        status,
        successor,
    ) = row.ok_or_else(|| error(404, "handoff_not_found", "Handoff request not found"))?;
    if let Some(succ) = successor {
        let successor_status: Option<String> = db.query_row("SELECT status FROM attempts WHERE id=? AND run_id=?", params![succ,run], |r| r.get(0)).optional().map_err(internal)?;
        return Ok((200,json!({"requestId":id,"state":status,"successorId":succ,"successorStatus":successor_status,"duplicate":true})));
    }
    if action == "cancel" {
        let changed = db.execute("UPDATE team_handoff_requests SET state='cancelled' WHERE id=? AND run_id=? AND state IN ('needs_owner','paused') AND successor_id IS NULL",params![id,run]).map_err(internal)?;
        if changed != 1 {
            return Err(error(409, "handoff_stale", "Handoff is no longer pending"));
        }
        return Ok((200, json!({"requestId":id,"state":"cancelled"})));
    }
    if action == "pause" {
        let changed = db.execute(
            "UPDATE team_handoff_requests SET state='paused' WHERE id=? AND run_id=? AND state IN ('needs_owner','paused') AND successor_id IS NULL",
            params![id,run],
        ).map_err(internal)?;
        if changed != 1 {
            return Err(error(409, "handoff_stale", "Handoff is no longer pending"));
        }
        let _ = crate::team_recovery::decide(
            state,
            registry,
            run,
            &json!({"assignmentId":assignment,"attemptId":prior_id,"action":"pause"}),
        );
        return Ok((200, json!({"requestId":id,"state":"paused"})));
    }
    if status != "needs_owner" && (status != "paused" || automatic) {
        return Err(error(409, "handoff_stale", "Handoff is no longer pending"));
    }
    let view = crate::teams::snapshot(&db, run, true)
        .map_err(internal)?
        .ok_or_else(|| error(404, "run_not_found", "Team not found"))?;
    let prior = view["attempts"]
        .as_array()
        .and_then(|v| {
            v.iter()
                .find(|a| a["id"] == prior_id && a["assignment_id"] == assignment)
        })
        .ok_or_else(|| error(409, "handoff_stale", "Prior attempt is missing"))?;
    let a = view["assignments"]
        .as_array()
        .and_then(|v| {
            v.iter()
                .find(|a| a["id"] == assignment && a["revision"] == prior["assignment_revision"])
        })
        .ok_or_else(|| error(409, "assignment_changed", "Assignment changed"))?;
    if view["closed"] == true
        || ["completed", "cancelled"].contains(&prior["status"].as_str().unwrap_or(""))
        || !prior["superseded_at"].is_null()
    {
        return Err(error(409, "handoff_stale", "Attempt is no longer eligible"));
    }
    let offer = crate::team_recovery::fetch_offer(&db, &prior_id)
        .ok_or_else(|| error(409, "recovery_offer_not_found", "Recovery offer is missing"))?;
    if [
        "cancelled",
        "declined",
        "reconciled_completed",
        "successor_created",
    ]
    .contains(&offer["state"].as_str().unwrap_or(""))
        || ["ambiguous", "reconciled_completed"]
            .contains(&offer["sideEffectStatus"].as_str().unwrap_or(""))
    {
        return Err(error(
            409,
            "recovery_reconciliation_required",
            "Recovery is cancelled, resolved, or has an unresolved external action",
        ));
    }
    let p = view["participants"]
        .as_array()
        .and_then(|v| v.iter().find(|p| p["id"] == pid && p["agentId"] == agent))
        .ok_or_else(|| {
            error(
                409,
                "handoff_target_not_authorized",
                "Target authorization changed",
            )
        })?;
    let (prior_tree, prior_source, prior_branch) =
        crate::team_snapshot::attempt_workspace(&db, run, &assignment, &prior_id)?;
    let source = prior_source.as_str();
    let scope: Value = serde_json::from_str(&scope_json).map_err(internal)?;
    if scope["worktree"] != prior_tree
        || scope["sourceRepo"] != prior_source
        || scope["branch"] != prior_branch
    {
        return Err(error(
            409,
            "handoff_scope_changed",
            "Prior workspace changed since the request",
        ));
    }
    let (entry, role, communication, provider, model) = crate::team_recovery::validate_target(
        &view,
        registry,
        p,
        a["purpose"].as_str().unwrap_or(""),
        None,
        None,
        Some(&prior_tree),
        Some(source),
    )?;
    if format!(
        "{:x}",
        Sha256::digest(
            json!({"entry":entry,"provider":provider,"model":model})
                .to_string()
                .as_bytes()
        )
    ) != target_json
    {
        return Err(error(
            409,
            "handoff_target_changed",
            "Target configuration changed since approval was requested",
        ));
    }
    let source_agent = view["participants"]
        .as_array()
        .and_then(|ps| {
            ps.iter().find(|p| {
                p["id"] == prior["worker"]
                    || (prior["worker"].is_null() && p["id"] == a["participant_id"])
            })
        })
        .and_then(|p| p["agentId"].as_str())
        .unwrap_or("");
    let harness = p["harness"]
        .as_str()
        .or_else(|| entry["harness"].as_str())
        .or_else(|| entry["type"].as_str())
        .unwrap_or("command");
    let expected_scope = json!({"sourceAgent":source_agent,"replacementAgent":agent,"harness":harness,"provider":provider,"model":model,"reason":"handoff","location":"isolated_snapshot","sourceRepo":prior_source,"worktree":prior_tree,"branch":prior_branch,"targetFingerprint":target_json});
    if scope != expected_scope {
        return Err(error(
            409,
            "handoff_scope_changed",
            "Handoff authorization scope changed",
        ));
    }
    let point = crate::team_snapshot::resolve_for_attempt(
        state,
        run,
        &assignment,
        &prior_id,
        Some(&snapshot),
    )?;
    if point["snapshotCommit"] != snapshot_commit {
        return Err(error(409, "checkpoint_changed", "Saved snapshot changed"));
    }
    let restored = crate::team_snapshot::restore_into_isolated(state, run, &snapshot)?;
    let tree = restored["worktree"]
        .as_str()
        .ok_or_else(|| error(500, "internal_error", "Restored workspace missing"))?;
    let branch = restored["branch"].as_str().unwrap_or("");
    let mut cleanup = RestoredWorktree {
        source,
        tree,
        branch,
        committed: false,
    };
    let prompt =
        crate::team_prompt::build(&view, a, p, &communication, role.as_ref()).map_err(internal)?;
    let prompt = format!("{prompt}\n\nContinue from saved snapshot {snapshot} in {tree}. Later edits may exist in the original workspace; do not overwrite or merge them automatically.");
    let generation = prior["authorization_generation"].as_i64().unwrap_or(1) + 1;
    let successor_id = uuid::Uuid::new_v4().to_string();
    let request = format!("handoff:{id}");
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(internal)?;
    let generation_arg =
        match body.get("leadGeneration") {
            Some(v) => Some(v.as_i64().ok_or_else(|| {
                error(400, "invalid_request", "leadGeneration must be an integer")
            })?),
            None => None,
        };
    crate::team_lead_loss::check_new_work(&tx, run, generation_arg, now())?;
    let current: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT state,successor_id FROM team_handoff_requests WHERE id=? AND run_id=?",
            params![id, run],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)?;
    if let Some((_, Some(succ))) = current.clone() {
        return Ok((
            200,
            json!({"requestId":id,"successorId":succ,"duplicate":true}),
        ));
    }
    if !current
        .is_some_and(|(state, _)| state == "needs_owner" || (state == "paused" && !automatic))
    {
        return Err(error(409, "handoff_stale", "Handoff state changed"));
    }
    let offer = crate::team_recovery::fetch_offer(&tx, &prior_id)
        .ok_or_else(|| error(409, "recovery_offer_not_found", "Recovery offer missing"))?;
    if !["needs_owner", "paused"].contains(&offer["state"].as_str().unwrap_or(""))
        || !["none", "reconciled_not_performed"]
            .contains(&offer["sideEffectStatus"].as_str().unwrap_or(""))
    {
        return Err(error(
            409,
            "recovery_reconciliation_required",
            "Recovery state changed",
        ));
    }
    let changed = tx.execute("UPDATE attempts SET superseded_at=?,updated=? WHERE id=? AND run_id=? AND assignment_id=? AND superseded_at IS NULL AND status NOT IN ('completed','cancelled') AND EXISTS(SELECT 1 FROM runs r WHERE r.id=attempts.run_id AND r.closed=0) AND EXISTS(SELECT 1 FROM assignments a WHERE a.id=attempts.assignment_id AND a.run_id=attempts.run_id AND a.revision=attempts.assignment_revision) AND NOT EXISTS(SELECT 1 FROM attempts s WHERE s.replaces_attempt_id=attempts.id)",params![now(),now(),prior_id,run,assignment]).map_err(internal)?;
    if changed != 1 {
        return Err(error(409, "handoff_stale", "Prior attempt changed"));
    }
    tx.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,communication,degraded,role_unresolved,created,updated,worker,authorization_generation,outcome,replaces_attempt_id) VALUES(?,?,?,?,?,?,?,'preparing',?,?,?,?,?,?,?,'pending',?)",params![successor_id,run,assignment,prior["assignment_revision"].as_i64().unwrap_or(1),request,prompt,a["purpose"].as_str().unwrap_or(""),communication,communication == "none",role.is_none(),now(),now(),pid,generation,prior_id]).map_err(internal)?;
    tx.execute(
        "CREATE TABLE IF NOT EXISTS native_attempt_owners(attempt_id TEXT PRIMARY KEY)",
        [],
    )
    .map_err(internal)?;
    tx.execute(
        "INSERT INTO native_attempt_owners VALUES(?)",
        [&successor_id],
    )
    .map_err(internal)?;
    tx.execute(
        "INSERT INTO team_handoff_workspaces VALUES(?,?,?,?,?)",
        params![successor_id, snapshot, tree, source, branch],
    )
    .map_err(internal)?;
    tx.execute(
        "UPDATE team_handoff_requests SET state='successor_created',successor_id=? WHERE id=?",
        params![successor_id, id],
    )
    .map_err(internal)?;
    tx.execute("UPDATE team_recovery_offers SET state='successor_created',successor_attempt_id=?,chosen_participant=?,chosen_agent=?,authorization_generation=?,updated=? WHERE attempt_id=?",params![successor_id,pid,agent,generation,now(),prior_id]).map_err(internal)?;
    let view = crate::teams::snapshot(&tx, run, true)
        .map_err(internal)?
        .ok_or_else(|| error(500, "internal_error", "Team disappeared"))?;
    let attempt = view["attempts"]
        .as_array()
        .and_then(|v| v.iter().find(|a| a["id"] == successor_id))
        .cloned()
        .ok_or_else(|| error(500, "internal_error", "Successor missing"))?;
    if action == "remember_fallback" {
        let scope: Value = serde_json::from_str(&scope_json).map_err(internal)?;
        crate::team_handoff_rules::remember(&tx, &scope, now()).map_err(internal)?;
    }
    tx.commit().map_err(internal)?;
    cleanup.committed = true;
    let (code, submitted) = crate::team_dispatch::submit_prepared(
        engine,
        state,
        registry,
        run,
        &assignment,
        &request,
        attempt,
        None,
        0,
    );
    Ok((
        code,
        json!({"requestId":id,"checkpointId":snapshot,"worktree":tree,"successorId":successor_id,"dispatch":submitted}),
    ))
}
pub fn decide(
    engine: &Arc<crate::engine::Engine>,
    state: &Path,
    registry: &[Value],
    run: &str,
    body: &Value,
) -> (u16, Value) {
    run_decide(engine, state, registry, run, body, false).unwrap_or_else(|e| e)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejected_restore_removes_only_the_new_worktree() {
        let dir = std::env::temp_dir().join(format!("handoff-cleanup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source");
        let tree = dir.join("restored");
        std::fs::create_dir_all(&source).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&source)
                .args(args)
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-q"]).status.success());
        assert!(git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "base"
        ])
        .status
        .success());
        let tree_text = tree.to_str().unwrap();
        assert!(git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "relay-cleanup-test",
            tree_text
        ])
        .status
        .success());
        {
            let _guard = RestoredWorktree {
                source: source.to_str().unwrap(),
                tree: tree_text,
                branch: "relay-cleanup-test",
                committed: false,
            };
        }
        assert!(source.is_dir());
        assert!(!tree.exists());
        assert!(!git(&[
            "show-ref",
            "--verify",
            "--quiet",
            "refs/heads/relay-cleanup-test"
        ])
        .status
        .success());
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn pending_request_is_durable_and_visible_after_reopen() {
        let dir = std::env::temp_dir().join(format!("handoff-list-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("team_schema.sql")).unwrap();
        schema(&db).unwrap();
        db.execute("INSERT INTO team_handoff_requests(id,run_id,assignment_id,prior_id,participant_id,agent_id,snapshot_id,target_json,scope_json,snapshot_commit,state,created) VALUES('r','run','a','p','worker','agent','snap','fingerprint','{}','commit','needs_owner',1)", []).unwrap();
        drop(db);
        let (status, body) = list(&dir, "run");
        assert_eq!(status, 200);
        assert_eq!(body["requests"][0]["requestId"], "r");
        assert_eq!(body["requests"][0]["checkpointId"], "snap");
        assert_eq!(body["requests"][0]["snapshotCommit"], "commit");
        assert_eq!(
            list(&dir, "another-run").1["requests"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
