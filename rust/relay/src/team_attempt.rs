use rusqlite::{params, Connection, OpenFlags};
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
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(internal)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    let view = crate::teams::snapshot(&tx, run, true)
        .map_err(internal)?
        .ok_or_else(|| {
            (
                404,
                json!({"error":"run_not_found","message":"Team run was not found"}),
            )
        })?;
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
                && p.get("args")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
                && !p.get("sandbox").and_then(Value::as_bool).unwrap_or(false)
        });
        if !matches!(kind, "command" | "stdio") || !valid {
            return Err((
                400,
                json!({"error":"read_only_unsupported","message":"Research and review require a valid readOnly argument profile; native sandbox execution is unsupported"}),
            ));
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
        ["preparing", "queued", "running", "submission_unknown"]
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
    let prompt = crate::team_prompt::build(&view, a, p, communication).map_err(internal)?;
    if ["prototype", "implementation"].contains(&purpose) {
        let revision = a["revision"].as_i64().unwrap_or(1);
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
            tx.execute("INSERT INTO dispatch_provenance(run_id,assignment_id,assignment_revision,source_repo,base_commit,branch,worktree,created) VALUES(?,?,?,?,?,?,?,?)", params![run,assignment,revision,repo,commit,branch,tree.to_string_lossy(),now]).map_err(internal)?;
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    tx.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,communication,degraded,role_unresolved,created,updated) VALUES(?,?,?,?,?,?,?,'preparing',?,?,0,?,?)", params![id,run,assignment,a["revision"].as_i64().unwrap_or(1),request,prompt,purpose,communication,communication == "none",now,now]).map_err(internal)?;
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
    Ok((result, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_and_request_replay() {
        let dir = std::env::temp_dir().join(format!("team-attempt-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = Connection::open(dir.join("teams.sqlite3")).unwrap();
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
}
