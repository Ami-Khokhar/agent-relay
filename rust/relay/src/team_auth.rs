use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

#[derive(Default)]
pub struct TeamAuth {
    // (run, participant, read_only). A read_only credential reaches only the
    // existing message surface (team view, messages, inbox, ack).
    tokens: HashMap<[u8; 32], (String, String, bool)>,
}

impl TeamAuth {
    pub fn authenticate(&self, token: &str) -> Option<(String, String)> {
        self.authenticate_scoped(token).map(|(run, participant, _)| (run, participant))
    }

    pub fn authenticate_scoped(&self, token: &str) -> Option<(String, String, bool)> {
        let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        self.tokens.get(&digest).cloned()
    }

    pub fn mint(&mut self, id: &str, body: &Value, state: &Path) -> (u16, Value) {
        let db = match crate::team_db::open_read(state.join("teams.sqlite3")) {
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
        let read_only = match body.get("scope") {
            None | Some(Value::Null) => false,
            Some(Value::String(s)) if s == "participant" => false,
            Some(Value::String(s)) if s == "read_only" => true,
            _ => return (400, json!({"error":"invalid_scope"})),
        };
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
            (id.to_owned(), participant.to_owned(), read_only),
        );
        (201, json!({"participantId":participant,"token":token,"scope":if read_only {"read_only"} else {"participant"}}))
    }

    pub fn revoke(&mut self, id: &str) {
        self.tokens.retain(|_, scope| scope.0 != id);
    }

    pub fn revoke_participant(&mut self, id: &str, participant: &str) {
        self.tokens
            .retain(|_, scope| scope.0 != id || scope.1 != participant);
    }

    pub fn view(&self, id: &str, participant: &str, state: &Path) -> (u16, Value) {
        let db = match crate::team_db::open_read(state.join("teams.sqlite3")) {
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
        filter_view(&mut team, participant);
        (200, json!({"team":team}))
    }
}

pub fn filter_view(team: &mut Value, participant: &str) {
    let Some(obj) = team.as_object_mut() else {
        return;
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
            e["visibility"] == "team"
                || ((e["recipient"].is_null() || e["recipient"] == participant || e["actor"] == participant)
                    && (e["actor"] == participant
                        || e["actor"] == "lead"
                        || e["recipient"] == participant))
        });
    }
    // Recompute correction links against only the events this participant may see.
    let visible: Vec<Value> = obj.get("events").cloned().unwrap_or_default().as_array().cloned().unwrap_or_default();
    let mut visible = visible;
    crate::teams::link_corrections(&mut visible);
    if let Some(events) = obj.get_mut("events").and_then(Value::as_array_mut) {
        *events = visible;
    }
    if let Some(inbox) = obj.get_mut("inbox").and_then(Value::as_object_mut) {
        inbox.retain(|key, _| key == participant);
    }
}
