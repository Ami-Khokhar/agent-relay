//! Lead disappearance (#882/E9): durable lead lifecycle, independent
//! continuation of already-authorized work, replacement-lead transfer, honest
//! remote-stop reporting, and deduped owner notices.
//!
//! Owns lazy tables `e9_lead_state`, `e9_assignment_authority`,
//! `e9_continuations`, `e9_owner_notices`, `e9_remote_stops` (created
//! idempotently here, never in team_schema.sql/team_db.rs). Notices are also
//! written as `events` rows with recipient `"owner"` plus a `deliveries` row,
//! so the existing owner inbox (`delivery peek/claim --recipient @owner`)
//! sees them, and are listed by the owner-only lead-notices route. Notice
//! bodies carry ids and the next action only, never prompts or results.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

fn now_f() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn err(status: u16, code: &str, message: &str) -> (u16, Value) {
    (status, json!({"error":code,"message":message}))
}
type Res<T> = Result<T, String>;

pub fn ensure(db: &Connection) -> Res<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS e9_lead_state(run_id TEXT PRIMARY KEY, lead TEXT NOT NULL, generation INTEGER NOT NULL DEFAULT 1, status TEXT NOT NULL DEFAULT 'active', previous_lead TEXT, abandoned_expires_at REAL, updated REAL NOT NULL);
         CREATE TABLE IF NOT EXISTS e9_assignment_authority(assignment_id TEXT PRIMARY KEY, run_id TEXT NOT NULL, independent_completion INTEGER NOT NULL DEFAULT 0, created REAL NOT NULL);
         CREATE TABLE IF NOT EXISTS e9_continuations(assignment_id TEXT NOT NULL, attempt_id TEXT NOT NULL, run_id TEXT NOT NULL, request_id TEXT, created REAL NOT NULL, PRIMARY KEY(assignment_id,attempt_id));
         CREATE TABLE IF NOT EXISTS e9_owner_notices(id TEXT PRIMARY KEY, run_id TEXT NOT NULL, dedup_key TEXT NOT NULL, kind TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'open', assignment_id TEXT, attempt_id TEXT, body TEXT NOT NULL, created REAL NOT NULL, dismissed_at REAL, UNIQUE(run_id,dedup_key));
         CREATE TABLE IF NOT EXISTS e9_remote_stops(attempt_id TEXT PRIMARY KEY, run_id TEXT NOT NULL, assignment_id TEXT, state TEXT NOT NULL, confirmed INTEGER NOT NULL DEFAULT 0, updated REAL NOT NULL);",
    )
    .map_err(|e| e.to_string())
}

#[derive(Clone)]
struct LeadState {
    lead: String,
    generation: i64,
    status: String,
    previous_lead: Option<String>,
    abandoned_expires_at: Option<f64>,
}

