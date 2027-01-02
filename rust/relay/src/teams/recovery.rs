use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub fn recover(state: &Path) -> Result<(), String> {
    let path = state.join(crate::stores::TEAMS);
    if !path.exists() {
        return Ok(());
    }
    let mut db = crate::teams::db::open_write(path).map_err(|e| e.to_string())?;
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='native_attempt_owners')", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if !exists {
        return Ok(());
    }
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    ensure_schema_tx(&tx)?;
    let rows = {
        let mut stmt = tx.prepare("SELECT a.id,a.run_id,a.task_id,a.assignment_id,a.request_id,a.superseded_at,a.authorization_generation,a.worker FROM attempts a JOIN native_attempt_owners n ON n.attempt_id=a.id WHERE a.status IN ('preparing','queued','running','submission_unknown') AND a.superseded_at IS NULL").map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(6).unwrap_or(1),
                ))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    let ledger =
        crate::teams::db::open_read(state.join(crate::stores::TASKS)).map_err(|e| e.to_string())?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs_f64();
    for (id, run, task, assignment, request, generation) in rows {
        let status: Option<String> = match &task {
            Some(task) => ledger
                .query_row(
                    "SELECT status FROM tasks WHERE id=? AND teamId=? AND assignmentId=?",
                    params![task, run, assignment],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?,
            None => None,
        };
        let status = status
            .filter(|s| {
                [
                    "completed",
                    "failed",
                    "cancelled",
                    "interrupted",
                    "timed_out",
                ]
                .contains(&s.as_str())
            })
            .unwrap_or_else(|| "interrupted".to_owned());
        // Recovery only settles still-authorized attempts. A superseded
        // attempt keeps its recorded outcome; its successor is the single
        // authorized attempt. Repeated recover() calls find no active rows,
        // so no duplicate events are emitted.
        tx.execute(
            "UPDATE attempts SET status=?,updated=?,outcome=? WHERE id=? AND superseded_at IS NULL",
            params![status, now, crate::teams::db::outcome_for_status(&status), id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute("UPDATE runs SET updated=? WHERE id=?", params![now, run])
            .map_err(|e| e.to_string())?;
        let body = json!({"attemptId":id,"assignmentId":assignment,"requestId":request,"status":status,"taskId":task}).to_string();
        tx.execute("INSERT INTO events(id,run_id,kind,actor,body,created) VALUES(?,?,'attempt','relay',?,?)", params![uuid::Uuid::new_v4().to_string(),run,body,now]).map_err(|e| e.to_string())?;
        // Record a needs-owner recovery offer in the lazy ledger. The
        // offer never dispatches by itself; cancelled attempts stay
        // cancelled so stale recovery state cannot revive them.
        let outcome = crate::teams::db::outcome_for_status(&status);
        let state_name = if status == "cancelled" { "cancelled" } else { "needs_owner" };
        let side_effect = if status == "submission_unknown" { "ambiguous" } else { "none" };
        let side_kind = if status == "submission_unknown" { Some("submission_unknown") } else { None };
        if status != "completed" {
            let view = crate::teams::snapshot(&tx, &run, true).ok().flatten().unwrap_or_else(|| json!({}));
            insert_offer_and_notify(&tx, &view, &run, &assignment, &id, state_name, side_effect, side_kind, (generation - 1).max(0), &outcome, &status, now)?;
        }
    }
    // A terminal commit can land without the persist hook recording an offer.
    // Sweep those native attempts so restart still saves the offer and notice.
    let missing: Vec<(String, String, String, String, String, i64)> = {
        let mut stmt = tx.prepare("SELECT a.id,a.run_id,a.assignment_id,a.status,a.outcome,a.authorization_generation FROM attempts a JOIN native_attempt_owners n ON n.attempt_id=a.id WHERE a.superseded_at IS NULL AND a.status IN ('failed','cancelled','interrupted','timed_out','submission_unknown') AND NOT EXISTS(SELECT 1 FROM attempts s WHERE s.replaces_attempt_id=a.id)").map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, Option<String>>(4)?.unwrap_or_else(|| "uncertain".to_string()), r.get::<_, i64>(5).unwrap_or(1)))).map_err(|e| e.to_string())?;
        rows.collect::<Result<_, _>>().map_err(|e| e.to_string())?
    };
    for (id, run, assignment, status, outcome, generation) in missing {
        let state_name = if status == "cancelled" { "cancelled" } else { "needs_owner" };
        let side_effect = if status == "submission_unknown" { "ambiguous" } else { "none" };
        let side_kind = if status == "submission_unknown" { Some("submission_unknown") } else { None };
        let view = crate::teams::snapshot(&tx, &run, true).ok().flatten().unwrap_or_else(|| json!({}));
        insert_offer_and_notify(&tx, &view, &run, &assignment, &id, state_name, side_effect, side_kind, (generation - 1).max(0), &outcome, &status, now)?;
    }
    tx.commit().map_err(|e| e.to_string())
}

// Only attempts of this relay are eligible: an attempt that the earlier Python
// service recorded is never started. A durable block bounds failed admissions.
pub fn auto_resume(
    engine: &std::sync::Arc<crate::tasks::engine::Engine>,
    state: &Path,
    registry: &[serde_json::Value],
) -> Result<(), String> {
    let path = state.join(crate::stores::TEAMS);
    if !path.exists() {
        return Ok(());
    }
    let db = crate::teams::db::open_read(&path).map_err(|e| e.to_string())?;
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='native_attempt_owners')", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if !exists {
        return Ok(());
    }
    let runs: Vec<String> = {
        let mut stmt = db
            .prepare("SELECT DISTINCT r.id FROM runs r JOIN attempts a ON a.run_id=r.id JOIN native_attempt_owners n ON n.attempt_id=a.id WHERE r.closed=0 AND a.status='interrupted'")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<_, _>>().map_err(|e| e.to_string())?
    };
    for run in runs {
        let Some(view) = crate::teams::snapshot(&db, &run, true)? else {
            continue;
        };
        if view["limits"]["auto_resume"] != true {
            continue;
        }
        for assignment in view["assignments"].as_array().into_iter().flatten() {
            if !["prototype", "implementation"]
                .contains(&assignment["purpose"].as_str().unwrap_or(""))
            {
                continue;
            }
            let Some(id) = assignment["id"].as_str() else {
                continue;
            };
            let Some(attempt) = view["attempts"]
                .as_array()
                .and_then(|xs| xs.iter().rev().find(|a| a["assignment_id"] == id))
            else {
                continue;
            };
            let Some(prior) = attempt["id"].as_str() else {
                continue;
            };
            if attempt["status"] != "interrupted"
                || attempt["assignment_revision"] != assignment["revision"]
            {
                continue;
            }
            let eligible: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM native_attempt_owners WHERE attempt_id=?) AND NOT EXISTS(SELECT 1 FROM events WHERE run_id=? AND assignment_id=? AND kind='resume_blocked' AND json_extract(body,'$.priorAttemptId')=?)", params![prior,run,id,prior], |r| r.get(0)).map_err(|e| e.to_string())?;
            if !eligible {
                continue;
            }
            // Owner recovery policy (#879): default `ask` records a
            // needs-owner offer and never auto-dispatches. Only a
            // non-ask mode whose safety gates already pass may resume.
            {
                let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
                let _ = record_offer(state, &run, id, prior, now);
                let policy = crate::preferences::recovery_policy(None, None, None).unwrap_or_else(|_| crate::preferences::default_recovery());
                let mode = policy["mode"].as_str().unwrap_or("ask");
                if mode == "ask" { continue; }
                let elig = eligibility(state, &run, id);
                if elig["cancelled"] == true || elig["sideEffectStatus"] == "ambiguous" || elig["sideEffectStatus"] == "reconciled_completed" || elig["retriesExhausted"] == true {
                    continue;
                }
                // Restart leaves offer stopStatus unknown; editing auto-resume
                // must re-check process evidence rather than wait for an owner assertion.
                if verify_editing_stop(state, &run, id, prior, now).is_err() {
                    continue;
                }
                if mode == "fallback" { continue; }
            }
            let (status, result) = crate::teams::resume::resume_expected(
                engine,
                state,
                registry,
                &run,
                &json!({"assignmentId":id}),
                Some(prior),
            );
            if status == 200 || status == 202 || result["error"] == "resume_stale" {
                if status == 202 {
                    if let Some(succ) = result["attempt"]["id"].as_str() {
                        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
                        let _ = note_successor(state, &run, id, prior, succ, now);
                    }
                }
                continue;
            }
            let reason = result["error"].as_str().unwrap_or("internal_error");
            if [
                "checkpoint_missing",
                "checkpoint_unsafe",
                "resume_no_checkpoint",
                "resume_not_editing",
                "resume_limit",
                "resume_not_interrupted",
                "resume_provenance_missing",
                "agent_not_configured",
                "source_repo_not_allowed",
                "run_closed",
                "time_limit",
                "communication_none",
                "role_not_supported",
                "team_owner_token_exposed",
                "worktree_failed",
            ]
            .contains(&reason)
            {
                record_block(state, &run, id, prior, reason)?;
            } else {
                log!(
                    "automatic resume failed run={run} assignment={id} reason={reason}"
                );
            }
        }
    }
    // #895: remembered owner fallback rules apply on restart for
    // still-open `needs_owner` offers, independent of the legacy
    // auto_resume limit/policy gates above.
    apply_remembered_rules(engine, state, registry)?;
    Ok(())
}

/// Apply exact-match remembered fallback rules (#895) at startup. Only
/// `needs_owner` offers are eligible; never paused, cancelled, declined,
/// successor-created or reconciled-completed offers. A rule whose target
/// or workspace no longer revalidates pauses the offer with a specific
/// reason; no substitute target is ever dispatched.
fn apply_remembered_rules(
    engine: &std::sync::Arc<crate::tasks::engine::Engine>,
    state: &Path,
    registry: &[Value],
) -> Result<(), String> {
    let path = state.join(crate::stores::TEAMS);
    if !path.exists() {
        return Ok(());
    }
    let db = crate::teams::db::open_write(&path).map_err(|e| e.to_string())?;
    ensure_schema_tx(&db)?;
    let has_offers: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='team_recovery_offers')", [], |r| r.get(0)).unwrap_or(false);
    if !has_offers {
        return Ok(());
    }
    let runs: Vec<String> = {
        let mut stmt = db.prepare("SELECT id FROM runs WHERE closed=0").map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| r.get(0)).map_err(|e| e.to_string())?;
        rows.collect::<Result<_, _>>().map_err(|e| e.to_string())?
    };
    let policy = crate::preferences::recovery_policy(None, None, None).unwrap_or_else(|_| crate::preferences::default_recovery());
    let max_retries = policy["maxRetries"].as_i64().unwrap_or(1);
    for run in runs {
        let Some(view) = crate::teams::snapshot(&db, &run, true)? else {
            continue;
        };
        let offers: Vec<Value> = {
            let mut stmt = db.prepare(&format!("SELECT {OFFER_COLS} FROM team_recovery_offers WHERE run_id=? AND state='needs_owner' ORDER BY created,attempt_id")).map_err(|e| e.to_string())?;
            let rows = stmt.query_map([&run], offer_json).map_err(|e| e.to_string())?;
            rows.collect::<Result<_, _>>().map_err(|e| e.to_string())?
        };
        for offer in offers {
            let attempt_id = offer["attemptId"].as_str().unwrap_or("").to_string();
            let assignment = offer["assignmentId"].as_str().unwrap_or("").to_string();
            if attempt_id.is_empty() || assignment.is_empty() {
                continue;
            }
            let Some(attempt) = view["attempts"].as_array().and_then(|xs| xs.iter().find(|a| a["id"] == attempt_id && a["assignment_id"] == assignment)).cloned() else {
                continue;
            };
            if !["failed", "interrupted", "timed_out", "submission_unknown"].contains(&attempt["status"].as_str().unwrap_or("")) {
                continue;
            }
            let native: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM native_attempt_owners WHERE attempt_id=?)", [&attempt_id], |r| r.get(0)).unwrap_or(false);
            if !native {
                continue;
            }
            let assignment_obj = view["assignments"].as_array().and_then(|xs| xs.iter().find(|a| a["id"] == assignment));
            let source_pid = attempt["worker"].as_str().or_else(|| assignment_obj.and_then(|a| a["participant_id"].as_str()));
            let source_agent = resolve_participant(&view, source_pid, None).and_then(|p| p["agentId"].as_str().map(str::to_string)).unwrap_or_default();
            let failure_reason = offer["failureReason"].as_str().map(str::to_string).unwrap_or_else(|| failure_reason_for(attempt["status"].as_str().unwrap_or(""), attempt["outcome"].as_str().unwrap_or("")));
            let workspace_key = offer["workspace"].as_str().unwrap_or("").to_string();
            let rule: Option<(String, Option<String>)> = db.query_row(
                "SELECT replacement_agent,replacement_participant FROM team_recovery_rules WHERE workspace=? AND source_agent=? AND failure_reason=?",
                params![workspace_key, source_agent, failure_reason],
                |r| Ok((r.get(0)?, r.get(1)?)),
            ).optional().map_err(|e| e.to_string())?;
            let Some((replacement_agent, replacement_participant)) = rule else {
                continue; // no remembered rule: leave the offer asking the owner
            };
            let now = now_sys();
            let pause = |reason: &str| {
                if let Ok(w) = crate::teams::db::open_write(&path) {
                    let _ = ensure_schema_tx(&w);
                    let _ = w.execute("UPDATE team_recovery_offers SET state='paused',pause_reason=?,updated=? WHERE attempt_id=? AND state='needs_owner'", params![reason, now, attempt_id]);
                }
            };
            let participant = replacement_participant.as_deref()
                .and_then(|pid| resolve_participant(&view, Some(pid), None))
                .or_else(|| resolve_participant(&view, None, Some(&replacement_agent)));
            let Some(participant) = participant else {
                pause("rule_target_unavailable:participant_missing");
                continue;
            };
            let purpose = attempt["purpose"].as_str().or_else(|| assignment_obj.and_then(|a| a["purpose"].as_str())).unwrap_or("");
            let editing = ["prototype", "implementation"].contains(&purpose);
            let revision = attempt["assignment_revision"].as_i64().or_else(|| assignment_obj.and_then(|a| a["revision"].as_i64()));
            let (worktree, source_repo) = provenance_paths(&view, &assignment, revision);
            if let Err((_code, err)) = validate_target(&view, registry, participant, purpose, None, None, worktree, source_repo) {
                let code = err["error"].as_str().unwrap_or("invalid_target");
                let reason = if code == "workspace_not_allowed" { "workspace_not_allowed".to_string() } else { format!("rule_target_unavailable:{code}") };
                pause(&reason);
                continue;
            }
            if offer["sideEffectStatus"] == "ambiguous" {
                pause("recovery_reconciliation_required");
                continue;
            }
            if offer["sideEffectStatus"] == "reconciled_completed" {
                pause("recovery_side_effect_completed");
                continue;
            }
            if offer["retriesUsed"].as_i64().unwrap_or(0) >= max_retries {
                pause("recovery_exhausted");
                continue;
            }
            if editing {
                if let Some((_, err)) = editing_stop_error(&db, &attempt_id) {
                    pause(err["error"].as_str().unwrap_or("recovery_stop_unverified"));
                    continue;
                }
                if verify_editing_stop(state, &run, &assignment, &attempt_id, now).is_err() {
                    pause("recovery_stop_unverified");
                    continue;
                }
            } else {
                let stop_ok = ["confirmed_stopped", "isolated"].contains(&offer["stopStatus"].as_str().unwrap_or("")) || attempt["outcome"] == "confirmed_failure";
                if !stop_ok {
                    pause("recovery_stop_unconfirmed");
                    continue;
                }
            }
            let participant_id = participant["id"].as_str().unwrap_or("").to_string();
            let request_id = format!("recovery:{}:{}", attempt_id, uuid::Uuid::new_v4().simple());
            match create_successor(state, &run, &assignment, &attempt_id, &participant_id, &request_id, registry, None, None, None, max_retries, now) {
                Ok((successor, true)) => {
                    let _ = crate::teams::dispatch::submit_prepared(engine, state, registry, &run, &assignment, &request_id, successor, None, 0);
                }
                Ok((_, false)) => {}
                Err((_code, err)) => {
                    let code_s = err["error"].as_str().unwrap_or("internal_error").to_string();
                    let reason = if ["workspace_not_allowed", "recovery_writer_alive", "recovery_stop_unverified"].contains(&code_s.as_str()) {
                        code_s.clone()
                    } else {
                        format!("rule_target_unavailable:{code_s}")
                    };
                    pause(&reason);
                }
            }
        }
    }
    Ok(())
}

fn record_block(
    state: &Path,
    run: &str,
    assignment: &str,
    prior: &str,
    reason: &str,
) -> Result<(), String> {
    let db = crate::teams::db::open_write(state.join(crate::stores::TEAMS)).map_err(|e| e.to_string())?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs_f64();
    let body = json!({"priorAttemptId":prior,"reason":reason}).to_string();
    db.execute("INSERT INTO events(id,run_id,kind,actor,assignment_id,body,created) SELECT ?,?,'resume_blocked','relay',?,?,? WHERE EXISTS(SELECT 1 FROM runs WHERE id=? AND closed=0) AND NOT EXISTS(SELECT 1 FROM events WHERE run_id=? AND assignment_id=? AND kind='resume_blocked' AND json_extract(body,'$.priorAttemptId')=?)", params![uuid::Uuid::new_v4().to_string(),run,assignment,body,now,run,run,assignment,prior]).map_err(|e| e.to_string())?;
    Ok(())
}

