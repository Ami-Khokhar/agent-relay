//! Durable owner-scoped projects with an optional parent link (#1005).
//!
//! Projects live in the existing `teams.sqlite3` workspace store. Placement is
//! only a display label: it grants no access to another project, and every
//! read and write here is scoped to the local owner.

pub(crate) mod folders;
pub(crate) mod participants;

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const OWNER: &str = "owner";

fn err(status: u16, code: &str) -> (u16, Value) {
    (status, json!({"error": code}))
}

pub(crate) fn not_found(id: &str) -> (u16, Value) {
    (404, json!({"error": "project_not_found", "message": format!("There is no project {id:?}. `agent-relay status` shows the projects that have work, and `GET /v1/projects` lists all of them.")}))
}

pub(crate) fn now() -> Result<f64, (u16, Value)> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .map_err(|_| err(500, "internal_error"))
}

pub(crate) fn open_database(state: &Path, create: bool) -> Result<Option<Connection>, (u16, Value)> {
    let path = state.join(crate::stores::TEAMS);
    if !create {
        if !path.exists() {
            return Ok(None);
        }
        return crate::teams::db::open_read(&path)
            .map(Some)
            .map_err(|_| err(500, "project_store_unavailable"));
    }
    open_for_write(state, Duration::from_secs(10)).map(Some)
}

pub(crate) fn open_for_write(state: &Path, wait: Duration) -> Result<Connection, (u16, Value)> {
    let path = crate::teams::db::create_private(state).map_err(|_| err(500, "project_store_unavailable"))?;
    let db = crate::teams::db::open_write(&path).map_err(|_| err(500, "project_store_unavailable"))?;
    db.busy_timeout(wait)
        .and_then(|_| db.execute_batch("BEGIN IMMEDIATE"))
        .and_then(|_| db.execute_batch(include_str!("../teams/schema.sql")))
        .and_then(|_| ensure_schema(&db))
        .and_then(|_| db.execute_batch("COMMIT"))
        .map_err(|_| err(500, "project_store_unavailable"))?;
    Ok(db)
}

/// Flat project IDs already present in the event and peer stores stay
/// readable as legacy records and can be parents without rewriting them.
fn legacy_ids(state: &Path) -> Vec<String> {
    let mut ids = BTreeSet::new();
    let mut collect = |path: &Path, peer_table: bool| {
        let Ok(db) = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        ) else {
            return;
        };
        let _ = db.busy_timeout(Duration::from_secs(1));
        let sql = if peer_table {
            "SELECT projects FROM peers LIMIT 500"
        } else {
            "SELECT DISTINCT project_id FROM events WHERE project_id IS NOT NULL AND project_id<>'' LIMIT 500"
        };
        let Ok(mut stmt) = db.prepare(sql) else { return };
        let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) else { return };
        for raw in rows.flatten() {
            if peer_table {
                if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&raw) {
                    for id in items.into_iter().filter_map(|v| v.as_str().map(str::to_owned)) {
                        if valid_id(&id) { ids.insert(id); }
                    }
                }
            } else if valid_id(&raw) {
                ids.insert(raw);
            }
        }
    };
    collect(&state.join(crate::stores::EVENTS), false);
    collect(&state.join(crate::stores::PEERS), true);
    ids.into_iter().collect()
}

pub(crate) fn table_exists(db: &Connection, table: &str) -> bool {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [table],
        |r| r.get(0),
    )
    .unwrap_or(false)
}

fn ensure_schema(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS projects(
            id TEXT PRIMARY KEY, owner TEXT NOT NULL DEFAULT 'owner',
            name TEXT NOT NULL, parent_id TEXT,
            created REAL NOT NULL, updated REAL NOT NULL);
         CREATE INDEX IF NOT EXISTS projects_owner_path ON projects(owner, parent_id, name, id);
         CREATE INDEX IF NOT EXISTS projects_parent ON projects(parent_id, name, id);
         CREATE TABLE IF NOT EXISTS project_folders(
            path TEXT PRIMARY KEY, project_id TEXT NOT NULL, created REAL NOT NULL);
         CREATE TABLE IF NOT EXISTS run_projects(
            run_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, from_source INTEGER NOT NULL);",
    )
}

fn valid_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && !value.contains('/')
}

