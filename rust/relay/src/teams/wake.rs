use crate::teams::messages::MESSAGE_KINDS;
use rusqlite::params;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    path::Path,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

const ACTIVE: &[&str] = &["preparing", "queued", "running", "submission_unknown"];
const EXPECTED: &[&str] = &[
    "assignment_active",
    "phase_gate",
    "spec_not_approved",
    "concurrency_limit",
    "agent_not_configured",
    "run_closed",
    "time_limit",
    "dependency_not_ready",
    "worktree_provenance_missing",
    "source_repo_not_allowed",
    "communication_none",
    "role_not_supported",
    "unknown_role",
    "role_delivery_unsupported",
    "team_owner_token_exposed",
];

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn skipped(reason: &str) -> Value {
    json!({"event_id": Value::Null, "assignment_id": Value::Null, "status": "skipped", "reason": reason, "attempt": Value::Null})
}

fn result(event: &str, assignment: &str, status: &str, reason: Option<&str>, attempt: Value) -> Value {
    json!({"event_id": event, "assignment_id": assignment, "status": status, "reason": reason, "attempt": attempt})
}

fn request_id(run: &str, assignment: &str, revision: i64, event: &str) -> String {
    let raw = format!("{run}\0{assignment}\0{revision}\0{event}");
    format!("wake:{:x}", Sha256::digest(raw.as_bytes()))
}

pub(crate) fn answer_requests(
    db: &rusqlite::Connection,
    run: &str,
) -> rusqlite::Result<HashSet<String>> {
    db.prepare(
        "SELECT a.id,a.revision,e.id FROM runs r JOIN events e ON e.run_id=r.id JOIN deliveries d ON d.event_id=e.id JOIN assignments a ON a.run_id=r.id AND a.participant_id=d.recipient WHERE r.id=? AND d.acknowledged IS NULL AND e.reply_to IS NOT NULL AND e.actor=r.lead AND e.created-COALESCE(r.window_started,r.created)>=json_extract(r.limits,'$.max_elapsed_seconds')",
    )?
    .query_map([run], |r| {
        let (assignment, revision, event) = (r.get::<_, String>(0)?, r.get(1)?, r.get::<_, String>(2)?);
        Ok(request_id(run, &assignment, revision, &event))
    })?
    .collect()
}

fn communication_for(registry: &[Value], agent_id: &str) -> Option<String> {
    registry.iter().find(|agent| agent["id"] == agent_id).map(|agent| {
        agent["communication"]
            .as_str()
            .unwrap_or(if agent["type"] == "http" { "none" } else { "poll" })
            .to_string()
    })
}

