use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

fn err(code: &str, message: &str) -> (u16, Value) {
    (409, json!({"error":code,"message":message}))
}
fn internal(e: impl std::fmt::Display) -> (u16, Value) {
    (
        500,
        json!({"error":"internal_error","message":e.to_string()}),
    )
}

pub fn prepare(
    state: &Path,
    run: &str,
    assignment: &str,
    request: &str,
    registry: &[Value],
    source: Option<&str>,
    base: Option<&str>,
) -> Result<(Value, bool), (u16, Value)> {
    prepare_inner(
        state, run, assignment, request, registry, source, base, None,
    )
}

pub struct Resume<'a> {
    pub prior: &'a str,
    pub provenance: &'a Value,
    pub checkpoint: &'a str,
}

#[allow(clippy::too_many_arguments)]
pub fn prepare_inner(
    state: &Path,
    run: &str,
    assignment: &str,
    request: &str,
    registry: &[Value],
    source: Option<&str>,
    base: Option<&str>,
    resume: Option<&Resume<'_>>,
) -> Result<(Value, bool), (u16, Value)> {
    if run.trim().is_empty() || assignment.trim().is_empty() || request.trim().is_empty() {
        return Err((
            400,
            json!({"error":"invalid_request_id","message":"A stable request ID is required"}),
        ));
    }
    let path = state.join("teams.sqlite3");
    if !path.exists() {
        return Err((
            404,
            json!({"error":"run_not_found","message":"Team run was not found"}),
        ));
    }
    let mut db = crate::team_db::open_write(path).map_err(internal)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    let mut view = crate::teams::snapshot(&tx, run, true)
        .map_err(internal)?
        .ok_or_else(|| {
            (
                404,
                json!({"error":"run_not_found","message":"Team run was not found"}),
            )
        })?;
    if let Some(resume) = resume {
        // Retrying a recovery whose successor already exists returns that
        // successor unchanged; the unique replaces_attempt_id index and the
        // IMMEDIATE transaction make a second successor impossible.
        if let Some(succ) = view["attempts"].as_array().and_then(|xs| {
            xs.iter()
                .find(|v| v["replaces_attempt_id"] == resume.prior)
        }) {
            return Ok((succ.clone(), false));
        }
        if let Some(e) = crate::team_recovery::resume_gate_transaction(&tx, resume.prior) { return Err(e); }
        if view["closed"] == true {
            return Err(err("run_closed", "Closed team runs cannot resume work"));
        }
        let a = view["assignments"]
            .as_array()
            .and_then(|xs| xs.iter().find(|a| a["id"] == assignment))
            .ok_or_else(|| (404, json!({"error":"assignment_not_found"})))?;
        if !["prototype", "implementation"].contains(&a["purpose"].as_str().unwrap_or("")) {
            return Err(err(
                "resume_not_editing",
                "Only editing assignments can resume",
            ));
        }
        let revision = a["revision"]
            .as_i64()
            .ok_or_else(|| internal("invalid revision"))?;
        let latest = view["attempts"]
            .as_array()
            .and_then(|xs| xs.iter().rev().find(|v| v["assignment_id"] == assignment))
            .ok_or_else(|| {
                err(
                    "resume_not_interrupted",
                    "Only an interrupted attempt can resume",
                )
            })?;
        if latest["id"] != resume.prior || latest["assignment_revision"] != revision {
            return Err(err("resume_stale", "The interrupted attempt has changed"));
        }
        if latest["status"] != "interrupted" {
            return Err(err(
                "resume_not_interrupted",
                "Only an interrupted attempt can resume",
            ));
        }
        if view["provenance"].as_array().and_then(|xs| {
            xs.iter()
                .find(|v| v["assignment_id"] == assignment && v["assignment_revision"] == revision)
        }) != Some(resume.provenance)
        {
            return Err(err("resume_stale", "The recorded provenance has changed"));
        }
        if view["attempts"].as_array().unwrap().iter().any(|v| {
            v["assignment_id"] == assignment
                && v["superseded_at"].is_null()
                && ["preparing", "queued", "running", "submission_unknown"]
                    .contains(&v["status"].as_str().unwrap_or(""))
        }) {
            return Err(err(
                "assignment_active",
                "This assignment already has an active execution",
            ));
        }
        let count = view["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "resumed" && e["assignment_id"] == assignment)
            .count() as u64;
        let limit = match view["limits"].get("max_resumes") {
            None => Some(1),
            Some(value) => value.as_u64(),
        };
        if limit.is_some_and(|limit| count >= limit) {
            return Err(err("resume_limit", "The run has reached its resume limit"));
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(internal)?
            .as_secs_f64();
        tx.execute(
            "UPDATE assignments SET revision=?,updated=? WHERE run_id=? AND id=?",
            params![revision + 1, now, run, assignment],
        )
        .map_err(internal)?;
        let body = json!({"assignmentId":assignment,"priorAttemptId":resume.prior,"priorRevision":revision,"revision":revision+1,"checkpoint":resume.checkpoint,"priorBranch":resume.provenance["branch"]}).to_string();
        tx.execute("INSERT INTO events(id,run_id,kind,actor,assignment_id,body,created) VALUES(?,?,'resumed','relay',?,?,?)", params![uuid::Uuid::new_v4().to_string(),run,assignment,body,now]).map_err(internal)?;
        view = crate::teams::snapshot(&tx, run, true)
            .map_err(internal)?
            .ok_or_else(|| internal("run disappeared"))?;
    }
    let a = view["assignments"]
        .as_array()
        .and_then(|v| v.iter().find(|a| a["id"] == assignment))
        .ok_or_else(|| {
            (
                404,
                json!({"error":"assignment_not_found","message":"Assignment was not found"}),
            )
        })?;
    let attempts = view["attempts"]
        .as_array()
        .ok_or_else(|| internal("missing attempts"))?;
    if let Some(old) = attempts.iter().find(|v| v["request_id"] == request) {
        if old["assignment_id"] != assignment || old["assignment_revision"] != a["revision"] {
            return Err(err(
                "request_id_conflict",
                "Request ID belongs to a different assignment revision",
            ));
        }
        return Ok((old.clone(), false));
    }
    if view["closed"] == true {
        return Err(err("run_closed", "Closed team runs cannot dispatch work"));
    }
    let purpose = a["purpose"].as_str().unwrap_or("");
    let phase = view["phase"].as_str().unwrap_or("");
    let prior = attempts
        .iter()
        .any(|v| v["assignment_id"] == assignment && v["assignment_revision"] == a["revision"]);
    let resumed = view["events"]
        .as_array()
        .and_then(|events| {
            events
                .iter()
                .rev()
                .find(|e| e["kind"] == "resumed" && e["assignment_id"] == assignment)
        })
        .and_then(|e| e["body"].as_str())
        .and_then(|body| serde_json::from_str::<Value>(body).ok())
        .and_then(|body| body["revision"].as_i64())
        .is_some_and(|revision| Some(revision) == a["revision"].as_i64());
    let allowed = match purpose {
        "research" => ["exploration", "specification", "review"].contains(&phase),
        "prototype" => phase == "prototype",
        "implementation" => phase == "build",
        "review" => ["build", "review"].contains(&phase),
        _ => false,
    };
    if !prior && !resumed && !allowed {
        return Err(err(
            "phase_gate",
            "Run phase does not permit this assignment purpose",
        ));
    }
    if purpose == "implementation" && view["approved"] != true {
        return Err(err(
            "spec_not_approved",
            "Implementation requires an approved specification",
        ));
    }
    let p = view["participants"]
        .as_array()
        .and_then(|v| v.iter().find(|p| p["id"] == a["participant_id"]))
        .ok_or_else(|| {
            err(
                "agent_not_configured",
                "Assignment participant has no configured agent",
            )
        })?;
    let agent = p["agentId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            err(
                "agent_not_configured",
                "Assignment participant has no configured agent",
            )
        })?;
    let entry = registry
        .iter()
        .find(|v| v["id"] == agent || v["agentId"] == agent)
        .ok_or_else(|| {
            err(
                "agent_not_configured",
                "Assignment participant has no configured agent",
            )
        })?;
    if let Some(resume) = resume {
        let point = crate::team_checkpoint::checkpoint(resume.provenance, entry).map_err(
            |(status, v)| match status {
                503 => (503, v),
                _ => (
                    409,
                    json!({"error":"resume_no_checkpoint","message":v["message"]}),
                ),
            },
        )?;
        if point["commit"] != resume.checkpoint {
            return Err(err(
                "resume_stale",
                "Checkpoint changed while preparing resume",
            ));
        }
        if !point["unsafe"].as_array().is_some_and(|a| a.is_empty()) {
            return Err(err("checkpoint_unsafe", "Checkpoint contains secret paths"));
        }
    }
    if ["research", "review"].contains(&purpose) {
        let kind = entry["type"].as_str().unwrap_or("command");
        let profile = entry["readOnly"].as_object();
        let valid = profile.is_some_and(|p| {
            p.keys()
                .all(|k| matches!(k.as_str(), "args" | "sandbox" | "inputSeparator"))
                && p.get("args")
                    .is_none_or(|v| v.as_array().is_some_and(|a| a.iter().all(Value::is_string)))
                && p.get("sandbox").is_none_or(Value::is_boolean)
                && p.get("inputSeparator")
                    .is_none_or(|v| kind == "command" && v.as_str().is_some_and(|s| !s.is_empty()))
                && (p.get("args")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
                    || p.get("sandbox") == Some(&json!(true)))
        });
        if !matches!(kind, "command" | "stdio") || !valid {
            return Err((
                400,
                json!({"error":"read_only_unsupported","message":"Research and review require a valid readOnly profile"}),
            ));
        }
        let refusal = |status, error: &str, message| Err((status, json!({"error":error,"message":message})));
        if let Some(message) = crate::engine::read_only_refusal(entry) {
            return refusal(400, "read_only_unsupported", message);
        }
        if let Some(message) = crate::engine::cwd_required(entry, None) {
            return refusal(400, "cwd_required", message);
        }
        if let Some(message) = crate::engine::team_token_refusal(entry) {
            return refusal(409, "team_owner_token_exposed", message);
        }
    }
    let communication = entry["communication"].as_str().unwrap_or(
        if entry["type"] == "http" || (entry["type"].is_null() && entry["command"].is_null()) {
            "none"
        } else {
            "poll"
        },
    );
    if !["push", "poll", "none"].contains(&communication) {
        return Err((400, json!({"error":"invalid_communication"})));
    }
    if communication == "none" && ["prototype", "implementation"].contains(&purpose) {
        return Err(err(
            "communication_none",
            "Participant cannot take editing work with communication none",
        ));
    }
    let role = crate::team_create::role_for(entry, p["role"].as_str().unwrap_or(""), true)
        .map_err(|(code, message)| err(code, &message))?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(internal)?
        .as_secs_f64();
    if let Some(max) = view["limits"]["max_elapsed_seconds"].as_f64() {
        if now
            - view["window_started"]
                .as_f64()
                .unwrap_or_else(|| view["created"].as_f64().unwrap_or(now))
            >= max
        {
            return Err(err(
                "time_limit",
                "Team run elapsed-time limit has been reached",
            ));
        }
    }
    for dep in a["dependencies"].as_array().into_iter().flatten() {
        let current = view["assignments"]
            .as_array()
            .and_then(|v| v.iter().find(|v| v["id"] == *dep));
        let ready = current.is_some_and(|d| {
            d["revision"] == a["dependency_revisions"][dep.as_str().unwrap_or("")]
                && attempts
                    .iter()
                    .rev()
                    .find(|t| {
                        t["assignment_id"] == *dep && t["assignment_revision"] == d["revision"]
                    })
                    .is_some_and(|t| t["status"] == "completed")
        });
        if !ready {
            return Err(err(
                "dependency_not_ready",
                "Assignment dependencies must complete before dispatch",
            ));
        }
    }
    let active = |v: &&Value| {
        v["superseded_at"].is_null()
            && ["preparing", "queued", "running", "submission_unknown"]
                .contains(&v["status"].as_str().unwrap_or(""))
    };
    if attempts
        .iter()
        .filter(active)
        .any(|v| v["assignment_id"] == assignment)
    {
        return Err(err(
            "assignment_active",
            "This assignment already has an active execution",
        ));
    }
    if view["limits"]["max_concurrency"]
        .as_u64()
        .is_some_and(|n| attempts.iter().filter(active).count() as u64 >= n)
    {
        return Err(err(
            "concurrency_limit",
            "Team run active attempt limit has been reached",
        ));
    }
    let prompt = crate::team_prompt::build(&view, a, p, communication, role).map_err(internal)?;
    if ["prototype", "implementation"].contains(&purpose) {
        let revision = a["revision"].as_i64().unwrap_or(1);
        let after_seq = view["events"]
            .as_array()
            .and_then(|events| events.iter().filter_map(|e| e["seq"].as_i64()).max())
            .unwrap_or(0);
        let existing = view["provenance"].as_array().and_then(|entries| {
            entries
                .iter()
                .find(|v| v["assignment_id"] == assignment && v["assignment_revision"] == revision)
        });
        let (repo, commit) = if let Some(prior) = existing {
            let repo = prior["source_repo"]
                .as_str()
                .ok_or_else(|| err("worktree_required", "Existing provenance is incomplete"))?;
            let commit = prior["base_commit"]
                .as_str()
                .ok_or_else(|| err("worktree_required", "Existing provenance is incomplete"))?;
            if source.is_some_and(|s| s != repo) || base.is_some_and(|s| s != commit) {
                return Err(err(
                    "provenance_conflict",
                    "Provenance differs from the existing assignment revision",
                ));
            }
            (repo, commit)
        } else {
            (source.filter(|s| !s.is_empty()).ok_or_else(|| (400,json!({"error":"worktree_required","message":"sourceRepo and baseCommit are required for editing work"})))?, base.filter(|s| !s.is_empty()).ok_or_else(|| (400,json!({"error":"worktree_required","message":"sourceRepo and baseCommit are required for editing work"})))?)
        };
        let (tree, branch) = crate::team_worktree::provision(
            state,
            run,
            p["id"].as_str().unwrap_or(""),
            entry,
            repo,
            commit,
            revision,
            resume.is_some() && existing.is_none(),
        )?;
        if let Some(prior) = existing {
            if prior["worktree"].as_str() != tree.to_str()
                || prior["branch"].as_str() != Some(branch.as_str())
            {
                return Err(err(
                    "provenance_conflict",
                    "Existing worktree provenance does not match",
                ));
            }
        } else {
            tx.execute("INSERT INTO dispatch_provenance(run_id,assignment_id,assignment_revision,source_repo,base_commit,branch,worktree,after_seq,created) VALUES(?,?,?,?,?,?,?,?,?)", params![run,assignment,revision,repo,commit,branch,tree.to_string_lossy(),after_seq,now]).map_err(internal)?;
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    let generation = match resume {
        Some(resume) => attempts
            .iter()
            .find(|v| v["id"] == resume.prior)
            .and_then(|v| v["authorization_generation"].as_i64())
            .unwrap_or(1)
            + 1,
        None => attempts
            .iter()
            .filter(|v| v["assignment_id"] == assignment)
            .filter_map(|v| v["authorization_generation"].as_i64())
            .max()
            .map(|g| g + 1)
            .unwrap_or(1),
    };
    let replaces = resume.map(|r| r.prior);
    tx.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,communication,degraded,role_unresolved,created,updated,worker,authorization_generation,outcome,replaces_attempt_id) VALUES(?,?,?,?,?,?,?,'preparing',?,?,?,?,?,?,?,'pending',?)", params![id,run,assignment,a["revision"].as_i64().unwrap_or(1),request,prompt,purpose,communication,communication == "none",role.is_none(),now,now,p["id"].as_str(),generation,replaces]).map_err(internal)?;
    if let Some(resume) = resume {
        // Resolve the offer while holding the same write lock as successor creation.
        let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='team_recovery_offers')", [], |r| r.get(0)).map_err(internal)?;
        if exists {
            tx.execute("UPDATE team_recovery_offers SET state='successor_created',successor_attempt_id=?,authorization_generation=?,retries_used=retries_used+1,updated=? WHERE attempt_id=?", params![id, generation, now, resume.prior]).map_err(internal)?;
        }
    }
    tx.execute(
        "CREATE TABLE IF NOT EXISTS native_attempt_owners (attempt_id TEXT PRIMARY KEY)",
        [],
    )
    .map_err(internal)?;
    tx.execute(
        "INSERT INTO native_attempt_owners(attempt_id) VALUES(?)",
        [&id],
    )
    .map_err(internal)?;
    let body = json!({"attemptId":id,"assignmentId":assignment,"requestId":request,"status":"preparing","taskId":null}).to_string();
    tx.execute(
        "INSERT INTO events(id,run_id,kind,actor,body,created) VALUES(?,?,'attempt','relay',?,?)",
        params![uuid::Uuid::new_v4().to_string(), run, body, now],
    )
    .map_err(internal)?;
    tx.execute("UPDATE runs SET updated=? WHERE id=?", params![now, run])
        .map_err(internal)?;
    let result = crate::teams::snapshot(&tx, run, true)
        .map_err(internal)?
        .unwrap()["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == id)
        .unwrap()
        .clone();
    tx.commit().map_err(internal)?;
    let trigger = if resume.is_some() { "resume" } else { "dispatch" };
    let _ = crate::team_checkpoint::capture_event(
        state, run, assignment, Some(&id), trigger, now, &json!({}),
    );
    Ok((result, true))
}

/// Create the single authorized successor for a prior attempt (#878).
///
/// The successor keeps the same assignment (task) id, revision, lineage,
/// dependencies and subscriptions; only the attempt identity changes, with
/// `authorization_generation` incremented and `replaces_attempt_id` linking
/// back to the prior attempt. The prior attempt is marked superseded in the
/// same IMMEDIATE transaction, so its late results can no longer commit
/// (see `team_dispatch::persist_with_generation`). Retrying recovery, or
/// racing two recovery requests, returns the existing successor instead of
/// creating a duplicate. A succeeded prior attempt cannot be superseded.
/// The new attempt's prompt is built exactly as a fresh dispatch would be;
/// no prompt or result is copied into history beyond the attempt row itself
/// and the `attempt` event carries ids/status only.
pub fn supersede(
    state: &Path,
    run: &str,
    assignment: &str,
    prior_attempt: &str,
    request: &str,
    registry: &[Value],
) -> Result<(Value, bool), (u16, Value)> {
    if run.trim().is_empty() || assignment.trim().is_empty() || prior_attempt.trim().is_empty() || request.trim().is_empty() {
        return Err((400, json!({"error":"invalid_request_id","message":"A stable request ID is required"})));
    }
    let path = state.join("teams.sqlite3");
    if !path.exists() {
        return Err((404, json!({"error":"run_not_found","message":"Team run was not found"})));
    }
    let mut db = crate::team_db::open_write(&path).map_err(internal)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(internal)?;
    let view = crate::teams::snapshot(&tx, run, true).map_err(internal)?.ok_or_else(|| (404, json!({"error":"run_not_found","message":"Team run was not found"})))?;
    let attempts = view["attempts"].as_array().ok_or_else(|| internal("missing attempts"))?;
    if let Some(succ) = attempts.iter().find(|v| v["replaces_attempt_id"] == prior_attempt) {
        return Ok((succ.clone(), false));
    }
    let prior = attempts.iter().find(|v| v["id"] == prior_attempt && v["assignment_id"] == assignment).ok_or_else(|| (404, json!({"error":"attempt_not_found","message":"Prior attempt was not found for this assignment"})))?;
    if prior["outcome"] == "succeeded" || prior["status"] == "completed" {
        return Err(err("attempt_already_succeeded", "A succeeded attempt cannot be superseded"));
    }
    if !prior["superseded_at"].is_null() {
        return Err(err("attempt_superseded", "Prior attempt is already superseded with no successor recorded"));
    }
    if view["closed"] == true {
        return Err(err("run_closed", "Closed team runs cannot create a successor attempt"));
    }
    let a = view["assignments"].as_array().and_then(|v| v.iter().find(|v| v["id"] == assignment)).ok_or_else(|| (404, json!({"error":"assignment_not_found","message":"Assignment was not found"})))?;
    let p = view["participants"].as_array().and_then(|v| v.iter().find(|p| p["id"] == a["participant_id"])).ok_or_else(|| err("agent_not_configured", "Assignment participant has no configured agent"))?;
    let agent = p["agentId"].as_str().unwrap_or("");
    let entry = registry.iter().find(|v| v["id"] == agent || v["agentId"] == agent);
    let role = entry.and_then(|e| crate::team_create::role_for(e, p["role"].as_str().unwrap_or(""), true).ok()).flatten();
    let communication = entry.and_then(|e| e["communication"].as_str()).unwrap_or("poll");
    let prompt = crate::team_prompt::build(&view, a, p, communication, role).map_err(internal)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(internal)?.as_secs_f64();
    let generation = prior["authorization_generation"].as_i64().unwrap_or(1) + 1;
    let revision = prior["assignment_revision"].as_i64().unwrap_or_else(|| a["revision"].as_i64().unwrap_or(1));
    let id = uuid::Uuid::new_v4().to_string();
    // Mark the prior attempt superseded first so no commit path can land a
    // late result from it after this transaction, then insert the successor.
    tx.execute("UPDATE attempts SET superseded_at=?,updated=?,outcome=CASE WHEN outcome='pending' THEN 'uncertain' ELSE outcome END WHERE id=? AND run_id=? AND superseded_at IS NULL", params![now,now,prior_attempt,run]).map_err(internal)?;
    tx.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,communication,degraded,role_unresolved,created,updated,worker,authorization_generation,outcome,replaces_attempt_id) VALUES(?,?,?,?,?,?,?,'preparing',?,?,?,?,?,?,?,'pending',?)", params![id,run,assignment,revision,request,prompt,prior["purpose"].as_str().unwrap_or(""),communication,communication=="none",role.is_none(),now,now,p["id"].as_str(),generation,prior_attempt]).map_err(internal)?;
    tx.execute("CREATE TABLE IF NOT EXISTS native_attempt_owners (attempt_id TEXT PRIMARY KEY)", []).map_err(internal)?;
    tx.execute("INSERT INTO native_attempt_owners(attempt_id) VALUES(?)", [&id]).map_err(internal)?;
    let body = json!({"attemptId":id,"assignmentId":assignment,"requestId":request,"status":"preparing","taskId":null,"replacesAttemptId":prior_attempt,"authorizationGeneration":generation}).to_string();
    tx.execute("INSERT INTO events(id,run_id,kind,actor,body,created) VALUES(?,?,'attempt','relay',?,?)", params![uuid::Uuid::new_v4().to_string(),run,body,now]).map_err(internal)?;
    tx.execute("UPDATE runs SET updated=? WHERE id=?", params![now,run]).map_err(internal)?;
    let result = crate::teams::snapshot(&tx, run, true).map_err(internal)?.unwrap()["attempts"].as_array().unwrap().iter().find(|v| v["id"] == id).unwrap().clone();
    tx.commit().map_err(internal)?;
    Ok((result, true))
}