pub(crate) fn valid_name(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 200 || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_owned())
}

#[derive(Clone)]
struct Project {
    id: String,
    name: String,
    parent_id: Option<String>,
    created: f64,
    updated: f64,
    folders: Vec<String>,
    legacy: bool,
}

fn with_legacy(mut all: Vec<Project>, state: &Path) -> Vec<Project> {
    for id in legacy_ids(state) {
        if !all.iter().any(|p| p.id == id) {
            all.push(Project { name: id.clone(), id, parent_id: None, created: 0.0, updated: 0.0, folders: Vec::new(), legacy: true });
        }
    }
    all
}

fn load_all(db: &Connection, owner: &str) -> Result<Vec<Project>, rusqlite::Error> {
    let mut stmt = db.prepare(
        "SELECT id,name,parent_id,created,updated FROM projects WHERE owner=?1",
    )?;
    let rows = stmt.query_map([owner], |r| {
        Ok(Project {
            id: r.get(0)?,
            name: r.get(1)?,
            parent_id: r.get(2)?,
            created: r.get(3)?,
            updated: r.get(4)?,
            folders: Vec::new(),
            legacy: false,
        })
    })?;
    let mut all: Vec<Project> = rows.collect::<Result<_, _>>()?;
    if table_exists(db, "project_folders") {
        let mut folders: HashMap<String, Vec<String>> = HashMap::new();
        let mut stmt = db.prepare("SELECT project_id,path FROM project_folders ORDER BY path")?;
        for row in stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
            let (project, path) = row?;
            folders.entry(project).or_default().push(path);
        }
        for project in &mut all {
            project.folders = folders.remove(&project.id).unwrap_or_default();
        }
    }
    Ok(all)
}

pub(crate) fn names(db: &Connection) -> rusqlite::Result<HashMap<String, String>> {
    if !table_exists(db, "projects") {
        return Ok(HashMap::new());
    }
    let mut stmt = db.prepare("SELECT id,name FROM projects")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.collect()
}

pub(crate) fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub(crate) fn insert(db: &Connection, id: &str, name: &str, parent: Option<&str>) -> Result<(), (u16, Value)> {
    db.execute(
        "INSERT INTO projects(id,owner,name,parent_id,created,updated) VALUES(?1,?2,?3,?4,?5,?5)",
        params![id, OWNER, name, parent, now()?],
    )
    .map_err(|_| err(500, "project_store_unavailable"))?;
    Ok(())
}

fn view(project: &Project, all: &[Project]) -> Value {
    let by_id: HashMap<&str, &Project> = all.iter().map(|p| (p.id.as_str(), p)).collect();
    let (mut names, mut ids) = (vec![project.name.clone()], vec![project.id.clone()]);
    let mut visited = HashSet::from([project.id.as_str()]);
    let mut cursor = project.parent_id.as_deref();
    while let Some(parent_id) = cursor {
        let Some(parent) = by_id.get(parent_id) else { break };
        if !visited.insert(parent.id.as_str()) {
            break;
        }
        names.push(parent.name.clone());
        ids.push(parent.id.clone());
        cursor = parent.parent_id.as_deref();
    }
    names.reverse();
    ids.reverse();
    json!({
        "id": project.id, "name": project.name, "parentId": project.parent_id,
        "path": names.join(" / "), "pathIds": ids, "folders": project.folders, "legacy": project.legacy,
        "createdAt": if project.legacy { Value::Null } else { json!(project.created) },
        "updatedAt": if project.legacy { Value::Null } else { json!(project.updated) },
    })
}

fn list(state: &Path) -> (u16, Value) {
    let registered = match open_database(state, false) {
        Ok(Some(db)) if table_exists(&db, "projects") => match load_all(&db, OWNER) {
            Ok(all) => all,
            Err(_) => return err(500, "internal_error"),
        },
        Ok(_) => Vec::new(),
        Err(e) => return e,
    };
    let all = with_legacy(registered, state);
    let mut projects: Vec<Value> = all.iter().map(|p| view(p, &all)).collect();
    projects.sort_by(|a, b| {
        let key = |v: &Value| {
            (
                v["path"].as_str().unwrap_or("").to_lowercase(),
                v["id"].as_str().unwrap_or("").to_owned(),
            )
        };
        key(a).cmp(&key(b))
    });
    (200, json!({"projects": projects}))
}

