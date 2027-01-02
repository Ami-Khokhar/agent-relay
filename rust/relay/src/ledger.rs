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
const FIELDS: [(&str, &str); 8] = [
    ("taskId", "id"),
    ("rootTaskId", "rootTaskId"),
    ("sessionId", "sessionId"),
    ("agentId", "agentId"),
    ("workflowId", "workflowId"),
    ("teamId", "teamId"),
    ("status", "status"),
    ("projectId", "projectId"),
];
pub const CREATED_OR_EMPTY: &str = "COALESCE(createdAt, '')";

#[derive(Default, Clone)]
struct UsageTotals {
    task_count: i64,
    by_status: [i64; 7],
    runtime_ms: i64,
    input_chars: i64,
    output_chars: i64,
    input_tokens: i64,
    output_tokens: i64,
    input_tokens_missing: i64,
    output_tokens_missing: i64,
}

impl UsageTotals {
    #[allow(clippy::too_many_arguments)]
    fn add_bucket(
        &mut self,
        status_idx: usize,
        count: i64,
        runtime_ms: i64,
        input_chars: i64,
        output_chars: i64,
        input_tokens: i64,
        output_tokens: i64,
        input_tokens_missing: i64,
        output_tokens_missing: i64,
    ) -> Result<(), String> {
        self.task_count = self.task_count.checked_add(count).ok_or("usage overflow")?;
        self.by_status[status_idx] = self.by_status[status_idx]
            .checked_add(count)
            .ok_or("usage overflow")?;
        self.runtime_ms = self
            .runtime_ms
            .checked_add(runtime_ms)
            .ok_or("usage overflow")?;
        self.input_chars = self
            .input_chars
            .checked_add(input_chars)
            .ok_or("usage overflow")?;
        self.output_chars = self
            .output_chars
            .checked_add(output_chars)
            .ok_or("usage overflow")?;
        self.input_tokens = self
            .input_tokens
            .checked_add(input_tokens)
            .ok_or("usage overflow")?;
        self.output_tokens = self
            .output_tokens
            .checked_add(output_tokens)
            .ok_or("usage overflow")?;
        self.input_tokens_missing = self
            .input_tokens_missing
            .checked_add(input_tokens_missing)
            .ok_or("usage overflow")?;
        self.output_tokens_missing = self
            .output_tokens_missing
            .checked_add(output_tokens_missing)
            .ok_or("usage overflow")?;
        Ok(())
    }

    fn to_value(&self) -> Value {
        let mut statuses = serde_json::Map::with_capacity(STATUSES.len());
        for (i, s) in STATUSES.iter().enumerate() {
            statuses.insert((*s).to_string(), json!(self.by_status[i]));
        }
        json!({
            "taskCount": self.task_count,
            "byStatus": statuses,
            "runtimeMs": self.runtime_ms,
            "inputChars": self.input_chars,
            "outputChars": self.output_chars,
            "inputTokens": self.input_tokens,
            "outputTokens": self.output_tokens,
            "inputTokensMissing": self.input_tokens_missing,
            "outputTokensMissing": self.output_tokens_missing,
        })
    }
}

fn sum_i64(row: &rusqlite::Row<'_>, idx: usize) -> Result<i64, String> {
    match row.get_ref(idx).map_err(|e| e.to_string())? {
        ValueRef::Null => Ok(0),
        ValueRef::Integer(n) => Ok(n),
        ValueRef::Real(_) => Err("usage overflow".into()),
        _ => Err("invalid ledger value".into()),
    }
}

