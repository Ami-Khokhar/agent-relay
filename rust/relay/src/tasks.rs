use crate::client;
use serde_json::{json, Map, Value};

pub fn tools() -> Vec<Value> {
    let defs = [
        ("list_agents", "List registered agents", json!({}), vec![]),
        (
            "delegate",
            "Submit a task to an agent; optionally wait for completion. Supply a stable requestId for each task so an uncertain network failure can be recovered by retrying with the same requestId without creating a duplicate. For large reports pass inputReferences (output reference ids) with a short input instead of copying bodies into the prompt.",
            json!({"agentId":{"type":"string"},"input":{"type":"string"},"inputReferences":{"type":"array","items":{"type":"string"}},"sessionId":{"type":"string"},"requestId":{"type":"string"},"timeoutMs":{"type":"integer","minimum":1},"cwd":{"type":"string"},"options":{"type":"object","additionalProperties":{"type":"string"}},"readOnly":{"type":"boolean"},"waitMs":{"type":"integer","minimum":1},"notify":{"type":"string","enum":["automatic","silent","completion","failure","attention","all"]},"urgency":{"type":"string","enum":["routine","urgent"]}}),
            vec!["agentId", "input"],
        ),
        (
            "get_task",
            "Read a task",
            json!({"taskId":{"type":"string"},"includeInput":{"type":"boolean"},"includeOutput":{"type":"boolean"}}),
            vec!["taskId"],
        ),
        (
            "list_tasks",
            "List tasks with optional filters",
            json!({"sessionId":{"type":"string"},"includeOutput":{"type":"string","enum":["true","false"]},"status":{"type":"string","enum":["queued","running","completed","failed","cancelled","timed_out"]},"limit":{"type":"integer","minimum":1}}),
            vec![],
        ),
        (
            "wait_task",
            "Read a task, optionally waiting for completion",
            json!({"taskId":{"type":"string"},"maxWaitMs":{"type":"integer","minimum":1},"includeOutput":{"type":"boolean"}}),
            vec!["taskId"],
        ),
        (
            "cancel_task",
            "Cancel a task and its dependent descendants, revoke their worker access, and mark already-finished descendants stale. HTTP tasks report request_only cancellation with cancellationConfirmed=false because the remote adapter is not told to stop.",
            json!({"taskId":{"type":"string"}}),
            vec!["taskId"],
        ),
        (
            "get_usage",
            "Read delegation usage for a scope",
            json!({"workspace":{"type":"string"},"sessionId":{"type":"string"},"taskId":{"type":"string"}}),
            vec![],
        ),
        (
            "inspect_output",
            "Inspect a task output reference: size, type, version, completeness and expiry. Call before reading pages.",
            json!({"refId":{"type":"string","minLength":1,"maxLength":128}}),
            vec!["refId"],
        ),
        (
            "read_output_page",
            "Read one bounded byte page of a task output. Offsets/limits are bytes. Concatenate contentBase64 across pages before decoding; a page may split a UTF-8 sequence. Follow nextOffset until eof.",
            json!({"refId":{"type":"string","minLength":1,"maxLength":128},"offset":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1}}),
            vec!["refId"],
        ),
        (
            "preview_task",
            "Preview a task submission without launching it: actual/allowed/overBy bytes for the selected adapter, refusal if any, selected reference metadata, and the delivery plan. Use before submitting large inline inputs.",
            json!({"agentId":{"type":"string"},"input":{"type":"string"},"inputReferences":{"type":"array","items":{"type":"string"}},"readOnly":{"type":"boolean"},"cwd":{"type":"string"},"options":{"type":"object","additionalProperties":{"type":"string"}}}),
            vec!["agentId", "input"],
        ),
        (
            "get_delegation_policy",
            "Read delegation policy for a scope",
            json!({"workspace":{"type":"string"},"sessionId":{"type":"string"},"taskId":{"type":"string"}}),
            vec![],
        ),
    ];
    defs.into_iter().map(|(name,description,properties,required)| json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}})).collect()
}
fn invalid(s: impl Into<String>) -> (i32, String) {
    (-32602, s.into())
}
fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}
pub(crate) fn valid_task_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
pub(crate) fn read_task(
    task_id: &str,
    include_input: bool,
    wait_ms: u64,
) -> Result<Value, client::RequestError> {
    read_task_output(task_id, include_input, wait_ms, true)
}
pub(crate) fn read_task_output(
    task_id: &str,
    include_input: bool,
    wait_ms: u64,
    include_output: bool,
) -> Result<Value, client::RequestError> {
    if !valid_task_id(task_id) {
        return Err("invalid task id".into());
    }
    let mut query = Vec::new();
    if wait_ms > 0 {
        query.push(format!("waitMs={wait_ms}"));
    }
    if include_input {
        query.push("includeInput=true".into());
    }
    if !include_output {
        query.push("includeOutput=false".into());
    }
    let path = format!(
        "/v1/tasks/{}{}",
        enc(task_id),
        if query.is_empty() {
            String::new()
        } else {
            format!("?{}", query.join("&"))
        }
    );
    client::task_request("GET", &path, None, wait_ms)
}
/// Sends a request that waits, once more at the relay's limit when it refuses the wait as too
/// long. `wait` is left at the wait that was last sent.
pub(crate) fn waiting(
    wait: &mut u64,
    send: impl Fn(u64) -> Result<Value, client::RequestError>,
) -> Result<Value, client::RequestError> {
    let reply = send(*wait);
    if !matches!(&reply, Err(e) if e.code.as_deref() == Some("invalid_wait")) {
        return reply;
    }
    let health = client::base_url()
        .ok()
        .and_then(|base| client::health(&base, std::time::Duration::from_secs(10)));
    // An older relay reports no limits; its own was fixed.
    match health.map(|h| h["limits"]["maxWaitMs"].as_u64().unwrap_or(600_000)) {
        Some(limit) if limit > 0 && limit < *wait => {
            *wait = limit;
            send(limit)
        }
        _ => reply,
    }
}
fn required<'a>(a: &'a Map<String, Value>, k: &str, max: usize) -> Result<&'a str, (i32, String)> {
    let s = a
        .get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && s.len() <= max)
        .ok_or_else(|| invalid(format!("{k} must be a non-empty string")))?;
    Ok(s)
}
pub(crate) fn result(v: Value, task_id: Option<String>) -> Value {
    let mut content = vec![json!({"type":"text","text":v.to_string()})];
    if let Some(id) = task_id {
        content.push(json!({
            "type":"resource_link",
            "uri":format!("relay://tasks/{id}"),
            "name":format!("Task {id}"),
            "description":"Subscribe to be notified when this task reaches a state its notify mode selects, then read it with resources/read.",
            "mimeType":"application/json"
        }));
    }
    json!({"content":content,"structuredContent":v})
}
pub(crate) fn error(e: String) -> Value {
    json!({"content":[{"type":"text","text":e}],"isError":true})
}
pub fn call(name: &str, args: &Map<String, Value>, schema: &Value) -> Result<Value, (i32, String)> {
    let props = schema["inputSchema"]["properties"].as_object().unwrap();
    for (k, v) in args {
        let p = props
            .get(k)
            .ok_or_else(|| invalid(format!("Unknown argument: {k}")))?;
        match p["type"].as_str().unwrap_or("") {
            "string" => {
                let s = required(
                    args,
                    k,
                    if k == "workspace" {
                        4096
                    } else if ["agentId", "taskId", "sessionId", "requestId", "refId"]
                        .contains(&k.as_str())
                    {
                        128
                    } else {
                        usize::MAX
                    },
                )?;
                if k == "notify" && !crate::preferences::valid_notify_mode(s) {
                    return Err(invalid("invalid notify"));
                }
                if k == "urgency" && !crate::preferences::valid_urgency(s) {
                    return Err(invalid("invalid urgency"));
                }
            }
            "integer" => {
                let ok = if k == "offset" {
                    v.as_u64().is_some()
                } else {
                    v.as_u64().filter(|n| *n > 0).is_some()
                };
                if !ok {
                    return Err(invalid(format!("{k} must be a positive integer")));
                }
            }
            "boolean" => {
                if !v.is_boolean() {
                    return Err(invalid(format!("{k} must be a boolean")));
                }
            }
            "object"
                if !v
                    .as_object()
                    .map(|m| m.iter().all(|(k, v)| !k.is_empty() && v.is_string()))
                    .unwrap_or(false) =>
            {
                return Err(invalid(
                    "options must be an object of option names to value strings",
                ));
            }
            _ => {}
        }
    }
    for k in schema["inputSchema"]["required"].as_array().unwrap() {
        required(
            args,
            k.as_str().unwrap(),
            if k == "input" { usize::MAX } else { 128 },
        )?;
    }
    let id = || enc(args["taskId"].as_str().unwrap());
    let mut body = Value::Object(args.clone());
    let mut wait = 0;
    let (method, path) = match name {
        "list_agents" => ("GET", "/v1/agents".to_string()),
        "delegate" => {
            wait = args.get("waitMs").and_then(Value::as_u64).unwrap_or(0);
            if let Ok(p) = std::env::var("AGENT_RELAY_PARENT_TASK_ID") {
                if !p.trim().is_empty() {
                    body["parentTaskId"] = json!(p);
                }
            }
            ("POST", "/v1/tasks".into())
        }
        "get_task" => ("GET", String::new()),
        "wait_task" => {
            wait = args.get("maxWaitMs").and_then(Value::as_u64).unwrap_or(0);
            ("GET", String::new())
        }
        "preview_task" => ("POST", "/v1/tasks/preview".into()),
        "cancel_task" => ("DELETE", format!("/v1/tasks/{}", id())),
        "inspect_output" => (
            "GET",
            format!(
                "/v1/output-references/{}/metadata",
                enc(args["refId"].as_str().unwrap())
            ),
        ),
        "read_output_page" => {
            let mut q = Vec::new();
            if let Some(o) = args.get("offset") {
                q.push(format!("offset={}", o.as_u64().unwrap()));
            }
            if let Some(l) = args.get("limit") {
                q.push(format!("limit={}", l.as_u64().unwrap()));
            }
            (
                "GET",
                format!(
                    "/v1/output-references/{}{}",
                    enc(args["refId"].as_str().unwrap()),
                    if q.is_empty() {
                        String::new()
                    } else {
                        format!("?{}", q.join("&"))
                    }
                ),
            )
        }
        "list_tasks" => {
            if let Some(s) = args.get("status") {
                if ![
                    "queued",
                    "running",
                    "completed",
                    "failed",
                    "cancelled",
                    "timed_out",
                ]
                .contains(&s.as_str().unwrap())
                {
                    return Err(invalid("invalid status"));
                }
            }
            let q = args
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{}={}",
                        enc(k),
                        enc(v
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| v.to_string())
                            .as_str())
                    )
                })
                .collect::<Vec<_>>()
                .join("&");
            (
                "GET",
                format!(
                    "/v1/tasks{}",
                    if q.is_empty() {
                        String::new()
                    } else {
                        format!("?{q}")
                    }
                ),
            )
        }
        _ => {
            let mut scope = args.clone();
            let parent = std::env::var("AGENT_RELAY_PARENT_TASK_ID").unwrap_or_default();
            if !std::env::var("AGENT_RELAY_WORKER_TOKEN")
                .unwrap_or_default()
                .trim()
                .is_empty()
            {
                if parent.is_empty() {
                    return Err(invalid("worker task context is missing"));
                }
                if !scope.is_empty()
                    && (scope.len() != 1 || scope.get("taskId") != Some(&json!(parent)))
                {
                    return Err(invalid("workers may only inspect their own task context"));
                }
                scope.clear();
                scope.insert("taskId".into(), json!(parent));
            } else if scope.is_empty() && !parent.is_empty() {
                scope.insert("taskId".into(), json!(parent));
            } else if scope.is_empty() {
                let cwd = std::env::current_dir()
                    .map_err(|e| invalid(format!("cannot determine workspace: {e}")))?;
                scope.insert("workspace".into(), json!(cwd.to_string_lossy()));
            }
            let q = scope
                .iter()
                .map(|(k, v)| format!("{}={}", enc(k), enc(v.as_str().unwrap())))
                .collect::<Vec<_>>()
                .join("&");
            (
                "GET",
                format!(
                    "/v1/delegation/{}{}",
                    if name == "get_usage" {
                        "usage"
                    } else {
                        "policy"
                    },
                    if q.is_empty() {
                        String::new()
                    } else {
                        format!("?{q}")
                    }
                ),
            )
        }
    };
    let asked = wait;
    let response = match name {
        "get_task" => read_task_output(
            args["taskId"].as_str().unwrap(),
            args.get("includeInput") == Some(&json!(true)),
            0,
            args.get("includeOutput") != Some(&json!(false)),
        ),
        "wait_task" => waiting(&mut wait, |ms| {
            read_task_output(args["taskId"].as_str().unwrap(), false, ms, args.get("includeOutput") != Some(&json!(false)))
        }),
        "preview_task" => client::task_request(method, &path, Some(&body), 0),
        "delegate" => waiting(&mut wait, |ms| {
            let mut body = body.clone();
            if ms > 0 {
                body["waitMs"] = json!(ms);
            }
            client::task_request(method, &path, Some(&body), ms)
        }),
        _ => client::task_request(method, &path, None, 0),
    };
    match response {
        Err(e) => Ok(e.tool_result()),
        Ok(mut v) => {
            if name == "delegate"
                && wait > 0
                && ["queued", "running"].contains(&v["status"].as_str().unwrap_or(""))
                && v.get("waitExpired").is_none()
            {
                if let Some(id) = v["id"].as_str().map(str::to_owned) {
                    match waiting(&mut wait, |ms| {
                        let path = format!("/v1/tasks/{}?waitMs={ms}", enc(&id));
                        client::task_request("GET", &path, None, ms)
                    }) {
                        Ok(w) => v = w,
                        Err(e) => {
                            wait = asked;
                            v["waitFailed"] = json!(true);
                            let code = e.code.as_deref().unwrap_or("wait_failed");
                            v["waitError"] = json!({"error":code,"message":format!("the task was created as {id} and its wait failed: {e}. Do not submit it again; call wait_task with this taskId")});
                        }
                    }
                }
            }
            if wait < asked {
                v["waitMs"] = json!(wait);
                v["waitClamped"] = json!(true);
            }
            let link = if name == "delegate" && v["notify"].as_str() != Some("silent") {
                v["id"].as_str().map(str::to_owned)
            } else {
                None
            };
            Ok(result(v, link))
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn schemas_and_validation() {
        assert_eq!(tools().len(), 11);
        assert!(call("delegate", &Map::new(), &tools()[1]).is_err());
        assert!(call(
            "list_agents",
            &Map::from_iter([("extra".into(), json!(1))]),
            &tools()[0]
        )
        .is_err());
        assert!(call(
            "delegate",
            &Map::from_iter([
                ("agentId".into(), json!("echo")),
                ("input".into(), json!("x")),
                ("notify".into(), json!("sometimes")),
            ]),
            &tools()[1]
        )
        .is_err());
        assert!(call(
            "delegate",
            &Map::from_iter([
                ("agentId".into(), json!("echo")),
                ("input".into(), json!("x")),
                ("urgency".into(), json!("whenever")),
            ]),
            &tools()[1]
        )
        .is_err());
    }
    #[test]
    fn task_ids_are_strict_path_segments() {
        for id in ["abc", "task-1", "A_b9"] {
            assert!(valid_task_id(id), "{id}");
        }
        for id in [
            "",
            "..",
            "a/b",
            "a?b",
            "a%2e",
            "a b",
            "a:b",
            &"x".repeat(129),
        ] {
            assert!(!valid_task_id(id), "{id}");
        }
    }

    #[test]
    fn save_output_uses_exclusive_unique_temp_and_preserves_sibling() {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::testing::temp_dir().join(format!("task-save-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("report.txt");
        let sibling = dir.join(".report.txt.tmp");
        std::fs::write(&sibling, "keep this file").unwrap();
        let saved = cli_save_output(
            &json!({"id":"t1", "status":"completed", "output":"new report"}),
            &dest,
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "new report");
        assert_eq!(std::fs::read_to_string(&sibling).unwrap(), "keep this file");
        assert_eq!(saved["bytesWritten"], "new report".len());
        #[cfg(unix)]
        assert_eq!(
            std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_output_cleans_temp_when_atomic_replace_fails() {
        let dir = crate::testing::temp_dir().join(format!("task-save-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("blocked");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dest.join("keep.txt"), "keep").unwrap();
        assert!(cli_save_output(
            &json!({"id":"t1", "status":"completed", "output":"new report"}),
            &dest,
        )
        .is_err());
        assert_eq!(std::fs::read_to_string(dest.join("keep.txt")).unwrap(), "keep");
        assert_eq!(
            std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(".blocked.")
                    && entry.file_name().to_string_lossy().ends_with(".tmp"))
                .count(),
            0
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[derive(clap::Args)]
pub struct TasksCli {
    #[command(subcommand)]
    action: TasksAction,
}

#[derive(clap::Subcommand)]
enum TasksAction {
    /// Preview a task without launching it
    Preview {
        #[arg(long, help = "Who does the work: an ID from the registry")]
        agent: String,
        #[arg(long, help = "What to do, as text")]
        input: Option<String>,
        #[arg(long, help = "Read what to do from this file")]
        input_file: Option<std::path::PathBuf>,
        #[arg(long, help = "Read what to do from standard input")]
        stdin: bool,
        #[arg(long, help = "Folder to work in, inside the agent's allowed folders")]
        cwd: Option<String>,
        #[arg(long, help = "Let the agent read files but not change them")]
        read_only: bool,
        #[arg(long, help = "Print the answer as JSON on one line")]
        json: bool,
    },
    /// Submit a task; --wait-ms 0 returns immediate nonblocking status
    Submit {
        #[arg(long, help = "Who does the work: an ID from the registry")]
        agent: String,
        #[arg(long, help = "What to do, as text")]
        input: Option<String>,
        #[arg(long, help = "Read what to do from this file")]
        input_file: Option<std::path::PathBuf>,
        #[arg(long, help = "Read what to do from standard input")]
        stdin: bool,
        #[arg(long, help = "Folder to work in, inside the agent's allowed folders")]
        cwd: Option<String>,
        #[arg(long, help = "Let the agent read files but not change them")]
        read_only: bool,
        #[arg(long, help = "Group the task under this session")]
        session_id: Option<String>,
        #[arg(long, help = "Your own ID for this request; sending it again returns the same task")]
        request_id: Option<String>,
        #[arg(long, help = "Stop the task after this many milliseconds")]
        timeout_ms: Option<u64>,
        #[arg(long, default_value_t = 0, help = "Wait up to this many milliseconds for the task to end; 0 answers at once")]
        wait_ms: u64,
        #[arg(long, help = "Also write the full output to this file")]
        save_output: Option<std::path::PathBuf>,
        #[arg(long, help = "Print the answer as JSON on one line")]
        json: bool,
    },
    /// Check task status; --wait-ms 0 returns immediate nonblocking status
    Status {
        #[arg(help = "ID of the task")]
        task_id: String,
        #[arg(long, default_value_t = 0, help = "Wait up to this many milliseconds for the task to end; 0 answers at once")]
        wait_ms: u64,
        #[arg(long, help = "Leave the output out of the answer")]
        no_output: bool,
        #[arg(long, help = "Also write the full output to this file")]
        save_output: Option<std::path::PathBuf>,
        #[arg(long, help = "Print the answer as JSON on one line")]
        json: bool,
    },
    /// Bounded wait for task completion and optional output save
    Wait {
        #[arg(help = "ID of the task")]
        task_id: String,
        #[arg(long, default_value_t = 30000, help = "Wait up to this many milliseconds for the task to end; 0 answers at once")]
        wait_ms: u64,
        #[arg(long, help = "Leave the output out of the answer")]
        no_output: bool,
        #[arg(long, help = "Also write the full output to this file")]
        save_output: Option<std::path::PathBuf>,
        #[arg(long, help = "Print the answer as JSON on one line")]
        json: bool,
    },
    /// Save a completed task's full output to a file and report truncation
    SaveOutput {
        #[arg(help = "ID of the task")]
        task_id: String,
        #[arg(help = "File to write")]
        output_path: std::path::PathBuf,
        #[arg(long, default_value_t = 0, help = "Wait up to this many milliseconds for the task to end; 0 answers at once")]
        wait_ms: u64,
        #[arg(long, help = "Print the answer as JSON on one line")]
        json: bool,
    },
}

fn cli_read_input(
    input: Option<String>,
    input_file: Option<std::path::PathBuf>,
    stdin: bool,
) -> Result<String, String> {
    let count = usize::from(input.is_some()) + usize::from(input_file.is_some()) + usize::from(stdin);
    if count != 1 {
        return Err("choose exactly one of --input, --input-file, or --stdin".into());
    }
    let text = if let Some(s) = input {
        s
    } else if let Some(path) = input_file {
        std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?
    } else {
        use std::io::Read;
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf).map_err(|e| e.to_string())?;
        buf
    };
    if text.is_empty() {
        return Err("task input must not be empty".into());
    }
    Ok(text)
}

fn cli_save_output(task: &Value, dest: &std::path::Path) -> Result<Value, String> {
    let Some(output) = task["output"].as_str() else {
        let status = task["status"].as_str().unwrap_or("unknown");
        let id = task["id"].as_str().unwrap_or("<task-id>");
        return Err(format!(
            "task {id} has no output yet (status={status}); wait with: agent-relay tasks wait {id} --wait-ms 30000 --save-output {}",
            dest.display()
        ));
    };
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    use std::io::Write;
    let name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("out");
    let (tmp, mut file) = loop {
        let candidate = dest.with_file_name(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(file) => break (candidate, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    };
    let write_result = (|| {
        file.write_all(output.as_bytes()).map_err(|e| e.to_string())?;
        drop(file);
        std::fs::rename(&tmp, dest).map_err(|e| e.to_string())
    })();
    if write_result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write_result?;
    let truncated = task["outputTruncated"] == true;
    if truncated {
        eprintln!(
            "warning: saved output for task {} to {} is truncated at the adapter limit",
            task["id"].as_str().unwrap_or(""),
            dest.display()
        );
    }
    Ok(json!({
        "path": dest.display().to_string(),
        "bytesWritten": output.len(),
        "truncated": truncated,
        "outputObjectId": task.get("outputObjectId").cloned().unwrap_or(Value::Null),
    }))
}

fn cli_print(value: &Value, compact: bool) {
    if compact {
        println!("{value}");
    } else {
        println!("{}", serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string()));
    }
}

pub fn run_cli(cli: TasksCli) -> Result<(), String> {
    match cli.action {
        TasksAction::Preview { agent, input, input_file, stdin, cwd, read_only, json } => {
            let prompt = cli_read_input(input, input_file, stdin)?;
            let mut body = json!({"agentId": agent, "input": prompt});
            if let Some(c) = cwd { body["cwd"] = json!(c); }
            if read_only { body["readOnly"] = json!(true); }
            let value = client::task_request("POST", "/v1/tasks/preview", Some(&body), 0)
                .map_err(|e| e.message)?;
            cli_print(&value, json);
            Ok(())
        }
        TasksAction::Submit {
            agent, input, input_file, stdin, cwd, read_only, session_id, request_id,
            timeout_ms, wait_ms, save_output, json,
        } => {
            let prompt = cli_read_input(input, input_file, stdin)?;
            let mut body = json!({"agentId": agent, "input": prompt});
            if let Some(c) = cwd { body["cwd"] = json!(c); }
            if read_only { body["readOnly"] = json!(true); }
            if let Some(s) = session_id { body["sessionId"] = json!(s); }
            if let Some(r) = request_id { body["requestId"] = json!(r); }
            if let Some(t) = timeout_ms {
                if t == 0 { return Err("--timeout-ms must be positive".into()); }
                body["timeoutMs"] = json!(t);
            }
            // wait_ms == 0 means immediate nonblocking submit: omit waitMs on the wire.
            if wait_ms > 0 {
                body["waitMs"] = json!(wait_ms);
            }
            let mut value = client::task_request("POST", "/v1/tasks", Some(&body), wait_ms)
                .map_err(|e| e.message)?;
            if let Some(dest) = save_output {
                value["savedOutput"] = cli_save_output(&value, &dest)?;
            }
            cli_print(&value, json);
            Ok(())
        }
        TasksAction::Status { task_id, wait_ms, no_output, save_output, json }
        | TasksAction::Wait { task_id, wait_ms, no_output, save_output, json } => {
            if save_output.is_some() && no_output {
                return Err("--save-output cannot be combined with --no-output".into());
            }
            let mut value = read_task_output(&task_id, false, wait_ms, !no_output)
                .map_err(|e| e.message)?;
            if let Some(dest) = save_output {
                value["savedOutput"] = cli_save_output(&value, &dest)?;
            }
            cli_print(&value, json);
            Ok(())
        }
        TasksAction::SaveOutput { task_id, output_path, wait_ms, json } => {
            let value = read_task_output(&task_id, false, wait_ms, true)
                .map_err(|e| e.message)?;
            let mut saved = cli_save_output(&value, &output_path)?;
            saved["taskId"] = value.get("id").cloned().unwrap_or(json!(task_id));
            saved["status"] = value.get("status").cloned().unwrap_or(Value::Null);
            cli_print(&saved, json);
            Ok(())
        }
    }
}
