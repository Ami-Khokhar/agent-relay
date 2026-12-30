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
    // #895: with an existing recovery offer, editing resume must not
    // blindly accept an owner-asserted stop or rewind the worktree to a
    // checkpoint. Verify the local writer stopped, then continue the same
    // assignment in the same workspace through the recovery path. The
    // legacy checkpoint flow below is unchanged when no offer exists.
    {
        let prior_id = prior["id"].as_str().unwrap_or("");
        let elig = crate::team_recovery::eligibility(state, run, assignment);
        if elig["exists"] == true && elig["offer"]["attemptId"] == prior_id {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
            if let Err(e) = crate::team_recovery::verify_editing_stop(state, run, assignment, prior_id, now) {
                return e;
            }
            let (status, result) = crate::team_recovery::decide(
                state,
                registry,
                run,
                &json!({"assignmentId":assignment,"attemptId":prior_id,"action":"continue_once"}),
            );
            if status != 200 && status != 202 {
                return (status, result);
            }
            let attempt = result["attempt"].clone();
            if status == 202 {
                let request = attempt["request_id"].as_str().unwrap_or("");
                let (code, submitted) = crate::team_dispatch::submit_prepared(
                    engine, state, registry, run, assignment, request, attempt.clone(), None, 0,
                );
                if code != 202 {
                    return (code, submitted);
                }
                let submitted_attempt = submitted["attempt"].clone();
                return (
                    202,
                    json!({"attempt":submitted_attempt,"revision":attempt["assignment_revision"],"priorAttempt":prior_id,"recovery":true}),
                );
            }
            return (
                200,
                json!({"attempt":attempt,"revision":attempt["assignment_revision"],"priorAttempt":prior_id,"recovery":true,"duplicate":true}),
            );
        }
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

    fn offered_editing_fixture() -> (std::path::PathBuf, rusqlite::Connection) {
        let dir = std::env::temp_dir().join(format!("team-resume895-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("team_schema.sql")).unwrap();
        let now = 1000.0f64;
        db.execute("INSERT INTO runs VALUES('run','objective','lead','build',NULL,1,0,'{}',?,?,NULL)", rusqlite::params![now, now]).unwrap();
        db.execute("INSERT INTO participants VALUES('run','worker','builder','command',NULL,'agent-a')", []).unwrap();
        db.execute("INSERT INTO assignments VALUES('assignment','run','worker','edit','[]',?,'implementation',1,'{}')", [now]).unwrap();
        db.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated,worker,authorization_generation,outcome) VALUES('prior','run','assignment',1,'request','prompt','implementation','interrupted',0,0,'worker',1,'uncertain')", []).unwrap();
        let source = dir.join("source");
        let worktree = dir.join("worktree");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        db.execute("INSERT INTO dispatch_provenance VALUES('run','assignment',1,?,?,?,?,0,?)", rusqlite::params![source.to_str().unwrap(), "basecommit", "feat/test", worktree.to_str().unwrap(), now]).unwrap();
        crate::team_recovery::record_offer(&dir, "run", "assignment", "prior", 1500.0).unwrap();
        (dir, db)
    }
    fn insert_writer(db: &rusqlite::Connection, pgid: i32) {
        db.execute_batch("CREATE TABLE IF NOT EXISTS team_execution_processes(attempt_id TEXT PRIMARY KEY, run_id TEXT NOT NULL, assignment_id TEXT NOT NULL, pid INTEGER NOT NULL, pgid INTEGER NOT NULL, started_at REAL NOT NULL);").unwrap();
        db.execute("INSERT OR REPLACE INTO team_execution_processes VALUES('prior','run','assignment',?,?,1500.0)", rusqlite::params![pgid, pgid]).unwrap();
    }
    fn spawned_sleep() -> (i32, std::process::Child) {
        use std::os::unix::process::CommandExt;
        let child = std::process::Command::new("/bin/sleep").arg("30").process_group(0).spawn().unwrap();
        (child.id() as i32, child)
    }

    #[test]
    fn resume_with_offer_and_dead_writer_continues_same_workspace() {
        let (dir, db) = offered_editing_fixture();
        let (pgid, mut child) = spawned_sleep();
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
        let _ = child.wait();
        insert_writer(&db, pgid);
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let agent = json!({"id":"agent-a","type":"command","command":"/bin/true","communication":"poll"});
        let engine = Engine::new(vec![agent.clone()], journal, &dir).unwrap();
        let (status, body) = resume_expected(
            &engine,
            &dir,
            &[agent],
            "run",
            &json!({"assignmentId":"assignment","stopStatus":"confirmed_stopped"}),
            None,
        );
        assert_eq!(status, 202, "{body}");
        assert_eq!(body["priorAttempt"], "prior");
        assert_eq!(body["revision"], 1);
        let successors: i64 = db.query_row("SELECT count(*) FROM attempts WHERE replaces_attempt_id='prior' AND assignment_revision=1", [], |r| r.get(0)).unwrap();
        assert_eq!(successors, 1, "same revision successor, no rewind or new worktree");
        let successor = body["attempt"]["id"].as_str().unwrap().to_string();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let settled: String = db.query_row("SELECT status FROM attempts WHERE id=?", [&successor], |r| r.get(0)).unwrap();
            if ["completed", "failed", "timed_out", "cancelled"].contains(&settled.as_str()) {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "successor did not settle: {settled}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(engine);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resume_with_offer_and_live_writer_is_blocked() {
        let (dir, db) = offered_editing_fixture();
        let (pgid, mut child) = spawned_sleep();
        insert_writer(&db, pgid);
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let engine = Engine::new(vec![], journal, &dir).unwrap();
        let (status, body) = resume_expected(
            &engine,
            &dir,
            &[],
            "run",
            &json!({"assignmentId":"assignment","stopStatus":"confirmed_stopped"}),
            None,
        );
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
        let _ = child.wait();
        assert_eq!(status, 409, "{body}");
        assert_eq!(body["error"], "recovery_writer_alive", "owner assertion cannot override a live writer");
        let successors: i64 = db.query_row("SELECT count(*) FROM attempts WHERE replaces_attempt_id='prior'", [], |r| r.get(0)).unwrap();
        assert_eq!(successors, 0);
        drop(engine);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
