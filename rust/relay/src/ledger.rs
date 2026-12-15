use base64::{engine::general_purpose::URL_SAFE, Engine};
use rusqlite::{types::ValueRef, Connection, OpenFlags};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const STATUSES: [&str; 7] = [
    "cancelled",
    "completed",
    "failed",
    "interrupted",
    "queued",
    "running",
    "timed_out",
];
const FIELDS: [(&str, &str); 7] = [
    ("taskId", "id"),
    ("rootTaskId", "rootTaskId"),
    ("sessionId", "sessionId"),
    ("agentId", "agentId"),
    ("workflowId", "workflowId"),
    ("teamId", "teamId"),
    ("status", "status"),
];

fn empty() -> Value {
    let statuses: serde_json::Map<String, Value> =
        STATUSES.iter().map(|s| (s.to_string(), json!(0))).collect();
    json!({"taskCount":0,"byStatus":statuses,"runtimeMs":0,"inputChars":0,"outputChars":0,"inputTokens":0,"outputTokens":0,"inputTokensMissing":0,"outputTokensMissing":0})
}
fn add(result: &mut Value, row: &Value) -> Result<(), String> {
    result["taskCount"] = json!(result["taskCount"].as_i64().unwrap() + 1);
    let status = row["status"].as_str().ok_or("invalid status in ledger")?;
    let count = result["byStatus"][status]
        .as_i64()
        .ok_or("invalid status in ledger")?;
    result["byStatus"][status] = json!(count + 1);
    for key in [
        "runtimeMs",
        "inputChars",
        "outputChars",
        "inputTokens",
        "outputTokens",
    ] {
        if let Some(n) = row[key].as_i64() {
            result[key] = json!(result[key]
                .as_i64()
                .unwrap()
                .checked_add(n)
                .ok_or("usage overflow")?);
        } else if key.ends_with("Tokens") {
            let missing = format!("{key}Missing");
            result[&missing] = json!(result[&missing].as_i64().unwrap() + 1);
        }
    }
    Ok(())
}

