use crate::client::RequestError;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const PREFIX: &str = "relay://tasks/";
const WAIT_MS: u64 = 10_000;
const RETRY: Duration = Duration::from_secs(1);
pub(crate) const MAX_WATCHES: usize = 16;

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
        // The process is about to exit, which would cut a line written now in half.
        if state.closed {
            return Ok(());
        }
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
    crate::tasks::cli::valid_task_id(id).then_some(id)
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
            "description":"Read a delegated task and subscribe to be notified when it reaches a state its notify mode selects.",
            "mimeType":"application/json"
        }]
    }))
}

pub fn read(request: &Value) -> Result<Value, (i32, String)> {
    let uri = request["params"]["uri"]
        .as_str()
        .ok_or_else(|| (-32602, "Invalid resource URI".to_string()))?;
    let id = task_id(uri).ok_or_else(|| (-32602, "Unknown resource".to_string()))?;
    let task = crate::tasks::cli::read_task(id, false, 0).map_err(read_failure)?;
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
    let task = crate::tasks::cli::read_task(id, false, 0).map_err(read_failure)?;
    let active = matches!(task["status"].as_str(), Some("queued" | "running"));
    let mut state = conn.state.lock().unwrap_or_else(|e| e.into_inner());
    if state.closed {
        return Err((-32603, "Connection is closing".into()));
    }
    if task["stale"] == true {
        return Ok((json!({}), Action::None));
    }
    if state.subscribed.contains(uri) {
        return Ok((json!({}), Action::None));
    }
    if active && state.active >= MAX_WATCHES {
        return Err((-32603, "Too many active task subscriptions".into()));
    }
    state.subscribed.insert(uri.to_owned());
    if !active {
        if crate::preferences::alerts(
            task["notify"].as_str(),
            task["status"].as_str().unwrap_or(""),
        ) {
            return Ok((json!({}), Action::Notify(uri.to_owned())));
        }
        return Ok((json!({}), Action::None));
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
        match crate::tasks::cli::read_task(&task_id, false, WAIT_MS) {
            Ok(task) if terminal(task["status"].as_str()) => {
                if watch.stop.load(Ordering::SeqCst) || conn.closed() {
                    break;
                }
                deliver = crate::tasks::cli::read_task(&task_id, false, 0).is_ok_and(|fresh| {
                    terminal(fresh["status"].as_str())
                        && fresh["stale"] != true
                        && crate::preferences::alerts(
                            fresh["notify"].as_str(),
                            fresh["status"].as_str().unwrap_or(""),
                        )
                });
                break;
            }
            Ok(_) => continue,
            Err(e) => match e.code.as_deref() {
                Some("unknown_task") => {
                    deliver = true;
                    break;
                }
                Some("forbidden" | "unauthorized") => break,
                None if !e.transport => break,
                _ => wait_for_relay(&conn, &watch),
            },
        }
    }
    finish(&conn, &task_id, &uri, &watch, deliver);
}

fn wait_for_relay(conn: &Connection, watch: &Watch) {
    let Ok(base) = crate::client::base_url() else { return };
    loop {
        thread::sleep(RETRY);
        let unwanted = watch.stop.load(Ordering::SeqCst) || conn.closed();
        if unwanted || crate::client::health(&base, RETRY).is_some() {
            return;
        }
    }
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