pub fn abort_resume(
    state: &Path,
    run: &str,
    assignment: &str,
    attempt: &str,
    revision: i64,
    resume: &Resume<'_>,
) -> Result<bool, String> {
    let mut db =
        crate::team_db::open_write(state.join("teams.sqlite3")).map_err(|e| e.to_string())?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let valid: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM assignments a JOIN attempts t ON t.assignment_id=a.id AND t.run_id=a.run_id WHERE a.run_id=? AND a.id=? AND a.revision=? AND t.id=? AND t.assignment_revision=? AND t.task_id IS NULL AND t.status IN ('preparing','failed') AND EXISTS (SELECT 1 FROM dispatch_provenance p WHERE p.run_id=a.run_id AND p.assignment_id=a.id AND p.assignment_revision=a.revision AND p.source_repo=? AND p.base_commit=?) AND EXISTS (SELECT 1 FROM attempts prior WHERE prior.run_id=a.run_id AND prior.assignment_id=a.id AND prior.id=? AND prior.assignment_revision=a.revision-1 AND prior.status='interrupted') AND NOT EXISTS (SELECT 1 FROM attempts other WHERE other.run_id=a.run_id AND other.assignment_id=a.id AND other.assignment_revision=a.revision AND other.id != t.id))", params![run,assignment,revision,attempt,revision,resume.provenance["source_repo"].as_str(),resume.checkpoint,resume.prior], |r| r.get(0)).map_err(|e| e.to_string())?;
    if !valid {
        return Ok(false);
    }
    let event: Option<String> = tx.query_row("SELECT id FROM events WHERE run_id=? AND assignment_id=? AND kind='resumed' AND json_extract(body,'$.revision')=? AND json_extract(body,'$.priorAttemptId')=? AND json_extract(body,'$.checkpoint')=? ORDER BY seq DESC LIMIT 1", params![run,assignment,revision,resume.prior,resume.checkpoint], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
    let Some(event) = event else {
        return Ok(false);
    };
    let has_offers: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='team_recovery_offers')", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if has_offers {
        tx.execute("UPDATE team_recovery_offers SET state='needs_owner',successor_attempt_id=NULL,authorization_generation=NULL,retries_used=MAX(retries_used-1,0) WHERE attempt_id=? AND state='successor_created' AND successor_attempt_id=?", params![resume.prior, attempt]).map_err(|e| e.to_string())?;
    }
    tx.execute("DELETE FROM events WHERE run_id=? AND kind='attempt' AND json_extract(body,'$.attemptId')=?", params![run,attempt]).map_err(|e| e.to_string())?;
    tx.execute(
        "DELETE FROM native_attempt_owners WHERE attempt_id=?",
        [attempt],
    )
    .map_err(|e| e.to_string())?;
    tx.execute(
        "DELETE FROM attempts WHERE id=? AND run_id=?",
        params![attempt, run],
    )
    .map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM dispatch_provenance WHERE run_id=? AND assignment_id=? AND assignment_revision=?", params![run,assignment,revision]).map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM events WHERE id=?", [event])
        .map_err(|e| e.to_string())?;
    tx.execute(
        "UPDATE assignments SET revision=? WHERE run_id=? AND id=? AND revision=?",
        params![revision - 1, run, assignment, revision],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn admission_and_request_replay() {
        let dir = std::env::temp_dir().join(format!("team-attempt-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("team_schema.sql")).unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        db.execute(
            "INSERT INTO runs VALUES('run','objective','lead','build',NULL,1,0,'{}',?,?,NULL)",
            params![now, now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO participants VALUES('run','worker','worker','command',NULL,'agent')",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO assignments VALUES('assignment','run','worker','do work','[]',?,'research',1,'{}')", [now]).unwrap();
        let registry =
            vec![json!({"id":"agent", "type":"command", "readOnly":{"args":["--read-only"]}})];
        assert_eq!(
            prepare(&dir, "run", "assignment", "request", &registry, None, None)
                .unwrap_err()
                .1["error"],
            "phase_gate"
        );
        db.execute("UPDATE runs SET phase='exploration' WHERE id='run'", [])
            .unwrap();
        let (created, is_new) =
            prepare(&dir, "run", "assignment", "request", &registry, None, None).unwrap();
        assert!(is_new);
        assert_eq!(created["status"], "preparing");
        let (replayed, is_new) =
            prepare(&dir, "run", "assignment", "request", &registry, None, None).unwrap();
        assert!(!is_new);
        assert_eq!(created["id"], replayed["id"]);
        db.execute(
            "UPDATE assignments SET revision=2 WHERE id='assignment'",
            [],
        )
        .unwrap();
        assert_eq!(
            prepare(&dir, "run", "assignment", "request", &registry, None, None)
                .unwrap_err()
                .1["error"],
            "request_id_conflict"
        );
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn supersede_state() -> (PathBuf, rusqlite::Connection) {
        let dir = std::env::temp_dir().join(format!("team-supersede-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("team_schema.sql")).unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64();
        db.execute("INSERT INTO runs VALUES('run','objective','lead','build',NULL,1,0,'{}',?,?,NULL)", params![now, now]).unwrap();
        db.execute("INSERT INTO participants VALUES('run','worker','worker','command',NULL,'agent')", []).unwrap();
        db.execute("INSERT INTO assignments VALUES('assignment','run','worker','do work','[]',?,'implementation',3,'{}')", [now]).unwrap();
        db.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,task_id,created,updated,worker,authorization_generation,outcome) VALUES('old','run','assignment',3,'req-old','secret prompt','implementation','running','task-old',?,?, 'worker',1,'pending')", params![now, now]).unwrap();
        db.execute("INSERT INTO events(id,run_id,kind,actor,recipient,assignment_id,body,created) VALUES('sub','run','message','lead','worker','assignment','watch this task',?)", [now]).unwrap();
        db.execute("INSERT INTO deliveries(event_id,recipient) VALUES('sub','worker')", []).unwrap();
        (dir, db)
    }

    fn registry() -> Vec<Value> { vec![json!({"id":"agent","type":"command"})] }

    #[test]
    fn supersede_rejects_late_old_result_and_successor_commits() {
        let (dir, db) = supersede_state();
        let (succ, is_new) = supersede(&dir, "run", "assignment", "old", "req-succ", &registry()).unwrap();
        assert!(is_new);
        assert_eq!(succ["replaces_attempt_id"], "old");
        assert_eq!(succ["authorization_generation"], 2);
        assert_eq!(succ["worker"], "worker");
        assert_eq!(succ["assignment_id"], "assignment");
        assert_eq!(succ["assignment_revision"], 3);
        assert_eq!(succ["outcome"], "pending");
        let succ_id = succ["id"].as_str().unwrap().to_string();
        // Retry of the same recovery returns the existing successor.
        let (retry, is_new) = supersede(&dir, "run", "assignment", "old", "req-succ", &registry()).unwrap();
        assert!(!is_new);
        assert_eq!(retry["id"], succ["id"]);
        // Late result from the superseded attempt is atomically rejected:
        // no status/result/outcome change and no new event carrying it.
        let events_before: i64 = db.query_row("SELECT count(*) FROM events", [], |r| r.get(0)).unwrap();
        crate::team_dispatch::persist(&dir, "run", "old", None, "completed", Some(&json!({"output":"late"}))).unwrap();
        crate::team_dispatch::persist_with_generation(&dir, "run", "old", Some(1), None, "completed", Some(&json!({"output":"late"})), std::time::Duration::from_secs(10)).unwrap();
        let old: (String, Option<String>, String, Option<f64>) = db.query_row("SELECT status,result,outcome,superseded_at FROM attempts WHERE id='old'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
        assert_eq!(old.0, "running");
        assert_eq!(old.1, None);
        assert_eq!(old.2, "uncertain");
        assert!(old.3.is_some());
        let events_after: i64 = db.query_row("SELECT count(*) FROM events", [], |r| r.get(0)).unwrap();
        assert_eq!(events_before, events_after);
        // Generation-stale commit from the successor itself is also rejected.
        crate::team_dispatch::persist_with_generation(&dir, "run", &succ_id, Some(1), None, "completed", Some(&json!({"output":"stale gen"})), std::time::Duration::from_secs(10)).unwrap();
        let succ_status: String = db.query_row("SELECT status FROM attempts WHERE id=?", [&succ_id], |r| r.get(0)).unwrap();
        assert_eq!(succ_status, "preparing");
        // The one authorized successor commits normally.
        crate::team_dispatch::persist_with_generation(&dir, "run", &succ_id, Some(2), None, "completed", Some(&json!({"output":"done"})), std::time::Duration::from_secs(10)).unwrap();
        let (status, outcome): (String, String) = db.query_row("SELECT status,outcome FROM attempts WHERE id=?", [&succ_id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((status.as_str(), outcome.as_str()), ("completed", "succeeded"));
        // Task identity, lineage and subscriptions are untouched, and no
        // event copies the raw prompt of either attempt.
        let assignment: (String, String, i64) = db.query_row("SELECT id,dependencies,revision FROM assignments WHERE run_id='run'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!(assignment, ("assignment".to_string(), "[]".to_string(), 3));
        let deliveries: i64 = db.query_row("SELECT count(*) FROM deliveries WHERE event_id='sub' AND recipient='worker'", [], |r| r.get(0)).unwrap();
        assert_eq!(deliveries, 1);
        let prompts_in_events: i64 = db.query_row("SELECT count(*) FROM events WHERE body LIKE '%secret prompt%'", [], |r| r.get(0)).unwrap();
        assert_eq!(prompts_in_events, 0);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_supersede_creates_exactly_one_successor() {
        let (dir, db) = supersede_state();
        drop(db);
        let mut handles = Vec::new();
        for request in ["req-a", "req-b"] {
            let dir = dir.clone();
            handles.push(std::thread::spawn(move || supersede(&dir, "run", "assignment", "old", request, &registry()).map(|(v, _)| v["id"].as_str().unwrap().to_string())));
        }
        let ids: Vec<String> = handles.into_iter().map(|h| h.join().unwrap().unwrap()).collect();
        assert_eq!(ids[0], ids[1]);
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        let successors: i64 = db.query_row("SELECT count(*) FROM attempts WHERE replaces_attempt_id='old'", [], |r| r.get(0)).unwrap();
        assert_eq!(successors, 1);
        let total: i64 = db.query_row("SELECT count(*) FROM attempts", [], |r| r.get(0)).unwrap();
        assert_eq!(total, 2);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn restart_after_supersede_still_rejects_old_result() {
        let (dir, db) = supersede_state();
        let (succ, _) = supersede(&dir, "run", "assignment", "old", "req-succ", &registry()).unwrap();
        drop(db);
        // Simulate a restart: only a fresh connection sees the transition.
        let db = crate::team_db::open_write(dir.join("teams.sqlite3")).unwrap();
        let (gen, superseded): (i64, Option<f64>) = db.query_row("SELECT authorization_generation,superseded_at FROM attempts WHERE id='old'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(gen, 1);
        assert!(superseded.is_some());
        crate::team_dispatch::persist(&dir, "run", "old", None, "completed", Some(&json!({"output":"late after restart"}))).unwrap();
        let status: String = db.query_row("SELECT status FROM attempts WHERE id='old'", [], |r| r.get(0)).unwrap();
        assert_eq!(status, "running");
        let succ_row: (i64, String) = db.query_row("SELECT authorization_generation,status FROM attempts WHERE id=?", [succ["id"].as_str().unwrap()], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(succ_row, (2, "preparing".to_string()));
        let history: i64 = db.query_row("SELECT count(*) FROM attempts", [], |r| r.get(0)).unwrap();
        assert_eq!(history, 2);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