fn record_blocked(
    state: &Path,
    run: &str,
    participant: &str,
    assignment: &str,
    event: &str,
) -> Result<(), String> {
    let mut db = crate::teams::db::open_write(state.join(crate::stores::TEAMS)).map_err(|e| e.to_string())?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let closed: i64 = tx
        .query_row("SELECT closed FROM runs WHERE id=?", [run], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if closed != 0 {
        return Ok(());
    }
    let exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM events WHERE run_id=? AND kind='wake_blocked' AND body LIKE ?)",
            params![run, format!("%\"{event}\"%" )],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if !exists {
        let body = json!({
            "participantId": participant,
            "assignmentId": assignment,
            "eventId": event,
            "reason": "communication_none",
        })
        .to_string();
        tx.execute(
            "INSERT INTO events(id,run_id,kind,actor,body,created) VALUES(?,?,?,'relay',?,?)",
            params![uuid::Uuid::new_v4().simple().to_string(), run, "wake_blocked", body, now()],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())
}

pub fn wake(
    engine: &Arc<crate::tasks::engine::Engine>,
    state: &Path,
    registry: &[Value],
    run_id: &str,
    participant_id: Option<&str>,
) -> Vec<Value> {
    let guard = engine.update_gate.lock();
    if let Some((_, refusal)) = crate::releases::update_gate::Gate::refusal(&guard) {
        return vec![skipped(refusal["error"].as_str().unwrap_or("admission_closed"))];
    }
    let Ok(db) = crate::teams::db::open_read(state.join(crate::stores::TEAMS)) else {
        return vec![];
    };
    let late_answers = crate::teams::lead_loss::parent_expired(&db, run_id, now())
        .unwrap_or(true)
        .then(|| answer_requests(&db, run_id).unwrap_or_default());
    if late_answers.as_ref().is_some_and(HashSet::is_empty) {
        return vec![skipped("time_limit")];
    }
    let Ok(Some(view)) = crate::teams::snapshot(&db, run_id, true) else {
        return vec![];
    };
    if view["closed"] == true {
        return vec![skipped("run_closed")];
    }
    let participants = view["participants"].as_array().cloned().unwrap_or_default();
    let assignments = view["assignments"].as_array().cloned().unwrap_or_default();
    let attempts = view["attempts"].as_array().cloned().unwrap_or_default();
    let provenance = view["provenance"].as_array().cloned().unwrap_or_default();
    let mut recipients: Vec<String> = participants
        .iter()
        .filter(|p| p["role"] != "lead")
        .filter_map(|p| p["id"].as_str().map(str::to_string))
        .collect();
    recipients.sort();
    if let Some(wanted) = participant_id {
        recipients.retain(|id| id == wanted);
    }
    let mut results = Vec::new();
    for recipient in recipients {
        let Some(assignment) = assignments.iter().find(|a| a["participant_id"] == recipient) else {
            continue;
        };
        let Some(assignment_id) = assignment["id"].as_str() else {
            continue;
        };
        let revision = assignment["revision"].as_i64().unwrap_or(1);
        let Some(record) = provenance.iter().find(|p| {
            p["assignment_id"] == assignment_id && p["assignment_revision"] == revision
        }) else {
            continue;
        };
        let after_seq = record["after_seq"].as_i64().unwrap_or(0);
        let unread = view["inbox"][&recipient]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|event| {
                let event_id = event["id"].as_str().unwrap_or("");
                event["acknowledged"].is_null()
                    && MESSAGE_KINDS.contains(&event["kind"].as_str().unwrap_or(""))
                    && event["seq"].as_i64().unwrap_or(0) > after_seq
                    && late_answers.as_ref().is_none_or(|requests| {
                        requests.contains(&request_id(run_id, assignment_id, revision, event_id))
                    })
            })
            .collect::<Vec<_>>();
        if unread.is_empty() {
            continue;
        }
        let agent_id = participants
            .iter()
            .find(|p| p["id"] == recipient)
            .and_then(|p| p["agentId"].as_str())
            .unwrap_or("");
        if communication_for(registry, agent_id).as_deref() == Some("none") {
            let event_id = unread[0]["id"].as_str().unwrap_or("");
            let _ = record_blocked(state, run_id, &recipient, assignment_id, event_id);
            results.push(result(
                event_id,
                assignment_id,
                "skipped",
                Some("communication_none"),
                Value::Null,
            ));
            continue;
        }
        for event in unread {
            let event_id = event["id"].as_str().unwrap_or("");
            let wake_id = request_id(run_id, assignment_id, revision, event_id);
            if let Some(existing) = attempts.iter().find(|a| a["request_id"] == wake_id) {
                results.push(result(
                    event_id,
                    assignment_id,
                    "skipped",
                    Some("already_processed"),
                    existing.clone(),
                ));
                continue;
            }
            if attempts.iter().any(|a| {
                a["assignment_id"] == assignment_id
                    && ACTIVE.contains(&a["status"].as_str().unwrap_or(""))
            }) {
                results.push(result(
                    event_id,
                    assignment_id,
                    "skipped",
                    Some("assignment_active"),
                    Value::Null,
                ));
                break;
            }
            let mut body = json!({"assignmentId": assignment_id, "requestId": wake_id});
            if let (Some(repo), Some(commit)) = (
                record["source_repo"].as_str(),
                record["base_commit"].as_str(),
            ) {
                body["sourceRepo"] = json!(repo);
                body["baseCommit"] = json!(commit);
            }
            let (status, dispatched) =
                crate::teams::dispatch::dispatch(engine, state, registry, run_id, &body);
            if status >= 400 {
                let code = dispatched["error"].as_str().unwrap_or("dispatch_failed");
                let outcome = if EXPECTED.contains(&code) {
                    "skipped"
                } else {
                    "failed"
                };
                results.push(result(event_id, assignment_id, outcome, Some(code), Value::Null));
                break;
            }
            results.push(result(
                event_id,
                assignment_id,
                "dispatched",
                None,
                dispatched.get("attempt").cloned().unwrap_or(dispatched),
            ));
            return results;
        }
    }
    results
}

pub fn reconcile(
    engine: Arc<crate::tasks::engine::Engine>,
    state: Arc<std::path::PathBuf>,
) {
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_secs(2));
        let registry = engine.agents();
        let path = state.join(crate::stores::TEAMS);
        if !path.exists() {
            continue;
        }
        let Ok(db) = crate::teams::db::open_read(&path) else {
            continue;
        };
        let Ok(mut stmt) = db.prepare("SELECT id FROM runs WHERE closed=0") else {
            continue;
        };
        let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) else {
            continue;
        };
        let runs: Vec<String> = rows.filter_map(Result::ok).collect();
        drop(stmt);
        drop(db);
        if !runs.is_empty() {
            let guard = engine.update_gate.lock();
            if crate::releases::update_gate::Gate::refusal(&guard).is_none() {
                let _ = crate::teams::recovery::auto_resume(&engine, &state, &registry);
            }
        }
        for run in runs {
            wake(&engine, &state, &registry, &run, None);
        }
    });
}
