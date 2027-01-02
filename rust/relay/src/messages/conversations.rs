use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};

fn stamp(v: &Value) -> f64 {
    if let Some(n) = v.as_f64() {
        return n;
    }
    let s = v.as_str().unwrap_or("");
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|d| d.timestamp_micros() as f64 / 1e6)
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
                .map(|d| d.and_utc().timestamp_micros() as f64 / 1e6)
        })
        .unwrap_or(0.0)
}
fn slug_uri(s: &str) -> Option<String> {
    let u = url::Url::parse(s).ok()?;
    let slug = if u.scheme() == "artifact" && u.path().is_empty() {
        u.host_str()?.to_string()
    } else if ["http", "https"].contains(&u.scheme())
        && ["localhost", "127.0.0.1", "[::1]", "::1"].contains(&u.host_str()?)
    {
        u.path()
            .strip_prefix("/a/")?
            .trim_end_matches('/')
            .to_string()
    } else {
        return None;
    };
    Regex::new(r"^[a-z0-9][a-z0-9-]{0,63}$")
        .unwrap()
        .is_match(&slug)
        .then_some(slug)
}
fn add_replies(out: &mut Vec<Value>, slug: &str, items: &[Value], parent: &str, common: &Value) {
    for r in items {
        let id = r["id"].as_str().unwrap_or("");
        let mut m = common.clone();
        for (k, v) in [
            ("id", json!(format!("artifact:{slug}:{id}"))),
            ("replyTo", json!(parent)),
            ("author", r["author"].clone()),
            ("kind", json!("reply")),
            ("body", r["body"].clone()),
            ("created", r["created"].clone()),
        ] {
            m[k] = v;
        }
        out.push(m);
        add_replies(
            out,
            slug,
            r["replies"].as_array().map(Vec::as_slice).unwrap_or(&[]),
            id,
            common,
        );
    }
}
pub fn query(filters: &BTreeMap<String, String>) -> Result<Value, String> {
    let fields = [
        "teamId",
        "slug",
        "threadId",
        "surface",
        "recipient",
        "unreadOnly",
        "limit",
        "cursor",
    ];
    if filters.keys().any(|k| !fields.contains(&k.as_str())) {
        return Err("invalid conversation filters".into());
    }
    if filters
        .values()
        .any(|v| v.is_empty() || v.chars().count() > 2048)
    {
        return Err("conversation filters must be nonempty strings".into());
    }
    let idre = Regex::new(r"^[A-Za-z0-9_@.:-]{1,256}$").unwrap();
    for k in ["teamId", "threadId", "recipient"] {
        if filters.get(k).is_some_and(|v| !idre.is_match(v)) {
            return Err(format!("invalid {k}"));
        }
    }
    if filters.get("slug").is_some_and(|v| {
        !Regex::new(r"^[a-z0-9][a-z0-9-]{0,63}$")
            .unwrap()
            .is_match(v)
    }) {
        return Err("invalid slug".into());
    }
    if !["team", "artifact"].contains(&filters.get("surface").map(String::as_str).unwrap_or("team"))
    {
        return Err("invalid surface".into());
    }
    if !["true", "false"].contains(
        &filters
            .get("unreadOnly")
            .map(String::as_str)
            .unwrap_or("false"),
    ) {
        return Err("invalid unreadOnly".into());
    }
    let raw = filters.get("limit").map(String::as_str).unwrap_or("50");
    let limit = raw
        .parse::<usize>()
        .ok()
        .filter(|n| {
            *n >= 1 && *n <= 200 && raw.len() <= 3 && raw.bytes().all(|b| b.is_ascii_digit())
        })
        .ok_or("limit must be between 1 and 200")?;
    // Cursors that were handed out carry a hash of this text, with its spaces after separators.
    let f: BTreeMap<_, _> = filters
        .iter()
        .filter(|(k, _)| *k != "cursor" && *k != "limit")
        .collect();
    let serial = format!(
        "{{{}}}",
        f.iter()
            .map(|(k, v)| format!(
                "{}: {}",
                serde_json::to_string(k).unwrap(),
                serde_json::to_string(v).unwrap()
            ))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let fingerprint = format!("{:x}", Sha256::digest(serial.as_bytes()));
    let after = if let Some(c) = filters.get("cursor") {
        let bytes = URL_SAFE_NO_PAD.decode(c).map_err(|_| "invalid cursor")?;
        let v: Value = serde_json::from_slice(&bytes).map_err(|_| "invalid cursor")?;
        let key = v["key"]
            .as_array()
            .filter(|x| x.len() == 2)
            .ok_or("invalid cursor")?;
        if v["filter"] != fingerprint {
            return Err("invalid cursor".into());
        }
        Some((
            key[0].as_f64().ok_or("invalid cursor")?,
            key[1].as_str().ok_or("invalid cursor")?.to_string(),
        ))
    } else {
        None
    };
    let mut messages = Vec::new();
    let mut links: HashMap<String, HashSet<String>> = HashMap::new();
    let root = std::env::var_os("AGENT_RELAY_STATE_DIR")
        .or_else(|| std::env::var_os("A2A_RELAY_STATE_DIR"));
    if let Some(root) = root {
        let path = std::path::PathBuf::from(root).join(crate::stores::TEAMS);
        if std::fs::symlink_metadata(&path)
            .map(|m| m.is_file() && !m.file_type().is_symlink())
            .unwrap_or(false)
        {
            let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|e| e.to_string())?;
            db.execute_batch("PRAGMA query_only=ON")
                .map_err(|e| e.to_string())?;
            let tables: HashSet<String> = db
                .prepare("SELECT name FROM sqlite_master WHERE type='table'")
                .map_err(|e| e.to_string())?
                .query_map([], |r| r.get(0))
                .map_err(|e| e.to_string())?
                .collect::<Result<_, _>>()
                .map_err(|e| e.to_string())?;
            if tables.contains("events") && tables.contains("artifacts") {
                let mut st = db
                    .prepare("SELECT run_id,uri FROM artifacts")
                    .map_err(|e| e.to_string())?;
                for row in st
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                    .map_err(|e| e.to_string())?
                {
                    let (run, uri) = row.map_err(|e| e.to_string())?;
                    if let Some(s) = slug_uri(&uri) {
                        links.entry(s).or_default().insert(run);
                    }
                }
                let mut deliveries: HashMap<String, Vec<Value>> = HashMap::new();
                if tables.contains("deliveries") {
                    let mut st = db
                        .prepare("SELECT event_id,recipient,acknowledged FROM deliveries")
                        .map_err(|e| e.to_string())?;
                    for row in st
                        .query_map([], |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, Option<f64>>(2)?,
                            ))
                        })
                        .map_err(|e| e.to_string())?
                    {
                        let (id, recipient, ack) = row.map_err(|e| e.to_string())?;
                        deliveries
                            .entry(id)
                            .or_default()
                            .push(json!({"recipient":recipient,"acknowledged":ack}));
                    }
                }
                let mut questions: HashMap<String, Option<String>> = HashMap::new();
                if tables.contains("user_questions") {
                    let mut st = db
                        .prepare("SELECT event_id,answer_event_id FROM user_questions")
                        .map_err(|e| e.to_string())?;
                    for row in st
                        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                        .map_err(|e| e.to_string())?
                    {
                        let (a, b) = row.map_err(|e| e.to_string())?;
                        questions.insert(a, b);
                    }
                }
                let has_request_cols = ["request_kind", "reply_to"].iter().all(|c| {
                    db.prepare("SELECT 1 FROM pragma_table_info('events') WHERE name=?1")
                        .and_then(|mut s| s.exists([*c]))
                        .unwrap_or(false)
                });
                let mut replied: HashSet<String> = HashSet::new();
                if has_request_cols {
                    let mut st = db
                        .prepare("SELECT reply_to FROM events WHERE reply_to IS NOT NULL")
                        .map_err(|e| e.to_string())?;
                    for row in st
                        .query_map([], |r| r.get::<_, String>(0))
                        .map_err(|e| e.to_string())?
                    {
                        replied.insert(row.map_err(|e| e.to_string())?);
                    }
                }
                let extra = if has_request_cols {
                    ",request_kind,reply_to"
                } else {
                    ",NULL,NULL"
                };
                let mut st=db.prepare(&format!("SELECT id,run_id,thread_id,actor,recipient,kind,body,created,assignment_id{extra} FROM events WHERE run_id<>'' ORDER BY seq")).map_err(|e|e.to_string())?;
                let rows = st
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, Option<String>>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, f64>(7)?,
                            r.get::<_, Option<String>>(8)?,
                            r.get::<_, Option<String>>(9)?,
                            r.get::<_, Option<String>>(10)?,
                        ))
                    })
                    .map_err(|e| e.to_string())?;
                for row in rows {
                    let (
                        id,
                        team,
                        thread,
                        actor,
                        recipient,
                        kind,
                        body,
                        created,
                        assignment,
                        request_kind,
                        reply_to_col,
                    ) = row.map_err(|e| e.to_string())?;
                    if ![
                        "message",
                        "question",
                        "proposal",
                        "challenge",
                        "request",
                        "advice",
                        "blocker",
                        "review_request",
                        "conclusion",
                        "user_question",
                        "user_answer",
                    ]
                    .contains(&kind.as_str())
                    {
                        continue;
                    }
                    let before = thread.filter(|x| !x.is_empty() && *x != id);
                    let thread = before.clone().filter(|_| kind != "user_question").unwrap_or_else(|| id.clone());
                    let status = questions
                        .get(&id)
                        .map(|a| {
                            if a.as_ref().is_some_and(|s| !s.is_empty()) {
                                "answered"
                            } else {
                                "pending"
                            }
                        })
                        .or_else(|| {
                            request_kind.as_ref().map(|_| {
                                if replied.contains(&id) {
                                    "answered"
                                } else {
                                    "pending"
                                }
                            })
                        });
                    let reply_to = reply_to_col
                        .filter(|s| !s.is_empty())
                        .or(before);
                    messages.push(json!({"id":format!("team:{team}:{id}"),"threadId":thread,"replyTo":reply_to,"surface":"team","author":actor,"recipients":recipient.into_iter().filter(|s|!s.is_empty()).collect::<Vec<_>>(),"kind":kind,"requestKind":request_kind,"body":body,"created":created,"context":{"teamId":team,"assignmentId":assignment},"status":status,"delivery":deliveries.get(&id).cloned().unwrap_or_default()}));
                }
            }
        }
    }
    for a in crate::artifacts::delivery::artifacts()? {
        let slug = a["slug"].as_str().unwrap_or("");
        let mut teams: Vec<_> = links.get(slug).into_iter().flatten().cloned().collect();
        teams.sort();
        for c in a["comments"].as_array().into_iter().flatten() {
            let id = c["id"].as_str().unwrap_or("");
            let common = json!({"threadId":id,"surface":"artifact","recipients":c.get("to").cloned().unwrap_or(json!([])),"context":{"slug":slug,"teamIds":teams,"version":c["version"],"anchor":c["anchor"]},"status":c["status"],"delivery":c.get("delivery").cloned().unwrap_or(json!([]))});
            let mut m = common.clone();
            for (k, v) in [
                ("id", json!(format!("artifact:{slug}:{id}"))),
                ("replyTo", Value::Null),
                ("author", c["author"].clone()),
                ("kind", json!("comment")),
                ("body", c["body"].clone()),
                ("created", c["created"].clone()),
            ] {
                m[k] = v;
            }
            messages.push(m);
            add_replies(
                &mut messages,
                slug,
                c["replies"].as_array().map(Vec::as_slice).unwrap_or(&[]),
                id,
                &common,
            );
        }
    }
    messages.retain(|m| {
        let ctx = &m["context"];
        if filters.get("surface").is_some_and(|v| m["surface"] != *v)
            || filters.get("threadId").is_some_and(|v| m["threadId"] != *v)
        {
            return false;
        }
        if let Some(v) = filters.get("teamId") {
            if ctx["teamId"] != *v
                && !ctx["teamIds"]
                    .as_array()
                    .is_some_and(|a| a.contains(&json!(v)))
            {
                return false;
            }
        }
        if let Some(v) = filters.get("slug") {
            if ctx["slug"] != *v
                && !ctx["teamId"]
                    .as_str()
                    .is_some_and(|t| links.get(v).is_some_and(|s| s.contains(t)))
            {
                return false;
            }
        }
        let recipient = filters.get("recipient");
        if recipient.is_some_and(|v| {
            !m["recipients"]
                .as_array()
                .is_some_and(|a| a.contains(&json!(v)))
        }) {
            return false;
        }
        if filters.get("unreadOnly").is_some_and(|v| v == "true") {
            return m["delivery"].as_array().is_some_and(|ds| {
                ds.iter().any(|d| {
                    let matches = recipient.is_none_or(|r| {
                        d.get("recipient").or_else(|| d.get("handle")) == Some(&json!(r))
                    });
                    matches
                        && if m["surface"] == "team" {
                            d["acknowledged"].is_null()
                        } else {
                            d["state"] == "queued" || d["state"] == "waiting"
                        }
                })
            });
        }
        true
    });
    messages.sort_by(|a, b| {
        stamp(&a["created"])
            .total_cmp(&stamp(&b["created"]))
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });
    if let Some((s, id)) = after {
        messages
            .retain(|m| (stamp(&m["created"]), m["id"].as_str().unwrap_or("")) > (s, id.as_str()));
    }
    let more = messages.len() > limit;
    messages.truncate(limit);
    let next = if more {
        let m = messages.last().unwrap();
        Some(
            URL_SAFE_NO_PAD.encode(
                serde_json::to_vec(
                    &json!({"filter":fingerprint,"key":[stamp(&m["created"]),m["id"]]}),
                )
                .unwrap(),
            ),
        )
    } else {
        None
    };
    Ok(json!({"messages":messages,"nextCursor":next}))
}
