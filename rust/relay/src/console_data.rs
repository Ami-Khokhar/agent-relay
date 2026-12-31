//! Read-only owner console projections. No schema is created or modified.
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

const KINDS: &str = "'message','question','proposal','challenge','request','advice','conclusion'";

pub(crate) fn team_reader(path: &Path) -> Result<Connection, String> {
    if path.file_name().and_then(|s| s.to_str()) != Some("teams.sqlite3") {
        return Err("no existing team database".into());
    }
    let parent = path.parent().ok_or("invalid team database path")?;
    let p = fs::symlink_metadata(parent).map_err(|_| "no team directory")?;
    if !p.is_dir() || p.uid() != unsafe { libc::geteuid() } || p.mode() & 0o077 != 0 {
        return Err("team directory must be private and user-owned".into());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| "no existing team database")?;
    let m = file
        .metadata()
        .map_err(|_| "cannot inspect team database")?;
    if !m.is_file() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o022 != 0 {
        return Err("unsafe team database".into());
    }
    // Avoid creating SQLite sidecars during a read-only request.
    for suffix in ["-wal", "-shm", "-journal"] {
        match fs::symlink_metadata(parent.join(format!("teams.sqlite3{suffix}"))) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err("team database has active sidecar state".into()),
        }
    }
    let mut header = [0u8; 20];
    file.read_exact(&mut header)
        .map_err(|_| "invalid team database")?;
    if &header[..16] != b"SQLite format 3\0" || header[18] != 1 || header[19] != 1 {
        return Err("team database must be checkpointed".into());
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NOFOLLOW
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| "cannot read team database")?;
    db.busy_timeout(std::time::Duration::from_secs(1))
        .map_err(|_| "cannot configure team database")?;
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; BEGIN;")
        .map_err(|_| "cannot secure team database")?;
    let after = fs::symlink_metadata(path).map_err(|_| "team database changed")?;
    if !after.is_file() || after.dev() != m.dev() || after.ino() != m.ino() {
        return Err("team database changed".into());
    }
    Ok(db)
}
fn table_exists(db: &Connection, name: &str) -> bool {
    db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)", [name], |r| r.get(0)).unwrap_or(false)
}
fn column_exists(db: &Connection, table: &str, column: &str) -> bool {
    db.query_row(&format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name=?1)"), [column], |r| r.get(0)).unwrap_or(false)
}
fn project_segment(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.~:-".contains(&c))
}
fn projects(db: &Connection) -> Vec<Value> {
    use std::collections::{HashMap, HashSet};
    if !table_exists(db, "projects") { return Vec::new(); }
    let mut rows = Vec::new();
    if let Ok(mut stmt) = db.prepare("SELECT id,name,parent_id FROM projects WHERE owner='owner' ORDER BY created,id LIMIT 200") {
        if let Ok(iter) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?))) {
            for row in iter.flatten() { rows.push(row); }
        }
    }
    let mut participants: HashMap<String, Vec<String>> = HashMap::new();
    if table_exists(db, "project_participants") {
        if let Ok(mut stmt) = db.prepare("SELECT project_id,participant_id FROM project_participants ORDER BY participant_id LIMIT 2000") {
            if let Ok(iter) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
                for (project, participant) in iter.flatten() { if project_segment(&participant) { participants.entry(project).or_default().push(participant); } }
            }
        }
    }
    let mut teams: HashMap<String, Vec<String>> = HashMap::new();
    let mut sessions: HashMap<String, Vec<String>> = HashMap::new();
    if table_exists(db, "project_links") {
        if let Ok(mut stmt) = db.prepare("SELECT project_id,kind,ref_id FROM project_links ORDER BY ref_id LIMIT 2000") {
            if let Ok(iter) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))) {
                for (project, kind, reference) in iter.flatten() {
                    if !project_segment(&reference) { continue; }
                    if kind == "team" { teams.entry(project).or_default().push(reference); }
                    else if kind == "session" { sessions.entry(project).or_default().push(reference); }
                }
            }
        }
    }
    let mut out = Vec::new();
    for (id, name, parent_id) in &rows {
        let (mut names, mut ids, mut seen, mut cursor) = (vec![name.clone()], vec![id.clone()], HashSet::from([id.as_str()]), parent_id.as_deref());
        while let Some(parent) = cursor {
            if !seen.insert(parent) { break; }
            let Some((_, parent_name, next)) = rows.iter().find(|(row_id, _, _)| row_id == parent).map(|(_, n, p)| (n.as_str(), n.as_str(), p.as_deref())) else { break; };
            names.push(parent_name.to_owned()); ids.push(parent.to_owned()); cursor = next;
        }
        names.reverse(); ids.reverse();
        out.push(json!({"id": id, "name": name, "parentId": parent_id, "path": names.join(" / "), "pathIds": ids,
            "participants": participants.get(id).cloned().unwrap_or_default(), "teamIds": teams.get(id).cloned().unwrap_or_default(), "sessionIds": sessions.get(id).cloned().unwrap_or_default()}));
    }
    out
}
fn metadata(path: &Path, show_text: bool) -> Result<(Vec<Value>, Vec<Value>, Vec<Value>, Vec<Value>, Vec<Value>), String> {
    let db = team_reader(path)?;
    let mut stmt = db
        .prepare("SELECT id,phase FROM runs ORDER BY updated DESC LIMIT 40")
        .map_err(|_| "invalid team database")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|_| "invalid teams")?;
    let mut teams = Vec::new();
    for row in rows {
        let (id, phase) = row.map_err(|_| "invalid teams")?;
        if crate::doorway_read::name(&id) && crate::doorway_read::name(&phase) {
            teams.push(
                json!({"id":id,"name":format!("Team {}", &id[..id.len().min(8)]),"status":phase}),
            );
        }
    }
    let team_visible = if column_exists(&db, "events", "visibility") { "MAX(CASE WHEN visibility='team' THEN 1 ELSE 0 END)" } else { "0" };
    let sql = format!("SELECT run_id,thread_id,MAX(CASE WHEN kind='conclusion' THEN 1 ELSE 0 END),{team_visible} FROM events WHERE thread_id IS NOT NULL AND kind IN ({KINDS}) GROUP BY run_id,thread_id ORDER BY MAX(seq) DESC LIMIT 100");
    let mut stmt = db.prepare(&sql).map_err(|_| "invalid team database")?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
        .map_err(|_| "invalid threads")?;
    let mut threads = Vec::new();
    for row in rows {
        let (team, id, concluded, shared) = row.map_err(|_| "invalid threads")?;
        if crate::doorway_read::name(&team) && crate::doorway_read::name(&id) {
            threads.push(json!({"id":id,"teamId":team,"status":if concluded != 0 {"concluded"} else {"open"},"visibility":if shared != 0 {"team"} else {"direct"}}));
        }
    }
    let mut stmt = db.prepare("SELECT a.id,a.run_id,a.participant_id,a.updated,a.dependencies, (SELECT status FROM attempts t WHERE t.assignment_id=a.id AND t.assignment_revision=a.revision ORDER BY t.updated DESC,t.id DESC LIMIT 1) FROM assignments a WHERE a.run_id IN (SELECT id FROM runs ORDER BY updated DESC LIMIT 40) ORDER BY a.updated DESC,a.id LIMIT 200").map_err(|_| "invalid assignments")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, f64>(3)?, r.get::<_, String>(4)?, r.get::<_, Option<String>>(5)?))).map_err(|_| "invalid assignments")?;
    let mut tasks = Vec::new();
    for row in rows {
        let (id, team, participant, updated, deps, status) = row.map_err(|_| "invalid assignments")?;
        let dependencies: Vec<String> = serde_json::from_str(&deps).map_err(|_| "invalid dependencies")?;
        if crate::doorway_read::name(&id) && crate::doorway_read::name(&team) && crate::doorway_read::name(&participant) {
            tasks.push(json!({"id":id,"teamId":team,"participant":participant,"status":status.unwrap_or_else(|| "not_started".into()),"updatedAt":updated,"dependencies":dependencies}));
        }
    }
    let mut stmt = db.prepare("SELECT e.id,e.run_id,substr(e.body,1,2000) FROM user_questions q JOIN events e ON e.id=q.event_id JOIN runs r ON r.id=e.run_id AND r.closed=0 WHERE q.answer_event_id IS NULL AND e.kind='user_question' ORDER BY e.seq DESC LIMIT 100").map_err(|_| "invalid team database")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))).map_err(|_| "invalid questions")?;
    let mut questions = Vec::new();
    for row in rows {
        let (id, team, question) = row.map_err(|_| "invalid questions")?;
        if crate::doorway_read::name(&id) && crate::doorway_read::name(&team) {
            let mut item = json!({"id":id,"teamId":team});
            if show_text {
                item["question"] = json!(question);
            }
            questions.push(item);
        }
    }
    Ok((teams, threads, tasks, questions, projects(&db)))
}
fn optional_name(value: Option<String>) -> Value {
    match value.filter(|item| crate::doorway_read::name(item)) {
        Some(item) => json!(item),
        None => Value::Null,
    }
}
pub(crate) fn parse_after_seq(query: &str) -> Result<i64, String> {
    let value = query
        .strip_prefix("after_seq=")
        .ok_or_else(|| "invalid_request".to_string())?;
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err("invalid_request".into());
    }
    value
        .parse::<i64>()
        .map_err(|_| "invalid_request".to_string())
}
/// Bounded read-only run events. Bodies stay out of this projection.
pub(crate) fn run_trace(path: &Path, run_id: &str, after_seq: Option<i64>) -> Result<Value, String> {
    if !crate::doorway_read::name(run_id) {
        return Err("run not found".into());
    }
    let db = team_reader(path)?;
    let run = db
        .query_row(
            "SELECT id,phase FROM runs WHERE id=?",
            params![run_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .map_err(|_| "run not found")?;
    if !crate::doorway_read::name(&run.0) || !crate::doorway_read::name(&run.1) {
        return Err("run not found".into());
    }
    let mut stmt = db.prepare("SELECT a.id,a.run_id,a.participant_id,a.updated,a.dependencies, (SELECT status FROM attempts t WHERE t.assignment_id=a.id AND t.assignment_revision=a.revision ORDER BY t.updated DESC,t.id DESC LIMIT 1) FROM assignments a WHERE a.run_id=? ORDER BY a.updated DESC,a.id LIMIT 200").map_err(|_| "invalid assignments")?;
    let rows = stmt.query_map(params![run_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, f64>(3)?, r.get::<_, String>(4)?, r.get::<_, Option<String>>(5)?))).map_err(|_| "invalid assignments")?;
    let mut tasks = Vec::new();
    for row in rows {
        let (id, team, participant, updated, deps, status) = row.map_err(|_| "invalid assignments")?;
        let dependencies: Vec<String> = serde_json::from_str(&deps).map_err(|_| "invalid dependencies")?;
        if crate::doorway_read::name(&id) && crate::doorway_read::name(&team) && crate::doorway_read::name(&participant) {
            tasks.push(json!({"id":id,"teamId":team,"participant":participant,"status":status.unwrap_or_else(|| "not_started".into()),"updatedAt":updated,"dependencies":dependencies}));
        }
    }
    let visibility = if column_exists(&db, "events", "visibility") { "visibility" } else { "'direct'" };
    let mut ordered = Vec::new();
    if let Some(cursor) = after_seq {
        let sql = format!("SELECT seq,id,kind,actor,recipient,thread_id,assignment_id,created,{visibility} FROM events WHERE run_id=? AND seq>? ORDER BY seq ASC LIMIT 201");
        let mut stmt = db.prepare(&sql).map_err(|_| "invalid events")?;
        let rows = stmt
            .query_map(params![run_id, cursor], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, f64>(7)?,
                    r.get::<_, String>(8)?,
                ))
            })
            .map_err(|_| "invalid events")?;
        for row in rows {
            ordered.push(row.map_err(|_| "invalid events")?);
        }
    } else {
        let sql = format!("SELECT seq,id,kind,actor,recipient,thread_id,assignment_id,created,{visibility} FROM events WHERE run_id=? ORDER BY seq DESC LIMIT 201");
        let mut stmt = db.prepare(&sql).map_err(|_| "invalid events")?;
        let rows = stmt
            .query_map(params![run_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, f64>(7)?,
                    r.get::<_, String>(8)?,
                ))
            })
            .map_err(|_| "invalid events")?;
        for row in rows {
            ordered.push(row.map_err(|_| "invalid events")?);
        }
    }
    let truncated = ordered.len() > 200;
    ordered.truncate(200);
    if after_seq.is_none() {
        ordered.reverse();
    }
    let mut events = Vec::new();
    for (seq, id, kind, actor, recipient, thread, assignment, created, visibility) in ordered {
        if !crate::doorway_read::name(&id) || !crate::doorway_read::name(&kind) {
            continue;
        }
        let actor = actor
            .filter(|item| crate::doorway_read::name(item))
            .unwrap_or_else(|| "unknown".into());
        events.push(json!({
            "id": id,
            "seq": seq,
            "kind": kind,
            "actor": actor,
            "recipient": optional_name(recipient),
            "threadId": optional_name(thread),
            "assignmentId": optional_name(assignment),
            "createdAt": created,
            "source": "team",
            "visibility": if visibility == "team" { "team" } else { "direct" }
        }));
    }
    let has_participants: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='participants')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    let mut participants = Vec::new();
    if has_participants {
        if let Ok(mut stmt) = db.prepare("SELECT id FROM participants WHERE run_id=? ORDER BY id LIMIT 100") {
            if let Ok(rows) = stmt.query_map(params![run_id], |r| r.get::<_, String>(0)) {
                for row in rows.flatten() {
                    if crate::doorway_read::name(&row) {
                        participants.push(json!(row));
                    }
                }
            }
        }
    }
    Ok(json!({
        "runId": run.0,
        "name": format!("Team {}", &run_id[..run_id.len().min(8)]),
        "status": run.1,
        "source": "team",
        "truncated": truncated,
        "participants": participants,
        "tasks": tasks,
        "events": events
    }))
}
/// Returns no conversation text unless explicitly enabled by the caller.
pub(crate) fn thread_messages(
    path: &Path,
    team: &str,
    thread: &str,
    show_text: bool,
) -> Result<Value, String> {
    if !show_text {
        return Err("conversation_text_disabled".into());
    }
    if !crate::doorway_read::name(team) || !crate::doorway_read::name(thread) {
        return Err("thread not found".into());
    }
    let db = team_reader(path)?;
    let sql = format!("SELECT kind,actor,substr(body,1,2000) FROM events WHERE run_id=? AND thread_id=? AND kind IN ({KINDS}) ORDER BY seq DESC LIMIT 40");
    let mut stmt = db.prepare(&sql).map_err(|_| "invalid team database")?;
    let rows = stmt
        .query_map(params![team, thread], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(|_| "invalid messages")?;
    let mut messages = Vec::new();
    for row in rows {
        let (kind, actor, body) = row.map_err(|_| "invalid messages")?;
        let actor = actor
            .filter(|a| crate::doorway_read::name(a))
            .unwrap_or_else(|| "unknown".into());
        messages.push(json!({"kind":kind,"actor":actor,"body":body}));
    }
    if messages.is_empty() {
        return Err("thread not found".into());
    }
    messages.reverse();
    Ok(json!({"id":thread,"teamId":team,"messages":messages}))
}
fn jobs(db: &Connection, now: i64, source: &str) -> Result<Vec<Value>, String> {
    let mut stmt=db.prepare("SELECT id,profile,status,expires FROM jobs ORDER BY (status='pending' AND expires>?) DESC,created DESC,id LIMIT 100").map_err(|_| "invalid jobs")?;
    let rows = stmt
        .query_map([now], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
        .map_err(|_| "invalid jobs")?;
    let mut out = Vec::new();
    for row in rows {
        let (id, profile, status, expires) = row.map_err(|_| "invalid jobs")?;
        out.push(json!({"id":id,"profile":profile,"status":if status == "pending" && expires <= now {"expired"} else {&status},"expiresAt":expires,"source":source}));
    }
    Ok(out)
}
/// Project bounded public fields; caller supplies advertised profile names and policy flags.
pub(crate) fn summary(
    inbox: &Path,
    local: &Path,
    team_db: Option<&Path>,
    advertised: &[String],
    now: i64,
    show_text: bool,
    keys_write: bool,
    job_deny: bool,
    team_write: bool,
) -> Result<Value, String> {
    let inbox = crate::doorway_read::state(inbox)?;
    let local = crate::doorway_read::state(local)?;
    if inbox == local {
        return Err("inbox and local state must be separate".into());
    }
    let db = crate::doorway_read::database(&inbox, false)?;
    let mut stmt=db.prepare("SELECT id,name,scopes,expires FROM keys LEFT JOIN key_expiry USING(id) WHERE active=1 AND name IS NOT NULL ORDER BY (expires IS NULL OR expires>?) DESC,name LIMIT 100").map_err(|_| "invalid keys")?;
    let rows = stmt
        .query_map([now], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })
        .map_err(|_| "invalid keys")?;
    let mut keys = Vec::new();
    for row in rows {
        let (id, name, scopes, expires) = row.map_err(|_| "invalid keys")?;
        let scopes: Value = serde_json::from_str(&scopes).map_err(|_| "invalid scopes")?;
        keys.push(json!({"name":name,"profiles":scopes,"expiresAt":expires,"active":expires.is_none_or(|v| v>now),"revision":crate::doorway_read::fingerprint(&json!(id))?}));
    }
    let incoming = jobs(&db, now, "inbox")?;
    crate::doorway_read::check_sidecars(&inbox)?;
    let db = crate::doorway_read::database(&local, false)?;
    let mut all = jobs(&db, now, "local")?;
    crate::doorway_read::check_sidecars(&local)?;
    let ids: HashSet<String> = all
        .iter()
        .filter_map(|v| v["id"].as_str().map(str::to_owned))
        .collect();
    all.extend(
        incoming
            .into_iter()
            .filter(|v| !ids.contains(v["id"].as_str().unwrap_or(""))),
    );
    let info = team_db.and_then(|p| metadata(p, show_text).ok());
    let available = info.is_some();
    let (teams, threads, tasks, questions, projects) = info.unwrap_or_default();
    let mut profiles = advertised.to_vec();
    profiles.sort();
    Ok(
        json!({"capabilities":{"teamBoard":available,"conversations":available,"keys":true,"doorway":true,"approval":false,"keysWrite":keys_write,"jobDeny":job_deny,"conversationText":available && show_text,"teamWrite":available && team_write},"teams":teams,"conversations":threads,"projects":projects,"tasks":tasks,"questions":questions,"keys":keys,"jobs":all,"profiles":profiles}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn team_projections_are_bounded_and_text_requires_opt_in() {
        let dir = std::env::temp_dir().join(format!("console-data-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("teams.sqlite3");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE runs(id TEXT,phase TEXT,updated INTEGER,closed INTEGER); CREATE TABLE events(seq INTEGER,id TEXT,run_id TEXT,thread_id TEXT,kind TEXT,actor TEXT,recipient TEXT,assignment_id TEXT,body TEXT,created REAL); CREATE TABLE user_questions(event_id TEXT,answer_event_id TEXT); CREATE TABLE assignments(id TEXT,run_id TEXT,participant_id TEXT,updated REAL,dependencies TEXT,revision INTEGER); CREATE TABLE attempts(id TEXT,assignment_id TEXT,assignment_revision INTEGER,updated REAL,status TEXT); INSERT INTO runs VALUES('team1','running',1,0); INSERT INTO runs VALUES('done','complete',0,1); INSERT INTO events VALUES(5,'q-closed','done',NULL,'user_question','lead',NULL,NULL,'too late',5); INSERT INTO user_questions VALUES('q-closed',NULL); INSERT INTO assignments VALUES('task1','team1','worker',1,'[]',1); INSERT INTO events VALUES(1,'m1','team1','thread1','message','bad actor','agent',NULL,'hello',1); INSERT INTO events VALUES(2,'m2','team1','thread1','conclusion','agent',NULL,NULL,'done',2); INSERT INTO events VALUES(3,'m3','team1','thread1','secret','agent',NULL,NULL,'private',3); INSERT INTO events VALUES(4,'q1','team1',NULL,'user_question','lead',NULL,NULL,'sensitive question',4); INSERT INTO user_questions VALUES('q1',NULL); INSERT INTO events VALUES(6,'asg1','team1',NULL,'assignment','lead','worker','task1','private assignment',6);").unwrap();
        drop(db);
        let (teams, threads, tasks, questions, projects) = metadata(&path, false).unwrap();
        assert!(projects.is_empty());
        assert_eq!(questions, [json!({"id":"q1","teamId":"team1"})]);
        let (_, _, _, questions, _) = metadata(&path, true).unwrap();
        assert_eq!(questions[0]["question"], "sensitive question");
        assert_eq!(tasks[0]["status"], "not_started");
        assert_eq!(tasks[0]["participant"], "worker");
        assert_eq!(teams[0]["name"], "Team team1");
        assert_eq!(threads[0]["status"], "concluded");
        assert!(thread_messages(&path, "team1", "thread1", false).is_err());
        let messages = thread_messages(&path, "team1", "thread1", true).unwrap();
        assert_eq!(messages["messages"].as_array().unwrap().len(), 2);
        assert_eq!(messages["messages"][0]["actor"], "unknown");
        let trace = run_trace(&path, "team1", None).unwrap();
        assert_eq!(trace["runId"], "team1");
        assert_eq!(trace["source"], "team");
        assert_eq!(trace["truncated"], false);
        assert_eq!(trace["tasks"][0]["id"], "task1");
        let events = trace["events"].as_array().unwrap();
        assert_eq!(events.iter().map(|event| event["seq"].as_i64().unwrap()).collect::<Vec<_>>(), vec![1, 2, 3, 4, 6]);
        assert_eq!(events[0]["actor"], "unknown");
        assert_eq!(events[4]["assignmentId"], "task1");
        assert_eq!(events[4]["recipient"], "worker");
        let encoded = trace.to_string();
        assert!(!encoded.contains("hello"));
        assert!(!encoded.contains("private assignment"));
        assert!(!encoded.contains("sensitive question"));
        let delta = run_trace(&path, "team1", Some(3)).unwrap();
        let delta_seqs = delta["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["seq"].as_i64().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(delta_seqs, vec![4, 6]);
        let empty = run_trace(&path, "team1", Some(6)).unwrap();
        assert_eq!(empty["events"].as_array().unwrap().len(), 0);
        assert_eq!(parse_after_seq("after_seq=0").unwrap(), 0);
        assert_eq!(parse_after_seq("after_seq=42").unwrap(), 42);
        for bad in ["", "after_seq=", "after_seq=-1", "after_seq=abc", "foo=1", "after_seq=1&after_seq=2"] {
            assert!(parse_after_seq(bad).is_err(), "{bad} should fail");
        }
        assert!(run_trace(&path, "missing", None).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
