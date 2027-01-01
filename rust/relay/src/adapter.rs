use serde_json::{json, Value};
use std::os::unix::process::CommandExt;
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) const LIMIT: usize = 1024 * 1024;
const LAST_WORDS: usize = 4096;
fn failed(s: &str) -> Value {
    json!({"status":"failed","output":"","error":s})
}
fn response(v: Value) -> Value {
    if v["protocolVersion"] != "relay.adapter/v1"
        || !matches!(v["status"].as_str(), Some("completed" | "failed"))
        || v.get("output").is_some_and(|x| !x.is_string())
        || v.get("error").is_some_and(|x| !x.is_string())
        || (v["status"] == "failed" && v["error"].as_str().unwrap_or("").is_empty())
    {
        return failed("Adapter returned an invalid relay.adapter/v1 response");
    }
    if let Some(usage) = v.get("usage") {
        if !usage.as_object().is_some_and(|m| {
            m.iter().all(|(k, v)| {
                match k.as_str() {
                    "inputTokens" | "outputTokens" | "totalTokens" => v.as_u64().is_some(),
                    "costUsd" => v.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0),
                    _ => false,
                }
            })
        }) {
            return failed("Adapter response usage must contain non-negative token counts or cost");
        }
    }
    let mut result = json!({"status":v["status"],"output":v.get("output").and_then(Value::as_str).unwrap_or("")});
    for key in ["error", "usage"] {
        if let Some(x) = v.get(key) {
            result[key] = x.clone();
        }
    }
    result
}
fn stdio_call(agent: &Value, sid: &str, req: &Value) -> Option<Vec<u8>> {
    if agent["type"] != "stdio" || agent.get("args").is_some_and(|a| !a.is_array()) {
        return None;
    }
    let mut cmd = Command::new(agent["command"].as_str()?);
    for x in agent["args"].as_array().into_iter().flatten() {
        cmd.arg(x.as_str()?);
    }
    cmd.env_clear();
    for name in ["PATH", "HOME", "TMPDIR"] {
        if let Some(v) = std::env::var_os(name) {
            cmd.env(name, v);
        }
    }
    for (k, v) in agent["env"].as_object().into_iter().flatten() {
        if let Some(s) = v.as_str() {
            cmd.env(k, s);
        }
    }
    cmd.env("A2A_ADAPTER_PROTOCOL", "relay.adapter/v1")
        .env("A2A_SESSION_ID", sid);
    if let Some(cwd) = agent["cwd"].as_str() {
        cmd.current_dir(cwd);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = cmd.spawn().ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let req = req.to_string();
        thread::spawn(move || {
            let _ = writeln!(stdin, "{req}");
        });
    }
    let stdout = child.stdout.take()?;
    let out = thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.take((LIMIT + 1) as u64).read_to_end(&mut bytes);
        bytes
    });
    let kill_group = |id: u32| unsafe { libc::kill(-(id as i32), libc::SIGKILL) };
    let deadline = Instant::now() + Duration::from_millis(crate::session_capability::TIMEOUT_MS);
    let status = loop {
        if let Ok(Some(s)) = child.try_wait() {
            break Some(s);
        }
        if Instant::now() >= deadline {
            kill_group(child.id());
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(10));
    };
    kill_group(child.id());
    let until = Instant::now() + Duration::from_millis(250);
    while !out.is_finished() && Instant::now() < until {
        thread::sleep(Duration::from_millis(5));
    }
    if !status?.success() || !out.is_finished() {
        return None;
    }
    let bytes = out.join().ok()?;
    (bytes.len() <= LIMIT).then_some(bytes)
}
pub fn probe_session(agent: &Value, sid: &str, href: &str, ws: &str) -> Option<Value> {
    let req = json!({"protocolVersion":"relay.adapter/v1","operation":"probeSession","sessionId":sid,"harnessRef":href,"workspace":ws,"timeoutMs":crate::session_capability::TIMEOUT_MS});
    crate::session_capability::valid_probe(
        &serde_json::from_slice::<Value>(&stdio_call(agent, sid, &req)?).ok()?,
    )
}
#[allow(clippy::too_many_arguments)]
pub fn resume_session(
    agent: &Value,
    sid: &str,
    aid: &str,
    href: &str,
    ws: &str,
    trigger: &str,
    task_id: &str,
    message: &str,
) -> Option<Value> {
    if agent["type"] != "stdio" {
        return None;
    }
    let req = json!({"protocolVersion":"relay.adapter/v1","operation":"resumeSession","sessionId":sid,"agentId":aid,"harnessRef":href,"workspace":ws,"triggerId":trigger,"taskId":task_id,"message":message,"timeoutMs":crate::session_capability::TIMEOUT_MS});
    let v: Value = serde_json::from_slice(&stdio_call(agent, sid, &req)?).ok()?;
    let ok = v["protocolVersion"] == "relay.adapter/v1"
        && v["operation"] == "resumeSession"
        && v["status"] == "accepted"
        && v["harnessRef"].as_str() == Some(href)
        && v["workspace"].as_str() == Some(ws);
    ok.then_some(v)
}
#[allow(clippy::too_many_arguments)]
pub fn steer_session(
    agent: &Value,
    sid: &str,
    aid: &str,
    href: &str,
    ws: &str,
    event_id: &str,
    message: &str,
    urgency: &str,
) -> Option<Value> {
    if agent["type"] != "stdio" {
        return None;
    }
    let req = json!({"protocolVersion":"relay.adapter/v1","operation":"steerSession","sessionId":sid,"agentId":aid,"harnessRef":href,"workspace":ws,"eventId":event_id,"message":message,"urgency":urgency,"timeoutMs":crate::session_capability::TIMEOUT_MS});
    let v: Value = serde_json::from_slice(&stdio_call(agent, sid, &req)?).ok()?;
    let ok = v["protocolVersion"] == "relay.adapter/v1"
        && v["operation"] == "steerSession"
        && matches!(v["status"].as_str(), Some("accepted" | "refused"))
        && v["harnessRef"].as_str() == Some(href)
        && v["workspace"].as_str() == Some(ws)
        && v["eventId"].as_str() == Some(event_id);
    ok.then_some(v)
}
/// The task text as a worker receives it: a prepending role's instructions, then the input.
pub(crate) fn composed_input(role: Option<&Value>, input: &str) -> String {
    let Some(r) = role.filter(|r| r["delivery"] == "prepend") else {
        return input.to_owned();
    };
    let header = r["inputHeader"]
        .as_str()
        .map(|s| format!("{s}\n\n"))
        .unwrap_or_default();
    format!(
        "{}\n\n{header}{input}",
        r["instructions"].as_str().unwrap_or("")
    )
}

