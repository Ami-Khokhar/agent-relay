use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Map, Value};
use std::{collections::BTreeMap, path::Path};

fn selected(value: &Value, keys: &[&str]) -> Value {
    let mut result = Map::new();
    for key in keys {
        result.insert(
            (*key).to_owned(),
            value.get(*key).cloned().unwrap_or(Value::Null),
        );
    }
    Value::Object(result)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn records(run: &Value) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let id = run["id"].as_str().ok_or("missing run id")?;
    let prefix = format!("runs/{id}/");
    let mut files = BTreeMap::new();
    let mut insert_json = |name: &str, value: Value| -> Result<(), String> {
        let mut bytes = serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        files.insert(format!("{prefix}{name}"), bytes);
        Ok(())
    };
    insert_json(
        "run.json",
        selected(
            run,
            &[
                "id",
                "objective",
                "lead",
                "phase",
                "approved",
                "closed",
                "created",
            ],
        ),
    )?;
    let events = run["events"].as_array().ok_or("missing events")?;
    let mut decisions = Vec::new();
    let mut milestones = Vec::new();
    for event in events {
        if event["kind"] == "conclusion" {
            let body: Value = serde_json::from_str(event["body"].as_str().unwrap_or(""))
                .map_err(|_| format!("stored conclusion {} is not valid JSON", event["id"]))?;
            if !body.is_object() || !body["summary"].is_string() || !body["rationale"].is_string() {
                return Err(format!(
                    "stored conclusion {} has invalid decision fields",
                    event["id"]
                ));
            }
            decisions.push(json!({"id":event["id"],"thread_id":event["thread_id"],"author":event["actor"],"created":event["created"],"summary":body["summary"],"rationale":body["rationale"],"action":body["action"],"needs_lead":truthy(&body["needs_lead"])}));
        } else if event["kind"] == "closed" {
            milestones.push(json!({"id":event["id"],"author":event["actor"],"created":event["created"],"summary":event["body"]}));
        }
    }
    if !decisions.is_empty() {
        insert_json("decisions.json", json!(decisions))?;
    }
    if !milestones.is_empty() {
        insert_json("milestones.json", json!(milestones))?;
    }
    let artifacts: Vec<Value> = run["artifacts"]
        .as_array()
        .ok_or("missing artifacts")?
        .iter()
        .map(|a| selected(a, &["id", "actor", "kind", "title", "uri", "created"]))
        .collect();
    if !artifacts.is_empty() {
        insert_json("artifacts.json", json!(artifacts))?;
    }
    if let Some(spec) = run["spec"].as_str().filter(|s| !s.is_empty()) {
        let approved = truthy(&run["approved"]);
        let title = if approved {
            "Approved specification"
        } else {
            "Draft specification"
        };
        let lead = run["lead"].as_str().unwrap_or("");
        files.insert(format!("{prefix}specification.md"), format!("# {title}\n\nRun: `{id}`\n\nLead: `{lead}`\n\nApproved: `{approved}`\n\n---\n\n{spec}\n").into_bytes());
    }
    Ok(files)
}

pub fn export(id: &str, state: &Path) -> (u16, Value) {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return (
            400,
            json!({"error":"invalid_id","message":"invalid team run id"}),
        );
    }
    let path = state.join("teams.sqlite3");
    if !path.exists() {
        return (
            404,
            json!({"error":"run_not_found","message":"Team run was not found"}),
        );
    }
    let result = (|| -> Result<Option<Value>, String> {
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|e| e.to_string())?;
        db.execute_batch("BEGIN").map_err(|e| e.to_string())?;
        let Some(run) = crate::teams::snapshot(&db, id, true)? else {
            return Ok(None);
        };
        let files = records(&run)?;
        drop(db);
        crate::history_git::publish(&state.join("team-history"), id, &files).map(Some)
    })();
    match result {
        Ok(Some(value)) => (200, value),
        Ok(None) => (
            404,
            json!({"error":"run_not_found","message":"Team run was not found"}),
        ),
        Err(e) => (500, json!({"error":"history_export_failed","message":e})),
    }
}