pub fn query(kind: &str, filters: &BTreeMap<String, String>) -> Result<Value, String> {
    if [
        "AGENT_RELAY_WORKER_TOKEN",
        "AGENT_RELAY_TEAM_TOKEN",
        "AGENT_RELAY_PARENT_TASK_ID",
    ]
    .iter()
    .any(|k| std::env::var_os(k).is_some())
    {
        return Err("history unavailable in worker or team context".into());
    }
    if kind != "tasks" && kind != "usage" {
        return Err("invalid history kind".into());
    }
    for (k, v) in filters {
        if let Some((_, _)) = FIELDS.iter().find(|(name, _)| *name == k) {
            if v.is_empty()
                || v.chars().count() > 1024
                || (k == "status" && !STATUSES.contains(&v.as_str()))
            {
                return Err(format!("invalid {k}"));
            }
        } else if k != "limit" && k != "cursor" {
            return Err("invalid history filters".into());
        }
    }
    let limit_str = filters.get("limit").map(String::as_str).unwrap_or("100");
    let limit: usize = limit_str.parse().map_err(|_| "invalid limit")?;
    if !limit_str.bytes().all(|c| c.is_ascii_digit()) || !(1..=500).contains(&limit) {
        return Err("invalid limit".into());
    }
    let cursor: Option<Vec<String>> = if let Some(c) = filters.get("cursor") {
        if c.len() > 4096 {
            return Err("invalid cursor".into());
        }
        let bytes = URL_SAFE.decode(c).map_err(|_| "invalid cursor")?;
        let v: Vec<String> = serde_json::from_slice(&bytes).map_err(|_| "invalid cursor")?;
        if v.len() != 2 || v[1].is_empty() {
            return Err("invalid cursor".into());
        }
        Some(v)
    } else {
        None
    };
    let dir = std::env::var_os("AGENT_RELAY_STATE_DIR")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("A2A_RELAY_STATE_DIR").filter(|v| !v.is_empty()))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".local/state/agent-relay")
        });
    let path = dir.join("executions.sqlite3");
    // Reject symlinks in every path component before SQLite can follow them.
    let mut component = std::path::PathBuf::new();
    for part in path.components() {
        component.push(part);
        if std::fs::symlink_metadata(&component)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_symlink()
        {
            return Err("symlink in history path".into());
        }
    }
    let db = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|e| e.to_string())?;
    let mut clauses = Vec::new();
    let mut args: Vec<String> = Vec::new();
    for (key, column) in FIELDS {
        if let Some(v) = filters.get(key) {
            clauses.push(format!("\"{column}\" = ?"));
            args.push(v.clone());
        }
    }
    if kind == "tasks" {
        if let Some(c) = cursor {
            clauses.push(
                "(COALESCE(createdAt, '') < ? OR (COALESCE(createdAt, '') = ? AND id < ?))".into(),
            );
            args.extend([c[0].clone(), c[0].clone(), c[1].clone()]);
        }
    }
    let mut sql = "SELECT id, parentTaskId, rootTaskId, depth, sessionId, agentId, workflowId, stepId, teamId, assignmentId, participantId, status, createdAt, startedAt, finishedAt, runtimeMs, inputChars, outputChars, inputTokens, outputTokens FROM tasks".to_string();
    if !clauses.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&clauses.join(" AND "));
    }
    if kind == "tasks" {
        sql.push_str(&format!(
            " ORDER BY COALESCE(createdAt, '') DESC, id DESC LIMIT {}",
            limit + 1
        ));
    }
    let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
    let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let mut rows = stmt
        .query(rusqlite::params_from_iter(args.iter()))
        .map_err(|e| e.to_string())?;
    let mut data = Vec::new();
    let mut totals = empty();
    let mut groups: [BTreeMap<String, Value>; 3] = Default::default();
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let mut obj = serde_json::Map::new();
        for (i, name) in names.iter().enumerate() {
            let v = match row.get_ref(i).map_err(|e| e.to_string())? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => json!(n),
                ValueRef::Real(n) => json!(n),
                ValueRef::Text(s) => json!(std::str::from_utf8(s).map_err(|e| e.to_string())?),
                ValueRef::Blob(_) => return Err("invalid ledger value".into()),
            };
            obj.insert(name.clone(), v);
        }
        let record = Value::Object(obj);
        if kind == "tasks" {
            data.push(record);
        } else {
            add(&mut totals, &record)?;
            for (i, field) in ["agentId", "workflowId", "teamId"].iter().enumerate() {
                if let Some(key) = record[*field].as_str() {
                    add(
                        groups[i].entry(key.to_string()).or_insert_with(empty),
                        &record,
                    )?;
                }
            }
        }
    }
    if kind == "tasks" {
        let next = if data.len() > limit {
            let row = &data[limit - 1];
            Some(
                URL_SAFE.encode(
                    serde_json::to_vec(&json!([
                        row["createdAt"].as_str().unwrap_or(""),
                        row["id"]
                    ]))
                    .map_err(|e| e.to_string())?,
                ),
            )
        } else {
            None
        };
        data.truncate(limit);
        return Ok(json!({"tasks":data,"nextCursor":next}));
    }
    let mut result = json!({"totals":totals});
    for (i, (field, name)) in [
        ("agentId", "byAgent"),
        ("workflowId", "byWorkflow"),
        ("teamId", "byTeam"),
    ]
    .iter()
    .enumerate()
    {
        result[*name] = Value::Array(
            groups[i]
                .iter()
                .map(|(k, v)| {
                    let mut v = v.clone();
                    v[*field] = json!(k);
                    v
                })
                .collect(),
        );
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn usage_counts_missing_tokens() {
        let mut total = empty();
        add(&mut total, &json!({"status":"completed", "runtimeMs":5, "inputChars":3, "outputChars":null, "inputTokens":null, "outputTokens":7})).unwrap();
        assert_eq!(total["taskCount"], 1);
        assert_eq!(total["byStatus"]["completed"], 1);
        assert_eq!(total["inputTokensMissing"], 1);
        assert_eq!(total["outputTokensMissing"], 0);
        assert_eq!(total["outputTokens"], 7);
    }
    #[test]
    fn rejects_invalid_filters_before_open() {
        let mut filters = BTreeMap::new();
        filters.insert("limit".into(), "0".into());
        assert!(query("tasks", &filters).is_err());
        filters.insert("limit".into(), "1".into());
        filters.insert("status".into(), "unknown".into());
        assert!(query("tasks", &filters).is_err());
    }
}