pub(crate) fn read(id: &str, state: &Path) -> (u16, Value) {
    if !valid_id(id) {
        return not_found(id);
    }
    let registered = match open_database(state, false) {
        Ok(Some(db)) if table_exists(&db, "projects") => match load_all(&db, OWNER) {
            Ok(all) => all,
            Err(_) => return err(500, "internal_error"),
        },
        Ok(_) => Vec::new(),
        Err(e) => return e,
    };
    let all = with_legacy(registered, state);
    match all.iter().find(|p| p.id == id) {
        Some(project) => (200, json!({"project": view(project, &all)})),
        None => not_found(id),
    }
}

fn parent_owner(db: &Connection, id: &str) -> Result<Option<String>, rusqlite::Error> {
    db.query_row("SELECT owner FROM projects WHERE id=?1", [id], |r| r.get(0))
        .optional()
}

fn require_parent(db: &Connection, state: &Path, id: &str) -> Result<(), (u16, Value)> {
    match parent_owner(db, id) {
        Ok(Some(owner)) if owner == OWNER => Ok(()),
        Ok(Some(_)) => Err(err(403, "forbidden_parent")),
        Ok(None) if legacy_ids(state).iter().any(|v| v == id) => Ok(()),
        Ok(None) => Err(err(404, "parent_not_found")),
        Err(_) => Err(err(500, "internal_error")),
    }
}

fn parent_field(value: Option<&Value>) -> Result<Option<Option<String>>, (u16, Value)> {
    match value {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(parent)) if valid_id(parent) => Ok(Some(Some(parent.clone()))),
        _ => Err(err(400, "invalid_request")),
    }
}

fn in_tx(
    db: &Connection,
    body: impl FnOnce() -> Result<(u16, Value), (u16, Value)>,
) -> (u16, Value) {
    if db.execute_batch("BEGIN IMMEDIATE").is_err() {
        return err(500, "project_store_unavailable");
    }
    match body() {
        Ok(response) => {
            if db.execute_batch("COMMIT").is_ok() {
                response
            } else {
                let _ = db.execute_batch("ROLLBACK");
                err(500, "project_store_unavailable")
            }
        }
        Err(e) => {
            let _ = db.execute_batch("ROLLBACK");
            e
        }
    }
}

fn create(body: &Value, state: &Path) -> (u16, Value) {
    let Some(obj) = body.as_object() else {
        return err(400, "invalid_request");
    };
    if obj.keys().any(|k| !["id", "name", "parentId"].contains(&k.as_str())) {
        return err(400, "invalid_request");
    }
    let Some(name) = obj.get("name").and_then(Value::as_str).and_then(valid_name) else {
        return err(400, "invalid_request");
    };
    let id = match obj.get("id") {
        None | Some(Value::Null) => new_id(),
        Some(Value::String(id)) if valid_id(id) => id.clone(),
        Some(_) => return err(400, "invalid_request"),
    };
    let parent = match parent_field(obj.get("parentId")) {
        Ok(Some(parent)) => parent,
        Ok(None) => None,
        Err(e) => return e,
    };
    let db = match open_database(state, true) {
        Ok(Some(db)) => db,
        Ok(None) => return err(500, "project_store_unavailable"),
        Err(e) => return e,
    };
    in_tx(&db, || {
        let taken: bool = db
            .query_row("SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1)", [&id], |r| r.get(0))
            .map_err(|_| err(500, "internal_error"))?;
        if taken || legacy_ids(state).iter().any(|v| v == &id) {
            return Err(err(409, "project_exists"));
        }
        if let Some(parent_id) = parent.as_deref() {
            require_parent(&db, state, parent_id)?;
        }
        insert(&db, &id, &name, parent.as_deref())?;
        let all = with_legacy(load_all(&db, OWNER).map_err(|_| err(500, "internal_error"))?, state);
        let created = all
            .iter()
            .find(|p| p.id == id)
            .ok_or_else(|| err(500, "internal_error"))?;
        Ok((201, json!({"project": view(created, &all)})))
    })
}