fn query_usage(db: &Connection, where_sql: &str, args: &[String]) -> Result<Value, String> {
    let sql = format!(
        "SELECT status, agentId, workflowId, teamId, COUNT(*),          COALESCE(SUM(runtimeMs), 0), COALESCE(SUM(inputChars), 0), COALESCE(SUM(outputChars), 0),          COALESCE(SUM(inputTokens), 0), COALESCE(SUM(outputTokens), 0),          SUM(CASE WHEN inputTokens IS NULL THEN 1 ELSE 0 END),          SUM(CASE WHEN outputTokens IS NULL THEN 1 ELSE 0 END)          FROM tasks{where_sql} GROUP BY status, agentId, workflowId, teamId"
    );
    let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
    let mut rows = stmt
        .query(rusqlite::params_from_iter(args.iter()))
        .map_err(|e| e.to_string())?;
    let mut totals = UsageTotals::default();
    let mut groups: [BTreeMap<String, UsageTotals>; 3] = Default::default();
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let status: Option<String> = row.get(0).map_err(|e| e.to_string())?;
        let status_idx = status
            .as_deref()
            .and_then(|s| STATUSES.iter().position(|known| *known == s))
            .ok_or("invalid status in ledger")?;
        let agent_id: Option<String> = row.get(1).map_err(|e| e.to_string())?;
        let workflow_id: Option<String> = row.get(2).map_err(|e| e.to_string())?;
        let team_id: Option<String> = row.get(3).map_err(|e| e.to_string())?;
        let count = sum_i64(row, 4)?;
        let runtime_ms = sum_i64(row, 5)?;
        let input_chars = sum_i64(row, 6)?;
        let output_chars = sum_i64(row, 7)?;
        let input_tokens = sum_i64(row, 8)?;
        let output_tokens = sum_i64(row, 9)?;
        let input_tokens_missing = sum_i64(row, 10)?;
        let output_tokens_missing = sum_i64(row, 11)?;

        totals.add_bucket(
            status_idx,
            count,
            runtime_ms,
            input_chars,
            output_chars,
            input_tokens,
            output_tokens,
            input_tokens_missing,
            output_tokens_missing,
        )?;
        for (i, key) in [agent_id, workflow_id, team_id].into_iter().enumerate() {
            if let Some(key) = key {
                groups[i].entry(key).or_default().add_bucket(
                    status_idx,
                    count,
                    runtime_ms,
                    input_chars,
                    output_chars,
                    input_tokens,
                    output_tokens,
                    input_tokens_missing,
                    output_tokens_missing,
                )?;
            }
        }
    }
    let mut result = json!({"totals": totals.to_value()});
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
                    let mut val = v.to_value();
                    val[*field] = json!(k);
                    val
                })
                .collect(),
        );
    }
    Ok(result)
}

