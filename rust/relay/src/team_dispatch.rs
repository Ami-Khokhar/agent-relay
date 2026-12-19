use crate::engine::{Engine, TeamContext};
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn persist(
    state: &Path,
    run: &str,
    attempt: &str,
    task: Option<&str>,
    status: &str,
    result: Option<&Value>,
) -> Result<(), String> {
    let mut db = Connection::open_with_flags(
        state.join("teams.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|e| e.to_string())?;
    db.busy_timeout(Duration::from_secs(10))
        .map_err(|e| e.to_string())?;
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
    let changed = tx.execute("UPDATE attempts SET task_id=COALESCE(?1,task_id),status=?2,result=?3,updated=?4 WHERE id=?5 AND run_id=?6 AND status IN ('preparing','queued','running','submission_unknown') AND (status != ?2 OR (task_id IS NULL AND ?1 IS NOT NULL))", params![task,status,serialized,now,attempt,run]).map_err(|e| e.to_string())?;
    if changed == 0 {
        return tx.commit().map_err(|e| e.to_string());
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
    tx.commit().map_err(|e| e.to_string())
}
fn snapshot(state: &Path, run: &str) -> Result<Value, String> {
    let db = Connection::open_with_flags(
        state.join("teams.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|e| e.to_string())?;
    crate::teams::snapshot(&db, run, true)?.ok_or_else(|| "run not found".to_owned())
}
pub fn dispatch(
    engine: &Arc<Engine>,
    state: &Path,
    registry: &[Value],
    run: &str,
    body: &Value,
) -> (u16, Value) {
    if !body.is_object() {
        return (400, json!({"error":"invalid_request"}));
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
    let (attempt, new) =
        match crate::team_attempt::prepare(state, run, assignment, request, registry, source, base)
        {
            Ok(v) => v,
            Err(e) => return e,
        };
    if !new {
        return (200, json!({"attempt":attempt}));
    }
    let Some(id) = attempt["id"].as_str() else {
        return (
            500,
            json!({"error":"internal_error","message":"Attempt ID missing"}),
        );
    };
    let fail = |status: u16, error: &str, message: &str| {
        let result = json!({"error":error,"message":message});
        match persist(state, run, id, None, "failed", Some(&result)) {
            Ok(()) => (status, result),
            Err(e) => (500, json!({"error":"internal_error","message":e})),
        }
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
    let Some(participant) = a["participant_id"].as_str() else {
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
            let tree = provenance
                .and_then(|v| v["worktree"].as_str())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            match tree {
                Some(tree) if tree.is_absolute() && tree.is_dir() => {
                    let source = provenance
                        .and_then(|v| v["source_repo"].as_str())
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
    let mut request = json!({"agentId":p["agentId"],"input":attempt["prompt"],"requestId":request_id,"sessionId":run});
    if read_only {
        request["readOnly"] = json!(true);
    }
    let (code, task) = engine.submit_team(
        request,
        TeamContext {
            run,
            participant,
            assignment,
            attempt: id,
            cwd: worktree.as_deref(),
            source_repo: source_repo.as_deref(),
        },
    );
    let task_id = task["id"].as_str();
    if !(code == 200 || code == 202) || task_id.is_none() {
        let _ = persist(state, run, id, None, "failed", Some(&task));
        return (if code >= 400 { code } else { 502 }, task);
    }
    let task_id = task_id.unwrap().to_owned();
    let status = task["status"].as_str().unwrap_or("queued");
    if let Err(e) = persist(state, run, id, Some(&task_id), status, None) {
        return (500, json!({"error":"internal_error","message":e}));
    }
    let (engine, state, run, id, tid) = (
        engine.clone(),
        PathBuf::from(state),
        run.to_owned(),
        id.to_owned(),
        task_id.clone(),
    );
    let response = match snapshot(&state, &run) {
        Ok(v) => (
            202,
            json!({"attempt":v["attempts"].as_array().and_then(|items| items.iter().find(|a| a["id"] == id)).cloned().unwrap_or(attempt)}),
        ),
        Err(e) => (500, json!({"error":"internal_error","message":e})),
    };
    std::thread::spawn(move || {
        let mut last_status = String::new();
        for _ in 0..432000 {
            if let Some(t) = engine.task_by_id(&tid) {
                let status = t["status"].as_str().unwrap_or("queued");
                if ["completed", "failed", "cancelled", "timed_out"].contains(&status) {
                    let mut result = serde_json::Map::new();
                    for key in ["output", "error", "outputTruncated", "finishedAt"] {
                        if let Some(v) = t.get(key) {
                            result.insert(key.to_owned(), v.clone());
                        }
                    }
                    result.insert("task_status".to_owned(), json!(status));
                    let _ = persist(
                        &state,
                        &run,
                        &id,
                        Some(&tid),
                        status,
                        Some(&Value::Object(result)),
                    );
                    return;
                }
                if status == "running" && last_status != status {
                    let _ = persist(&state, &run, &id, Some(&tid), status, None);
                    last_status = status.to_owned();
                }
            } else {
                let _ = persist(
                    &state,
                    &run,
                    &id,
                    Some(&tid),
                    "interrupted",
                    Some(&json!({"error":"task_not_found"})),
                );
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let _ = persist(
            &state,
            &run,
            &id,
            Some(&tid),
            "interrupted",
            Some(&json!({"error":"monitor_timeout"})),
        );
    });
    response
}
