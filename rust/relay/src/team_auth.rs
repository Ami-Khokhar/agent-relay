use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

#[derive(Default)]
pub struct TeamAuth {
    tokens: HashMap<[u8; 32], (String, String)>,
}

impl TeamAuth {
    pub fn authenticate(&self, token: &str) -> Option<(String, String)> {
        let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        self.tokens.get(&digest).cloned()
    }

    pub fn mint(&mut self, id: &str, body: &Value, state: &Path) -> (u16, Value) {
        let db = match Connection::open_with_flags(
            state.join("teams.sqlite3"),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        ) {
            Ok(db) => db,
            Err(_) => {
                return (
                    404,
                    json!({"error":"run_not_found","message":"Team run was not found"}),
                )
            }
        };
        let run: Result<Option<(String, bool)>, _> = db
            .query_row("SELECT lead,closed FROM runs WHERE id=?", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional();
        let (lead, closed) = match run {
            Ok(Some(run)) => run,
            Ok(None) => {
                return (
                    404,
                    json!({"error":"run_not_found","message":"Team run was not found"}),
                )
            }
            Err(_) => return (500, json!({"error":"internal_error"})),
        };
        if closed {
            return (
                409,
                json!({"error":"run_closed","message":"Closed team runs cannot be changed"}),
            );
        }
        let Some(participant) = body.get("participantId").and_then(Value::as_str) else {
            return (400, json!({"error":"invalid_participant"}));
        };
        let exists: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM participants WHERE run_id=? AND id=?)",
                [id, participant],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if participant == lead || !exists {
            return (400, json!({"error":"invalid_participant"}));
        }
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        self.tokens
            .retain(|_, scope| scope.0 != id || scope.1 != participant);
        self.tokens.insert(
            Sha256::digest(token.as_bytes()).into(),
            (id.to_owned(), participant.to_owned()),
        );
        (201, json!({"participantId":participant,"token":token}))
    }

    pub fn revoke(&mut self, id: &str) {
        self.tokens.retain(|_, scope| scope.0 != id);
    }

    pub fn view(&self, id: &str, participant: &str, state: &Path) -> (u16, Value) {
        let db = match Connection::open_with_flags(
            state.join("teams.sqlite3"),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        ) {
            Ok(db) => db,
            Err(_) => return (404, json!({"error":"run_not_found"})),
        };
        if db.execute_batch("BEGIN").is_err() {
            return (500, json!({"error":"internal_error"}));
        }
        let mut team = match crate::teams::snapshot(&db, id, true) {
            Ok(Some(team)) => team,
            Ok(None) => return (404, json!({"error":"run_not_found"})),
            Err(_) => return (500, json!({"error":"internal_error"})),
        };
        if team["closed"] == true {
            return (403, json!({"error":"forbidden"}));
        }
        let Some(obj) = team.as_object_mut() else {
            return (500, json!({"error":"internal_error"}));
        };
        obj.remove("provenance");
        let mut mine = HashSet::new();
        if let Some(assignments) = obj.get_mut("assignments").and_then(Value::as_array_mut) {
            assignments.retain(|a| a["participant_id"] == participant);
            for a in assignments {
                if let Some(id) = a["id"].as_str() {
                    mine.insert(id.to_owned());
                }
            }
        }
        if let Some(attempts) = obj.get_mut("attempts").and_then(Value::as_array_mut) {
            attempts.retain(|a| {
                a["assignment_id"]
                    .as_str()
                    .is_some_and(|id| mine.contains(id))
            });
        }
        if let Some(events) = obj.get_mut("events").and_then(Value::as_array_mut) {
            events.retain(|e| {
                (e["recipient"].is_null()
                    || e["recipient"] == participant
                    || e["actor"] == participant)
                    && (e["actor"] == participant
                        || e["actor"] == "lead"
                        || e["recipient"] == participant)
            });
        }
        if let Some(inbox) = obj.get_mut("inbox").and_then(Value::as_object_mut) {
            inbox.retain(|key, _| key == participant);
        }
        (200, json!({"team":team}))
    }
}
