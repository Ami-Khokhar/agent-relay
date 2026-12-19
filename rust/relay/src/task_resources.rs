use crate::client::RequestError;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

const PREFIX: &str = "relay://tasks/";
const WAIT_MS: u64 = 10_000;
const MAX_WATCHES: usize = 16;

pub struct Watch {
    stop: AtomicBool,
}

struct State {
    out: io::Stdout,
    closed: bool,
    subscribed: HashSet<String>,
    watches: HashMap<String, Arc<Watch>>,
    active: usize,
}

pub struct Connection {
    state: Mutex<State>,
}

pub enum Action {
    None,
    Notify(String),
    Watch {
        task_id: String,
        uri: String,
        watch: Arc<Watch>,
    },
}

impl Connection {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State {
                out: io::stdout(),
                closed: false,
                subscribed: HashSet::new(),
                watches: HashMap::new(),
                active: 0,
            }),
        }
    }

    pub fn write(&self, value: &Value) -> Result<(), String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        write_line(&mut state.out, value)
    }

    pub fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        state.subscribed.clear();
        for watch in state.watches.values() {
            watch.stop.store(true, Ordering::SeqCst);
        }
        state.watches.clear();
    }

    fn closed(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).closed
    }
}

fn write_line(out: &mut io::Stdout, value: &Value) -> Result<(), String> {
    writeln!(out, "{value}").map_err(|e| e.to_string())?;
    out.flush().map_err(|e| e.to_string())
}

fn notification(uri: &str) -> Value {
    json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":{"uri":uri}})
}

fn task_id(uri: &str) -> Option<&str> {
    let id = uri.strip_prefix(PREFIX)?;
    crate::tasks::valid_task_id(id).then_some(id)
}

fn terminal(status: Option<&str>) -> bool {
    matches!(
        status,
        Some("completed" | "failed" | "cancelled" | "timed_out")
    )
}

fn unavailable(error: &RequestError) -> bool {
    matches!(
        error.code.as_deref(),
        Some("unauthorized" | "forbidden" | "unknown_task")
    ) || error.message.contains("token")
        || error.message.contains("unavailable")
}

fn read_failure(error: RequestError) -> (i32, String) {
    if unavailable(&error) {
        (-32602, "Task unavailable".into())
    } else {
        (-32603, format!("relay task read failed: {}", error.message))
    }
}

pub fn templates(request: &Value) -> Result<Value, (i32, String)> {
    if request["params"].get("cursor").is_some() {
        return Err((-32602, "No further page".into()));
    }
    Ok(json!({
        "resourceTemplates":[{
            "uriTemplate":"relay://tasks/{taskId}",
            "name":"Relay task",
            "description":"Read a delegated task and subscribe to be notified when it finishes.",
            "mimeType":"application/json"
        }]
    }))
}

pub fn read(request: &Value) -> Result<Value, (i32, String)> {
    let uri = request["params"]["uri"]
        .as_str()
        .ok_or_else(|| (-32602, "Invalid resource URI".to_string()))?;
    let id = task_id(uri).ok_or_else(|| (-32602, "Unknown resource".to_string()))?;
    let task = crate::tasks::read_task(id, false, 0).map_err(read_failure)?;
    Ok(json!({"contents":[{
        "uri":uri,
        "mimeType":"application/json",
        "text":task.to_string()
    }]}))
}

pub fn subscribe(
    conn: &Arc<Connection>,
    request: &Value,
) -> Result<(Value, Action), (i32, String)> {
    let uri = request["params"]["uri"]
        .as_str()
        .ok_or_else(|| (-32602, "Invalid resource URI".to_string()))?;
    let id = task_id(uri).ok_or_else(|| (-32602, "Unknown resource".to_string()))?;
    let task = crate::tasks::read_task(id, false, 0).map_err(read_failure)?;
    let active = matches!(task["status"].as_str(), Some("queued" | "running"));
    let mut state = conn.state.lock().unwrap_or_else(|e| e.into_inner());
    if state.closed {
        return Err((-32603, "Connection is closing".into()));
    }
    if state.subscribed.contains(uri) {
        return Ok((json!({}), Action::None));
    }
    if active && state.active >= MAX_WATCHES {
        return Err((-32603, "Too many active task subscriptions".into()));
    }
    state.subscribed.insert(uri.to_owned());
    if !active {
        return Ok((json!({}), Action::Notify(uri.to_owned())));
    }
    let watch = Arc::new(Watch {
        stop: AtomicBool::new(false),
    });
    state.watches.insert(id.to_owned(), watch.clone());
    state.active += 1;
    Ok((
        json!({}),
        Action::Watch {
            task_id: id.to_owned(),
            uri: uri.to_owned(),
            watch,
        },
    ))
}