pub fn tasks_sql(
    mut clauses: Vec<String>,
    args: &mut Vec<String>,
    cursor: Option<Vec<String>>,
    limit: usize,
    records_projects: bool,
) -> String {
    if let Some(c) = cursor {
        let start_at_cursor = format!("{CREATED_OR_EMPTY} <= ?");
        let skip_cursor_row = format!("({CREATED_OR_EMPTY} < ? OR id < ?)");
        clauses.push(format!("({start_at_cursor} AND {skip_cursor_row})"));
        args.extend([c[0].clone(), c[0].clone(), c[1].clone()]);
    }
    let project = if records_projects { ", projectId" } else { "" };
    let mut sql = format!("SELECT id, parentTaskId, rootTaskId, depth, sessionId, agentId, workflowId, stepId, teamId, assignmentId, participantId, status, createdAt, startedAt, finishedAt, runtimeMs, inputChars, outputChars, inputTokens, outputTokens{project} FROM tasks");
    if !clauses.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&clauses.join(" AND "));
    }
    sql.push_str(&format!(" ORDER BY {CREATED_OR_EMPTY} DESC, id DESC LIMIT {}", limit + 1));
    sql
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
    if kind == "usage" {
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };
        return query_usage(&db, &where_sql, &args);
    }
    let records_projects = db
        .query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('tasks') WHERE name='projectId')", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let sql = tasks_sql(clauses, &mut args, cursor, limit, records_projects);
    let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
    let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let mut rows = stmt
        .query(rusqlite::params_from_iter(args.iter()))
        .map_err(|e| e.to_string())?;
    let mut data = Vec::new();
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
        data.push(Value::Object(obj));
    }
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
    Ok(json!({"tasks": data, "nextCursor": next}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn usage_counts_missing_tokens_and_groups_dimensions() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE tasks(id TEXT PRIMARY KEY, agentId TEXT, workflowId TEXT, teamId TEXT, status TEXT, createdAt TEXT, runtimeMs INTEGER, inputChars INTEGER, outputChars INTEGER, inputTokens INTEGER, outputTokens INTEGER);
             INSERT INTO tasks VALUES('t1','codex','wf1','team1','completed','2026-01-01T00:00:01Z',5,3,NULL,NULL,7);
             INSERT INTO tasks VALUES('t2','codex',NULL,'team1','failed','2026-01-01T00:00:02Z',10,4,8,12,NULL);
             INSERT INTO tasks VALUES('t3','echo','wf1',NULL,'completed','2026-01-01T00:00:03Z',2,1,2,3,4);",
        )
        .unwrap();
        let res = query_usage(&db, "", &[]).unwrap();
        let total = &res["totals"];
        assert_eq!(total["taskCount"], 3);
        assert_eq!(total["byStatus"]["completed"], 2);
        assert_eq!(total["byStatus"]["failed"], 1);
        assert_eq!(total["runtimeMs"], 17);
        assert_eq!(total["inputTokens"], 15);
        assert_eq!(total["outputTokens"], 11);
        assert_eq!(total["inputTokensMissing"], 1);
        assert_eq!(total["outputTokensMissing"], 1);
        assert_eq!(res["byAgent"].as_array().unwrap().len(), 2);
        assert_eq!(res["byWorkflow"][0]["workflowId"], "wf1");
        assert_eq!(res["byWorkflow"][0]["taskCount"], 2);
        assert_eq!(res["byTeam"][0]["teamId"], "team1");
        assert_eq!(res["byTeam"][0]["taskCount"], 2);
    }
    #[test]
    fn usage_rejects_invalid_status_and_overflow() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE tasks(id TEXT PRIMARY KEY, agentId TEXT, workflowId TEXT, teamId TEXT, status TEXT, runtimeMs INTEGER, inputChars INTEGER, outputChars INTEGER, inputTokens INTEGER, outputTokens INTEGER);
             INSERT INTO tasks VALUES('t1','codex',NULL,NULL,'bogus',1,1,1,1,1);",
        )
        .unwrap();
        assert!(query_usage(&db, "", &[]).is_err());

        let db2 = Connection::open_in_memory().unwrap();
        db2.execute_batch(
            "CREATE TABLE tasks(id TEXT PRIMARY KEY, agentId TEXT, workflowId TEXT, teamId TEXT, status TEXT, runtimeMs INTEGER, inputChars INTEGER, outputChars INTEGER, inputTokens INTEGER, outputTokens INTEGER);
             INSERT INTO tasks VALUES('t1','codex',NULL,NULL,'completed',9223372036854775807,0,0,0,0);
             INSERT INTO tasks VALUES('t2','echo',NULL,NULL,'completed',1,0,0,0,0);",
        )
        .unwrap();
        assert!(query_usage(&db2, "", &[]).is_err());
    }
    fn page_plan(path: &std::path::Path, cursor: Option<[&str; 2]>) -> String {
        let mut args = Vec::new();
        let cursor = cursor.map(|c| c.map(String::from).to_vec());
        let sql = tasks_sql(Vec::new(), &mut args, cursor, 50, false);
        let db = Connection::open(path).unwrap();
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let steps = stmt
            .query_map(rusqlite::params_from_iter(args.iter()), |r| r.get(3))
            .unwrap();
        steps.collect::<Result<Vec<String>, _>>().unwrap().join(" ")
    }
    #[test]
    fn task_pages_read_the_created_index_without_sorting() {
        let dir = crate::testing::temp_dir().join(format!("ledger-plan-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("executions.sqlite3");
        Connection::open(&path).unwrap().execute_batch(
            "CREATE TABLE tasks (id TEXT PRIMARY KEY, parentTaskId TEXT, rootTaskId TEXT, depth INTEGER, sessionId TEXT, agentId TEXT, workflowId TEXT, stepId TEXT, teamId TEXT, assignmentId TEXT, participantId TEXT, status TEXT, createdAt TEXT, startedAt TEXT, finishedAt TEXT, runtimeMs INTEGER, inputChars INTEGER, outputChars INTEGER, inputTokens INTEGER, outputTokens INTEGER);
             CREATE INDEX tasks_created ON tasks (createdAt DESC, id DESC);",
        )
        .unwrap();
        assert!(page_plan(&path, None).contains("TEMP B-TREE"));
        drop(crate::journal::Journal::open(&dir).unwrap());
        assert_eq!(page_plan(&path, None), "SCAN tasks USING INDEX tasks_created_order");
        for created in ["", "2026-01-01T00:00:00Z"] {
            assert_eq!(
                page_plan(&path, Some([created, "id"])),
                "SEARCH tasks USING INDEX tasks_created_order (<expr><?)"
            );
        }
        let old: i64 = Connection::open(&path)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='tasks_created'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(old, 0);
        std::fs::remove_dir_all(dir).unwrap();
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