fn load_or_create(db: &Connection, run: &str, now: f64) -> Res<Option<LeadState>> {
    ensure(db)?;
    let row = db
        .query_row(
            "SELECT lead,generation,status,previous_lead,abandoned_expires_at FROM e9_lead_state WHERE run_id=?",
            [run],
            |r| {
                Ok(LeadState {
                    lead: r.get(0)?,
                    generation: r.get(1)?,
                    status: r.get(2)?,
                    previous_lead: r.get(3)?,
                    abandoned_expires_at: r.get(4)?,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())?;
    if let Some(ls) = row {
        return Ok(Some(ls));
    }
    let lead: Option<String> = db
        .query_row("SELECT lead FROM runs WHERE id=?", [run], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;
    let Some(lead) = lead else { return Ok(None) };
    db.execute(
        "INSERT OR IGNORE INTO e9_lead_state(run_id,lead,generation,status,updated) VALUES(?, ?,1,'active',?)",
        params![run, lead, now],
    )
    .map_err(|e| e.to_string())?;
    Ok(Some(LeadState {
        lead,
        generation: 1,
        status: "active".into(),
        previous_lead: None,
        abandoned_expires_at: None,
    }))
}

fn lead_json(ls: &LeadState) -> Value {
    json!({"participantId":ls.lead,"generation":ls.generation,"status":ls.status,
           "previousLead":ls.previous_lead,"abandonedExpiresAt":ls.abandoned_expires_at})
}

/// Original authority is recorded at assignment time only. Recovery and lead
/// loss never call this, so the value is never widened after the fact.
pub fn record_assignment_authority(
    db: &Connection,
    run: &str,
    assignment: &str,
    independent: bool,
    now: f64,
) -> Res<()> {
    ensure(db)?;
    db.execute(
        "INSERT INTO e9_assignment_authority(assignment_id,run_id,independent_completion,created) VALUES(?,?,?,?) ON CONFLICT(assignment_id) DO UPDATE SET independent_completion=excluded.independent_completion,run_id=excluded.run_id",
        params![assignment, run, independent as i64, now],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn parent_expired(db: &Connection, run: &str, now: f64) -> Res<bool> {
    let row: Option<(String, f64, Option<f64>)> = db
        .query_row(
            "SELECT limits,created,window_started FROM runs WHERE id=?",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let Some((limits, created, window)) = row else {
        return Ok(false);
    };
    let limits: Value = serde_json::from_str(&limits).unwrap_or(Value::Null);
    Ok(limits
        .get("max_elapsed_seconds")
        .and_then(Value::as_f64)
        .is_some_and(|max| now - window.unwrap_or(created) >= max))
}

/// Pure generation check on any connection. Legacy runs with no e9 row are
/// generation 1. A supplied generation that differs is stale.
pub fn check_generation(db: &Connection, run: &str, generation: Option<i64>) -> Result<(), (u16, Value)> {
    let Some(generation) = generation else {
        return Ok(());
    };
    ensure(db).map_err(|_| err(500, "internal_error", "Lead state unavailable"))?;
    let current: Option<i64> = db
        .query_row(
            "SELECT generation FROM e9_lead_state WHERE run_id=?",
            [run],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| err(500, "internal_error", "Lead state unavailable"))?;
    if generation != current.unwrap_or(1) {
        return Err(err(
            409,
            "stale_lead_generation",
            "Lead generation is stale; a replacement lead holds authority",
        ));
    }
    Ok(())
}

/// Gate for new dispatch/assignment work: stale generation, owner
/// cancellation and lead absence refuse, and expired parent authority
/// refuses every request that does not carry the owner's answer.
pub fn check_new_work(
    db: &Connection,
    run: &str,
    generation: Option<i64>,
    request: Option<&str>,
    now: f64,
) -> Result<(), (u16, Value)> {
    check_generation(db, run, generation)?;
    ensure(db).map_err(|_| err(500, "internal_error", "Lead state unavailable"))?;
    let status: Option<String> = db
        .query_row(
            "SELECT status FROM e9_lead_state WHERE run_id=?",
            [run],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| err(500, "internal_error", "Lead state unavailable"))?;
    match status.as_deref() {
        Some("owner_cancelled") => {
            return Err(err(409, "lead_cancelled", "Owner cancelled this run; recovery is blocked"))
        }
        Some("disconnected") | Some("lead_failed") => {
            return Err(err(409, "lead_unavailable", "Lead is unavailable; no new work may be dispatched"))
        }
        _ => {}
    }
    check_time_limit(db, run, request, now)
}

pub fn check_time_limit(
    db: &Connection,
    run: &str,
    request: Option<&str>,
    now: f64,
) -> Result<(), (u16, Value)> {
    let unavailable = |_| err(500, "internal_error", "Team time limit unavailable");
    if !parent_expired(db, run, now).map_err(unavailable)? {
        return Ok(());
    }
    let answers = crate::team_wake::answer_requests(db, run).map_err(|e| unavailable(e.to_string()))?;
    if request.is_some_and(|request| answers.contains(request)) {
        return Ok(());
    }
    Err(err(409, "time_limit", "Team run elapsed-time limit has been reached"))
}

pub fn check_dispatch_allowed(state: &Path, run: &str, body: &Value, now: f64) -> Result<(), (u16, Value)> {
    let path = state.join("teams.sqlite3");
    if !path.exists() {
        return Ok(());
    }
    let generation = match body.get("leadGeneration") {
        None => None,
        Some(v) => match v.as_i64() {
            Some(g) => Some(g),
            None => return Err(err(400, "invalid_request", "leadGeneration must be an integer")),
        },
    };
    let db = crate::team_db::open_write(path).map_err(|_| err(500, "internal_error", "Lead state unavailable"))?;
    check_new_work(&db, run, generation, body["requestId"].as_str(), now)
}

fn create_notice(
    db: &Connection,
    run: &str,
    dedup_key: &str,
    kind: &str,
    assignment: Option<&str>,
    attempt: Option<&str>,
    next_action: &str,
    extra: Value,
    now: f64,
) -> Res<bool> {
    ensure(db)?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    let mut body = json!({"runId":run,"kind":kind,"assignmentId":assignment,"attemptId":attempt,"nextAction":next_action});
    if let Some(extra) = extra.as_object() {
        for (k, v) in extra {
            body[k.clone()] = v.clone();
        }
    }
    let inserted = db
        .execute(
            "INSERT OR IGNORE INTO e9_owner_notices(id,run_id,dedup_key,kind,assignment_id,attempt_id,body,created) VALUES(?,?,?,?,?,?,?,?)",
            params![id, run, dedup_key, kind, assignment, attempt, body.to_string(), now],
        )
        .map_err(|e| e.to_string())?;
    if inserted == 0 {
        return Ok(false);
    }
    let mut event_body = body.clone();
    event_body["noticeId"] = json!(id);
    event_body["dedupKey"] = json!(dedup_key);
    db.execute(
        "INSERT INTO events(id,run_id,kind,actor,recipient,assignment_id,body,created) VALUES(?,?,'owner_notice','relay','owner',?,?,?)",
        params![id, run, assignment, event_body.to_string(), now],
    )
    .map_err(|e| e.to_string())?;
    db.execute(
        "INSERT OR IGNORE INTO deliveries(event_id,recipient) VALUES(?,'owner')",
        [id],
    )
    .map_err(|e| e.to_string())?;
    Ok(true)
}

fn abandoned_expiry(db: &Connection, run: &str, ls: &LeadState) -> Option<f64> {
    // E7's snapshot table, when present, wins over our standalone field.
    let exists: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='worktree_snapshots')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    if exists {
        let cols: Vec<String> = db
            .prepare("SELECT name FROM pragma_table_info('worktree_snapshots')")
            .and_then(|mut s| {
                s.query_map([], |r| r.get::<_, String>(0))
                    .map(|rows| rows.filter_map(|r| r.ok()).collect())
            })
            .unwrap_or_default();
        let key = if cols.iter().any(|c| c == "run_id") {
            "run_id"
        } else if cols.iter().any(|c| c == "team_id") {
            "team_id"
        } else {
            ""
        };
        if !key.is_empty() {
            for col in ["expires_at", "expiry", "expires", "snapshot_expires_at", "expire_at"] {
                if let Some(found) = cols.iter().find(|c| *c == col) {
                    let sql = format!("SELECT MIN({found}) FROM worktree_snapshots WHERE {key}=?");
                    if let Ok(Some(v)) = db.query_row(&sql, [run], |r| r.get::<_, Option<f64>>(0)) {
                        return Some(v);
                    }
                }
            }
        }
    }
    ls.abandoned_expires_at
}

fn reconcile_run_tx(db: &Connection, run: &str, now: f64) -> Res<Value> {
    ensure(db)?;
    let Some(ls) = load_or_create(db, run, now)? else {
        return Ok(json!({"runId":run,"continued":0,"notices":0}));
    };
    let mut continued = 0usize;
    let mut notices = 0usize;
    // <=24h-before-expiry reminder (deduped by expiry value).
    if let Some(exp) = abandoned_expiry(db, run, &ls) {
        if exp - now <= 86_400.0
            && create_notice(
                db,
                run,
                &format!("expiry-reminder:{run}:{}", exp as i64),
                "expiry_reminder",
                None,
                None,
                "Review abandoned work before its snapshot expires",
                json!({"expiresAt":exp}),
                now,
            )?
        {
            notices += 1;
        }
    }
    if ls.status != "disconnected" && ls.status != "lead_failed" {
        return Ok(json!({"runId":run,"continued":continued,"notices":notices,"leadStatus":ls.status}));
    }
    let expired = parent_expired(db, run, now)?;
    // Latest non-superseded active attempt per assignment.
    let mut latest: HashMap<String, (String, String, Option<String>)> = HashMap::new();
    {
        let mut stmt = db
            .prepare(
                "SELECT id,assignment_id,request_id,worker FROM attempts WHERE run_id=? AND superseded_at IS NULL AND status IN ('preparing','queued','running','submission_unknown') ORDER BY created,id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([run], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for row in rows {
            let (attempt, assignment, request, worker) = row.map_err(|e| e.to_string())?;
            latest.insert(assignment, (attempt, request, worker));
        }
    }
    for (assignment, (attempt, request, _worker)) in &latest {
        let allowed: bool = db
            .query_row(
                "SELECT independent_completion FROM e9_assignment_authority WHERE assignment_id=?",
                [assignment],
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .unwrap_or(0)
            != 0;
        if !allowed {
            if create_notice(
                db, run, &format!("denied:{assignment}:{attempt}"), "decision_required",
                Some(assignment), Some(attempt),
                "Decide independent continuation or a replacement lead",
                json!({"reason":"independent_completion_denied","leadStatus":ls.status}), now,
            )? {
                notices += 1;
            }
        } else if expired {
            // Expired parent authority is never restored by lead loss.
            if create_notice(
                db, run, &format!("expired:{assignment}:{attempt}"), "decision_required",
                Some(assignment), Some(attempt),
                "Parent authority expired; decide the run's fate",
                json!({"reason":"parent_authority_expired","leadStatus":ls.status}), now,
            )? {
                notices += 1;
            }
        } else {
            // Healthy authorized work is left untouched: no re-dispatch, no
            // status change. The durable continuation row + event are the
            // once-only record that survives restarts.
            let inserted = db
                .execute(
                    "INSERT OR IGNORE INTO e9_continuations(assignment_id,attempt_id,run_id,request_id,created) VALUES(?,?,?, ?,?)",
                    params![assignment, attempt, run, request, now],
                )
                .map_err(|e| e.to_string())?;
            if inserted > 0 {
                continued += 1;
                let body = json!({"runId":run,"assignmentId":assignment,"attemptId":attempt,"requestId":request,"leadGeneration":ls.generation,"independentCompletion":true}).to_string();
                db.execute(
                    "INSERT INTO events(id,run_id,kind,actor,assignment_id,body,created) VALUES(?,?,'lead_loss_continuation','relay',?,?,?)",
                    params![uuid::Uuid::new_v4().simple().to_string(), run, assignment, body, now],
                )
                .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(json!({"runId":run,"continued":continued,"notices":notices,"leadStatus":ls.status,"parentExpired":expired}))
}

fn open_write(state: &Path) -> Res<Connection> {
    let path = state.join("teams.sqlite3");
    if !path.exists() {
        return Err("run_not_found".into());
    }
    crate::team_db::open_write(path).map_err(|e| e.to_string())
}

/// Startup/recovery entry point (called from service.rs after
/// team_recovery::recover; E8 may also call reconcile_run_at after its own
/// recovery pass). Idempotent across restarts.
pub fn reconcile_at(state: &Path, now: f64) -> Res<Value> {
    if !state.join("teams.sqlite3").exists() {
        return Ok(json!({"runs":0}));
    }
    let db = open_write(state)?;
    ensure(&db)?;
    let runs: Vec<String> = {
        let mut stmt = db
            .prepare("SELECT run_id FROM e9_lead_state")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<_, _>>().map_err(|e| e.to_string())?
    };
    let mut out = Vec::new();
    for run in &runs {
        out.push(reconcile_run_tx(&db, run, now)?);
    }
    Ok(json!({"runs":out.len(),"results":out}))
}
pub fn reconcile(state: &Path) -> Res<Value> {
    reconcile_at(state, now_f())
}
pub fn reconcile_run_at(state: &Path, run: &str, now: f64) -> Res<Value> {
    let db = open_write(state)?;
    reconcile_run_tx(&db, run, now)
}

pub fn record_stop_at(state: &Path, run: &str, attempt: &str, confirmed: bool, now: f64) -> Res<()> {
    let db = open_write(state)?;
    ensure(&db)?;
    let assignment: Option<String> = db
        .query_row("SELECT assignment_id FROM attempts WHERE id=? AND run_id=?", params![attempt, run], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;
    let (state_name, flag) = if confirmed {
        ("confirmed_stopped", 1)
    } else {
        ("unconfirmed", 0)
    };
    db.execute(
        "INSERT INTO e9_remote_stops(attempt_id,run_id,assignment_id,state,confirmed,updated) VALUES(?,?,?,?,?,?) ON CONFLICT(attempt_id) DO UPDATE SET state=excluded.state,confirmed=excluded.confirmed,updated=excluded.updated",
        params![attempt, run, assignment, state_name, flag, now],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn status_value(db: &Connection, run: &str) -> Res<Value> {
    ensure(db)?;
    let Some(ls) = load_or_create(db, run, now_f())? else {
        return Err("run_not_found".into());
    };
    let mut continuations = Vec::new();
    {
        let mut stmt = db.prepare("SELECT assignment_id,attempt_id,request_id FROM e9_continuations WHERE run_id=? ORDER BY assignment_id").map_err(|e| e.to_string())?;
        let rows = stmt.query_map([run], |r| Ok(json!({"assignmentId":r.get::<_, String>(0)?,"attemptId":r.get::<_, String>(1)?,"requestId":r.get::<_, Option<String>>(2)?}))).map_err(|e| e.to_string())?;
        for row in rows { continuations.push(row.map_err(|e| e.to_string())?); }
    }
    let mut stops = Vec::new();
    {
        let mut stmt = db.prepare("SELECT attempt_id,assignment_id,state,confirmed FROM e9_remote_stops WHERE run_id=? ORDER BY attempt_id").map_err(|e| e.to_string())?;
        let rows = stmt.query_map([run], |r| Ok(json!({"attemptId":r.get::<_, String>(0)?,"assignmentId":r.get::<_, Option<String>>(1)?,"state":r.get::<_, String>(2)?,"stopConfirmed":r.get::<_, i64>(3)? != 0}))).map_err(|e| e.to_string())?;
        for row in rows { stops.push(row.map_err(|e| e.to_string())?); }
    }
    let notices = notices_value(db, run)?;
    Ok(json!({"lead":lead_json(&ls),"continuations":continuations,"stops":stops,"notices":notices}))
}

fn notices_value(db: &Connection, run: &str) -> Res<Vec<Value>> {
    ensure(db)?;
    let mut stmt = db
        .prepare("SELECT id,dedup_key,kind,status,assignment_id,attempt_id,body,created,dismissed_at FROM e9_owner_notices WHERE run_id=? ORDER BY created,id")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([run], |r| {
            Ok(json!({"noticeId":r.get::<_, String>(0)?,"dedupKey":r.get::<_, String>(1)?,"kind":r.get::<_, String>(2)?,"status":r.get::<_, String>(3)?,"assignmentId":r.get::<_, Option<String>>(4)?,"attemptId":r.get::<_, Option<String>>(5)?,"body":serde_json::from_str::<Value>(&r.get::<_, String>(6)?).unwrap_or(Value::Null),"created":r.get::<_, f64>(7)?,"dismissedAt":r.get::<_, Option<f64>>(8)?}))
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
}

pub fn status_at(state: &Path, id: &str) -> (u16, Value) {
    match open_write(state).and_then(|db| status_value(&db, id)) {
        Ok(v) => (200, v),
        Err(e) if e == "run_not_found" => err(404, "run_not_found", "Team run was not found"),
        Err(_) => err(500, "internal_error", "Lead state unavailable"),
    }
}

pub fn dismiss_at(state: &Path, run: &str, notice_id: &str, dedup_key: Option<&str>, now: f64) -> (u16, Value) {
    let result = (|| -> Res<u16> {
        let db = open_write(state)?;
        ensure(&db)?;
        // Dismissal only marks the notice; events, attempts, checkpoints,
        // snapshots and history are never purged here.
        let changed = if let Some(key) = dedup_key {
            db.execute("UPDATE e9_owner_notices SET status='dismissed',dismissed_at=? WHERE run_id=? AND dedup_key=? AND status<>'dismissed'", params![now, run, key]).map_err(|e| e.to_string())?
        } else {
            db.execute("UPDATE e9_owner_notices SET status='dismissed',dismissed_at=? WHERE run_id=? AND id=? AND status<>'dismissed'", params![now, run, notice_id]).map_err(|e| e.to_string())?
        };
        let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM e9_owner_notices WHERE run_id=? AND (id=? OR (?,?,dedup_key) IS NOT NULL AND dedup_key=?))", params![run, notice_id, run, notice_id, dedup_key.unwrap_or("")], |r| r.get(0)).unwrap_or(false);
        Ok(if changed > 0 || exists { 200 } else if exists { 200 } else { 404 })
    })();
    match result {
        Ok(200) => (200, json!({"ok":true,"runId":run,"noticeId":notice_id})),
        Ok(_) => err(404, "notice_not_found", "Owner notice was not found"),
        Err(_) => err(500, "internal_error", "Lead state unavailable"),
    }
}

fn transition_tx(db: &Connection, run: &str, action: &str, body: &Value, actor: &str, is_owner: bool, now: f64) -> Result<(u16, Value), String> {
    ensure(db)?;
    let Some(ls) = load_or_create(db, run, now)? else {
        return Ok(err(404, "run_not_found", "Team run was not found"));
    };
    if !is_owner && actor != ls.lead {
        return Ok(err(403, "forbidden", "Only the owner or the current lead may record lead lifecycle changes"));
    }
    if matches!(action, "cancel" | "replace") && !is_owner {
        return Ok(err(403, "owner_required", "Only the owner may cancel the run or replace the lead"));
    }
    let actor_label = if is_owner { "owner".to_owned() } else { actor.to_string() };
    let event = |kind: &str, body: Value| -> Res<()> {
        db.execute(
            "INSERT INTO events(id,run_id,kind,actor,body,created) VALUES(?,?,?, ?,?,?)",
            params![uuid::Uuid::new_v4().simple().to_string(), run, kind, actor_label, body.to_string(), now],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    };
    let abandoned: Option<f64> = body.get("abandonedExpiresAt").and_then(Value::as_f64);
    if ls.status == "owner_cancelled" {
        if action == "cancel" {
            return Ok((200, json!({"ok":true,"lead":lead_json(&ls)})));
        }
        return Ok(err(409, "lead_cancelled", "Owner cancellation blocks recovery"));
    }
    match action {
        "disconnect" => {
            if ls.status == "disconnected" {
                return Ok((200, json!({"ok":true,"lead":lead_json(&ls)})));
            }
            if ls.status != "active" {
                return Ok(err(409, "invalid_transition", "Only an active lead can disconnect"));
            }
            db.execute("UPDATE e9_lead_state SET status='disconnected',updated=?,abandoned_expires_at=COALESCE(?,abandoned_expires_at) WHERE run_id=?", params![now, abandoned, run]).map_err(|e| e.to_string())?;
            event("lead_disconnected", json!({"runId":run,"lead":ls.lead,"generation":ls.generation,"status":"disconnected"}))?;
        }
        "fail" => {
            if ls.status == "lead_failed" {
                return Ok((200, json!({"ok":true,"lead":lead_json(&ls)})));
            }
            if ls.status != "active" && ls.status != "disconnected" {
                return Ok(err(409, "invalid_transition", "Lead failure cannot be recorded from this state"));
            }
            db.execute("UPDATE e9_lead_state SET status='lead_failed',updated=?,abandoned_expires_at=COALESCE(?,abandoned_expires_at) WHERE run_id=?", params![now, abandoned, run]).map_err(|e| e.to_string())?;
            event("lead_failed", json!({"runId":run,"lead":ls.lead,"generation":ls.generation,"status":"lead_failed"}))?;
        }
        "reconnect" => {
            if ls.status != "disconnected" {
                return Ok(err(409, "invalid_transition", "Only a disconnected lead can reconnect; a failed lead needs replacement"));
            }
            db.execute("UPDATE e9_lead_state SET status='active',updated=? WHERE run_id=? AND generation=?", params![now, run, ls.generation]).map_err(|e| e.to_string())?;
            event("lead_reconnected", json!({"runId":run,"lead":ls.lead,"generation":ls.generation,"status":"active"}))?;
        }
        "cancel" => {
            db.execute("UPDATE e9_lead_state SET status='owner_cancelled',updated=?,abandoned_expires_at=COALESCE(?,abandoned_expires_at) WHERE run_id=?", params![now, abandoned, run]).map_err(|e| e.to_string())?;
            db.execute("UPDATE runs SET closed=1,updated=? WHERE id=?", params![now, run]).map_err(|e| e.to_string())?;
            // Revoke local authorization everywhere; remote stop stays
            // unconfirmed until a worker actually confirms it.
            let mut attempt_ids = Vec::new();
            {
                let mut stmt = db.prepare("SELECT id,assignment_id FROM attempts WHERE run_id=? AND superseded_at IS NULL AND status IN ('preparing','queued','running','submission_unknown')").map_err(|e| e.to_string())?;
                let rows = stmt.query_map([run], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(|e| e.to_string())?;
                for row in rows {
                    let (attempt, assignment) = row.map_err(|e| e.to_string())?;
                    db.execute("INSERT OR IGNORE INTO e9_remote_stops(attempt_id,run_id,assignment_id,state,confirmed,updated) VALUES(?,?,?,'unconfirmed',0,?)", params![attempt, run, assignment, now]).map_err(|e| e.to_string())?;
                    attempt_ids.push(attempt);
                }
            }
            db.execute("UPDATE attempts SET status='cancelled',outcome='cancelled',updated=? WHERE run_id=? AND superseded_at IS NULL AND status IN ('preparing','queued','running','submission_unknown')", params![now, run]).map_err(|e| e.to_string())?;
            event("lead_cancelled", json!({"runId":run,"lead":ls.lead,"generation":ls.generation,"status":"owner_cancelled","attemptIds":attempt_ids,"stopConfirmed":false}))?;
            create_notice(db, run, &format!("abandoned:{run}"), "abandoned", None, None, "Review abandoned work; data is retained and nothing was confirmed stopped remotely", json!({"reason":"owner_cancelled","stopConfirmed":false}), now)?;
        }
        "replace" => {
            let opted_in = body.get("ownerOptIn").and_then(Value::as_bool).unwrap_or(false)
                || body.get("optIn").and_then(Value::as_bool).unwrap_or(false);
            if !opted_in {
                return Ok(err(403, "owner_opt_in_required", "Replacement lead requires explicit owner opt-in"));
            }
            if ls.status != "disconnected" && ls.status != "lead_failed" {
                return Ok(err(409, "invalid_transition", "A replacement lead requires a disconnected or failed lead"));
            }
            let new_lead = body.get("newLeadId").or_else(|| body.get("replacementLeadId")).or_else(|| body.get("participantId")).and_then(Value::as_str).unwrap_or("");
            if new_lead.is_empty() || new_lead == ls.lead {
                return Ok(err(400, "invalid_request", "newLeadId must name a different participant"));
            }
            let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM participants WHERE run_id=? AND id=?)", params![run, new_lead], |r| r.get(0)).map_err(|e| e.to_string())?;
            if !exists {
                return Ok(err(400, "invalid_request", "Replacement lead must be an existing participant"));
            }
            if let Some(expected) = body.get("expectedGeneration").and_then(Value::as_i64) {
                if expected != ls.generation {
                    return Ok(err(409, "stale_lead_generation", "Expected generation is stale; the transfer already happened"));
                }
            }
            let in_flight: i64 = db.query_row("SELECT count(*) FROM attempts WHERE run_id=? AND superseded_at IS NULL AND status IN ('preparing','queued','running','submission_unknown')", [run], |r| r.get(0)).map_err(|e| e.to_string())?;
            // Single atomic transfer: the CAS on generation+status means a
            // racing second replacement matches zero rows.
            let changed = db.execute(
                "UPDATE e9_lead_state SET lead=?,previous_lead=?,generation=generation+1,status='active',updated=? WHERE run_id=? AND generation=? AND status IN ('disconnected','lead_failed')",
                params![new_lead, ls.lead, now, run, ls.generation],
            ).map_err(|e| e.to_string())?;
            if changed == 0 {
                return Ok(err(409, "replacement_conflict", "Lead authority was already transferred"));
            }
            event("lead_replaced", json!({"runId":run,"previousLead":ls.lead,"newLead":new_lead,"previousGeneration":ls.generation,"generation":ls.generation + 1,"rationale":"owner_opt_in_after_lead_loss","reconciledInFlight":in_flight}))?;
            create_notice(db, run, &format!("replacement:{}:{}", ls.generation, ls.generation + 1), "replacement", None, None, "Replacement lead authorized; reconcile in-flight work before new dispatch", json!({"previousLead":ls.lead,"newLead":new_lead,"generation":ls.generation + 1}), now)?;
        }
        _ => return Ok(err(400, "invalid_request", "Unknown lead action")),
    }
    let updated = load_or_create(db, run, now)?.unwrap_or(ls);
    Ok((200, json!({"ok":true,"lead":lead_json(&updated)})))
}

pub fn transition_at(state: &Path, run: &str, action: &str, body: &Value, actor: &str, is_owner: bool, now: f64) -> (u16, Value) {
    let db = match open_write(state) {
        Ok(db) => db,
        Err(_) => return err(404, "run_not_found", "Team run was not found"),
    };
    let result = (|| -> Res<(u16, Value)> {
        db.execute_batch("BEGIN IMMEDIATE").map_err(|e| e.to_string())?;
        let out = transition_tx(&db, run, action, body, actor, is_owner, now);
        match out {
            Ok(v) => { db.execute_batch("COMMIT").map_err(|e| e.to_string())?; Ok(v) }
            Err(e) => { let _ = db.execute_batch("ROLLBACK"); Err(e) }
        }
    })();
    let (code, mut value) = match result {
        Ok(v) => v,
        Err(_) => return err(500, "internal_error", "Lead state unavailable"),
    };
    if code == 200 && action == "cancel" {
        // Owner cancellation is also an execution event: capture immediate
        // checkpoints (and opted-in final snapshots through the checkpoint hook).
        let cancelled: Vec<(String, String)> = crate::team_db::open_read(state.join("teams.sqlite3"))
            .ok()
            .and_then(|db| {
                let mut stmt = db.prepare("SELECT id,assignment_id FROM attempts WHERE run_id=? AND status='cancelled' AND updated=?").ok()?;
                let rows = stmt.query_map(rusqlite::params![run, now], |r| Ok((r.get(0)?, r.get(1)?))).ok()?;
                rows.collect::<Result<Vec<_>, _>>().ok()
            })
            .unwrap_or_default();
        for (attempt, assignment) in cancelled {
            let _ = crate::team_checkpoint::capture_event(state, run, &assignment, Some(&attempt), "cancelled", now, &json!({}));
        }
    }
    if code == 200 && matches!(action, "disconnect" | "fail") {
        let _ = reconcile_run_at(state, run, now);
        let (_, status) = status_at(state, run);
        if status.is_object() {
            if let Some(obj) = value.as_object_mut() {
                obj.insert("lead".into(), status["lead"].clone());
                obj.insert("notices".into(), status["notices"].clone());
            }
        }
    }
    (code, value)
}

/// Owner routes: GET status (action None) and POST lifecycle actions.
pub fn route_owner(method: &str, id: &str, action: Option<&str>, body: &Value, state: &Path) -> (u16, Value) {
    match (method, action) {
        ("GET", None) => status_at(state, id),
        ("POST", Some(action)) => transition_at(state, id, action, body, "owner", true, now_f()),
        _ => err(405, "method_not_allowed", "Method not allowed for lead route"),
    }
}

pub fn route_notices(method: &str, id: &str, dismiss: bool, body: &Value, state: &Path) -> (u16, Value) {
    if dismiss {
        if method != "POST" {
            return err(405, "method_not_allowed", "Dismissal requires POST");
        }
        let notice = body.get("noticeId").or_else(|| body.get("id")).and_then(Value::as_str).unwrap_or("");
        let dedup = body.get("dedupKey").and_then(Value::as_str);
        if notice.is_empty() && dedup.is_none() {
            return err(400, "invalid_request", "noticeId or dedupKey is required");
        }
        return dismiss_at(state, id, notice, dedup, now_f());
    }
    if method != "GET" {
        return err(405, "method_not_allowed", "Method not allowed for notices route");
    }
    let _ = reconcile_at(state, now_f());
    match open_write(state).and_then(|db| notices_value(&db, id)) {
        Ok(notices) => (200, json!({"notices":notices})),
        Err(e) if e == "run_not_found" => err(404, "run_not_found", "Team run was not found"),
        Err(_) => err(500, "internal_error", "Lead state unavailable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn fixture(limits: &str, created: f64) -> (std::path::PathBuf, Connection) {
        let dir = std::env::temp_dir().join(format!("e9-lead-loss-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = Connection::open(dir.join("teams.sqlite3")).unwrap();
        db.execute_batch(include_str!("team_schema.sql")).unwrap();
        db.execute(
            "INSERT INTO runs(id,objective,lead,phase,approved,closed,limits,created,updated,window_started) VALUES('run','obj','lead','build',1,0,?, ?, ?, ?)",
            params![limits, created, created, created],
        ).unwrap();
        for p in ["lead", "worker-a", "worker-b", "worker-c"] {
            db.execute("INSERT INTO participants(run_id,id,role) VALUES('run',?,'worker')", [p]).unwrap();
        }
        for (a, w) in [("a1", "worker-a"), ("a2", "worker-b"), ("a3", "worker-c")] {
            db.execute("INSERT INTO assignments(id,run_id,participant_id,text,dependencies,updated,purpose,revision) VALUES(?, 'run', ?, 'do it', '[]', 0, 'research', 1)", params![a, w]).unwrap();
            db.execute(
                "INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,worker,created,updated) VALUES(?, 'run', ?, 1, ?, 'prompt', 'research', 'running', ?, 0, 0)",
                params![format!("att-{a}"), a, format!("req-{a}"), w],
            ).unwrap();
        }
        (dir, db)
    }
    fn count(db: &Connection, sql: &str) -> i64 {
        db.query_row(sql, [], |r| r.get(0)).unwrap()
    }
    fn freshen(db: &Connection) {
        // team_assign uses the real clock; move the run window to now.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
        db.execute("UPDATE runs SET created=?,window_started=?", params![now, now]).unwrap();
    }

    #[test]
    fn three_workers_disconnected_allowed_finish_once_denied_one_notice() {
        let (dir, db) = fixture("{\"max_elapsed_seconds\":100000}", 1000.0);
        record_assignment_authority(&db, "run", "a1", true, 1000.0).unwrap();
        record_assignment_authority(&db, "run", "a2", true, 1000.0).unwrap();
        // a3 has no authority row: default denied.
        let (code, _) = transition_at(&dir, "run", "disconnect", &json!({}), "owner", true, 1100.0);
        assert_eq!(code, 200);
        // Healthy allowed work finishes through the normal persist CAS;
        // its durable result is preserved and never re-dispatched.
        crate::team_dispatch::persist(&dir, "run", "att-a1", None, "completed", Some(&json!({"ok":true}))).unwrap();
        reconcile_at(&dir, 1200.0).unwrap();
        reconcile_at(&dir, 1300.0).unwrap(); // restart-style repeat: no dupes
        assert_eq!(count(&db, "SELECT count(*) FROM e9_continuations"), 2); // a1 (finished) + a2 (running), each once
        let result: String = db.query_row("SELECT result FROM attempts WHERE id='att-a1'", [], |r| r.get(0)).unwrap();
        assert_eq!(result, "{\"ok\":true}");
        let denied_status: String = db.query_row("SELECT status FROM attempts WHERE id='att-a3'", [], |r| r.get(0)).unwrap();
        assert_eq!(denied_status, "running"); // untouched, not woken/dispatched
        assert_eq!(count(&db, "SELECT count(*) FROM e9_owner_notices WHERE kind='decision_required'"), 1);
        assert_eq!(count(&db, "SELECT count(*) FROM deliveries d JOIN events e ON e.id=d.event_id WHERE d.recipient='owner' AND e.kind='owner_notice'"), 1);
        assert_eq!(count(&db, "SELECT count(*) FROM events WHERE kind='lead_loss_continuation'"), 2);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn disconnect_vs_fail_vs_cancel_and_cancel_after_loss_blocks_recovery() {
        let (dir, db) = fixture("{\"max_elapsed_seconds\":100000}", 0.0);
        let (c, v) = transition_at(&dir, "run", "disconnect", &json!({}), "owner", true, 10.0);
        assert_eq!((c, v["lead"]["status"].as_str()), (200, Some("disconnected")));
        let (c, v) = transition_at(&dir, "run", "reconnect", &json!({}), "lead", false, 11.0);
        assert_eq!((c, v["lead"]["status"].as_str()), (200, Some("active")));
        let (c, v) = transition_at(&dir, "run", "fail", &json!({}), "owner", true, 12.0);
        assert_eq!((c, v["lead"]["status"].as_str()), (200, Some("lead_failed")));
        let (c, _v) = transition_at(&dir, "run", "reconnect", &json!({}), "lead", false, 13.0);
        assert_eq!(c, 409); // failed lead cannot just reconnect
        // Owner cancellation after lead loss wins and is terminal.
        let (c, v) = transition_at(&dir, "run", "cancel", &json!({}), "owner", true, 14.0);
        assert_eq!((c, v["lead"]["status"].as_str()), (200, Some("owner_cancelled")));
        assert_eq!(count(&db, "SELECT closed FROM runs WHERE id='run'"), 1);
        assert_eq!(transition_at(&dir, "run", "reconnect", &json!({}), "lead", false, 15.0).0, 409);
        assert_eq!(transition_at(&dir, "run", "replace", &json!({"ownerOptIn":true,"newLeadId":"worker-a"}), "owner", true, 16.0).0, 409);
        // Restart: still cancelled.
        let (_, status) = status_at(&dir, "run");
        assert_eq!(status["lead"]["status"], "owner_cancelled");
        // Remote stop is honestly unconfirmed.
        assert!(status["stops"].as_array().unwrap().iter().all(|s| s["stopConfirmed"] == false));
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn replacement_race_one_transfer_and_stale_lead_denied() {
        let (dir, db) = fixture("{\"max_elapsed_seconds\":100000}", 0.0);
        freshen(&db);
        transition_at(&dir, "run", "disconnect", &json!({}), "owner", true, 10.0);
        let body = json!({"ownerOptIn":true,"newLeadId":"worker-a","expectedGeneration":1});
        let (c1, v1) = transition_at(&dir, "run", "replace", &body, "owner", true, 11.0);
        assert_eq!(c1, 200);
        assert_eq!(v1["lead"]["generation"], 2);
        assert_eq!(v1["lead"]["previousLead"], "lead");
        let (c2, _) = transition_at(&dir, "run", "replace", &body, "owner", true, 12.0);
        assert_eq!(c2, 409); // racing second transfer loses exactly once
        // Stale generation is denied on dispatch and assignment gates.
        assert_eq!(check_dispatch_allowed(&dir, "run", &json!({"leadGeneration":1}), 20.0).unwrap_err().0, 409);
        assert!(check_dispatch_allowed(&dir, "run", &json!({"leadGeneration":2}), 20.0).is_ok());
        let (ac, av) = crate::team_assign::assign("run", &json!({"participantId":"worker-b","assignment":"x","leadGeneration":1}), &dir);
        assert_eq!(ac, 409);
        assert_eq!(av["error"], "stale_lead_generation");
        // No auto-promotion without owner opt-in.
        let (dir2, db2) = fixture("{\"max_elapsed_seconds\":100000}", 0.0);
        transition_at(&dir2, "run", "disconnect", &json!({}), "owner", true, 10.0);
        assert_eq!(transition_at(&dir2, "run", "replace", &json!({"newLeadId":"worker-a"}), "owner", true, 11.0).0, 403);
        drop(db2);
        std::fs::remove_dir_all(dir2).unwrap();
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn expired_parent_authority_is_not_restored() {
        let (dir, db) = fixture("{\"max_elapsed_seconds\":100}", 0.0);
        record_assignment_authority(&db, "run", "a1", true, 0.0).unwrap();
        transition_at(&dir, "run", "disconnect", &json!({}), "owner", true, 1000.0);
        assert_eq!(count(&db, "SELECT count(*) FROM e9_continuations"), 0);
        assert_eq!(count(&db, "SELECT count(*) FROM e9_owner_notices WHERE json_extract(body,'$.reason')='parent_authority_expired'"), 1);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn expiry_reminder_at_24h_deduped_and_dismissal_keeps_data() {
        let (dir, db) = fixture("{\"max_elapsed_seconds\":100000}", 0.0);
        let (c, _) = transition_at(&dir, "run", "cancel", &json!({"abandonedExpiresAt":52400.0}), "owner", true, 1000.0);
        assert_eq!(c, 200);
        reconcile_at(&dir, 1000.0).unwrap(); // 14.3h before expiry
        reconcile_at(&dir, 1100.0).unwrap(); // restart repeat
        assert_eq!(count(&db, "SELECT count(*) FROM e9_owner_notices WHERE kind='expiry_reminder'"), 1);
        let notice_id: String = db.query_row("SELECT id FROM e9_owner_notices WHERE kind='expiry_reminder'", [], |r| r.get(0)).unwrap();
        let events_before = count(&db, "SELECT count(*) FROM events");
        let attempts_before = count(&db, "SELECT count(*) FROM attempts");
        let (dc, _) = dismiss_at(&dir, "run", &notice_id, None, 1200.0);
        assert_eq!(dc, 200);
        let status: String = db.query_row("SELECT status FROM e9_owner_notices WHERE id=?", [&notice_id], |r| r.get(0)).unwrap();
        assert_eq!(status, "dismissed");
        assert_eq!(count(&db, "SELECT count(*) FROM events"), events_before);
        assert_eq!(count(&db, "SELECT count(*) FROM attempts"), attempts_before);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn actor_validation_and_assign_authority_storage() {
        let (dir, db) = fixture("{\"max_elapsed_seconds\":100000}", 0.0);
        freshen(&db);
        assert_eq!(transition_at(&dir, "run", "disconnect", &json!({}), "worker-a", false, 10.0).0, 403);
        assert_eq!(transition_at(&dir, "run", "cancel", &json!({}), "lead", false, 10.0).0, 403);
        let (c, _) = crate::team_assign::assign("run", &json!({"participantId":"worker-a","assignment":"allowed work","independentCompletion":true}), &dir);
        assert_eq!(c, 200);
        let aid: String = db.query_row("SELECT id FROM assignments WHERE participant_id='worker-a' ORDER BY updated DESC LIMIT 1", [], |r| r.get(0)).unwrap();
        let flag: i64 = db.query_row("SELECT independent_completion FROM e9_assignment_authority WHERE assignment_id=?", [&aid], |r| r.get(0)).unwrap();
        assert_eq!(flag, 1);
        let (c2, _) = crate::team_assign::assign("run", &json!({"participantId":"worker-b","assignment":"default work"}), &dir);
        assert_eq!(c2, 200);
        let aid2: String = db.query_row("SELECT id FROM assignments WHERE participant_id='worker-b'", [], |r| r.get(0)).unwrap();
        let flag2: i64 = db.query_row("SELECT independent_completion FROM e9_assignment_authority WHERE assignment_id=?", [&aid2], |r| r.get(0)).unwrap();
        assert_eq!(flag2, 0); // default false
        let (c3, _) = crate::team_assign::assign("run", &json!({"participantId":"worker-c","assignment":"bad","independentCompletion":"yes"}), &dir);
        assert_eq!(c3, 400);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn confirmed_stop_updates_honest_reporting() {
        let (dir, db) = fixture("{\"max_elapsed_seconds\":100000}", 0.0);
        transition_at(&dir, "run", "cancel", &json!({}), "owner", true, 10.0);
        record_stop_at(&dir, "run", "att-a1", true, 20.0).unwrap();
        let (_, status) = status_at(&dir, "run");
        let a1 = status["stops"].as_array().unwrap().iter().find(|s| s["attemptId"] == "att-a1").unwrap().clone();
        assert_eq!(a1["stopConfirmed"], true);
        assert_eq!(a1["state"], "confirmed_stopped");
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
