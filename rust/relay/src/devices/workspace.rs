use serde_json::{json, Value};
use std::collections::BTreeMap;

pub fn route(method: &str, path: &str, query: &BTreeMap<String, String>, is_owner: bool) -> (u16, Value) {
    if !is_owner {
        return (403, json!({"error":"forbidden"}));
    }
    if method != "GET" {
        return (405, json!({"error":"method_not_allowed"}));
    }
    if path == "/v1/workspace" {
        workspace()
    } else if path == "/v1/events/inbox" {
        inbox(query)
    } else {
        (404, json!({"error":"not_found"}))
    }
}

fn workspace() -> (u16, Value) {
    let peers = crate::devices::peers::store().ok().and_then(|g| g.as_ref().and_then(|s| s.list().ok())).unwrap_or_default();
    let pending = crate::devices::delivery::store().ok().and_then(|g| g.as_ref().and_then(|s| s.pending_count().ok())).unwrap_or(0);
    let stale = crate::devices::remote_tasks::store().ok().and_then(|g| g.as_ref().and_then(|s| s.stale_count().ok())).unwrap_or(0);
    let connected = peers.iter().filter(|p| p["confirmed"] == true && p["remoteConfirmed"] == true && p["revoked"] != true).count();
    (200, json!({
        "deviceId": crate::devices::peers::device_id(&std::path::PathBuf::from(std::env::var_os("AGENT_RELAY_STATE_DIR").or_else(|| std::env::var_os("A2A_RELAY_STATE_DIR")).unwrap_or_else(|| ".".into()))).ok(),
        "devices": peers,
        "connected": connected,
        "pending": pending,
        "stale": stale,
        "delivery": "http",
        "fallback": "inbox",
        "harnessPush": false
    }))
}

fn inbox(query: &BTreeMap<String, String>) -> (u16, Value) {
    let Some(sub) = query.get("subscriptionId") else { return (400, json!({"error":"invalid_request"})); };
    let notify = query.get("notify").map(String::as_str).unwrap_or("all");
    let events = match crate::messages::events::store() {
        Ok(guard) => match guard.as_ref() {
            Some(store) => match store.read(sub, 100) {
                Ok(events) => events,
                Err(e) if e == "subscription_expired" => return (410, json!({"error":"subscription_expired"})),
                Err(_) => return (404, json!({"error":"not_found"})),
            },
            None => return (500, json!({"error":"events_unavailable"})),
        },
        Err(_) => return (500, json!({"error":"events_unavailable"})),
    };
    let mut groups: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for event in events {
        let status = event["payload"]["status"].as_str().unwrap_or("");
        if notify == "silent" { continue; }
        if notify == "completion" && status != "completed" && !status.is_empty() { continue; }
        if notify == "failure" && !["failed", "timed_out", "interrupted"].contains(&status) && !status.is_empty() { continue; }
        let key = event["taskId"].as_str().or(event["stream"].as_str()).unwrap_or("ungrouped").to_owned();
        groups.entry(key).or_default().push(event);
    }
    let grouped = groups.into_iter().map(|(id, items)| json!({"groupId": id, "count": items.len(), "items": items})).collect::<Vec<_>>();
    (200, json!({"groups": grouped, "fallback":"inbox"}))
}
