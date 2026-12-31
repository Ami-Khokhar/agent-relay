//! The change feed behind `GET /v1/workflows/events`: step and run status changes in one order.
//! Like Python's it lives in memory only, and the oldest events fall off the back.
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Condvar, LazyLock, Mutex},
    time::{Duration, Instant},
};

const MAX_EVENTS: usize = 4096;

#[derive(Default)]
struct Feed {
    seq: u64,
    events: VecDeque<Value>,
    /// The last reported run and step statuses of each run this process can still change.
    seen: HashMap<String, (String, HashMap<String, String>)>,
}

static FEED: LazyLock<Mutex<Feed>> = LazyLock::new(Default::default);
static CHANGED: Condvar = Condvar::new();

fn text(value: &Value) -> String {
    value.as_str().unwrap_or("").to_owned()
}

/// A pending step that the engine is about to skip.
fn has_doomed_step(run: &Value) -> bool {
    let steps = run["steps"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    steps
        .iter()
        .filter(|s| s["status"] == "pending")
        .any(|step| {
            let needs: Vec<&str> = step["needs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|need| steps.iter().find(|s| s["id"] == *need))
                .filter_map(|s| s["status"].as_str())
                .collect();
            let lost = |s: &&str| ["failed", "skipped", "cancelled"].contains(s);
            if step["needsPolicy"] == "any" {
                !needs.is_empty() && needs.iter().all(lost)
            } else {
                needs.iter().any(lost)
            }
        })
}

/// Record what changed in a run that is about to be read back by its callers.
pub(crate) fn record(run: &Value) {
    let mut feed = FEED.lock().unwrap_or_else(|e| e.into_inner());
    let feed = &mut *feed;
    let id = text(&run["id"]);
    let status = text(&run["status"]);
    let steps: Vec<(String, String)> = run["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|step| (text(&step["id"]), text(&step["status"])))
        .collect();
    // Only a new or resumed run is queued: that is the baseline, not a change.
    if status == "queued" {
        feed.seen.insert(id, (status, steps.into_iter().collect()));
        return;
    }
    // A run loaded after a restart has no baseline, and Python's feed does not replay it either.
    let Some((last_run, last_steps)) = feed.seen.get_mut(&id) else {
        return;
    };
    let ended = ["completed", "failed", "cancelled"].contains(&status.as_str());
    let settled = steps
        .iter()
        .all(|(_, s)| ["completed", "failed", "skipped", "cancelled"].contains(&s.as_str()));
    // Python skips the dependents of a failed step and then reports the run's end ahead of the
    // steps that ended with it, so hold those changes until the engine gets there.
    if !ended && (settled || has_doomed_step(run)) {
        return;
    }
    let mut changes = Vec::new();
    if *last_run != status {
        changes.push((Value::Null, last_run.clone(), status.clone()));
        *last_run = status;
    }
    for (step, now) in steps {
        // "ready" is a retry between attempts, which Python relaunches before reporting.
        let last = last_steps
            .entry(step.clone())
            .or_insert_with(|| "pending".into());
        if now != "ready" && *last != now {
            changes.push((json!(step), last.clone(), now.clone()));
            *last = now;
        }
    }
    if settled {
        feed.seen.remove(&id);
    }
    for (step, old, new) in changes {
        feed.seq += 1;
        feed.events.push_back(json!({"seq":feed.seq,"sessionId":run["sessionId"],"workflowId":run["id"],"stepId":step,"oldStatus":old,"newStatus":new}));
    }
    while feed.events.len() > MAX_EVENTS {
        feed.events.pop_front();
    }
    CHANGED.notify_all();
}

/// Publish a pressure crossing to the same session-scoped feed as status changes.
pub(crate) fn pressure_alert(run: &Value, threshold: &str, reading: &Value) {
    let mut feed = FEED.lock().unwrap_or_else(|e| e.into_inner());
    feed.seq += 1;
    let seq = feed.seq;
    feed.events.push_back(json!({"seq":seq,"sessionId":run["sessionId"],"workflowId":run["id"],"type":"pressure_alert","threshold":threshold,"verdict":reading["verdict"],"reasons":reading["reasons"],"sampledAt":reading["sampledAt"]}));
    while feed.events.len() > MAX_EVENTS { feed.events.pop_front(); }
    CHANGED.notify_all();
}

/// The session's changes after `after`, waiting up to `wait` for the first one.
fn wait_events(session: &str, after: u64, wait: Duration) -> Vec<Value> {
    let deadline = Instant::now() + wait;
    let mut feed = FEED.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let events: Vec<Value> = feed
            .events
            .iter()
            .filter(|e| e["sessionId"] == session && e["seq"].as_u64() > Some(after))
            .cloned()
            .collect();
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !events.is_empty() || remaining.is_zero() {
            return events;
        }
        feed = CHANGED
            .wait_timeout(feed, remaining)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

pub(crate) fn route(query: &BTreeMap<String, String>) -> (u16, Value) {
    // Python's query parser drops blank values, so they read as absent.
    let get = |key: &str| query.get(key).map(String::as_str).filter(|v| !v.is_empty());
    let Some(session) = get("sessionId").filter(|s| s.chars().count() <= 128) else {
        return (400, json!({"error":"invalid_session_id"}));
    };
    let after = match get("after") {
        None => 0,
        Some(v) if v.bytes().all(|b| b.is_ascii_digit()) => v.parse().unwrap_or(u64::MAX),
        Some(_) => {
            return (
                400,
                json!({"error":"invalid_after","message":"after must be a non-negative integer"}),
            )
        }
    };
    let max_wait = crate::engine::max_wait_ms();
    let wait = match get("waitMs").map(str::parse::<u64>) {
        None => 0,
        Some(Ok(ms)) if (1..=max_wait).contains(&ms) => ms,
        Some(_) => {
            return (
                400,
                json!({"error":"invalid_wait","message":format!("waitMs must be an integer from 1 to {max_wait}; GET /v1/tasks/:id?waitMs= waits on an existing task")}),
            )
        }
    };
    let events = wait_events(session, after, Duration::from_millis(wait));
    (200, json!({"events":events}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_events_are_scoped_to_the_workflow_session() {
        let run = json!({"id":"wf-pressure-scoped","sessionId":"pressure-owner"});
        pressure_alert(&run, "ok", &json!({"verdict":"warn","reasons":["swap"],"sampledAt":"now"}));
        let events = wait_events("pressure-owner", 0, Duration::ZERO);
        let event = events.iter().find(|e| e["workflowId"] == "wf-pressure-scoped").unwrap();
        assert_eq!(event["type"], "pressure_alert");
        assert_eq!(event["reasons"], json!(["swap"]));
        assert!(wait_events("pressure-other", 0, Duration::ZERO).is_empty());
    }

    #[test]
    fn the_feed_drops_its_oldest_events_at_the_limit() {
        let mut run = json!({"id":"wf-cap","sessionId":"cap","status":"queued","steps":[{"id":"a","status":"pending"}]});
        record(&run);
        run["status"] = json!("running");
        for turn in 0..MAX_EVENTS + 10 {
            run["steps"][0]["status"] = json!(["running", "pending"][turn % 2]);
            record(&run);
        }
        let events = wait_events("cap", 0, Duration::ZERO);
        assert_eq!(events.len(), MAX_EVENTS);
        assert_eq!(FEED.lock().unwrap().events.len(), MAX_EVENTS);
        assert!(events[0]["seq"].as_u64() > Some(10));
    }
}