// ---- Owner-controlled recovery (#879/E8) ----
// Lazy ledger table owned by this module; teams/schema.sql / teams/db.rs are
// untouched so parallel workstreams need no shared schema edits.
pub(crate) fn ensure_schema_tx(db: &rusqlite::Connection) -> Result<(), String> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS team_recovery_offers(\
         attempt_id TEXT PRIMARY KEY, run_id TEXT NOT NULL, assignment_id TEXT NOT NULL,\
         state TEXT NOT NULL, stop_status TEXT NOT NULL DEFAULT 'unknown', stop_evidence TEXT,\
         side_effect_status TEXT NOT NULL DEFAULT 'none', side_effect_kind TEXT,\
         retries_used INTEGER NOT NULL DEFAULT 0, successor_attempt_id TEXT,\
         chosen_participant TEXT, chosen_agent TEXT, chosen_provider TEXT, chosen_model TEXT,\
         session_id TEXT, authorization_generation INTEGER, outcome TEXT,\
         created REAL NOT NULL, updated REAL NOT NULL,\
         failure_reason TEXT, pause_reason TEXT, workspace TEXT,\
         proposed_participant TEXT, proposed_agent TEXT, proposed_harness TEXT, proposed_model TEXT,\
         notification_channel TEXT);\
         CREATE INDEX IF NOT EXISTS team_recovery_offers_run ON team_recovery_offers(run_id,assignment_id,created);\
         CREATE TABLE IF NOT EXISTS team_recovery_rules(\
           workspace TEXT NOT NULL, source_agent TEXT NOT NULL, failure_reason TEXT NOT NULL,\
           replacement_agent TEXT NOT NULL, replacement_participant TEXT,\
           created REAL NOT NULL, created_by TEXT NOT NULL,\
           PRIMARY KEY(workspace, source_agent, failure_reason));\
         CREATE TABLE IF NOT EXISTS team_recovery_notices(\
           attempt_id TEXT PRIMARY KEY, run_id TEXT NOT NULL, channel TEXT NOT NULL, notified_at REAL NOT NULL);\
         CREATE TABLE IF NOT EXISTS team_execution_processes(\
           attempt_id TEXT PRIMARY KEY, run_id TEXT NOT NULL, assignment_id TEXT NOT NULL,\
           pid INTEGER NOT NULL, pgid INTEGER NOT NULL, started_at REAL NOT NULL);",
    )
    .map_err(|e| e.to_string())?;
    // Additive migration for pre-#895 databases.
    let mut existing: Vec<String> = Vec::new();
    {
        let mut stmt = db.prepare("PRAGMA table_info(team_recovery_offers)").map_err(|e| e.to_string())?;
        let names = stmt.query_map([], |r| r.get::<_, String>(1)).map_err(|e| e.to_string())?;
        for n in names { existing.push(n.map_err(|e| e.to_string())?); }
    }
    for col in ["failure_reason", "pause_reason", "workspace", "proposed_participant", "proposed_agent", "proposed_harness", "proposed_model", "notification_channel"] {
        if !existing.iter().any(|c| c == col) {
            db.execute(&format!("ALTER TABLE team_recovery_offers ADD COLUMN {col} TEXT"), []).map_err(|e| e.to_string())?;
        }
    }
    backfill_offer_metadata(db)?;
    Ok(())
}
fn backfill_offer_metadata(db: &rusqlite::Connection) -> Result<(), String> {
    db.execute(
        "UPDATE team_recovery_offers SET failure_reason=(
            SELECT CASE
              WHEN a.status='cancelled' OR a.outcome='cancelled' THEN 'cancelled'
              WHEN a.status='failed' OR a.outcome='confirmed_failure' THEN 'confirmed_failure'
              ELSE 'lost_contact' END
            FROM attempts a WHERE a.id=team_recovery_offers.attempt_id)
         WHERE failure_reason IS NULL",
        [],
    ).map_err(|e| e.to_string())?;
    db.execute(
        "UPDATE team_recovery_offers SET workspace=(
            SELECT p.worktree FROM dispatch_provenance p
            JOIN attempts a ON a.id=team_recovery_offers.attempt_id
            WHERE p.run_id=a.run_id AND p.assignment_id=a.assignment_id AND p.assignment_revision=a.assignment_revision
              AND p.worktree IS NOT NULL AND p.worktree != '')
         WHERE workspace IS NULL",
        [],
    ).map_err(|e| e.to_string())?;
    db.execute(
        "UPDATE team_recovery_offers SET
           proposed_participant=COALESCE(proposed_participant, (
             SELECT COALESCE(a.worker, s.participant_id) FROM attempts a
             JOIN assignments s ON s.id=a.assignment_id WHERE a.id=team_recovery_offers.attempt_id)),
           proposed_agent=COALESCE(proposed_agent, (
             SELECT p.agent_id FROM attempts a
             JOIN assignments s ON s.id=a.assignment_id
             JOIN participants p ON p.run_id=a.run_id AND p.id=COALESCE(a.worker, s.participant_id)
             WHERE a.id=team_recovery_offers.attempt_id)),
           proposed_harness=COALESCE(proposed_harness, (
             SELECT p.harness FROM attempts a
             JOIN assignments s ON s.id=a.assignment_id
             JOIN participants p ON p.run_id=a.run_id AND p.id=COALESCE(a.worker, s.participant_id)
             WHERE a.id=team_recovery_offers.attempt_id)),
           proposed_model=COALESCE(proposed_model, (
             SELECT p.model FROM attempts a
             JOIN assignments s ON s.id=a.assignment_id
             JOIN participants p ON p.run_id=a.run_id AND p.id=COALESCE(a.worker, s.participant_id)
             WHERE a.id=team_recovery_offers.attempt_id))
         WHERE proposed_participant IS NULL OR proposed_agent IS NULL OR proposed_harness IS NULL OR proposed_model IS NULL",
        [],
    ).map_err(|e| e.to_string())?;
    Ok(())
}
fn now_sys() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}
const OFFER_COLS: &str = "attempt_id,run_id,assignment_id,state,stop_status,stop_evidence,side_effect_status,side_effect_kind,retries_used,successor_attempt_id,chosen_participant,chosen_agent,chosen_provider,chosen_model,session_id,authorization_generation,outcome,created,updated,failure_reason,pause_reason,workspace,proposed_participant,proposed_agent,proposed_harness,proposed_model,notification_channel";
fn offer_json(row: &rusqlite::Row) -> rusqlite::Result<Value> {
    Ok(json!({
        "attemptId": row.get::<_, String>(0)?, "runId": row.get::<_, String>(1)?,
        "assignmentId": row.get::<_, String>(2)?, "state": row.get::<_, String>(3)?,
        "stopStatus": row.get::<_, String>(4)?, "stopEvidence": row.get::<_, Option<String>>(5)?,
        "sideEffectStatus": row.get::<_, String>(6)?, "sideEffectKind": row.get::<_, Option<String>>(7)?,
        "retriesUsed": row.get::<_, i64>(8)?, "successorAttemptId": row.get::<_, Option<String>>(9)?,
        "chosenParticipantId": row.get::<_, Option<String>>(10)?, "chosenAgentId": row.get::<_, Option<String>>(11)?,
        "chosenProvider": row.get::<_, Option<String>>(12)?, "chosenModel": row.get::<_, Option<String>>(13)?,
        "sessionId": row.get::<_, Option<String>>(14)?, "authorizationGeneration": row.get::<_, Option<i64>>(15)?,
        "outcome": row.get::<_, Option<String>>(16)?, "created": row.get::<_, f64>(17)?, "updated": row.get::<_, f64>(18)?,
        "failureReason": row.get::<_, Option<String>>(19)?, "pauseReason": row.get::<_, Option<String>>(20)?,
        "workspace": row.get::<_, Option<String>>(21)?,
        "proposal": json!({"participantId": row.get::<_, Option<String>>(22)?, "agentId": row.get::<_, Option<String>>(23)?, "harness": row.get::<_, Option<String>>(24)?, "model": row.get::<_, Option<String>>(25)?}),
        "notificationChannel": row.get::<_, Option<String>>(26)?,
    }))
}
fn fetch_offer(db: &rusqlite::Connection, attempt: &str) -> Option<Value> {
    db.query_row(&format!("SELECT {OFFER_COLS} FROM team_recovery_offers WHERE attempt_id=?"), [attempt], offer_json).ok()
}
fn fetch_latest_offer(db: &rusqlite::Connection, run: &str, assignment: &str) -> Option<Value> {
    db.query_row(&format!("SELECT {OFFER_COLS} FROM team_recovery_offers WHERE run_id=? AND assignment_id=? ORDER BY created DESC, attempt_id DESC LIMIT 1"), params![run, assignment], offer_json).ok()
}
fn failure_reason_for(status: &str, outcome: &str) -> String {
    if status == "cancelled" || outcome == "cancelled" {
        "cancelled".to_string()
    } else if status == "failed" || outcome == "confirmed_failure" {
        "confirmed_failure".to_string()
    } else {
        "lost_contact".to_string()
    }
}
struct OfferMeta {
    failure_reason: String,
    workspace: Option<String>,
    proposal_participant: Option<String>,
    proposal_agent: Option<String>,
    proposal_harness: Option<String>,
    proposal_model: Option<String>,
}
fn participant_by_id(view: &Value, id: Option<&str>) -> Option<Value> {
    let id = id?;
    view["participants"].as_array()?.iter().find(|p| p["id"] == id).cloned()
}
fn proposal_json(meta: &OfferMeta) -> Value {
    json!({"participantId": meta.proposal_participant, "agentId": meta.proposal_agent, "harness": meta.proposal_harness, "model": meta.proposal_model})
}
fn compute_meta(view: &Value, assignment: &str, prior: &Value, status: &str, outcome: &str, retries: i64) -> OfferMeta {
    let assignment_obj = view["assignments"].as_array().and_then(|xs| xs.iter().find(|a| a["id"] == assignment));
    let prior_pid = prior["worker"].as_str().or_else(|| assignment_obj.and_then(|a| a["participant_id"].as_str()));
    let prior_participant = participant_by_id(view, prior_pid);
    let revision = prior["assignment_revision"].as_i64().or_else(|| assignment_obj.and_then(|a| a["revision"].as_i64()));
    let workspace = view["provenance"].as_array()
        .and_then(|xs| xs.iter().find(|v| v["assignment_id"] == assignment && revision.is_some_and(|r| v["assignment_revision"] == r)))
        .and_then(|v| v["worktree"].as_str()).filter(|s| !s.is_empty()).map(str::to_string);
    // Default proposal: the prior worker (or assignment participant). Under
    // fallback policy, the next ordered candidate when it still resolves.
    let mut proposal_participant = prior_participant.clone();
    let policy = crate::preferences::recovery_policy(None, None, None).unwrap_or_else(|_| crate::preferences::default_recovery());
    if policy["mode"].as_str() == Some("fallback") {
        if let Some(candidate) = policy["fallbackAgents"].as_array().and_then(|xs| xs.get(retries.max(0) as usize)).and_then(Value::as_str) {
            if let Some(p) = resolve_participant(view, Some(candidate), Some(candidate)) {
                proposal_participant = Some(p.clone());
            }
        }
    }
    OfferMeta {
        failure_reason: failure_reason_for(status, outcome),
        workspace,
        proposal_participant: proposal_participant.as_ref().and_then(|p| p["id"].as_str()).map(str::to_string),
        proposal_agent: proposal_participant.as_ref().and_then(|p| p["agentId"].as_str()).filter(|s| !s.is_empty()).map(str::to_string),
        proposal_harness: proposal_participant.as_ref().and_then(|p| p["harness"].as_str()).map(str::to_string),
        proposal_model: proposal_participant.as_ref().and_then(|p| p["model"].as_str()).map(str::to_string),
    }
}
fn lead_recipient(db: &rusqlite::Connection, view: &Value, run: &str) -> Option<String> {
    let lead_id = view["lead"].as_str().map(str::to_string).or_else(|| {
        db.query_row("SELECT lead FROM runs WHERE id=?", [run], |r| r.get::<_, String>(0)).ok()
    })?;
    let participant = participant_by_id(view, Some(&lead_id))?;
    if participant["agentId"].as_str().filter(|s| !s.is_empty()).is_none() { return None; }
    let has_e9: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='e9_lead_state')", [], |r| r.get(0)).unwrap_or(false);
    if has_e9 {
        let status: Option<String> = db.query_row("SELECT status FROM e9_lead_state WHERE run_id=?", [run], |r| r.get(0)).ok();
        if let Some(s) = status { if s != "active" { return None; } }
    }
    Some(lead_id)
}
fn notify_once(db: &rusqlite::Connection, run: &str, assignment: &str, attempt: &str, status: &str, outcome: &str, meta: &OfferMeta, channel: &str, recipient: &str, now: f64) -> Result<bool, String> {
    let already: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM team_recovery_notices WHERE attempt_id=?)", [attempt], |r| r.get(0)).map_err(|e| e.to_string())?;
    if already { return Ok(false); }
    let kind = if channel == "lead" { "recovery_offer" } else { "owner_notice" };
    let body = json!({
        "runId": run, "kind": kind, "assignmentId": assignment, "attemptId": attempt,
        "failure": {"reason": meta.failure_reason, "outcome": outcome, "status": status},
        "proposal": proposal_json(meta), "workspace": meta.workspace,
        "options": ["continue_once", "remember_fallback", "pause"], "nextAction": "ask_owner",
    }).to_string();
    let event_id = uuid::Uuid::new_v4().to_string();
    db.execute("INSERT INTO events(id,run_id,kind,actor,recipient,assignment_id,body,created) VALUES(?,?,?,'relay',?,?,?,?)", params![event_id, run, kind, recipient, assignment, body, now]).map_err(|e| e.to_string())?;
    db.execute("INSERT OR IGNORE INTO deliveries(event_id,recipient) VALUES(?,?)", params![event_id, recipient]).map_err(|e| e.to_string())?;
    db.execute("INSERT OR IGNORE INTO team_recovery_notices(attempt_id,run_id,channel,notified_at) VALUES(?,?,?,?)", params![attempt, run, channel, now]).map_err(|e| e.to_string())?;
    Ok(true)
}
fn insert_offer_and_notify(db: &rusqlite::Connection, view: &Value, run: &str, assignment: &str, prior: &str, state_name: &str, side: &str, side_kind: Option<&str>, retries: i64, outcome: &str, status: &str, now: f64) -> Result<bool, String> {
    if status == "completed" || outcome == "succeeded" { return Ok(false); }
    let prior_obj = view["attempts"].as_array().and_then(|xs| xs.iter().find(|a| a["id"] == prior)).cloned().unwrap_or_else(|| json!({}));
    let meta = compute_meta(view, assignment, &prior_obj, status, outcome, retries);
    let inserted = db.execute("INSERT OR IGNORE INTO team_recovery_offers(attempt_id,run_id,assignment_id,state,stop_status,side_effect_status,side_effect_kind,retries_used,outcome,failure_reason,workspace,proposed_participant,proposed_agent,proposed_harness,proposed_model,created,updated) VALUES(?,?,?,?,'unknown',?,?,?,?,?,?,?,?,?,?,?,?)",
        params![prior, run, assignment, state_name, side, side_kind, retries, outcome, meta.failure_reason, meta.workspace, meta.proposal_participant, meta.proposal_agent, meta.proposal_harness, meta.proposal_model, now, now]).map_err(|e| e.to_string())?;
    backfill_offer_metadata(db)?;
    let noticed: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM team_recovery_notices WHERE attempt_id=?)", [prior], |r| r.get(0)).unwrap_or(false);
    if !noticed {
        let (channel, recipient) = match lead_recipient(db, view, run) {
            Some(id) => ("lead", id),
            None => ("owner", "owner".to_string()),
        };
        notify_once(db, run, assignment, prior, status, outcome, &meta, channel, &recipient, now)?;
        db.execute("UPDATE team_recovery_offers SET notification_channel=? WHERE attempt_id=? AND notification_channel IS NULL", params![channel, prior]).map_err(|e| e.to_string())?;
    }
    Ok(inserted > 0)
}
/// Process-group evidence is owned by `teams::execution`; this module only
/// consumes it and never kills anything.
enum StopCheck { Alive(i32), Missing, Unverified }
fn check_process_stop(db: &rusqlite::Connection, attempt: &str) -> StopCheck {
    let has: bool = match db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='team_execution_processes')", [], |r| r.get(0)) {
        Ok(has) => has,
        Err(_) => return StopCheck::Unverified,
    };
    if !has { return StopCheck::Missing; }
    let row = db.query_row("SELECT pgid FROM team_execution_processes WHERE attempt_id=?", [attempt], |r| r.get::<_, i64>(0));
    match row {
        Err(rusqlite::Error::QueryReturnedNoRows) => StopCheck::Missing,
        Ok(raw) => match i32::try_from(raw) {
            Ok(pgid) if pgid > 1 && crate::teams::execution::process_group_alive(pgid) => StopCheck::Alive(pgid),
            _ => StopCheck::Unverified,
        },
        Err(_) => StopCheck::Unverified,
    }
}
fn never_started_db(db: &rusqlite::Connection, attempt: &str) -> bool {
    db.query_row(
        "SELECT status, task_id FROM attempts WHERE id=?",
        [attempt],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
    ).ok().is_some_and(|(status, task)| task.is_none() && status == "failed")
}
fn editing_stop_error(db: &rusqlite::Connection, attempt: &str) -> Option<(u16, Value)> {
    match check_process_stop(db, attempt) {
        StopCheck::Alive(pgid) => Some((409, json!({"error":"recovery_writer_alive","message":"A process from the prior writer's local process group is still alive; stop is not proven.","pgid":pgid}))),
        StopCheck::Missing if never_started_db(db, attempt) => None,
        StopCheck::Missing | StopCheck::Unverified => Some((409, json!({"error":"recovery_stop_unverified","message":"The prior writer's stop is unverified; a missing process group does not rule out detached descendants."}))),
    }
}
// Legacy attempts without a process record retain their checkpoint flow. Once
// a record exists, an absent group cannot establish that all writers stopped.
fn recorded_editing_stop_error(db: &rusqlite::Connection, attempt: &str) -> Option<(u16, Value)> {
    let purpose: Option<String> = db.query_row("SELECT purpose FROM attempts WHERE id=?", [attempt], |r| r.get(0)).ok();
    if purpose.is_some_and(|p| ["prototype", "implementation"].contains(&p.as_str())) && !matches!(check_process_stop(db, attempt), StopCheck::Missing) {
        return editing_stop_error(db, attempt);
    }
    None
}
/// A process group cannot account for descendants that detached from it.
/// Only an attempt known never to have started can currently be verified.
pub fn verify_editing_stop(state: &Path, _run: &str, _assignment: &str, prior: &str, now: f64) -> Result<String, (u16, Value)> {
    let path = state.join(crate::stores::TEAMS);
    let evidence = crate::teams::execution::stop_evidence(state, prior, now);
    match (evidence["status"].as_str(), evidence["evidence"].as_str()) {
        (_, Some("writer_alive")) => Err((409, json!({"error":"recovery_writer_alive","message":"A process from the prior writer's local process group is still alive; stop is not proven.","pgid":evidence["pgid"]}))),
        (_, Some("no_process_evidence")) if crate::teams::db::open_read(&path).ok().is_some_and(|db| matches!(check_process_stop(&db, prior), StopCheck::Missing) && never_started_db(&db, prior)) => {
            let label = "never_started".to_string();
            if let Ok(w) = crate::teams::db::open_write(&path) {
                let _ = ensure_schema_tx(&w);
                let _ = w.execute("UPDATE team_recovery_offers SET stop_status='confirmed_stopped',stop_evidence=?,updated=? WHERE attempt_id=?", params![label, now, prior]);
            }
            Ok(label)
        }
        _ => Err((409, json!({"error":"recovery_stop_unverified","message":"The prior writer's stop is unverified; a missing process group does not rule out detached descendants."}))),
    }
}
/// Hook called by `teams::dispatch::persist_with_generation` after a terminal
/// commit lands. Records the recovery offer and notifies exactly once.
pub fn on_attempt_settled(state: &Path, run: &str, assignment: &str, attempt: &str, status: &str, now: f64) {
    if !["failed", "cancelled", "timed_out", "submission_unknown", "interrupted"].contains(&status) { return; }
    if let Err(error) = record_offer(state, run, assignment, attempt, now) {
        log!("failed to record recovery offer for team attempt {attempt}: {error}");
    }
}
/// Record (idempotently) a needs-owner offer for a prior attempt. A
/// succeeded attempt gets no offer; a cancelled attempt's offer stays
/// cancelled so recovery state can never revive it.
pub fn record_offer(state: &Path, run: &str, assignment: &str, prior: &str, now: f64) -> Result<Option<Value>, String> {
    let path = state.join(crate::stores::TEAMS);
    if !path.exists() { return Ok(None); }
    let mut db = crate::teams::db::open_write(&path).map_err(|e| e.to_string())?;
    ensure_schema_tx(&db)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    let view = crate::teams::snapshot(&tx, run, true).map_err(|e| e.to_string())?.ok_or_else(|| "run not found".to_string())?;
    let Some(attempt) = view["attempts"].as_array().and_then(|xs| xs.iter().find(|a| a["id"] == prior && a["assignment_id"] == assignment)) else { return Ok(None); };
    if attempt["outcome"] == "succeeded" || attempt["status"] == "completed" { return Ok(None); }
    let generation = attempt["authorization_generation"].as_i64().unwrap_or(1);
    let outcome = attempt["outcome"].as_str().unwrap_or("uncertain").to_string();
    let state_name = if attempt["status"] == "cancelled" { "cancelled" } else { "needs_owner" };
    let status_str = attempt["status"].as_str().unwrap_or("").to_string();
    let (side, kind) = if attempt["status"] == "submission_unknown" { ("ambiguous", Some("submission_unknown")) } else { ("none", None) };
    insert_offer_and_notify(&tx, &view, run, assignment, prior, state_name, side, kind, (generation - 1).max(0), &outcome, &status_str, now)?;
    if state_name == "cancelled" {
        tx.execute("UPDATE team_recovery_offers SET state='cancelled',updated=? WHERE attempt_id=? AND state!='successor_created'", params![now, prior]).map_err(|e| e.to_string())?;
    }
    let offer = fetch_offer(&tx, prior);
    tx.commit().map_err(|e| e.to_string())?;
    Ok(offer)
}
pub fn mark_side_effect(state: &Path, run: &str, assignment: &str, prior: &str, kind: &str, now: f64) -> Result<Option<Value>, String> {
    record_offer(state, run, assignment, prior, now)?;
    let db = crate::teams::db::open_write(state.join(crate::stores::TEAMS)).map_err(|e| e.to_string())?;
    ensure_schema_tx(&db)?;
    db.execute("UPDATE team_recovery_offers SET side_effect_status='ambiguous',side_effect_kind=?,updated=? WHERE attempt_id=? AND side_effect_status='none'", params![kind, now, prior]).map_err(|e| e.to_string())?;
    Ok(fetch_offer(&db, prior))
}
pub fn apply_stop_status(state: &Path, run: &str, assignment: &str, prior: &str, stop: &str, evidence: Option<&str>, now: f64) -> Result<Option<Value>, String> {
    if !["confirmed_stopped", "isolated"].contains(&stop) { return Err("invalid_stop_status".into()); }
    record_offer(state, run, assignment, prior, now)?;
    let db = crate::teams::db::open_write(state.join(crate::stores::TEAMS)).map_err(|e| e.to_string())?;
    ensure_schema_tx(&db)?;
    db.execute("UPDATE team_recovery_offers SET stop_status=?,stop_evidence=?,updated=? WHERE attempt_id=?", params![stop, evidence, now, prior]).map_err(|e| e.to_string())?;
    Ok(fetch_offer(&db, prior))
}
pub fn note_successor(state: &Path, run: &str, assignment: &str, prior: &str, successor: &str, now: f64) -> Result<Option<Value>, String> {
    let _ = record_offer(state, run, assignment, prior, now);
    let db = crate::teams::db::open_write(state.join(crate::stores::TEAMS)).map_err(|e| e.to_string())?;
    ensure_schema_tx(&db)?;
    let generation: Option<i64> = db.query_row("SELECT authorization_generation FROM attempts WHERE id=?", [successor], |r| r.get(0)).ok();
    db.execute("UPDATE team_recovery_offers SET state='successor_created',successor_attempt_id=?,authorization_generation=?,retries_used=retries_used+1,updated=? WHERE attempt_id=? AND state NOT IN ('cancelled','successor_created')", params![successor, generation, now, prior]).map_err(|e| e.to_string())?;
    Ok(fetch_offer(&db, prior))
}
/// Eligibility snapshot reused by `auto_resume`, `teams::resume` and E9 (#882).
pub fn eligibility(state: &Path, run: &str, assignment: &str) -> Value {
    let policy = crate::preferences::recovery_policy(None, None, None).unwrap_or_else(|_| crate::preferences::default_recovery());
    let max = policy["maxRetries"].as_i64().unwrap_or(1);
    let path = state.join(crate::stores::TEAMS);
    let db = match crate::teams::db::open_read(&path) { Ok(db) => db, Err(_) => return json!({"exists":false,"runId":run,"assignmentId":assignment,"cancelled":false,"stopStatus":"unknown","sideEffectStatus":"none","retriesUsed":0,"maxRetries":max,"retriesExhausted":false,"policy":policy}) };
    let has_table: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='team_recovery_offers')", [], |r| r.get(0)).unwrap_or(false);
    if !has_table { return json!({"exists":false,"runId":run,"assignmentId":assignment,"cancelled":false,"stopStatus":"unknown","sideEffectStatus":"none","retriesUsed":0,"maxRetries":max,"retriesExhausted":false,"policy":policy}); }
    match fetch_latest_offer(&db, run, assignment) {
        Some(o) => {
            let used = o["retriesUsed"].as_i64().unwrap_or(0);
            json!({"exists":true,"offer":o,"runId":run,"assignmentId":assignment,"cancelled":o["state"]=="cancelled","stopStatus":o["stopStatus"],"sideEffectStatus":o["sideEffectStatus"],"retriesUsed":used,"maxRetries":max,"retriesExhausted":used>=max,"state":o["state"],"policy":policy})
        }
        None => json!({"exists":false,"runId":run,"assignmentId":assignment,"cancelled":false,"stopStatus":"unknown","sideEffectStatus":"none","retriesUsed":0,"maxRetries":max,"retriesExhausted":false,"policy":policy}),
    }
}
/// Gate for the legacy resume route. Returns Some(error) to refuse.
/// Automatic calls (expected prior given) additionally require a
/// confirmed stop; owner calls still require no cancellation, no
/// ambiguous side effect and retry budget when an offer exists.
pub fn resume_gate(state: &Path, run: &str, assignment: &str, prior: &str, automatic: bool) -> Option<(u16, Value)> {
    let path = state.join(crate::stores::TEAMS);
    if let Ok(db) = crate::teams::db::open_read(&path) {
        let has_offer = fetch_offer(&db, prior).is_some();
        if !has_offer { if let Some(e) = recorded_editing_stop_error(&db, prior) { return Some(e); } }
    } else {
        return Some((409, json!({"error":"recovery_stop_unverified","message":"Cannot verify the prior writer's stop."})));
    }
    let elig = eligibility(state, run, assignment);
    if elig["exists"] != true { return None; }
    let offer = elig["offer"].clone();
    if offer["attemptId"] != prior { return None; }
    let refuse = |code: &str, msg: &str| Some((409, json!({"error":code,"message":msg})));
    if elig["cancelled"] == true { return refuse("recovery_cancelled", "Recovery was cancelled by the owner; no successor may be created"); }
    if offer["state"] == "declined" { return refuse("recovery_declined", "Owner declined recovery for this attempt"); }
    if elig["sideEffectStatus"] == "ambiguous" { return refuse("recovery_reconciliation_required", "Attempt may have performed an ambiguous side effect; reconcile before retry"); }
    if elig["sideEffectStatus"] == "reconciled_completed" || offer["state"] == "reconciled_completed" { return refuse("recovery_side_effect_completed", "Side effect already completed; a successor would duplicate it"); }
    if elig["retriesExhausted"] == true { return refuse("recovery_exhausted", "Recovery retry bound exhausted"); }
    // A process group does not contain detached descendants; owner assertion
    // and a confirmed_failure outcome cannot prove that the writer stopped.
    let editing = {
        let purpose: Option<String> = crate::teams::db::open_read(state.join(crate::stores::TEAMS)).ok()
            .and_then(|db| db.query_row("SELECT purpose FROM attempts WHERE id=?", [prior], |r| r.get(0)).ok());
        purpose.is_some_and(|p| ["prototype", "implementation"].contains(&p.as_str()))
    };
    if editing {
        let path = state.join(crate::stores::TEAMS);
        if let Ok(db) = crate::teams::db::open_read(&path) {
            if let Some(e) = editing_stop_error(&db, prior) { return Some(e); }
        }
        return None;
    }
    let stop_ok = ["confirmed_stopped", "isolated"].contains(&offer["stopStatus"].as_str().unwrap_or(""));
    let confirmed_failure = offer["outcome"] == "confirmed_failure";
    if automatic && !stop_ok && !confirmed_failure { return refuse("recovery_stop_unconfirmed", "Confirm the prior attempt stopped or isolate it before a writable successor"); }
    if !automatic && !stop_ok && !confirmed_failure {
        // Owner-initiated legacy resume is itself an owner decision, but a
        // recovery offer already engaged the safety gate: stop must be proven.
        return refuse("recovery_stop_unconfirmed", "Confirm the prior attempt stopped or isolate it before a writable successor");
    }
    None
}
pub fn resume_gate_transaction(db: &rusqlite::Connection, prior: &str) -> Option<(u16, Value)> {
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='team_recovery_offers')", [], |r| r.get(0)).unwrap_or(false);
    if !exists { return recorded_editing_stop_error(db, prior); }
    let Some(offer) = fetch_offer(db, prior) else { return recorded_editing_stop_error(db, prior); };
    let refuse = |code: &str, msg: &str| Some((409, json!({"error":code,"message":msg})));
    match offer["state"].as_str().unwrap_or("") {
        "cancelled" => return refuse("recovery_cancelled", "Recovery was cancelled by the owner"),
        "declined" => return refuse("recovery_declined", "Owner declined recovery"),
        "reconciled_completed" => return refuse("recovery_side_effect_completed", "Side effect already completed"),
        _ => {}
    }
    if offer["sideEffectStatus"] == "ambiguous" { return refuse("recovery_reconciliation_required", "Reconcile the side effect before retry"); }
    if offer["sideEffectStatus"] == "reconciled_completed" { return refuse("recovery_side_effect_completed", "Side effect already completed"); }
    let policy = crate::preferences::recovery_policy(None, None, None).unwrap_or_else(|_| crate::preferences::default_recovery());
    if offer["retriesUsed"].as_i64().unwrap_or(0) >= policy["maxRetries"].as_i64().unwrap_or(1) { return refuse("recovery_exhausted", "Recovery retry bound exhausted"); }
    let purpose: Option<String> = db.query_row("SELECT purpose FROM attempts WHERE id=?", [prior], |r| r.get(0)).ok();
    if purpose.is_some_and(|p| ["prototype", "implementation"].contains(&p.as_str())) {
        if let Some(e) = editing_stop_error(db, prior) { return Some(e); }
        return None;
    }
    if !["confirmed_stopped", "isolated"].contains(&offer["stopStatus"].as_str().unwrap_or("")) && offer["outcome"] != "confirmed_failure" { return refuse("recovery_stop_unconfirmed", "Confirm the prior attempt stopped or isolate it"); }
    None
}
fn err409(code: &str, msg: &str) -> (u16, Value) { (409, json!({"error":code,"message":msg})) }
fn resolve_participant<'a>(view: &'a Value, participant_id: Option<&str>, agent_id: Option<&str>) -> Option<&'a Value> {
    let parts = view["participants"].as_array()?;
    if let Some(pid) = participant_id { if let Some(p) = parts.iter().find(|p| p["id"] == pid) { return Some(p); } }
    if let Some(aid) = agent_id { return parts.iter().find(|p| p["agentId"] == aid); }
    None
}
fn workspace_allowed(entry: &Value, worktree: Option<&str>, source_repo: Option<&str>) -> bool {
    // Managed worktrees live under relay state, not allowedRoots. Dispatch already
    // authorized the source checkout, so recovery revalidates that source.
    let target = source_repo.filter(|s| !s.is_empty()).or(worktree);
    let Some(path) = target else { return true };
    let w = Path::new(path);
    if !w.is_absolute() { return false; }
    let roots: Vec<String> = entry["allowedRoots"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    let check = |root: &str| -> bool {
        let (Ok(r), Ok(x)) = (std::fs::canonicalize(root), std::fs::canonicalize(w)) else { return Path::new(root).is_absolute() && w.starts_with(root) };
        x.starts_with(r)
    };
    if !roots.is_empty() { return roots.iter().any(|r| check(r)); }
    if let Some(cwd) = entry["cwd"].as_str() { return check(cwd); }
    true
}
fn provenance_paths<'a>(view: &'a Value, assignment: &str, revision: Option<i64>) -> (Option<&'a str>, Option<&'a str>) {
    let prov = view["provenance"].as_array().and_then(|xs| xs.iter().find(|v| v["assignment_id"] == assignment && revision.is_some_and(|r| v["assignment_revision"] == r)));
    (prov.and_then(|v| v["worktree"].as_str()), prov.and_then(|v| v["source_repo"].as_str()))
}
fn validate_target(view: &Value, registry: &[Value], participant: &Value, purpose: &str, expected_provider: Option<&str>, expected_model: Option<&str>, provenance_worktree: Option<&str>, provenance_source: Option<&str>) -> Result<(Value, Option<Value>, String, Option<String>, Option<String>), (u16, Value)> {
    let pid = participant["id"].as_str().unwrap_or("");
    let agent_id = participant["agentId"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| err409("agent_not_configured", "Target participant has no configured agent"))?;
    let entry = registry.iter().find(|v| v["id"] == agent_id || v["agentId"] == agent_id).ok_or_else(|| err409("agent_not_configured", "Target agent is not in the registry"))?.clone();
    if let Some(message) = crate::tasks::engine::team_token_refusal(&entry) { return Err(err409("team_owner_token_exposed", &message)); }
    let role = crate::teams::create::role_for(&entry, participant["role"].as_str().unwrap_or(""), true).map_err(|(code, message)| err409(code, &message))?;
    let communication = entry["communication"].as_str().unwrap_or(if entry["type"] == "http" || (entry["type"].is_null() && entry["command"].is_null()) { "none" } else { "poll" }).to_string();
    if !["push", "poll", "none"].contains(&communication.as_str()) { return Err((400, json!({"error":"invalid_communication"}))); }
    if communication == "none" && ["prototype", "implementation"].contains(&purpose) { return Err(err409("communication_none", "Participant cannot take editing work with communication none")); }
    if ["research", "review"].contains(&purpose) {
        let kind = entry["type"].as_str().unwrap_or("command");
        let profile = entry["readOnly"].as_object().cloned();
        let valid = profile.as_ref().is_some_and(|p| p.keys().all(|k| matches!(k.as_str(), "args" | "sandbox" | "inputSeparator")) && p.get("args").is_none_or(|v| v.as_array().is_some_and(|a| a.iter().all(Value::is_string))) && p.get("sandbox").is_none_or(Value::is_boolean) && p.get("inputSeparator").is_none_or(|v| kind == "command" && v.as_str().is_some_and(|s| !s.is_empty())) && (p.get("args").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) || p.get("sandbox") == Some(&json!(true))));
        if !matches!(kind, "command" | "stdio") || !valid { return Err((400, json!({"error":"read_only_unsupported","message":"Research and review require a valid readOnly profile"}))); }
        if let Some(m) = crate::tasks::engine::read_only_refusal(&entry) { return Err((400, json!({"error":"read_only_unsupported","message":m}))); }
        if let Some(m) = crate::tasks::engine::cwd_required(&entry, None) { return Err((400, json!({"error":"cwd_required","message":m}))); }
    }
    if !workspace_allowed(&entry, provenance_worktree, provenance_source) { return Err(err409("workspace_not_allowed", "Successor workspace is outside the target agent's allowed roots")); }
    let provider = entry["provider"].as_str().or_else(|| entry["providerId"].as_str()).map(str::to_string);
    let model = participant["model"].as_str().or_else(|| entry["model"].as_str()).map(str::to_string);
    if let Some(ep) = expected_provider { if provider.as_deref() != Some(ep) { return Err(err409("provider_mismatch", "Requested provider is not the target participant's declared provider")); } }
    if let Some(em) = expected_model { if model.as_deref() != Some(em) { return Err(err409("model_mismatch", "Requested model is not the target participant's declared model")); } }
    let _ = (pid, view);
    let role_owned = role.cloned();
    Ok((entry, role_owned, communication, provider, model))
}
fn check_session(state: &Path, body: &Value, agent_id: &str, entry: &Value) -> Option<(u16, Value)> {
    let Some(sid_raw) = body.get("sessionId") else { return None };
    let Some(sid) = sid_raw.as_str().filter(|s| !s.is_empty()) else { return Some(err409("session_unavailable", "sessionId must be a nonempty string when continuation is requested")); };
    if !crate::sessions::exists(sid) { return Some(err409("session_unavailable", "Requested session does not exist")); }
    if entry["type"] == "stdio" && !crate::sessions::capability::stdio_supported(entry) { return Some(err409("session_unavailable", "Target agent does not support session continuation")); }
    match crate::sessions::capability::binding(state, sid, agent_id) {
        Ok(Some(b)) if b["revoked"] != true => None,
        Ok(Some(_)) => Some(err409("session_unavailable", "Session binding was revoked")),
        Ok(None) => Some(err409("session_unavailable", "No session binding or consent for the target agent")),
        Err(_) => Some(err409("session_unavailable", "Session binding unavailable")),
    }
}
fn latest_checkpoint_ref(db: &rusqlite::Connection, run: &str, assignment: &str) -> Option<(i64, String)> {
    let has: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='structured_checkpoints')", [], |r| r.get(0)).unwrap_or(false);
    if !has { return None; }
    db.query_row("SELECT seq,digest FROM structured_checkpoints WHERE run_id=? AND assignment_id=? ORDER BY seq DESC LIMIT 1", params![run, assignment], |r| Ok((r.get(0)?, r.get(1)?))).ok()
}
fn create_successor(state: &Path, run: &str, assignment: &str, prior_attempt: &str, participant_id: &str, request: &str, registry: &[Value], expected_provider: Option<&str>, expected_model: Option<&str>, session_id: Option<&str>, max_retries: i64, now: f64) -> Result<(Value, bool), (u16, Value)> {
    let path = state.join(crate::stores::TEAMS);
    let mut db = crate::teams::db::open_write(&path).map_err(|e| (500, json!({"error":"internal_error","message":e.to_string()})))?;
    ensure_schema_tx(&db).map_err(|e| (500, json!({"error":"internal_error","message":e})))?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| (500, json!({"error":"internal_error","message":e.to_string()})))?;
    let view = crate::teams::snapshot(&tx, run, true).map_err(|e| (500, json!({"error":"internal_error","message":e})))?.ok_or_else(|| (404, json!({"error":"run_not_found"})))?;
    let attempts = view["attempts"].as_array().ok_or_else(|| (500, json!({"error":"internal_error"})))?;
    if let Some(succ) = attempts.iter().find(|v| v["replaces_attempt_id"] == prior_attempt) { return Ok((succ.clone(), false)); }
    let prior = attempts.iter().find(|v| v["id"] == prior_attempt && v["assignment_id"] == assignment).ok_or_else(|| (404, json!({"error":"attempt_not_found"})))?.clone();
    let offer = fetch_offer(&tx, prior_attempt).ok_or_else(|| err409("recovery_offer_not_found", "Recovery offer no longer exists"))?;
    match offer["state"].as_str().unwrap_or("") {
        "cancelled" => return Err(err409("recovery_cancelled", "Recovery was cancelled by the owner")),
        "declined" => return Err(err409("recovery_declined", "Owner declined recovery for this attempt")),
        "reconciled_completed" => return Err(err409("recovery_side_effect_completed", "Side effect already completed")),
        _ => {}
    }
    if offer["sideEffectStatus"] == "ambiguous" { return Err(err409("recovery_reconciliation_required", "Ambiguous side effect must be reconciled before retry")); }
    if offer["sideEffectStatus"] == "reconciled_completed" { return Err(err409("recovery_side_effect_completed", "Side effect already completed")); }
    if offer["retriesUsed"].as_i64().unwrap_or(0) >= max_retries { return Err(err409("recovery_exhausted", "Recovery retry bound exhausted")); }
    let editing_purpose = ["prototype", "implementation"].contains(&prior["purpose"].as_str().unwrap_or(""));
    if editing_purpose {
        // A confirmed_failure outcome alone never proves the writer stopped.
        if let Some(e) = editing_stop_error(&tx, prior_attempt) { return Err(e); }
    } else if !["confirmed_stopped", "isolated"].contains(&offer["stopStatus"].as_str().unwrap_or("")) && prior["outcome"] != "confirmed_failure" { return Err(err409("recovery_stop_unconfirmed", "Confirm the prior attempt stopped or isolate it before a writable successor")); }
    if prior["outcome"] == "succeeded" || prior["status"] == "completed" { return Err(err409("attempt_already_succeeded", "A succeeded attempt cannot be superseded")); }
    if prior["status"] == "cancelled" { return Err(err409("recovery_cancelled", "Cancelled attempts cannot be recovered")); }
    if view["closed"] == true { return Err(err409("run_closed", "Closed team runs cannot create a successor attempt")); }
    let a = view["assignments"].as_array().and_then(|v| v.iter().find(|v| v["id"] == assignment)).ok_or_else(|| (404, json!({"error":"assignment_not_found"})))?.clone();
    let p = view["participants"].as_array().and_then(|v| v.iter().find(|p| p["id"] == participant_id)).ok_or_else(|| err409("handoff_target_not_authorized", "Target participant is not in this run"))?.clone();
    let revision = prior["assignment_revision"].as_i64().unwrap_or_else(|| a["revision"].as_i64().unwrap_or(1));
    let provenance = view["provenance"].as_array().and_then(|xs| xs.iter().find(|v| v["assignment_id"] == assignment && v["assignment_revision"] == revision)).cloned();
    if editing_purpose {
        // Same-workspace handoff: existing provenance and worktree only.
        // Never provision, reset, rewind, or create a new branch.
        let Some(prov) = provenance.as_ref() else { return Err(err409("worktree_required", "Editing recovery requires existing dispatch provenance for this assignment revision")); };
        let worktree = prov["worktree"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| err409("worktree_required", "Editing recovery requires the original worktree"))?;
        if !Path::new(worktree).is_dir() { return Err(err409("workspace_missing", "The original worktree for this assignment no longer exists")); }
    }
    let (entry, role, communication, provider, model) = validate_target(&view, registry, &p, prior["purpose"].as_str().unwrap_or(""), expected_provider, expected_model, provenance.as_ref().and_then(|v| v["worktree"].as_str()), provenance.as_ref().and_then(|v| v["source_repo"].as_str()))?;
    let agent_id = entry["id"].as_str().or_else(|| entry["agentId"].as_str()).unwrap_or("").to_string();
    let prompt = crate::teams::prompt::build(&view, &a, &p, &communication, role.as_ref()).map_err(|e| (500, json!({"error":"internal_error","message":e})))?;
    let prompt = if editing_purpose {
        let prov = provenance.as_ref().unwrap();
        let branch = prov["branch"].as_str().filter(|s| !s.is_empty()).unwrap_or("(unknown branch)");
        let worktree = prov["worktree"].as_str().unwrap_or("");
        let checkpoint = latest_checkpoint_ref(&tx, run, assignment);
        match checkpoint {
            Some((seq, digest)) => format!("{prompt}\n\nRecovery handoff: continue the same assignment in the existing workspace (branch {branch}, worktree {worktree}). Do not restart from the base commit; picked-up work is already in that worktree. Latest structured checkpoint: seq {seq}, digest {digest}."),
            None => format!("{prompt}\n\nRecovery handoff: continue the same assignment in the existing workspace (branch {branch}, worktree {worktree}). Do not restart from the base commit; picked-up work is already in that worktree. Latest structured checkpoint: none recorded."),
        }
    } else { prompt };
    let generation = prior["authorization_generation"].as_i64().unwrap_or(1) + 1;
    let id = uuid::Uuid::new_v4().to_string();
    tx.execute("UPDATE attempts SET superseded_at=?,updated=?,outcome=CASE WHEN outcome='pending' THEN 'uncertain' ELSE outcome END WHERE id=? AND run_id=? AND superseded_at IS NULL", params![now, now, prior_attempt, run]).map_err(|e| (500, json!({"error":"internal_error","message":e.to_string()})))?;
    tx.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,communication,degraded,role_unresolved,created,updated,worker,authorization_generation,outcome,replaces_attempt_id) VALUES(?,?,?,?,?,?,?,'preparing',?,?,?,?,?,?,?,'pending',?)", params![id, run, assignment, revision, request, prompt, prior["purpose"].as_str().unwrap_or(""), communication, communication == "none", role.is_none(), now, now, participant_id, generation, prior_attempt]).map_err(|e| (500, json!({"error":"internal_error","message":e.to_string()})))?;
    tx.execute(crate::teams::attempt::NATIVE_OWNERS, []).map_err(|e| (500, json!({"error":"internal_error","message":e.to_string()})))?;
    tx.execute("INSERT INTO native_attempt_owners(attempt_id) VALUES(?)", [&id]).map_err(|e| (500, json!({"error":"internal_error","message":e.to_string()})))?;
    let body = json!({"attemptId":id,"assignmentId":assignment,"requestId":request,"status":"preparing","taskId":null,"replacesAttemptId":prior_attempt,"authorizationGeneration":generation,"recovery":true,"participantId":participant_id,"agentId":agent_id,"provider":provider.clone(),"model":model.clone()}).to_string();
    tx.execute("INSERT INTO events(id,run_id,kind,actor,body,created) VALUES(?,?,'attempt','relay',?,?)", params![uuid::Uuid::new_v4().to_string(), run, body, now]).map_err(|e| (500, json!({"error":"internal_error","message":e.to_string()})))?;
    tx.execute("UPDATE team_recovery_offers SET state='successor_created',pause_reason=NULL,successor_attempt_id=?,chosen_participant=?,chosen_agent=?,chosen_provider=?,chosen_model=?,session_id=?,authorization_generation=?,retries_used=retries_used+1,updated=? WHERE attempt_id=?", params![id, participant_id, agent_id, provider, model, session_id, generation, now, prior_attempt]).map_err(|e| (500, json!({"error":"internal_error","message":e.to_string()})))?;
    tx.execute("UPDATE runs SET updated=? WHERE id=?", params![now, run]).map_err(|e| (500, json!({"error":"internal_error","message":e.to_string()})))?;
    let result = crate::teams::snapshot(&tx, run, true).map_err(|e| (500, json!({"error":"internal_error","message":e})))?.unwrap()["attempts"].as_array().unwrap().iter().find(|v| v["id"] == id).unwrap().clone();
    tx.commit().map_err(|e| (500, json!({"error":"internal_error","message":e.to_string()})))?;
    let _ = crate::teams::checkpoint::capture_event(
        state, run, assignment, Some(&id), "handoff", now, &json!({}),
    );
    Ok((result, true))
}
/// Save (upsert) an owner-authorized remembered fallback rule. Called only
/// after the target validated and a successor was created (#895).
fn save_rule(state: &Path, scope: &Value, replacement_participant: &str, now: f64) -> Result<Value, String> {
    let db = crate::teams::db::open_write(state.join(crate::stores::TEAMS)).map_err(|e| e.to_string())?;
    ensure_schema_tx(&db)?;
    let workspace = scope["workspace"].as_str().unwrap_or("").to_string();
    let source_agent = scope["sourceAgent"].as_str().unwrap_or("").to_string();
    let failure_reason = scope["failureReason"].as_str().unwrap_or("").to_string();
    let replacement_agent = scope["replacementAgent"].as_str().unwrap_or("").to_string();
    db.execute(
        "INSERT INTO team_recovery_rules(workspace,source_agent,failure_reason,replacement_agent,replacement_participant,created,created_by) VALUES(?,?,?,?,?,?, 'owner') \
         ON CONFLICT(workspace,source_agent,failure_reason) DO UPDATE SET replacement_agent=excluded.replacement_agent,replacement_participant=excluded.replacement_participant,created=excluded.created,created_by=excluded.created_by",
        params![workspace, source_agent, failure_reason, replacement_agent, replacement_participant, now],
    ).map_err(|e| e.to_string())?;
    Ok(json!({
        "workspace": scope["workspace"].clone(), "sourceAgent": scope["sourceAgent"].clone(),
        "failureReason": scope["failureReason"].clone(), "replacementAgent": scope["replacementAgent"].clone(),
        "replacementParticipant": replacement_participant, "createdBy": "owner",
        "scope": scope.clone(),
    }))
}
pub fn decide(state: &Path, registry: &[Value], run: &str, body: &Value) -> (u16, Value) {
    let policy = crate::preferences::recovery_policy(None, None, None).unwrap_or_else(|_| crate::preferences::default_recovery());
    decide_with_policy(state, registry, run, body, &policy, now_sys())
}
pub fn decide_with_policy(state: &Path, registry: &[Value], run: &str, body: &Value, policy: &Value, now: f64) -> (u16, Value) {
    let Some(assignment) = body.get("assignmentId").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) else {
        return (400, json!({"error":"invalid_request","message":"assignmentId is required"}));
    };
    let Some(action_raw) = body.get("action").and_then(Value::as_str) else {
        return (400, json!({"error":"invalid_request","message":"action is required"}));
    };
    let action = match action_raw { "retry" => "retry_same", other => other };
    // Resolve the prior attempt: explicit id wins, otherwise the latest
    // attempt for the assignment (or its latest recovery offer).
    let db_read = match crate::teams::db::open_read(state.join(crate::stores::TEAMS)) { Ok(db) => db, Err(_) => return (404, json!({"error":"run_not_found"})) };
    let view = match crate::teams::snapshot(&db_read, run, true) { Ok(Some(v)) => v, Ok(None) => return (404, json!({"error":"run_not_found"})), Err(e) => return (500, json!({"error":"internal_error","message":e})) };
    let explicit_prior = body.get("attemptId").or_else(|| body.get("priorAttemptId")).and_then(Value::as_str).map(str::to_string);
    let prior_attempt: String = match explicit_prior {
        Some(p) => p,
        None => match view["attempts"].as_array().and_then(|xs| xs.iter().rev().find(|a| a["assignment_id"] == assignment)) {
            Some(latest) => {
                // A replay that observes the newly created active successor
                // still targets its prior offer, rather than making a chain
                // of successors from the same owner decision. A terminal
                // successor can itself be recovered on a later decision.
                let active = ["preparing", "queued", "running", "submission_unknown"].contains(&latest["status"].as_str().unwrap_or(""));
                let id = if active { latest["replaces_attempt_id"].as_str().or_else(|| latest["id"].as_str()) } else { latest["id"].as_str() };
                match id { Some(id) => id.to_string(), None => return (500, json!({"error":"internal_error"})) }
            }
            None => return (404, json!({"error":"attempt_not_found"})),
        },
    };
    let prior_value = view["attempts"].as_array().and_then(|xs| xs.iter().find(|a| a["id"] == prior_attempt && a["assignment_id"] == assignment)).cloned();
    let Some(prior_value) = prior_value else { return (404, json!({"error":"attempt_not_found"})); };
    if record_offer(state, run, assignment, &prior_attempt, now).map_err(|e| e).err().is_some() {
        return (500, json!({"error":"internal_error","message":"could not record recovery offer"}));
    }
    let update_offer = |fields: &[(&str, Value)]| -> Value {
        if let Ok(db) = crate::teams::db::open_write(state.join(crate::stores::TEAMS)) {
            let _ = ensure_schema_tx(&db);
            let sets: Vec<String> = fields.iter().enumerate().map(|(i, (k, _))| format!("{k}=?{}", i + 1)).collect();
            let n = fields.len();
            let sql = format!("UPDATE team_recovery_offers SET {},updated=?{} WHERE attempt_id=?{} AND state != 'successor_created'", sets.join(","), n + 1, n + 2);
            let mut wire: Vec<rusqlite::types::Value> = Vec::new();
            for (_, v) in fields {
                wire.push(match v { Value::String(s) => rusqlite::types::Value::Text(s.clone()), Value::Number(num) => num.as_i64().map(rusqlite::types::Value::Integer).unwrap_or(rusqlite::types::Value::Real(num.as_f64().unwrap_or(0.0))), Value::Bool(b) => rusqlite::types::Value::Integer(if *b { 1 } else { 0 }), _ => rusqlite::types::Value::Null });
            }
            wire.push(rusqlite::types::Value::Real(now));
            wire.push(rusqlite::types::Value::Text(prior_attempt.clone()));
            let _ = db.execute(&sql, rusqlite::params_from_iter(wire));
            if let Some(o) = fetch_offer(&db, &prior_attempt) { return o; }
        }
        json!(null)
    };
    let fetch = |state: &Path| -> Option<Value> { crate::teams::db::open_read(state.join(crate::stores::TEAMS)).ok().and_then(|db| fetch_offer(&db, &prior_attempt)) };
    let purpose_for_gate = view["assignments"].as_array().and_then(|xs| xs.iter().find(|v| v["id"] == assignment)).and_then(|a| a["purpose"].as_str()).or_else(|| prior_value["purpose"].as_str()).unwrap_or("");
    let is_editing = ["prototype", "implementation"].contains(&purpose_for_gate);
    // Owner-asserted stop in any request body is recorded before gates.
    // Editing assignments ignore it: an assertion cannot establish that all
    // descendants stopped.
    if !is_editing {
    if let Some(stop) = body.get("stopStatus").and_then(Value::as_str) {
        if !["confirmed_stopped", "isolated"].contains(&stop) { return (400, json!({"error":"invalid_stop_status","message":"stopStatus must be confirmed_stopped or isolated"})); }
        if let Err(e) = apply_stop_status(state, run, assignment, &prior_attempt, stop, body.get("stopEvidence").and_then(Value::as_str), now) { return (500, json!({"error":"internal_error","message":e})); }
    }
    }
    let offer = fetch(state).unwrap_or_else(|| json!(null));
    if offer.is_null() { return (404, json!({"error":"recovery_offer_not_found"})); }
    match action {
        "confirm_stop" | "isolate" => {
            if is_editing {
                // Verified evidence only; neither action may be owner-asserted.
                return match verify_editing_stop(state, run, assignment, &prior_attempt, now) {
                    Ok(_) => (200, json!({"offer":fetch(state).unwrap_or_else(|| json!(null)),"action":action})),
                    Err(e) => e,
                };
            }
            let stop = if action == "isolate" { "isolated" } else { body.get("stopStatus").and_then(Value::as_str).unwrap_or("confirmed_stopped") };
            if stop != "confirmed_stopped" && stop != "isolated" { return (400, json!({"error":"invalid_stop_status"})); }
            match apply_stop_status(state, run, assignment, &prior_attempt, stop, body.get("stopEvidence").and_then(Value::as_str), now) {
                Ok(Some(o)) => (200, json!({"offer":o,"action":action})),
                Ok(None) => (404, json!({"error":"recovery_offer_not_found"})),
                Err(e) => (500, json!({"error":"internal_error","message":e})),
            }
        }
        "record_side_effect" | "mark_side_effect" => {
            let kind = body.get("sideEffectKind").and_then(Value::as_str).unwrap_or("external_action");
            match mark_side_effect(state, run, assignment, &prior_attempt, kind, now) {
                Ok(Some(o)) => (200, json!({"offer":o,"action":action})),
                _ => (500, json!({"error":"internal_error"})),
            }
        }
        "reconcile" => {
            if offer["state"] == "cancelled" { return err409("recovery_cancelled", "Cancelled recovery cannot be reconciled into a successor"); }
            let outcome = body.get("sideEffectOutcome").and_then(Value::as_str).or_else(|| body.get("sideEffectResolution").and_then(Value::as_str));
            match outcome {
                Some("completed") => {
                    let o = update_offer(&[("side_effect_status", json!("reconciled_completed")), ("state", json!("reconciled_completed"))]);
                    if o["state"] == "successor_created" { return err409("recovery_already_resolved", "A successor already exists"); }
                    (200, json!({"offer":o,"action":action,"sideEffectOutcome":"completed","successorAllowed":false}))
                }
                Some("not_performed") => {
                    let o = update_offer(&[("side_effect_status", json!("reconciled_not_performed")), ("state", json!("needs_owner"))]);
                    if o["state"] == "successor_created" { return err409("recovery_already_resolved", "A successor already exists"); }
                    (200, json!({"offer":o,"action":action,"sideEffectOutcome":"not_performed","successorAllowed":true}))
                }
                _ => (400, json!({"error":"invalid_request","message":"sideEffectOutcome must be completed or not_performed"})),
            }
        }
        "pause" => {
            if offer["state"] == "successor_created" { return err409("recovery_already_resolved", "A successor already exists"); }
            if offer["state"] == "cancelled" { return err409("recovery_cancelled", "Recovery was cancelled by the owner; pause cannot revive it"); }
            let o = update_offer(&[("state", json!("paused")), ("pause_reason", json!("owner_paused"))]);
            if o["state"] == "successor_created" { return err409("recovery_already_resolved", "A successor already exists"); }
            (200, json!({"offer":o,"action":action}))
        }
        "cancel" | "decline" => {
            if offer["state"] == "successor_created" { return err409("recovery_already_resolved", "A successor already exists; cancellation cannot remove it"); }
            let new_state = if action == "cancel" { "cancelled" } else { "declined" };
            let o = update_offer(&[("state", json!(new_state))]);
            if o["state"] == "successor_created" { return err409("recovery_already_resolved", "A successor already exists"); }
            (200, json!({"offer":o,"action":action}))
        }
        "retry_same" | "same_agent_retry" | "fallback" | "handoff" | "manual_handoff" | "continue_once" | "remember_fallback" => {
            let is_handoff = action == "handoff" || action == "manual_handoff";
            // Terminal states first; an existing successor is idempotent.
            if offer["state"] == "successor_created" {
                if let Some(succ_id) = offer["successorAttemptId"].as_str() {
                    // A racing decision can observe the successor committed after
                    // our initial snapshot, so read the attempt from fresh state.
                    let fresh = crate::teams::db::open_read(state.join(crate::stores::TEAMS)).ok().and_then(|db| crate::teams::snapshot(&db, run, true).ok().flatten());
                    let succ = fresh.as_ref().and_then(|v| v["attempts"].as_array()).and_then(|xs| xs.iter().find(|a| a["id"] == succ_id)).cloned().unwrap_or(Value::Null);
                    if !succ.is_null() {
                        return (200, json!({"offer":offer,"attempt":succ,"duplicate":true}));
                    }
                }
                return err409("recovery_already_resolved", "Recovery already produced a successor");
            }
            if offer["state"] == "cancelled" || prior_value["status"] == "cancelled" { return err409("recovery_cancelled", "Owner cancellation wins; no successor may be created"); }
            if offer["state"] == "declined" { return err409("recovery_declined", "Owner declined recovery for this attempt"); }
            if offer["state"] == "reconciled_completed" || offer["sideEffectStatus"] == "reconciled_completed" { return err409("recovery_side_effect_completed", "Side effect already completed; a successor would duplicate it"); }
            if offer["sideEffectStatus"] == "ambiguous" { return err409("recovery_reconciliation_required", "Ambiguous side effect must be reconciled before retry"); }
            let max_retries = policy["maxRetries"].as_i64().unwrap_or(1);
            let retries_used = offer["retriesUsed"].as_i64().unwrap_or(0);
            if retries_used >= max_retries {
                let _ = update_offer(&[("state", json!("exhausted"))]);
                return err409("recovery_exhausted", "Recovery retry bound exhausted; no successor created");
            }
            // Resolve the target participant for this action.
            let explicit_pid = body.get("participantId").and_then(Value::as_str);
            let explicit_aid = body.get("agentId").and_then(Value::as_str);
            let has_explicit = explicit_pid.is_some() || explicit_aid.is_some();
            let fallback_candidate = |retries_used: i64, view: &Value, policy: &Value| -> Result<Value, (u16, Value)> {
                let list: Vec<String> = policy["fallbackAgents"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
                if list.is_empty() { return Err(err409("fallback_not_authorized", "No owner-authorized fallback agents are configured")); }
                let idx = retries_used.max(0) as usize;
                let Some(candidate) = list.get(idx) else { return Err(err409("fallback_exhausted", "Ordered fallback list exhausted")); };
                match resolve_participant(view, Some(candidate.as_str()), Some(candidate.as_str())) { Some(p) => Ok(p.clone()), None => Err(err409("fallback_not_authorized", "Next ordered fallback is no longer authorized; no successor created")) }
            };
            let participant_resolved: Result<Value, (u16, Value)> = if action == "fallback" {
                fallback_candidate(retries_used, &view, policy)
            } else if action == "remember_fallback" && !has_explicit {
                fallback_candidate(retries_used, &view, policy)
            } else if is_handoff {
                if !has_explicit { Err((400, json!({"error":"invalid_request","message":"handoff requires participantId or agentId"}))) }
                else { match resolve_participant(&view, explicit_pid, explicit_aid) { Some(p) => Ok(p.clone()), None => Err(err409("handoff_target_not_authorized", "Handoff target is not an authorized participant in this run")) } }
            } else if (action == "continue_once" || action == "remember_fallback") && has_explicit {
                match resolve_participant(&view, explicit_pid, explicit_aid) { Some(p) => Ok(p.clone()), None => Err(err409("handoff_target_not_authorized", "Target is not an authorized participant in this run")) }
            } else {
                let a = view["assignments"].as_array().and_then(|xs| xs.iter().find(|v| v["id"] == assignment));
                let pid = a.and_then(|a| a["participant_id"].as_str()).unwrap_or("");
                match resolve_participant(&view, Some(pid), None) { Some(p) => Ok(p.clone()), None => Err(err409("agent_not_configured", "Assignment participant has no configured agent")) }
            };
            let participant = match participant_resolved { Ok(p) => p, Err(e) => return e };
            let participant_id = participant["id"].as_str().unwrap_or("").to_string();
            let agent_id = participant["agentId"].as_str().unwrap_or("").to_string();
            // `remember_fallback` (#895): the owner must echo the exact
            // computed scope before any rule is saved or successor created.
            let computed_scope = if action == "remember_fallback" {
                let fresh_offer = fetch(state).unwrap_or_else(|| offer.clone());
                let source_pid = prior_value["worker"].as_str().or_else(|| view["assignments"].as_array().and_then(|xs| xs.iter().find(|v| v["id"] == assignment)).and_then(|a| a["participant_id"].as_str()));
                let source_agent = resolve_participant(&view, source_pid, None).and_then(|p| p["agentId"].as_str()).map(str::to_string);
                Some(json!({
                    "workspace": fresh_offer.get("workspace").cloned().unwrap_or(Value::Null),
                    "sourceAgent": source_agent,
                    "failureReason": fresh_offer.get("failureReason").cloned().unwrap_or_else(|| json!(failure_reason_for(prior_value["status"].as_str().unwrap_or(""), prior_value["outcome"].as_str().unwrap_or("")))),
                    "replacementAgent": participant["agentId"].clone(),
                }))
            } else { None };
            if action == "remember_fallback" {
                let scope = computed_scope.clone().unwrap();
                if body.get("scope") != Some(&scope) {
                    return (400, json!({"error":"scope_confirmation_required","message":"Echo the exact recovery scope to save this fallback rule.","scope":scope}));
                }
            }
            // Read-only recovery keeps the legacy owner assertion /
            // confirmed_failure gate.
            if is_editing {
                if let Err(e) = verify_editing_stop(state, run, assignment, &prior_attempt, now) { return e; }
            } else {
                let stop_ok = ["confirmed_stopped", "isolated"].contains(&offer["stopStatus"].as_str().unwrap_or("")) || prior_value["outcome"] == "confirmed_failure";
                if !stop_ok { return err409("recovery_stop_unconfirmed", "Confirm the prior attempt stopped or isolate it before a writable successor"); }
            }
            if let Some(entry) = registry.iter().find(|v| v["id"] == agent_id || v["agentId"] == agent_id) {
                if let Some(e) = check_session(state, body, &agent_id, entry) { return e; }
            }
            let request_id = body.get("requestId").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).map(str::to_string).unwrap_or_else(|| format!("recovery:{}:{}", prior_attempt, uuid::Uuid::new_v4().simple()));
            let expected_provider = body.get("provider").and_then(Value::as_str);
            let expected_model = body.get("model").and_then(Value::as_str);
            let session_id = body.get("sessionId").and_then(Value::as_str);
            match create_successor(state, run, assignment, &prior_attempt, &participant_id, &request_id, registry, expected_provider, expected_model, session_id, max_retries, now) {
                Ok((attempt, is_new)) => {
                    let o = fetch(state).unwrap_or(offer.clone());
                    let status = if is_new { 202 } else { 200 };
                    let mut result = json!({"offer":o,"attempt":attempt,"priorAttemptId":prior_attempt,"action":action,"duplicate":!is_new});
                    if action == "remember_fallback" {
                        // Target validated and successor committed: only now
                        // may the owner rule be saved.
                        match save_rule(state, computed_scope.as_ref().unwrap(), &participant_id, now) {
                            Ok(rule) => { result["rule"] = rule.clone(); result["scope"] = rule["scope"].clone(); }
                            Err(e) => return (500, json!({"error":"internal_error","message":e})),
                        }
                    }
                    (status, result)
                }
                Err(e) => e,
            }
        }
        _ => (400, json!({"error":"invalid_request","message":"unknown recovery action"})),
    }
}
pub fn list_offers(state: &Path, run: &str) -> (u16, Value) {
    let path = state.join(crate::stores::TEAMS);
    if !path.exists() { return (404, json!({"error":"run_not_found"})); }
    let db = match crate::teams::db::open_write(&path) { Ok(db) => db, Err(e) => return (500, json!({"error":"internal_error","message":e.to_string()})) };
    if let Err(e) = ensure_schema_tx(&db) { return (500, json!({"error":"internal_error","message":e})); }
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM runs WHERE id=?)", [run], |r| r.get(0)).unwrap_or(false);
    if !exists { return (404, json!({"error":"run_not_found"})); }
    let offers: Vec<Value> = match db.prepare(&format!("SELECT {OFFER_COLS} FROM team_recovery_offers WHERE run_id=? ORDER BY created,attempt_id")) {
        Ok(mut stmt) => stmt.query_map([run], offer_json).map(|rows| rows.filter_map(Result::ok).collect()).unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    let policy = crate::preferences::recovery_policy(None, None, None).unwrap_or_else(|_| crate::preferences::default_recovery());
    (200, json!({"runId":run,"policy":policy,"offers":offers}))
}
pub fn route(
    method: &str,
    path: &str,
    body: &Value,
    registry: &[Value],
    state: &Path,
    engine: &std::sync::Arc<crate::tasks::engine::Engine>,
) -> (u16, Value) {
    let Some(run) = path
        .strip_prefix("/v1/teams/")
        .and_then(|p| p.strip_suffix("/recovery"))
        .filter(|id| !id.is_empty() && !id.contains('/'))
    else {
        return (404, json!({"error":"not_found"}));
    };
    match method {
        "GET" => list_offers(state, run),
        "POST" => {
            let action = body["action"].as_str().unwrap_or("");
            let launching = [
                "retry",
                "retry_same",
                "same_agent_retry",
                "fallback",
                "handoff",
                "manual_handoff",
                "continue_once",
                "remember_fallback",
            ]
            .contains(&action);
            if launching {
                if body.get("sessionId").is_some() {
                    return err409(
                        "session_unavailable",
                        "Recovery session continuation is not supported",
                    );
                }
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs_f64();
                if let Err(response) =
                    crate::teams::lead_loss::check_dispatch_allowed(state, run, body, now)
                {
                    return response;
                }
                // Editing successors are supported (#895) on the same
                // assignment revision/provenance/worktree through the
                // verified-stop gate in `decide`; no route refusal here.
            }
            let (status, mut result) = decide(state, registry, run, body);
            if launching && status == 202 && result["duplicate"] == false {
                let attempt = result["attempt"].clone();
                let assignment = attempt["assignment_id"].as_str().unwrap_or("");
                let request = attempt["request_id"].as_str().unwrap_or("");
                let (code, submitted) = crate::teams::dispatch::submit_prepared(
                    engine,
                    state,
                    registry,
                    run,
                    assignment,
                    request,
                    attempt.clone(),
                    None,
                    0,
                );
                if code != 202 {
                    return (code, submitted);
                }
                result["attempt"] = submitted["attempt"].clone();
                return (code, result);
            }
            (status, result)
        }
        _ => (405, json!({"error":"method_not_allowed"})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn records_a_single_block_per_attempt_and_skips_closed_runs() {
        let dir = crate::testing::temp_dir().join(format!("team-block-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        db.execute_batch(
            "INSERT INTO runs VALUES('run','objective','lead','build',NULL,1,0,'{}',0,0,NULL);",
        )
        .unwrap();
        record_block(&dir, "run", "assignment", "attempt", "checkpoint_missing").unwrap();
        record_block(&dir, "run", "assignment", "attempt", "resume_limit").unwrap();
        let (count, body): (i64, String) = db
            .query_row(
                "SELECT count(*), body FROM events WHERE kind='resume_blocked'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap(),
            json!({"priorAttemptId":"attempt", "reason":"checkpoint_missing"})
        );
        db.execute("UPDATE runs SET closed=1", []).unwrap();
        record_block(&dir, "run", "assignment", "other", "resume_limit").unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn recovers_only_native_active_attempts() {
        let dir = crate::testing::temp_dir().join(format!("team-recovery-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        db.execute_batch("CREATE TABLE native_attempt_owners(attempt_id TEXT PRIMARY KEY); INSERT INTO runs VALUES('run','objective','lead','build',NULL,1,0,'{}',0,0,NULL);").unwrap();
        for (id, task, status, native) in [
            ("native", Some("task"), "running", true),
            ("lost", None, "preparing", true),
            ("python", None, "running", false),
            ("terminal", None, "completed", true),
        ] {
            db.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,task_id,created,updated) VALUES(?,'run','assignment',1,?,'prompt','research',?,?,0,0)",params![id,id,status,task]).unwrap();
            if native {
                db.execute("INSERT INTO native_attempt_owners VALUES(?)", [id])
                    .unwrap();
            }
        }
        let ledger = rusqlite::Connection::open(dir.join("executions.sqlite3")).unwrap();
        ledger.execute_batch("CREATE TABLE tasks(id TEXT, teamId TEXT, assignmentId TEXT, status TEXT); INSERT INTO tasks VALUES('task','run','assignment','timed_out');").unwrap();
        recover(&dir).unwrap();
        for (id, expected) in [
            ("native", "timed_out"),
            ("lost", "interrupted"),
            ("python", "running"),
            ("terminal", "completed"),
        ] {
            let status: String = db
                .query_row("SELECT status FROM attempts WHERE id=?", [id], |r| r.get(0))
                .unwrap();
            assert_eq!(status, expected);
        }
        // Repeated recover() is a no-op: no duplicate attempt events, and
        // outcomes record uncertainty instead of confirmed failure for lost
        // work. #895 adds exactly one owner notice per settled attempt.
        recover(&dir).unwrap();
        let count: i64 = db
            .query_row("SELECT count(*) FROM events WHERE kind='attempt'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2);
        let notices: i64 = db.query_row("SELECT count(*) FROM events WHERE kind='owner_notice'", [], |r| r.get(0)).unwrap();
        assert_eq!(notices, 2);
        let outcomes: Vec<(String, String)> = db.prepare("SELECT id,outcome FROM attempts WHERE id IN ('native','lost') ORDER BY id").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(outcomes, vec![("lost".to_string(), "uncertain".to_string()), ("native".to_string(), "uncertain".to_string())]);
        drop(ledger);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn dead_pgid() -> i32 {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("/bin/sleep").arg("30").process_group(0).spawn().unwrap();
        let pgid = child.id() as i32;
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
        let _ = child.wait();
        pgid
    }
    fn live_pgid() -> (i32, std::process::Child) {
        use std::os::unix::process::CommandExt;
        let child = std::process::Command::new("/bin/sleep").arg("30").process_group(0).spawn().unwrap();
        (child.id() as i32, child)
    }
    fn kill_pgid(pgid: i32, child: &mut std::process::Child) {
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
        let _ = child.wait();
    }
    fn insert_process_row(db: &rusqlite::Connection, attempt: &str, pgid: i32) {
        db.execute_batch("CREATE TABLE IF NOT EXISTS team_execution_processes(attempt_id TEXT PRIMARY KEY, run_id TEXT NOT NULL, assignment_id TEXT NOT NULL, pid INTEGER NOT NULL, pgid INTEGER NOT NULL, started_at REAL NOT NULL);").unwrap();
        db.execute("INSERT OR REPLACE INTO team_execution_processes VALUES(?,?,?,?,?,1500.0)", params![attempt, "run", "assignment", pgid, pgid]).unwrap();
    }
    fn never_started(db: &rusqlite::Connection, attempt: &str) {
        db.execute("DELETE FROM team_execution_processes WHERE attempt_id=?", [attempt]).unwrap();
        db.execute("UPDATE attempts SET status='failed',task_id=NULL WHERE id=?", [attempt]).unwrap();
    }
    fn recovery_fixture() -> (std::path::PathBuf, rusqlite::Connection) {
        let dir = crate::testing::temp_dir().join(format!("team-recovery-e8-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        let now = 1000.0f64;
        db.execute("INSERT INTO runs VALUES('run','objective','lead','build',NULL,1,0,'{}',?,?,NULL)", params![now, now]).unwrap();
        db.execute("INSERT INTO participants VALUES('run','worker','builder','command',NULL,'agent-a')", []).unwrap();
        db.execute("INSERT INTO participants VALUES('run','alt','builder','stdio',NULL,'agent-b')", []).unwrap();
        db.execute("INSERT INTO assignments VALUES('assignment','run','worker','do work','[]',?,'implementation',1,'{}')", [now]).unwrap();
        db.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,task_id,created,updated,worker,authorization_generation,outcome) VALUES('prior','run','assignment',1,'req-prior','secret prompt','implementation','interrupted','task-prior',?,?,'worker',1,'uncertain')", params![now, now]).unwrap();
        // Editing fixture (#895): real source/worktree dirs with provenance,
        // and a dead local process-group row for the prior writer.
        let source = dir.join("source");
        let worktree = dir.join("worktree");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        db.execute("INSERT INTO dispatch_provenance VALUES('run','assignment',1,?,?,?,?,0,?)", params![source.to_str().unwrap(), "basecommit", "feat/test", worktree.to_str().unwrap(), now]).unwrap();
        insert_process_row(&db, "prior", dead_pgid());
        (dir, db)
    }
    fn registry_e8() -> Vec<Value> {
        vec![
            json!({"id":"agent-a","type":"command","command":"/bin/true","communication":"poll","provider":"prov-a","model":"model-a"}),
            json!({"id":"agent-b","type":"stdio","command":"/bin/true","communication":"poll","provider":"prov-b","model":"model-b","sessionResume":{"enabled":true}}),
        ]
    }
    fn policy_e8(mode: &str, max: i64, fallbacks: Value) -> Value {
        json!({"mode":mode,"maxRetries":max,"fallbackAgents":fallbacks})
    }
    fn attempt_count(db: &rusqlite::Connection) -> i64 {
        db.query_row("SELECT count(*) FROM attempts", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn successor_transaction_rechecks_owner_decision_and_legacy_gate() {
        for (state, side, expected) in [
            ("cancelled", "none", "recovery_cancelled"),
            ("declined", "none", "recovery_declined"),
            ("needs_owner", "ambiguous", "recovery_reconciliation_required"),
            ("needs_owner", "reconciled_completed", "recovery_side_effect_completed"),
        ] {
            let (dir, db) = recovery_fixture();
            record_offer(&dir, "run", "assignment", "prior", 2000.0).unwrap();
            db.execute("UPDATE team_recovery_offers SET state=?,side_effect_status=?,stop_status='isolated' WHERE attempt_id='prior'", params![state, side]).unwrap();
            let result = create_successor(&dir, "run", "assignment", "prior", "worker", "request", &registry_e8(), None, None, None, 1, 2001.0);
            assert_eq!(result.unwrap_err().1["error"], expected);
            assert_eq!(attempt_count(&db), 1);
            assert_eq!(resume_gate_transaction(&db, "prior").unwrap().1["error"], expected);
            if state == "declined" {
                assert_eq!(resume_gate(&dir, "run", "assignment", "prior", false).unwrap().1["error"], "recovery_declined");
            }
            drop(db);
            std::fs::remove_dir_all(dir).unwrap();
        }
        let (dir, db) = recovery_fixture();
        record_offer(&dir, "run", "assignment", "prior", 2000.0).unwrap();
        db.execute("UPDATE team_recovery_offers SET state='exhausted' WHERE attempt_id='prior'", []).unwrap();
        db.execute("DELETE FROM team_execution_processes WHERE attempt_id='prior'", []).unwrap();
        assert_eq!(resume_gate(&dir, "run", "assignment", "prior", false).unwrap().1["error"], "recovery_stop_unverified");
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ask_policy_records_offer_and_stop_gate_blocks_until_confirmed() {
        let (dir, db) = recovery_fixture();
        let offer = record_offer(&dir, "run", "assignment", "prior", 2000.0).unwrap().unwrap();
        assert_eq!(offer["state"], "needs_owner");
        assert_eq!(offer["stopStatus"], "unknown");
        assert_eq!(offer["failureReason"], "lost_contact");
        // Idempotent: a second record does not duplicate or reset.
        let again = record_offer(&dir, "run", "assignment", "prior", 2001.0).unwrap().unwrap();
        assert_eq!(again["attemptId"], "prior");
        let reg = registry_e8();
        let pol = policy_e8("ask", 1, json!([]));
        // #895 editing gate: owner assertion alone is not evidence. With no
        // local process evidence the successor is refused as unverified.
        db.execute("DELETE FROM team_execution_processes WHERE attempt_id='prior'", []).unwrap();
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","action":"retry_same","stopStatus":"confirmed_stopped"}), &pol, 2002.0);
        assert_eq!(status, 409);
        assert_eq!(body["error"], "recovery_stop_unverified");
        assert_eq!(attempt_count(&db), 1, "no successor while stop unverified");
        // A failed attempt known never to have started can be continued.
        never_started(&db, "prior");
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","action":"retry_same","stopStatus":"confirmed_stopped"}), &pol, 2003.0);
        assert_eq!(status, 202, "{body}");
        assert_eq!(body["attempt"]["replaces_attempt_id"], "prior");
        assert_eq!(body["attempt"]["authorization_generation"], 2);
        assert_eq!(body["attempt"]["worker"], "worker");
        assert_eq!(body["attempt"]["assignment_id"], "assignment");
        assert_eq!(body["attempt"]["assignment_revision"], 1);
        let succ = body["attempt"]["id"].as_str().unwrap().to_string();
        assert_eq!(body["offer"]["state"], "successor_created");
        assert_eq!(body["offer"]["successorAttemptId"], succ);
        // Old attempt write-back after successor exists is rejected by E5 CAS.
        crate::teams::dispatch::persist_with_generation(&dir, "run", "prior", Some(1), None, "completed", Some(&json!({"output":"late"})), std::time::Duration::from_secs(10)).unwrap();
        let (status, result): (String, Option<String>) = db.query_row("SELECT status,result FROM attempts WHERE id='prior'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(status, "failed");
        assert_eq!(result, None);
        // No prompt leakage into offers/events from recovery.
        let offers = db.query_row("SELECT count(*) FROM events WHERE body LIKE '%secret prompt%'", [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(offers, 0);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn retry_exhaustion_creates_no_successor() {
        let (dir, db) = recovery_fixture();
        let reg = registry_e8();
        let pol = policy_e8("same_agent_retry", 0, json!([]));
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","action":"retry_same","stopStatus":"isolated"}), &pol, 2000.0);
        assert_eq!(status, 409);
        assert_eq!(body["error"], "recovery_exhausted");
        assert_eq!(attempt_count(&db), 1);
        let offer = fetch_offer(&db, "prior").unwrap();
        assert_eq!(offer["state"], "exhausted");
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn revoked_fallback_refuses_without_dispatch() {
        let (dir, db) = recovery_fixture();
        let reg = registry_e8();
        let pol = policy_e8("fallback", 1, json!(["ghost-agent"]));
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","action":"fallback","stopStatus":"confirmed_stopped"}), &pol, 2000.0);
        assert_eq!(status, 409);
        assert_eq!(body["error"], "fallback_not_authorized");
        assert_eq!(attempt_count(&db), 1);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ordered_fallback_uses_explicit_authorized_alternative() {
        let (dir, db) = recovery_fixture();
        never_started(&db, "prior");
        let reg = registry_e8();
        let pol = policy_e8("fallback", 2, json!(["alt"]));
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","action":"fallback","stopStatus":"isolated"}), &pol, 2000.0);
        assert_eq!(status, 202, "{body}");
        assert_eq!(body["attempt"]["worker"], "alt");
        assert_eq!(body["offer"]["chosenAgentId"], "agent-b");
        assert_eq!(body["offer"]["chosenProvider"], "prov-b");
        assert_eq!(body["offer"]["chosenModel"], "model-b");
        assert_eq!(body["offer"]["authorizationGeneration"], 2);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn manual_handoff_cross_participant_same_task() {
        let (dir, db) = recovery_fixture();
        never_started(&db, "prior");
        let reg = registry_e8();
        let pol = policy_e8("ask", 1, json!([]));
        // Provider/model must match the target's declared identity.
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","action":"handoff","participantId":"alt","agentId":"agent-b","provider":"prov-b","model":"wrong","stopStatus":"isolated"}), &pol, 2000.0);
        assert_eq!(status, 409);
        assert_eq!(body["error"], "model_mismatch");
        assert_eq!(attempt_count(&db), 1);
        // Explicit owner handoff works even with fallback disabled (ask mode).
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","action":"manual_handoff","participantId":"alt","agentId":"agent-b","provider":"prov-b","model":"model-b","stopStatus":"isolated"}), &pol, 2001.0);
        assert_eq!(status, 202, "{body}");
        assert_eq!(body["attempt"]["worker"], "alt");
        assert_eq!(body["attempt"]["assignment_id"], "assignment");
        let assignments: i64 = db.query_row("SELECT count(*) FROM assignments", [], |r| r.get(0)).unwrap();
        assert_eq!(assignments, 1, "no duplicate task/assignment");
        let revision: i64 = db.query_row("SELECT revision FROM assignments WHERE id='assignment'", [], |r| r.get(0)).unwrap();
        assert_eq!(revision, 1);
        assert_eq!(body["offer"]["chosenParticipantId"], "alt");
        assert_eq!(body["offer"]["chosenAgentId"], "agent-b");
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unavailable_session_blocks_handoff() {
        let (dir, db) = recovery_fixture();
        never_started(&db, "prior");
        let reg = registry_e8();
        let pol = policy_e8("ask", 1, json!([]));
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","action":"handoff","participantId":"alt","sessionId":"sess-does-not-exist-e8","stopStatus":"isolated"}), &pol, 2000.0);
        assert_eq!(status, 409);
        assert_eq!(body["error"], "session_unavailable");
        assert_eq!(attempt_count(&db), 1);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ambiguous_side_effect_blocks_until_reconciled_without_duplicate_successor() {
        let (dir, db) = recovery_fixture();
        let reg = registry_e8();
        let pol = policy_e8("ask", 2, json!([]));
        mark_side_effect(&dir, "run", "assignment", "prior", "publication_lost_ack", 2000.0).unwrap();
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","action":"retry_same","stopStatus":"confirmed_stopped"}), &pol, 2001.0);
        assert_eq!(status, 409);
        assert_eq!(body["error"], "recovery_reconciliation_required");
        // Owner reconciles as completed (publication may have happened):
        // no successor may ever be created for this attempt.
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","action":"reconcile","sideEffectOutcome":"completed"}), &pol, 2002.0);
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["successorAllowed"], false);
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","action":"retry_same","stopStatus":"confirmed_stopped"}), &pol, 2003.0);
        assert_eq!(status, 409);
        assert_eq!(body["error"], "recovery_side_effect_completed");
        assert_eq!(attempt_count(&db), 1, "no duplicate publication successor");
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reconcile_not_performed_allows_retry() {
        let (dir, db) = recovery_fixture();
        never_started(&db, "prior");
        let reg = registry_e8();
        let pol = policy_e8("ask", 1, json!([]));
        mark_side_effect(&dir, "run", "assignment", "prior", "external_action_lost_ack", 2000.0).unwrap();
        let (status, _) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","action":"reconcile","sideEffectOutcome":"not_performed"}), &pol, 2001.0);
        assert_eq!(status, 200);
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","action":"retry_same","stopStatus":"confirmed_stopped"}), &pol, 2002.0);
        assert_eq!(status, 202, "{body}");
        assert_eq!(attempt_count(&db), 2);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_replaced_attempt_cannot_report_late_and_only_its_successor_finishes() {
        let (dir, db) = recovery_fixture();
        db.execute_batch("UPDATE assignments SET purpose='research'; UPDATE attempts SET status='submission_unknown',purpose='research';").unwrap();
        record_offer(&dir, "run", "assignment", "prior", 2000.0).unwrap();
        let registry = vec![json!({"id":"agent-a","type":"command","command":"/bin/true","communication":"poll","readOnly":{"args":["-s"]}})];
        let decide = |body: Value| decide_with_policy(&dir, &registry, "run", &body, &policy_e8("ask", 1, json!([])), 2001.0);
        let (status, body) = decide(json!({"assignmentId":"assignment","action":"reconcile","sideEffectOutcome":"not_performed"}));
        assert_eq!(status, 200, "{body}");
        let (status, body) = decide(json!({"assignmentId":"assignment","action":"retry_same","stopStatus":"confirmed_stopped"}));
        assert_eq!(status, 202, "{body}");
        let successor = body["attempt"]["id"].as_str().unwrap();
        drop(db);
        let db = crate::teams::db::open_write(dir.join("teams.sqlite3")).unwrap();
        let attempt = |id: &str| db.query_row("SELECT status,result,outcome FROM attempts WHERE id=?", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?))).unwrap();
        let events = || db.query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0)).unwrap();
        let report = |id: &str, generation| crate::teams::dispatch::persist_with_generation(&dir, "run", id, generation, None, "completed", Some(&json!({"output":"done"})), std::time::Duration::from_secs(10)).unwrap();
        let (prior, recorded) = (attempt("prior"), events());
        assert_eq!(prior.0, "submission_unknown", "its state alone would still accept a result");
        report("prior", None);
        report("prior", Some(1));
        report(successor, Some(1));
        assert_eq!(attempt("prior"), prior);
        assert_eq!(attempt(successor).0, "preparing");
        assert_eq!(events(), recorded);
        report(successor, Some(2));
        let (status, _, outcome) = attempt(successor);
        assert_eq!((status.as_str(), outcome.as_str()), ("completed", "succeeded"));
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn replay_without_prior_targets_active_successors_offer() {
        let (dir, db) = recovery_fixture();
        never_started(&db, "prior");
        let body = json!({"assignmentId":"assignment","action":"retry_same","stopStatus":"isolated"});
        let policy = policy_e8("ask", 3, json!([]));
        let first = decide_with_policy(&dir, &registry_e8(), "run", &body, &policy, 2000.0);
        let second = decide_with_policy(&dir, &registry_e8(), "run", &body, &policy, 2001.0);
        assert_eq!((first.0, second.0), (202, 200), "{first:?} {second:?}");
        assert_eq!(first.1["attempt"]["id"], second.1["attempt"]["id"]);
        assert_eq!(attempt_count(&db), 2);
        let successor = first.1["attempt"]["id"].as_str().unwrap();
        db.execute("UPDATE attempts SET status='failed',outcome='confirmed_failure' WHERE id=?", [successor]).unwrap();
        never_started(&db, successor);
        let third = decide_with_policy(&dir, &registry_e8(), "run", &body, &policy, 2002.0);
        assert_eq!(third.0, 202, "{third:?}");
        assert_eq!(third.1["attempt"]["replaces_attempt_id"], successor);
        assert_eq!(attempt_count(&db), 3);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn concurrent_recovery_decisions_create_single_successor() {
        let (dir, db) = recovery_fixture();
        never_started(&db, "prior");
        drop(db);
        let mut handles = Vec::new();
        for _ in 0..2 {
            let dir = dir.clone();
            let reg = registry_e8();
            let pol = policy_e8("ask", 3, json!([]));
            handles.push(std::thread::spawn(move || {
                decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","action":"retry_same","stopStatus":"isolated"}), &pol, 2000.0)
            }));
        }
        let results: Vec<(u16, Value)> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert!(results.iter().all(|(s, _)| *s == 200 || *s == 202), "{results:?}");
        let ids: Vec<&str> = results.iter().filter_map(|(_, b)| b["attempt"]["id"].as_str()).collect();
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0], ids[1], "both decisions return the single successor");
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        let successors: i64 = db.query_row("SELECT count(*) FROM attempts WHERE replaces_attempt_id='prior'", [], |r| r.get(0)).unwrap();
        assert_eq!(successors, 1);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancellation_survives_restart_and_blocks_recovery() {
        let (dir, db) = recovery_fixture();
        let reg = registry_e8();
        let pol = policy_e8("same_agent_retry", 3, json!(["alt"]));
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","action":"cancel"}), &pol, 2000.0);
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["offer"]["state"], "cancelled");
        drop(db);
        // Restart: reopen state, re-run startup recovery recording; the
        // cancelled offer must not be revived and no successor appears.
        let _ = record_offer(&dir, "run", "assignment", "prior", 3000.0).unwrap();
        let offer = record_offer(&dir, "run", "assignment", "prior", 3001.0).unwrap().unwrap();
        assert_eq!(offer["state"], "cancelled");
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","action":"retry_same","stopStatus":"confirmed_stopped"}), &pol, 3002.0);
        assert_eq!(status, 409);
        assert_eq!(body["error"], "recovery_cancelled");
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","action":"handoff","participantId":"alt","stopStatus":"isolated"}), &pol, 3003.0);
        assert_eq!(status, 409);
        assert_eq!(body["error"], "recovery_cancelled");
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        assert_eq!(attempt_count(&db), 1);
        assert_eq!(eligibility(&dir, "run", "assignment")["cancelled"], true);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn submission_unknown_offer_is_ambiguous_by_default() {
        let (dir, db) = recovery_fixture();
        db.execute("UPDATE attempts SET status='submission_unknown' WHERE id='prior'", []).unwrap();
        let offer = record_offer(&dir, "run", "assignment", "prior", 2000.0).unwrap().unwrap();
        assert_eq!(offer["sideEffectStatus"], "ambiguous");
        assert_eq!(offer["sideEffectKind"], "submission_unknown");
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn worktree_str(dir: &Path) -> String { dir.join("worktree").to_str().unwrap().to_string() }
    fn insert_rule(db: &rusqlite::Connection, workspace: &str, source: &str, failure: &str, repl_agent: &str, repl_participant: Option<&str>) {
        db.execute_batch("CREATE TABLE IF NOT EXISTS team_recovery_rules(workspace TEXT NOT NULL, source_agent TEXT NOT NULL, failure_reason TEXT NOT NULL, replacement_agent TEXT NOT NULL, replacement_participant TEXT, created REAL NOT NULL, created_by TEXT NOT NULL, PRIMARY KEY(workspace, source_agent, failure_reason));").unwrap();
        db.execute("INSERT OR REPLACE INTO team_recovery_rules VALUES(?,?,?,?,?,1500.0,'owner')", params![workspace, source, failure, repl_agent, repl_participant]).unwrap();
    }
    fn rule_count(db: &rusqlite::Connection) -> i64 {
        db.query_row("SELECT count(*) FROM team_recovery_rules", [], |r| r.get(0)).unwrap_or(0)
    }
    fn native_prior(db: &rusqlite::Connection) {
        db.execute_batch("CREATE TABLE IF NOT EXISTS native_attempt_owners(attempt_id TEXT PRIMARY KEY); INSERT OR IGNORE INTO native_attempt_owners VALUES('prior');").unwrap();
    }
    fn empty_engine(dir: &Path) -> std::sync::Arc<crate::tasks::engine::Engine> {
        let journal = crate::tasks::journal::Journal::open(dir).unwrap();
        crate::tasks::engine::Engine::new(vec![], journal, dir).unwrap()
    }

    #[test]
    fn failure_reason_split_and_notification_once_lead_owner_and_disconnected() {
        // Lead available: notification goes to the lead exactly once.
        let (dir, db) = recovery_fixture();
        db.execute("INSERT INTO participants VALUES('run','lead','lead','command',NULL,'agent-a')", []).unwrap();
        db.execute("UPDATE attempts SET status='failed',outcome='confirmed_failure' WHERE id='prior'", []).unwrap();
        let offer = record_offer(&dir, "run", "assignment", "prior", 2000.0).unwrap().unwrap();
        assert_eq!(offer["failureReason"], "confirmed_failure");
        assert_eq!(offer["notificationChannel"], "lead");
        assert_eq!(offer["workspace"], worktree_str(&dir));
        assert_eq!(offer["proposal"]["participantId"], "worker");
        assert_eq!(offer["proposal"]["agentId"], "agent-a");
        let _ = record_offer(&dir, "run", "assignment", "prior", 2001.0).unwrap();
        let (n, body): (i64, String) = db.query_row("SELECT count(*),body FROM events WHERE kind='recovery_offer' AND recipient='lead'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(n, 1);
        assert!(!body.contains("secret prompt"), "notice carries no prompt text: {body}");
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["failure"]["reason"], "confirmed_failure");
        assert_eq!(parsed["failure"]["status"], "failed");
        assert_eq!(parsed["options"], json!(["continue_once", "remember_fallback", "pause"]));
        assert_eq!(parsed["nextAction"], "ask_owner");
        let deliveries: i64 = db.query_row("SELECT count(*) FROM deliveries d JOIN events e ON e.id=d.event_id WHERE e.kind='recovery_offer' AND d.recipient='lead'", [], |r| r.get(0)).unwrap();
        assert_eq!(deliveries, 1);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
        // No lead participant: owner inbox fallback, still exactly once.
        let (dir, db) = recovery_fixture();
        let offer = record_offer(&dir, "run", "assignment", "prior", 2000.0).unwrap().unwrap();
        assert_eq!(offer["failureReason"], "lost_contact");
        assert_eq!(offer["notificationChannel"], "owner");
        let _ = record_offer(&dir, "run", "assignment", "prior", 2001.0).unwrap();
        let notices: i64 = db.query_row("SELECT count(*) FROM events WHERE kind='owner_notice' AND recipient='owner'", [], |r| r.get(0)).unwrap();
        assert_eq!(notices, 1);
        let deliveries: i64 = db.query_row("SELECT count(*) FROM deliveries d JOIN events e ON e.id=d.event_id WHERE e.kind='owner_notice' AND d.recipient='owner'", [], |r| r.get(0)).unwrap();
        assert_eq!(deliveries, 1);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
        // Lead disconnected (e9 state): owner fallback again.
        let (dir, db) = recovery_fixture();
        db.execute("INSERT INTO participants VALUES('run','lead','lead','command',NULL,'agent-a')", []).unwrap();
        db.execute_batch("CREATE TABLE IF NOT EXISTS e9_lead_state(run_id TEXT PRIMARY KEY, lead TEXT NOT NULL, generation INTEGER NOT NULL DEFAULT 1, status TEXT NOT NULL DEFAULT 'active', previous_lead TEXT, abandoned_expires_at REAL, updated REAL NOT NULL); INSERT INTO e9_lead_state VALUES('run','lead',1,'disconnected',NULL,NULL,1000.0);").unwrap();
        let offer = record_offer(&dir, "run", "assignment", "prior", 2000.0).unwrap().unwrap();
        assert_eq!(offer["notificationChannel"], "owner");
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn editing_continue_once_same_workspace_with_checkpoint_handoff() {
        let (dir, db) = recovery_fixture();
        never_started(&db, "prior");
        db.execute_batch("CREATE TABLE IF NOT EXISTS structured_checkpoints(run_id TEXT, assignment_id TEXT, attempt_id TEXT, seq INTEGER, trigger TEXT, created REAL, digest TEXT, evidence TEXT, PRIMARY KEY(run_id, assignment_id, seq)); INSERT INTO structured_checkpoints VALUES('run','assignment','prior',7,'failed',1500.0,'digest42','{}');").unwrap();
        let reg = registry_e8();
        let pol = policy_e8("ask", 2, json!([]));
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","attemptId":"prior","action":"continue_once"}), &pol, 2000.0);
        assert_eq!(status, 202, "{body}");
        let succ = body["attempt"]["id"].as_str().unwrap().to_string();
        assert_eq!(body["attempt"]["assignment_revision"], 1);
        assert_eq!(body["attempt"]["worker"], "worker");
        assert_eq!(rule_count(&db), 0, "continue_once never saves a rule");
        let prompt: String = db.query_row("SELECT prompt FROM attempts WHERE id=?", [&succ], |r| r.get(0)).unwrap();
        assert!(prompt.contains("Recovery handoff"), "{prompt}");
        assert!(prompt.contains("feat/test"), "{prompt}");
        assert!(prompt.contains(&worktree_str(&dir)), "{prompt}");
        assert!(prompt.contains("seq 7"), "{prompt}");
        assert!(prompt.contains("digest42"), "{prompt}");
        let (prov_count, revision): (i64, i64) = db.query_row("SELECT (SELECT count(*) FROM dispatch_provenance),(SELECT revision FROM assignments WHERE id='assignment')", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((prov_count, revision), (1, 1), "same provenance and revision, no new worktree/branch");
        // A late result from the prior attempt is rejected by the CAS.
        crate::teams::dispatch::persist_with_generation(&dir, "run", "prior", Some(1), None, "completed", Some(&json!("late")), std::time::Duration::from_secs(10)).unwrap();
        let prior_status: String = db.query_row("SELECT status FROM attempts WHERE id='prior'", [], |r| r.get(0)).unwrap();
        assert_eq!(prior_status, "failed");
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn editing_writer_alive_no_evidence_and_confirm_stop() {
        let (dir, db) = recovery_fixture();
        db.execute("UPDATE attempts SET status='failed',outcome='confirmed_failure' WHERE id='prior'", []).unwrap();
        let (pgid, mut child) = live_pgid();
        insert_process_row(&db, "prior", pgid);
        let reg = registry_e8();
        let pol = policy_e8("ask", 2, json!([]));
        // Owner assertion cannot override a live writer.
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","attemptId":"prior","action":"continue_once","stopStatus":"confirmed_stopped"}), &pol, 2000.0);
        assert_eq!(status, 409);
        assert_eq!(body["error"], "recovery_writer_alive");
        assert_eq!(attempt_count(&db), 1);
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","attemptId":"prior","action":"confirm_stop"}), &pol, 2001.0);
        assert_eq!(status, 409);
        assert_eq!(body["error"], "recovery_writer_alive");
        kill_pgid(pgid, &mut child);
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","attemptId":"prior","action":"confirm_stop"}), &pol, 2002.0);
        assert_eq!(status, 409, "{body}");
        assert_eq!(body["error"], "recovery_stop_unverified");
        // Confirmed failure alone is insufficient without process evidence.
        db.execute("DELETE FROM team_execution_processes WHERE attempt_id='prior'", []).unwrap();
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","attemptId":"prior","action":"continue_once"}), &pol, 2003.0);
        assert_eq!(status, 409);
        assert_eq!(body["error"], "recovery_stop_unverified");
        assert_eq!(attempt_count(&db), 1);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remember_fallback_requires_exact_scope_then_saves_rule() {
        let (dir, db) = recovery_fixture();
        never_started(&db, "prior");
        db.execute("UPDATE attempts SET status='failed',outcome='confirmed_failure' WHERE id='prior'", []).unwrap();
        let reg = registry_e8();
        let pol = policy_e8("ask", 2, json!([]));
        let expected = json!({"workspace": worktree_str(&dir), "sourceAgent": "agent-a", "failureReason": "confirmed_failure", "replacementAgent": "agent-b"});
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","attemptId":"prior","action":"remember_fallback","participantId":"alt","agentId":"agent-b"}), &pol, 2000.0);
        assert_eq!(status, 400);
        assert_eq!(body["error"], "scope_confirmation_required");
        assert_eq!(body["scope"], expected);
        assert_eq!(rule_count(&db), 0);
        assert_eq!(attempt_count(&db), 1);
        let mut wrong = expected.clone();
        wrong["workspace"] = json!("/somewhere/else");
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","attemptId":"prior","action":"remember_fallback","participantId":"alt","agentId":"agent-b","scope":wrong}), &pol, 2001.0);
        assert_eq!(status, 400);
        assert_eq!(body["error"], "scope_confirmation_required");
        assert_eq!(rule_count(&db), 0);
        assert_eq!(attempt_count(&db), 1);
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","attemptId":"prior","action":"remember_fallback","participantId":"alt","agentId":"agent-b","scope":expected}), &pol, 2002.0);
        assert_eq!(status, 202, "{body}");
        assert_eq!(body["attempt"]["worker"], "alt");
        assert_eq!(body["rule"]["replacementAgent"], "agent-b");
        assert_eq!(body["rule"]["sourceAgent"], "agent-a");
        let (repl_agent, repl_participant, created_by): (String, Option<String>, String) = db.query_row("SELECT replacement_agent,replacement_participant,created_by FROM team_recovery_rules", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((repl_agent.as_str(), repl_participant.as_deref(), created_by.as_str()), ("agent-b", Some("alt"), "owner"));
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pause_blocks_remembered_auto_and_owner_may_continue_from_pause() {
        let (dir, db) = recovery_fixture();
        never_started(&db, "prior");
        native_prior(&db);
        let _ = record_offer(&dir, "run", "assignment", "prior", 1500.0).unwrap();
        insert_rule(&db, &worktree_str(&dir), "agent-a", "lost_contact", "agent-b", Some("alt"));
        let reg = registry_e8();
        let pol = policy_e8("ask", 2, json!([]));
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","attemptId":"prior","action":"pause"}), &pol, 2000.0);
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["offer"]["state"], "paused");
        assert_eq!(body["offer"]["pauseReason"], "owner_paused");
        let engine = empty_engine(&dir);
        auto_resume(&engine, &dir, &reg).unwrap();
        drop(engine);
        assert_eq!(attempt_count(&db), 1, "paused offers never auto-dispatch");
        let paused: String = db.query_row("SELECT state FROM team_recovery_offers WHERE attempt_id='prior'", [], |r| r.get(0)).unwrap();
        assert_eq!(paused, "paused");
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","attemptId":"prior","action":"continue_once"}), &pol, 2100.0);
        assert_eq!(status, 202, "{body}");
        assert_eq!(attempt_count(&db), 2);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remembered_rule_auto_dispatch_exact_match_only() {
        // Exact match dispatches once at startup.
        {
            let (dir, db) = recovery_fixture();
            never_started(&db, "prior");
            native_prior(&db);
            let _ = record_offer(&dir, "run", "assignment", "prior", 1500.0).unwrap();
            insert_rule(&db, &worktree_str(&dir), "agent-a", "confirmed_failure", "agent-b", Some("alt"));
            let engine = empty_engine(&dir);
            auto_resume(&engine, &dir, &registry_e8()).unwrap();
            drop(engine);
            assert_eq!(attempt_count(&db), 2);
            let succ: i64 = db.query_row("SELECT count(*) FROM attempts WHERE replaces_attempt_id='prior' AND worker='alt'", [], |r| r.get(0)).unwrap();
            assert_eq!(succ, 1);
            let state: String = db.query_row("SELECT state FROM team_recovery_offers WHERE attempt_id='prior'", [], |r| r.get(0)).unwrap();
            assert_eq!(state, "successor_created");
            drop(db);
            std::fs::remove_dir_all(&dir).unwrap();
        }
        // Workspace, source, and failure mismatches never match.
        for (workspace, source, failure) in [
            ("/elsewhere".to_string(), "agent-a".to_string(), "lost_contact".to_string()),
            ("WORKTREE".to_string(), "agent-b".to_string(), "lost_contact".to_string()),
            ("WORKTREE".to_string(), "agent-a".to_string(), "confirmed_failure".to_string()),
        ] {
            let (dir, db) = recovery_fixture();
            native_prior(&db);
            let _ = record_offer(&dir, "run", "assignment", "prior", 1500.0).unwrap();
            let ws = if workspace == "WORKTREE" { worktree_str(&dir) } else { workspace };
            insert_rule(&db, &ws, &source, &failure, "agent-b", Some("alt"));
            let engine = empty_engine(&dir);
            auto_resume(&engine, &dir, &registry_e8()).unwrap();
            drop(engine);
            assert_eq!(attempt_count(&db), 1, "mismatched rule {ws} {source} {failure} must not dispatch");
            let state: String = db.query_row("SELECT state FROM team_recovery_offers WHERE attempt_id='prior'", [], |r| r.get(0)).unwrap();
            assert_eq!(state, "needs_owner");
            drop(db);
            std::fs::remove_dir_all(&dir).unwrap();
        }
        // Revoked target: pause with a specific reason, never substitute.
        {
            let (dir, db) = recovery_fixture();
            native_prior(&db);
            let _ = record_offer(&dir, "run", "assignment", "prior", 1500.0).unwrap();
            insert_rule(&db, &worktree_str(&dir), "agent-a", "lost_contact", "ghost-agent", None);
            let engine = empty_engine(&dir);
            auto_resume(&engine, &dir, &registry_e8()).unwrap();
            drop(engine);
            assert_eq!(attempt_count(&db), 1);
            let (state, reason): (String, Option<String>) = db.query_row("SELECT state,pause_reason FROM team_recovery_offers WHERE attempt_id='prior'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            assert_eq!(state, "paused");
            assert!(reason.unwrap_or_default().starts_with("rule_target_unavailable"), "specific pause reason recorded");
            drop(db);
            std::fs::remove_dir_all(&dir).unwrap();
        }
        // Live writer at startup: pause as recovery_writer_alive, no dispatch.
        {
            let (dir, db) = recovery_fixture();
            native_prior(&db);
            let _ = record_offer(&dir, "run", "assignment", "prior", 1500.0).unwrap();
            insert_rule(&db, &worktree_str(&dir), "agent-a", "lost_contact", "agent-b", Some("alt"));
            let (pgid, mut child) = live_pgid();
            insert_process_row(&db, "prior", pgid);
            let engine = empty_engine(&dir);
            auto_resume(&engine, &dir, &registry_e8()).unwrap();
            drop(engine);
            kill_pgid(pgid, &mut child);
            assert_eq!(attempt_count(&db), 1);
            let (state, reason): (String, Option<String>) = db.query_row("SELECT state,pause_reason FROM team_recovery_offers WHERE attempt_id='prior'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            assert_eq!((state.as_str(), reason.as_deref()), ("paused", Some("recovery_writer_alive")));
            drop(db);
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn read_only_legacy_owner_stop_assertion_still_works() {
        let dir = crate::testing::temp_dir().join(format!("team-recovery-ro-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        let now = 1000.0f64;
        db.execute("INSERT INTO runs VALUES('run','objective','lead','build',NULL,1,0,'{}',?,?,NULL)", params![now, now]).unwrap();
        db.execute("INSERT INTO participants VALUES('run','worker','builder','command',NULL,'agent-a')", []).unwrap();
        db.execute("INSERT INTO assignments VALUES('assignment','run','worker','read things','[]',?,'research',1,'{}')", [now]).unwrap();
        db.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,task_id,created,updated,worker,authorization_generation,outcome) VALUES('prior','run','assignment',1,'req-prior','prompt','research','interrupted','task-prior',?,?,'worker',1,'uncertain')", params![now, now]).unwrap();
        // No team_execution_processes row at all: read-only keeps the legacy
        // owner-asserted stop behavior and must not require process evidence.
        let reg = vec![json!({"id":"agent-a","type":"command","command":"/bin/true","communication":"poll","readOnly":{"args":["-s"]}})];
        let pol = policy_e8("ask", 1, json!([]));
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","attemptId":"prior","action":"continue_once","stopStatus":"confirmed_stopped"}), &pol, 2000.0);
        assert_eq!(status, 202, "{body}");
        assert_eq!(body["attempt"]["worker"], "worker");
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn duplicate_continue_once_creates_single_successor() {
        let (dir, db) = recovery_fixture();
        never_started(&db, "prior");
        let reg = registry_e8();
        let pol = policy_e8("ask", 2, json!([]));
        let body = json!({"assignmentId":"assignment","attemptId":"prior","action":"continue_once"});
        let (s1, b1) = decide_with_policy(&dir, &reg, "run", &body, &pol, 2000.0);
        let (s2, b2) = decide_with_policy(&dir, &reg, "run", &body, &pol, 2001.0);
        assert_eq!((s1, s2), (202, 200), "{b1} {b2}");
        assert_eq!(b1["attempt"]["id"], b2["attempt"]["id"]);
        assert_eq!(b2["duplicate"], true);
        let successors: i64 = db.query_row("SELECT count(*) FROM attempts WHERE replaces_attempt_id='prior'", [], |r| r.get(0)).unwrap();
        assert_eq!(successors, 1);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancelled_offer_is_final_with_cancelled_failure_reason() {
        let (dir, db) = recovery_fixture();
        db.execute("UPDATE attempts SET status='cancelled',outcome='cancelled' WHERE id='prior'", []).unwrap();
        let offer = record_offer(&dir, "run", "assignment", "prior", 2000.0).unwrap().unwrap();
        assert_eq!(offer["state"], "cancelled");
        assert_eq!(offer["failureReason"], "cancelled");
        let reg = registry_e8();
        let pol = policy_e8("ask", 2, json!([]));
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","attemptId":"prior","action":"continue_once"}), &pol, 2001.0);
        assert_eq!(status, 409);
        assert_eq!(body["error"], "recovery_cancelled");
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","attemptId":"prior","action":"pause"}), &pol, 2002.0);
        assert_eq!(status, 409);
        assert_eq!(body["error"], "recovery_cancelled");
        assert_eq!(attempt_count(&db), 1);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn recover_completed_ledger_creates_no_offer_or_notice() {
        let dir = crate::testing::temp_dir().join(format!("team-recovery-complete-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        db.execute_batch("CREATE TABLE native_attempt_owners(attempt_id TEXT PRIMARY KEY); INSERT INTO native_attempt_owners VALUES('native'); INSERT INTO runs VALUES('run','objective','lead','build',NULL,1,0,'{}',0,0,NULL); INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,task_id,created,updated) VALUES('native','run','assignment',1,'req','prompt','research','running','task',0,0);").unwrap();
        let ledger = rusqlite::Connection::open(dir.join("executions.sqlite3")).unwrap();
        ledger.execute_batch("CREATE TABLE tasks(id TEXT, teamId TEXT, assignmentId TEXT, status TEXT); INSERT INTO tasks VALUES('task','run','assignment','completed');").unwrap();
        recover(&dir).unwrap();
        let status: String = db.query_row("SELECT status FROM attempts WHERE id='native'", [], |r| r.get(0)).unwrap();
        assert_eq!(status, "completed");
        let offers: i64 = db.query_row("SELECT count(*) FROM team_recovery_offers", [], |r| r.get(0)).unwrap_or(0);
        let notices: i64 = db.query_row("SELECT count(*) FROM events WHERE kind='owner_notice'", [], |r| r.get(0)).unwrap();
        assert_eq!(offers, 0, "completed work must not open a recovery offer");
        assert_eq!(notices, 0, "completed work must not notify the owner");
        drop(ledger);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recover_records_offer_for_failed_attempt_missing_hook() {
        let (dir, db) = recovery_fixture();
        native_prior(&db);
        db.execute("UPDATE attempts SET status='failed',outcome='confirmed_failure' WHERE id='prior'", []).unwrap();
        let ledger = rusqlite::Connection::open(dir.join("executions.sqlite3")).unwrap();
        ledger.execute_batch("CREATE TABLE IF NOT EXISTS tasks(id TEXT, teamId TEXT, assignmentId TEXT, status TEXT);").unwrap();
        recover(&dir).unwrap();
        recover(&dir).unwrap();
        let offer = fetch_offer(&db, "prior").expect("restart recreates the missing offer");
        assert_eq!(offer["state"], "needs_owner");
        assert_eq!(offer["failureReason"], "confirmed_failure");
        let notices: i64 = db.query_row("SELECT count(*) FROM team_recovery_notices WHERE attempt_id='prior'", [], |r| r.get(0)).unwrap();
        assert_eq!(notices, 1);
        drop(ledger);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn record_offer_notifies_when_offer_exists_without_notice() {
        let (dir, db) = recovery_fixture();
        db.execute("UPDATE attempts SET status='failed',outcome='confirmed_failure' WHERE id='prior'", []).unwrap();
        ensure_schema_tx(&db).unwrap();
        db.execute("INSERT INTO team_recovery_offers(attempt_id,run_id,assignment_id,state,stop_status,side_effect_status,retries_used,outcome,created,updated) VALUES('prior','run','assignment','needs_owner','unknown','none',0,'confirmed_failure',1,1)", []).unwrap();
        let offer = record_offer(&dir, "run", "assignment", "prior", 2000.0).unwrap().unwrap();
        assert_eq!(offer["failureReason"], "confirmed_failure");
        assert_eq!(offer["workspace"], worktree_str(&dir));
        let _ = record_offer(&dir, "run", "assignment", "prior", 2001.0).unwrap();
        let notices: i64 = db.query_row("SELECT count(*) FROM team_recovery_notices WHERE attempt_id='prior'", [], |r| r.get(0)).unwrap();
        let deliveries: i64 = db.query_row("SELECT count(*) FROM deliveries d JOIN events e ON e.id=d.event_id WHERE e.kind IN ('owner_notice','recovery_offer')", [], |r| r.get(0)).unwrap();
        assert_eq!(notices, 1);
        assert_eq!(deliveries, 1);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_offer_row_is_backfilled_without_rewriting_state() {
        let (dir, db) = recovery_fixture();
        db.execute_batch("DROP TABLE IF EXISTS team_recovery_offers; CREATE TABLE team_recovery_offers(attempt_id TEXT PRIMARY KEY, run_id TEXT NOT NULL, assignment_id TEXT NOT NULL, state TEXT NOT NULL, stop_status TEXT NOT NULL DEFAULT 'unknown', stop_evidence TEXT, side_effect_status TEXT NOT NULL DEFAULT 'none', side_effect_kind TEXT, retries_used INTEGER NOT NULL DEFAULT 0, successor_attempt_id TEXT, chosen_participant TEXT, chosen_agent TEXT, chosen_provider TEXT, chosen_model TEXT, session_id TEXT, authorization_generation INTEGER, outcome TEXT, created REAL NOT NULL, updated REAL NOT NULL); INSERT INTO team_recovery_offers(attempt_id,run_id,assignment_id,state,stop_status,side_effect_status,retries_used,outcome,created,updated) VALUES('prior','run','assignment','needs_owner','unknown','none',0,'uncertain',1,1);").unwrap();
        let (status, body) = list_offers(&dir, "run");
        assert_eq!(status, 200, "{body}");
        let offer = &body["offers"][0];
        assert_eq!(offer["state"], "needs_owner");
        assert_eq!(offer["stopStatus"], "unknown");
        assert_eq!(offer["failureReason"], "lost_contact");
        assert_eq!(offer["workspace"], worktree_str(&dir));
        assert_eq!(offer["proposal"]["participantId"], "worker");
        assert_eq!(offer["proposal"]["agentId"], "agent-a");
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn persisted_absent_group_and_corrupt_pgid_do_not_unlock_resume() {
        let (dir, db) = recovery_fixture();
        ensure_schema_tx(&db).unwrap();
        db.execute("INSERT INTO team_recovery_offers(attempt_id,run_id,assignment_id,state,stop_status,stop_evidence,side_effect_status,retries_used,outcome,created,updated) VALUES('prior','run','assignment','needs_owner','confirmed_stopped','process_group_absent:123','none',0,'confirmed_failure',1,1)", []).unwrap();
        assert_eq!(resume_gate_transaction(&db, "prior").unwrap().1["error"], "recovery_stop_unverified");
        db.execute("UPDATE team_execution_processes SET pgid=? WHERE attempt_id='prior'", [i64::from(i32::MAX) + 123]).unwrap();
        assert_eq!(resume_gate_transaction(&db, "prior").unwrap().1["error"], "recovery_stop_unverified");
        db.execute("DELETE FROM team_recovery_offers", []).unwrap();
        assert_eq!(resume_gate_transaction(&db, "prior").unwrap().1["error"], "recovery_stop_unverified");
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn invalid_pgid_does_not_unlock_editing_successor() {
        let (dir, db) = recovery_fixture();
        insert_process_row(&db, "prior", 0);
        let (status, body) = decide_with_policy(&dir, &registry_e8(), "run", &json!({"assignmentId":"assignment","attemptId":"prior","action":"continue_once"}), &policy_e8("ask", 2, json!([])), 2000.0);
        assert_eq!(status, 409, "{body}");
        assert_eq!(body["error"], "recovery_stop_unverified");
        assert_eq!(attempt_count(&db), 1);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn never_started_failed_attempt_can_continue_without_process_row() {
        let (dir, db) = recovery_fixture();
        db.execute("DELETE FROM team_execution_processes WHERE attempt_id='prior'", []).unwrap();
        db.execute("UPDATE attempts SET status='failed',outcome='confirmed_failure',task_id=NULL WHERE id='prior'", []).unwrap();
        let (status, body) = decide_with_policy(&dir, &registry_e8(), "run", &json!({"assignmentId":"assignment","attemptId":"prior","action":"continue_once"}), &policy_e8("ask", 2, json!([])), 2000.0);
        assert_eq!(status, 202, "{body}");
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn managed_worktree_is_allowed_when_source_repo_is_allowed() {
        let (dir, db) = recovery_fixture();
        never_started(&db, "prior");
        let source = dir.join("source");
        let reg = vec![json!({"id":"agent-a","type":"command","command":"/bin/true","communication":"poll","allowedRoots":[source.to_str().unwrap()]})];
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","attemptId":"prior","action":"continue_once"}), &policy_e8("ask", 2, json!([])), 2000.0);
        assert_eq!(status, 202, "{body}");
        assert_eq!(body["attempt"]["assignment_revision"], 1);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recovery_refuses_source_outside_allowed_roots() {
        let (dir, db) = recovery_fixture();
        never_started(&db, "prior");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let reg = vec![json!({"id":"agent-a","type":"command","command":"/bin/true","communication":"poll","allowedRoots":[outside.to_str().unwrap()]})];
        let (status, body) = decide_with_policy(&dir, &reg, "run", &json!({"assignmentId":"assignment","attemptId":"prior","action":"continue_once"}), &policy_e8("ask", 2, json!([])), 2000.0);
        assert_eq!(status, 409, "{body}");
        assert_eq!(body["error"], "workspace_not_allowed");
        assert_eq!(attempt_count(&db), 1);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

}
