use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

fn key(scope: &Value) -> Result<String, String> {
    let object = scope.as_object().ok_or("handoff scope must be an object")?;
    let mut values = Vec::new();
    for name in [
        "sourceAgent",
        "replacementAgent",
        "harness",
        "provider",
        "model",
        "reason",
        "location",
        "sourceRepo",
        "worktree",
        "branch",
        "targetFingerprint",
    ] {
        let value = object
            .get(name)
            .ok_or_else(|| format!("missing handoff scope: {name}"))?;
        if matches!(name, "provider" | "model") && value.is_null() {
            values.push(Value::Null);
        } else if value.as_str().map_or(false, |s| !s.trim().is_empty()) {
            values.push(value.clone());
        } else {
            return Err(format!("invalid handoff scope: {name}"));
        }
    }
    if scope["reason"] != "handoff" || scope["location"] != "isolated_snapshot" {
        return Err("invalid handoff reason or location".into());
    }
    Ok(json!(values).to_string())
}

pub fn remember(db: &Connection, scope: &Value, now: f64) -> Result<(), String> {
    let key = key(scope)?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS team_handoff_rules(scope TEXT PRIMARY KEY, created REAL NOT NULL)")
        .map_err(|e| e.to_string())?;
    db.execute(
        "INSERT OR REPLACE INTO team_handoff_rules(scope,created) VALUES(?1,?2)",
        params![key, now],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn matches(db: &Connection, scope: &Value) -> Result<bool, String> {
    let key = key(scope)?;
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='team_handoff_rules')", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if !exists {
        return Ok(false);
    }
    Ok(db
        .query_row(
            "SELECT 1 FROM team_handoff_rules WHERE scope=?1",
            [key],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rules_require_every_exact_scope_field() {
        let db = Connection::open_in_memory().unwrap();
        let scope = json!({"sourceAgent":"a","replacementAgent":"b","harness":"h","provider":null,"model":null,"reason":"handoff","location":"isolated_snapshot","sourceRepo":"/repo","worktree":"/tree","branch":"relay/test","targetFingerprint":"fingerprint"});
        assert!(!matches(&db, &scope).unwrap());
        remember(&db, &scope, 1.0).unwrap();
        assert!(matches(&db, &scope).unwrap());
        for field in [
            "sourceAgent",
            "replacementAgent",
            "harness",
            "provider",
            "model",
            "reason",
            "location",
            "sourceRepo",
            "worktree",
            "branch",
            "targetFingerprint",
        ] {
            let mut changed = scope.clone();
            changed[field] = json!("different");
            assert!(!matches(&db, &changed).unwrap_or(false), "{field}");
            changed.as_object_mut().unwrap().remove(field);
            assert!(matches(&db, &changed).is_err(), "{field}");
        }
    }
}