/// Reports the spawned adapter child PID immediately after `cmd.spawn()` and before any I/O.
/// HTTP and early-refusal paths never call it.
pub fn run_observed<F: FnOnce(u32)>(
    agent: &Value,
    task: &Value,
    worker_token: &str,
    cancel: &AtomicBool,
    on_spawn: F,
) -> Value {
    let kind = agent["type"].as_str().unwrap_or("command");
    let role = task.get("_team_role").or_else(|| agent.get("_role"));
    let precomposed = task["_team_role_precomposed"].as_bool().unwrap_or(false);
    let input = composed_input(
        role.filter(|_| !precomposed),
        task["input"].as_str().unwrap_or(""),
    );
    if kind == "http" {
        let mut task = task.clone();
        task["input"] = json!(input);
        task["role"] = role.cloned().unwrap_or(Value::Null);
        return crate::http_adapter::run(agent, &task, cancel);
    }
    if kind != "command" && kind != "stdio" {
        return failed("Unsupported adapter");
    }
    let read_only = task["readOnly"].as_bool().unwrap_or(false);
    let sandboxed = read_only && agent["readOnly"]["sandbox"] == true;
    let has_args = agent["readOnly"]["args"]
        .as_array()
        .is_some_and(|a| !a.is_empty());
    if read_only && !sandboxed && !has_args {
        return failed("Read-only execution is unsupported");
    }
    if cancel.load(Ordering::SeqCst) {
        return json!({"status":"cancelled","output":""});
    }
    let Some(program) = agent["command"].as_str() else {
        return failed("Missing adapter command");
    };
    let mut cmd = Command::new(program);
    for list in [&agent["args"], &task["_extra_args"]] {
        if let Some(xs) = list.as_array() {
            for x in xs {
                let Some(s) = x.as_str() else {
                    return failed("Invalid adapter argument");
                };
                cmd.arg(s);
            }
        }
    }
    if read_only {
        let profile = &agent["readOnly"];
        if let Some(args) = profile["args"].as_array() {
            for arg in args {
                let Some(arg) = arg.as_str() else {
                    return failed("Invalid read-only arguments");
                };
                cmd.arg(arg);
            }
        }
        if kind == "command" {
            if let Some(separator) = profile["inputSeparator"].as_str().filter(|s| !s.is_empty()) {
                cmd.arg(separator);
            } else if has_args && input.starts_with('-') {
                return failed("Read-only command input starts with an option");
            }
        }
    }
    if kind == "command" && !read_only {
        if let Some(separator) = agent["inputSeparator"].as_str().filter(|s| !s.is_empty()) {
            cmd.arg(separator);
        } else if input.starts_with('-') {
            return failed("Command input starts with an option");
        }
    }
    if kind == "command" {
        cmd.arg(&input);
    }
    let timeout_ms = task["timeoutMs"].as_u64().unwrap_or(900000);
    let deadline = Instant::now()
        .checked_add(Duration::from_millis(timeout_ms))
        .unwrap_or_else(Instant::now);
    if sandboxed {
        let wrapped = crate::sandbox::wrap(&cmd, agent, task, worker_token, deadline);
        // Finding the git metadata may have used the task's time up, or outlived a cancel.
        if cancel.load(Ordering::SeqCst) {
            return json!({"status":"cancelled","output":""});
        }
        if Instant::now() >= deadline {
            return json!({"status":"timed_out","output":"","error":overrun(timeout_ms, &[])});
        }
        cmd = match wrapped {
            Ok(wrapped) => wrapped,
            Err(error) => return failed(&error),
        };
    }
    cmd.env_clear();
    for name in [
        "PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "TMPDIR", "SHELL",
    ] {
        if let Some(v) = std::env::var_os(name) {
            cmd.env(name, v);
        }
    }
    if let Some(xs) = agent["inheritEnv"].as_array() {
        for x in xs {
            if let Some(name) = x.as_str() {
                if let Some(v) = std::env::var_os(name) {
                    cmd.env(name, v);
                }
            }
        }
    }
    if let Some(env) = agent["env"].as_object() {
        for (k, v) in env {
            if let Some(s) = v.as_str() {
                cmd.env(k, s);
            }
        }
    }
    for name in [
        "AGENT_RELAY_TOKEN",
        "A2A_RELAY_TOKEN",
        "AGENT_RELAY_TOKEN_FILE",
        "A2A_RELAY_TOKEN_FILE",
        "AGENT_RELAY_WORKER_TOKEN",
        "AGENT_RELAY_TEAM_TOKEN",
        "AGENT_RELAY_TEAM_ID",
        "AGENT_RELAY_TEAM_PARTICIPANT_ID",
        "AGENT_RELAY_URL",
        "A2A_RELAY_URL",
        "AGENT_RELAY_PARENT_TASK_ID",
        "AGENT_RELAY_MCP_CONFIG",
    ] {
        cmd.env_remove(name);
    }
    cmd.env("A2A_ADAPTER_PROTOCOL", "relay.adapter/v1");
    // Marks a worker even without a capability, so the relay's tools never treat it as the owner.
    if task["teamId"].is_null() {
        cmd.env("AGENT_RELAY_PARENT_TASK_ID", task["id"].as_str().unwrap_or(""));
    }
    if !worker_token.is_empty() {
        cmd.env("AGENT_RELAY_URL", crate::client::local_address());
        if let Some(team_id) = task["teamId"].as_str() {
            cmd.env("AGENT_RELAY_TEAM_TOKEN", worker_token)
                .env("AGENT_RELAY_TEAM_ID", team_id)
                .env(
                    "AGENT_RELAY_TEAM_PARTICIPANT_ID",
                    task["participantId"].as_str().unwrap_or(""),
                );
        } else {
            cmd.env("AGENT_RELAY_WORKER_TOKEN", worker_token);
        }
    }
    cmd.env("A2A_TASK_ID", task["id"].as_str().unwrap_or(""))
        .env("A2A_SESSION_ID", task["sessionId"].as_str().unwrap_or(""));
    if let Some(cwd) = task["cwd"].as_str().or_else(|| agent["cwd"].as_str()) {
        cmd.current_dir(cwd);
    }
    if !worker_token.is_empty() && task["teamId"].is_string() {
        cmd = match team_worker_path(cmd) {
            Ok(cmd) => cmd,
            Err(error) => return failed(&error),
        };
    }
    cmd.stdin(if kind == "stdio" {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .process_group(0);
    #[cfg(target_os = "linux")]
    unsafe {
        cmd.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() == 1 {
                return Err(std::io::Error::other("parent exited"));
            }
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(x) => x,
        Err(e) => return failed(&format!("Could not start adapter: {e}")),
    };
    let started = Instant::now();
    on_spawn(child.id());
    if let Some(mut stdin) = child.stdin.take() {
        let mut req = json!({"protocolVersion":"relay.adapter/v1","task":{"id":task["id"],"sessionId":task["sessionId"],"input":input,"timeoutMs":task["timeoutMs"]}});
        if let Some(r) = role {
            if r["delivery"] == "adapter" {
                req["role"] = json!({"id":r["id"],"instructions":r["instructions"]});
            }
        }
        thread::spawn(move || {
            let _ = writeln!(stdin, "{req}");
        });
    }
    let budget = Arc::new(Mutex::new((0usize, false)));
    // Readers append to a shared buffer: a descendant outside the group can hold a
    // pipe open past the grace below, and what was already read must still be returned.
    let pump = |mut pipe: Box<dyn Read + Send>, budget: Arc<Mutex<(usize, bool)>>| {
        let out = Arc::new(Mutex::new((Vec::new(), Vec::new())));
        let sink = out.clone();
        let reader = thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut used = budget.lock().unwrap();
                let take = n.min(LIMIT.saturating_sub(used.0));
                let (kept, last) = &mut *sink.lock().unwrap();
                kept.extend_from_slice(&buf[..take]);
                last.extend_from_slice(&buf[..n]);
                last.drain(..last.len().saturating_sub(LAST_WORDS));
                used.0 += take;
                used.1 |= take < n;
            }
        });
        (reader, out)
    };
    let (out_reader, out) = pump(Box::new(child.stdout.take().unwrap()), budget.clone());
    let (err_reader, err) = pump(Box::new(child.stderr.take().unwrap()), budget.clone());
    let status = loop {
        if let Ok(Some(s)) = child.try_wait() {
            break Some(s);
        }
        if cancel.load(Ordering::SeqCst) || Instant::now() >= deadline {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.wait();
            break None;
        }
        thread::sleep(pause_in_proportion_to(started.elapsed()));
    };
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let wait_until = Instant::now() + Duration::from_millis(250);
    while (!out_reader.is_finished() || !err_reader.is_finished()) && Instant::now() < wait_until {
        thread::sleep(Duration::from_millis(1));
    }
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_string();
    let (stdout, last_stdout) = {
        let out = out.lock().unwrap();
        (text(&out.0), text(&out.1))
    };
    let (stderr, last_stderr) = {
        let err = err.lock().unwrap();
        (text(&err.0), text(&err.1))
    };
    let truncated = budget.lock().unwrap().1;
    let Some(status) = status else {
        if cancel.load(Ordering::SeqCst) {
            return json!({"status":"cancelled","output":stdout,"error":"Adapter stopped"});
        }
        let error = overrun(timeout_ms, &[last_stdout, last_stderr]);
        return json!({"status":"timed_out","output":stdout,"error":error,"outputTruncated":truncated});
    };
    if !status.success() {
        return json!({"status":"failed","output":stdout,"error":if stderr.is_empty() { format!("Adapter exited with {status}") } else { stderr }});
    }
    if kind == "command" {
        return json!({"status":"completed","output":stdout,"outputTruncated":truncated});
    }
    if truncated {
        return json!({"status":"failed","output":"","error":"Adapter response exceeded output limit","outputTruncated":true});
    }
    match serde_json::from_str(&stdout) {
        Ok(v) => response(v),
        Err(_) => failed("Adapter returned invalid JSON"),
    }
}