fn update(id: &str, body: &Value, state: &Path) -> (u16, Value) {
    if !valid_id(id) {
        return not_found(id);
    }
    let Some(obj) = body.as_object() else {
        return err(400, "invalid_request");
    };
    if obj.is_empty() || obj.keys().any(|k| !["name", "parentId", "folder"].contains(&k.as_str())) {
        return err(400, "invalid_request");
    }
    let name = match obj.get("name") {
        None => None,
        Some(value) => match value.as_str().and_then(valid_name) {
            Some(name) => Some(name),
            None => return err(400, "invalid_request"),
        },
    };
    let parent = match parent_field(obj.get("parentId")) {
        Ok(value) => value,
        Err(e) => return e,
    };
    let folder = match obj.get("folder") {
        None => None,
        Some(value) => match value.as_str().map(Path::new).filter(|folder| folder.is_absolute() && folder.is_dir()).and_then(|folder| folder.canonicalize().ok()) {
            Some(folder) => Some(folder),
            None => return (400, json!({"error":"invalid_folder","message":"folder must be the absolute path of an existing folder"})),
        },
    };
    let exists = state.join(crate::stores::TEAMS).exists();
    if !exists {
        return not_found(id);
    }
    let db = match open_database(state, true) {
        Ok(Some(db)) => db,
        Ok(None) => return err(500, "project_store_unavailable"),
        Err(e) => return e,
    };
    in_tx(&db, || {
        let current: Option<Project> = db
            .query_row(
                "SELECT id,name,parent_id,created,updated FROM projects WHERE id=?1 AND owner=?2",
                params![id, OWNER],
                |r| {
                    Ok(Project {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        parent_id: r.get(2)?,
                        created: r.get(3)?,
                        updated: r.get(4)?,
                        folders: Vec::new(),
                        legacy: false,
                    })
                },
            )
            .optional()
            .map_err(|_| err(500, "internal_error"))?;
        let Some(current) = current else {
            return Err(not_found(id));
        };
        let new_parent = match parent {
            None => current.parent_id.clone(),
            Some(next) => {
                if let Some(parent_id) = next.as_deref() {
                    if parent_id == id {
                        return Err(err(409, "project_cycle"));
                    }
                    require_parent(&db, state, parent_id)?;
                    let mut cursor = Some(parent_id.to_owned());
                    let mut visited = HashSet::new();
                    while let Some(candidate) = cursor {
                        if candidate == id || !visited.insert(candidate.clone()) {
                            return Err(err(409, "project_cycle"));
                        }
                        cursor = db
                            .query_row(
                                "SELECT parent_id FROM projects WHERE id=?1 AND owner=?2",
                                params![candidate, OWNER],
                                |r| r.get::<_, Option<String>>(0),
                            )
                            .optional()
                            .map_err(|_| err(500, "internal_error"))?
                            .flatten();
                    }
                }
                next
            }
        };
        let new_name = name.unwrap_or(current.name);
        let changed = db
            .execute(
                "UPDATE projects SET name=?1,parent_id=?2,updated=?3 WHERE id=?4 AND owner=?5",
                params![new_name, new_parent, now()?, id, OWNER],
            )
            .map_err(|_| err(500, "project_store_unavailable"))?;
        if changed != 1 {
            return Err(not_found(id));
        }
        if let Some(folder) = &folder {
            crate::projects::folders::assign(&db, folder, id)?;
        }
        let all = with_legacy(load_all(&db, OWNER).map_err(|_| err(500, "internal_error"))?, state);
        let updated = all
            .iter()
            .find(|p| p.id == id)
            .ok_or_else(|| err(500, "internal_error"))?;
        Ok((200, json!({"project": view(updated, &all)})))
    })
}

pub(crate) fn route(
    method: &str,
    path: &str,
    body: &Value,
    is_owner: bool,
    state: &Path,
) -> (u16, Value) {
    if !is_owner {
        return err(403, "forbidden");
    }
    if path == "/v1/projects" {
        return match method {
            "GET" => list(state),
            "POST" => create(body, state),
            _ => err(405, "method_not_allowed"),
        };
    }
    let Some(id) = path
        .strip_prefix("/v1/projects/")
        .filter(|id| !id.is_empty() && !id.contains('/'))
    else {
        return err(404, "not_found");
    };
    match method {
        "GET" => read(id, state),
        "PATCH" => update(id, body, state),
        _ => err(405, "method_not_allowed"),
    }
}