pub fn unsubscribe(conn: &Arc<Connection>, request: &Value) -> Result<Value, (i32, String)> {
    let uri = request["params"]["uri"]
        .as_str()
        .ok_or_else(|| (-32602, "Invalid resource URI".to_string()))?;
    let id = task_id(uri).ok_or_else(|| (-32602, "Unknown resource".to_string()))?;
    let mut state = conn.state.lock().unwrap_or_else(|e| e.into_inner());
    state.subscribed.remove(uri);
    if let Some(watch) = state.watches.get(id) {
        watch.stop.store(true, Ordering::SeqCst);
    }
    Ok(json!({}))
}

pub fn emit(conn: &Arc<Connection>, action: Action) {
    match action {
        Action::None => {}
        Action::Notify(uri) => {
            let mut state = conn.state.lock().unwrap_or_else(|e| e.into_inner());
            if !state.closed && state.subscribed.contains(&uri) {
                let _ = write_line(&mut state.out, &notification(&uri));
            }
        }
        Action::Watch {
            task_id,
            uri,
            watch,
        } => {
            let conn = conn.clone();
            thread::spawn(move || watch_task(conn, task_id, uri, watch));
        }
    }
}

fn watch_task(conn: Arc<Connection>, task_id: String, uri: String, watch: Arc<Watch>) {
    let mut deliver = false;
    loop {
        if watch.stop.load(Ordering::SeqCst) || conn.closed() {
            break;
        }
        match crate::tasks::read_task(&task_id, false, WAIT_MS) {
            Ok(task) if terminal(task["status"].as_str()) => {
                if watch.stop.load(Ordering::SeqCst) || conn.closed() {
                    break;
                }
                deliver = crate::tasks::read_task(&task_id, false, 0)
                    .is_ok_and(|fresh| terminal(fresh["status"].as_str()));
                break;
            }
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    finish(&conn, &task_id, &uri, &watch, deliver);
}

fn finish(conn: &Arc<Connection>, task_id: &str, uri: &str, watch: &Arc<Watch>, deliver: bool) {
    let mut state = conn.state.lock().unwrap_or_else(|e| e.into_inner());
    let current = state
        .watches
        .get(task_id)
        .is_some_and(|current| Arc::ptr_eq(current, watch));
    if current {
        state.watches.remove(task_id);
    }
    state.active = state.active.saturating_sub(1);
    if current
        && deliver
        && !watch.stop.load(Ordering::SeqCst)
        && !state.closed
        && state.subscribed.contains(uri)
    {
        let _ = write_line(&mut state.out, &notification(uri));
    }
    if current && !deliver {
        state.subscribed.remove(uri);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_strict_task_resource_uris() {
        assert_eq!(task_id("relay://tasks/task-1"), Some("task-1"));
        for uri in [
            "relay://tasks/",
            "relay://tasks/..",
            "relay://tasks/a/b",
            "relay://tasks/a?x=1",
            "relay://tasks/%2e%2e",
            "relay://other/task-1",
            "skill://agent-relay/SKILL.md",
        ] {
            assert_eq!(task_id(uri), None, "{uri}");
        }
    }

    #[test]
    fn templates_are_single_page() {
        let value = templates(&json!({"params":{}})).unwrap();
        assert_eq!(
            value["resourceTemplates"][0]["uriTemplate"],
            "relay://tasks/{taskId}"
        );
        assert_eq!(
            templates(&json!({"params":{"cursor":"next"}}))
                .unwrap_err()
                .0,
            -32602
        );
    }
}