pub(crate) fn overrun(timeout_ms: u64, last_words: &[String]) -> String {
    let mut error = vec![format!("Agent exceeded {timeout_ms} ms")];
    error.extend(last_words.iter().filter(|words| !words.is_empty()).cloned());
    error.join("\n")
}

fn pause_in_proportion_to(runtime: Duration) -> Duration {
    (runtime / 10).clamp(Duration::from_millis(1), Duration::from_millis(20))
}

fn team_worker_path(mut cmd: Command) -> Result<Command, String> {
    let executable = std::env::current_exe()
        .map_err(|_| "cannot locate the Relay executable for the team worker".to_owned())?;
    // Cargo unit tests run adapter code from a differently named test binary.
    if executable.file_name() != Some(std::ffi::OsStr::new("agent-relay")) {
        return Ok(cmd);
    }
    let dir = executable
        .parent()
        .ok_or("cannot locate the Relay executable directory")?;
    let original = cmd
        .get_envs()
        .find(|(key, _)| *key == "PATH")
        .and_then(|(_, value)| value.map(|value| value.to_os_string()));
    let mut paths = vec![dir.to_path_buf()];
    match original {
        Some(path) => paths.extend(std::env::split_paths(&path)),
        None => paths.extend([std::path::PathBuf::from("/usr/bin"), "/bin".into()]),
    }
    let path = std::env::join_paths(paths)
        .map_err(|_| "cannot add the Relay executable to the team worker PATH".to_owned())?;
    cmd.env("PATH", path);
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn run(agent: &Value, task: &Value, worker_token: &str, cancel: &AtomicBool) -> Value {
        run_observed(agent, task, worker_token, cancel, |_| {})
    }
    #[test]
    fn command_runs_and_strips_credentials() {
        let agent = json!({"type":"command","command":"/bin/sh","args":["-c","printf '%s' \"${AGENT_RELAY_TOKEN-unset}\""] ,"env":{"AGENT_RELAY_TOKEN":"secret"}});
        let result = run(
            &agent,
            &json!({"input":"", "timeoutMs":1000}),
            "",
            &AtomicBool::new(false),
        );
        assert_eq!(result["status"], "completed");
        assert_eq!(result["output"], "unset");
    }
    #[test]
    fn timeout_kills_process() {
        let agent = json!({"type":"command","command":"/bin/sleep"});
        let started = Instant::now();
        let result = run(
            &agent,
            &json!({"input":"3", "timeoutMs":30}),
            "",
            &AtomicBool::new(false),
        );
        assert_eq!(result["status"], "timed_out");
        assert!(started.elapsed() < Duration::from_secs(2), "the process ended by itself");
    }
    #[test]
    fn a_short_task_is_noticed_soon_after_it_ends() {
        let agent = json!({"type":"command","command":"/bin/sleep"});
        let task = json!({"input":"0.005", "timeoutMs":10000});
        let fastest = (0..20)
            .map(|_| {
                let started = Instant::now();
                assert_eq!(run(&agent, &task, "", &AtomicBool::new(false))["status"], "completed");
                started.elapsed()
            })
            .min()
            .unwrap();
        assert!(fastest < Duration::from_millis(20), "the fastest of 20 runs took {fastest:?}");
    }
    #[test]
    fn output_survives_a_descendant_that_keeps_the_pipes_open() {
        // setsid takes the child out of the group the adapter kills; the pipe read
        // makes the parent exit only after that has happened.
        let script = r#"use POSIX; pipe(R, W);
if (fork) { close W; <R>; print "answer"; print STDERR "why"; exit $ARGV[0] }
POSIX::setsid(); close W; sleep 2"#;
        for (code, status, error) in [
            ("0", "completed", Value::Null),
            ("1", "failed", json!("why")),
        ] {
            let result = run(
                &json!({"type":"command","command":"/usr/bin/perl","args":["-e",script]}),
                &json!({"input":code, "timeoutMs":10000}),
                "",
                &AtomicBool::new(false),
            );
            assert_eq!(result["status"], status);
            assert_eq!(result["output"], "answer");
            assert_eq!(result["error"], error);
        }
    }
    #[test]
    fn run_observed_reports_real_child_pid() {
        let pid = std::sync::Arc::new(std::sync::Mutex::new(None::<u32>));
        let slot = pid.clone();
        let result = run_observed(
            &json!({"type":"command","command":"/bin/sh","args":["-c","echo $$"]}),
            &json!({"input":"", "timeoutMs":2000}),
            "",
            &AtomicBool::new(false),
            move |child| *slot.lock().unwrap() = Some(child),
        );
        assert_eq!(result["status"], "completed");
        let observed = pid.lock().unwrap().expect("observer called");
        assert!(observed > 1);
        assert_eq!(result["output"].as_str().unwrap().trim(), observed.to_string());
    }
    #[test]
    fn read_only_fails_closed() {
        let result = run(
            &json!({"type":"command","command":"/bin/true"}),
            &json!({"readOnly":true}),
            "",
            &AtomicBool::new(false),
        );
        assert_eq!(result["status"], "failed");
    }
    #[test]
    fn rejects_option_input_and_bad_usage() {
        let result = run(
            &json!({"type":"command","command":"/bin/true"}),
            &json!({"input":"--bad"}),
            "",
            &AtomicBool::new(false),
        );
        assert_eq!(result["status"], "failed");
        assert_eq!(
            response(
                json!({"protocolVersion":"relay.adapter/v1","status":"completed","usage":{"inputTokens":-1}})
            )["status"],
            "failed"
        );
    }
    #[test]
    fn accepts_separator() {
        let result = run(
            &json!({"type":"command","command":"/bin/echo","inputSeparator":"--"}),
            &json!({"input":"--data"}),
            "",
            &AtomicBool::new(false),
        );
        assert_eq!(result["output"], "-- --data");
    }
}
