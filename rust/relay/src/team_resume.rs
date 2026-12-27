use crate::engine::Engine;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::Arc};

pub fn resume(
    engine: &Arc<Engine>,
    state: &Path,
    registry: &[Value],
    run: &str,
    body: &Value,
) -> (u16, Value) {
    resume_expected(engine, state, registry, run, body, None)
}

pub(crate) fn resume_expected(
    engine: &Arc<Engine>,
    state: &Path,
    registry: &[Value],
    run: &str,
    body: &Value,
    expected: Option<&str>,
) -> (u16, Value) {
    let Some(assignment) = body.get("assignmentId").and_then(Value::as_str) else {
        return (400, json!({"error":"invalid_request"}));
    };
    let db = match crate::team_db::open_read(state.join("teams.sqlite3")) {
        Ok(db) => db,
        Err(_) => return (404, json!({"error":"run_not_found"})),
    };
    let view = match crate::teams::snapshot(&db, run, true) {
        Ok(Some(v)) => v,
        Ok(None) => return (404, json!({"error":"run_not_found"})),
        Err(e) => return (500, json!({"error":"internal_error","message":e})),
    };
    let Some(a) = view["assignments"]
        .as_array()
        .and_then(|xs| xs.iter().find(|v| v["id"] == assignment))
    else {
        return (404, json!({"error":"assignment_not_found"}));
    };
    if !["prototype", "implementation"].contains(&a["purpose"].as_str().unwrap_or("")) {
        return (409, json!({"error":"resume_not_editing"}));
    }
    let Some(provenance) = view["provenance"].as_array().and_then(|xs| {
        xs.iter()
            .find(|v| v["assignment_id"] == assignment && v["assignment_revision"] == a["revision"])
    }) else {
        return (409, json!({"error":"resume_provenance_missing"}));
    };
    let Some(prior) = view["attempts"]
        .as_array()
        .and_then(|xs| xs.iter().rev().find(|v| v["assignment_id"] == assignment))
    else {
        return (409, json!({"error":"resume_not_interrupted"}));
    };
    if expected.is_some_and(|id| prior["id"] != id) {
        return (409, json!({"error":"resume_stale"}));
    }
    if prior["status"] != "interrupted" {
        return (409, json!({"error":"resume_not_interrupted"}));
    }
    // Recovery safety gate (#879): cancellation, ambiguous side effects,
    // retry exhaustion and unconfirmed stop refuse resume when a recovery
    // offer exists. An owner body may assert stop confirmation here.
    {
        let prior_id = prior["id"].as_str().unwrap_or("");
        if let Some(stop) = body.get("stopStatus").and_then(Value::as_str) {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
            if crate::team_recovery::apply_stop_status(state, run, assignment, prior_id, stop, body.get("stopEvidence").and_then(Value::as_str), now).is_err() {
                return (400, json!({"error":"invalid_stop_status"}));
            }
        }
        if let Some(e) = crate::team_recovery::resume_gate(state, run, assignment, prior_id, expected.is_some()) {
            return e;
        }
    }
    let (status, inspected) = crate::team_checkpoint::inspect(state, registry, run, body);
    if status != 200 {
        return if status == 400 {
            (
                409,
                json!({"error":"resume_no_checkpoint","message":inspected["message"]}),
            )
        } else {
            (status, inspected)
        };
    }
    let point = &inspected["checkpoint"];
    if !point["unsafe"].as_array().is_some_and(|a| a.is_empty()) {
        return (409, json!({"error":"checkpoint_unsafe"}));
    }
    if point["commit"] == provenance["base_commit"] {
        return (409, json!({"error":"checkpoint_missing"}));
    }
    let Some(commit) = point["commit"].as_str() else {
        return (500, json!({"error":"internal_error"}));
    };
    let Some(prior_id) = prior["id"].as_str() else {
        return (500, json!({"error":"internal_error"}));
    };
    let request = format!(
        "resume:{:x}",
        Sha256::digest(format!("{run}\0{assignment}\0{prior_id}\0{commit}").as_bytes())
    );
    let dispatch = json!({"assignmentId":assignment,"requestId":request,"sourceRepo":provenance["source_repo"],"baseCommit":commit});
    let resume = crate::team_attempt::Resume {
        prior: prior_id,
        provenance,
        checkpoint: commit,
    };
    let (status, result) = crate::team_dispatch::dispatch_inner(
        engine,
        state,
        registry,
        run,
        &dispatch,
        Some(&resume),
    );
    if status != 200 && status != 202 {
        return (status, result);
    }
    if let Some(succ) = result["attempt"]["id"].as_str() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        let _ = crate::team_recovery::note_successor(state, run, assignment, prior_id, succ, now);
    }
    (
        202,
        json!({"attempt":result["attempt"],"checkpoint":commit,"revision":result["attempt"]["assignment_revision"],"priorAttempt":prior_id}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_refuses_a_prior_attempt_that_is_no_longer_the_latest() {
        let dir = std::env::temp_dir().join(format!("team-resume-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("team_schema.sql")).unwrap();
        db.execute_batch("INSERT INTO runs VALUES('run','objective','lead','build',NULL,1,0,'{}',0,0,NULL); INSERT INTO assignments(id,run_id,participant_id,text,dependencies,updated) VALUES('assignment','run','codex','edit','[]',0); INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated) VALUES('latest','run','assignment',1,'request','prompt','implementation','interrupted',0,0); INSERT INTO dispatch_provenance(run_id,assignment_id,assignment_revision,created) VALUES('run','assignment',1,0);").unwrap();
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let engine = Engine::new(vec![], journal, &dir).unwrap();

        let (status, body) = resume_expected(
            &engine,
            &dir,
            &[],
            "run",
            &json!({"assignmentId":"assignment"}),
            Some("inspected"),
        );

        assert_eq!((status, body), (409, json!({"error":"resume_stale"})));
        let attempts: (i64, i64) = db
            .query_row(
                "SELECT (SELECT COUNT(*) FROM attempts),(SELECT revision FROM assignments)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(attempts, (1, 1));
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
