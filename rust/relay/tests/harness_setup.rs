mod ending;

use serde_json::{json, Value};
use std::{
    fs, io::{Read, Write}, net::TcpListener, os::unix::fs::PermissionsExt, path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio}, sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const SECRET: &str = "fake-env-secret-859";
const TOKEN: &str = "harness-setup-test-token";
static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Temp(PathBuf);
impl Drop for Temp { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
fn temp(tag: &str) -> Temp {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("relay-harness-setup-{tag}-{}-{nanos}-{n}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    Temp(fs::canonicalize(dir).unwrap())
}
fn write_fake(dir: &Path, log: &Path, fail_catalog: bool) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let pi_catalog = if fail_catalog {
        "echo unavailable >&2; exit 3".to_owned()
    } else {
        "printf 'provider model context\\nlocal fast-model 128k\\nlocal deep-model 128k\\nremote cloud-model 128k\\n'; exit 0".to_owned()
    };
    let pi = format!("#!/bin/sh\nprintf 'pi' >> '{0}'\nfor a in \"$@\"; do printf ' <%s>' \"$a\" >> '{0}'; done\nprintf '\\n' >> '{0}'\nif [ \"${{1:-}}\" = \"--list-models\" ]; then {pi_catalog}; fi\necho fake-pi-output\n", log.display());
    let oc = "#!/bin/sh\nprintf 'opencode' >> '{0}'\nfor a in \"$@\"; do printf ' <%s>' \"$a\" >> '{0}'; done\nprintf '\\n' >> '{0}'\nif [ \"${1:-}\" = \"models\" ]; then printf 'local/oc-model\\nremote/oc-cloud\\n'; exit 0; fi\necho fake-opencode-output\n".replace("{0}", &log.display().to_string());
    for (name, text) in [("pi", pi), ("opencode", oc)] {
        let path = dir.join(name);
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    dir.to_path_buf()
}
fn run_configure(root: &Path, path_env: &str, registry: &Path, input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_agent-relay"))
        .args(["setup", "--configure"])
        .current_dir(root)
        .env("PATH", path_env)
        .env("HOME", root.join("home"))
        .env("AGENT_RELAY_AGENTS_FILE", registry)
        .env("FAKE_SECRET_ENV", SECRET)
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN")
        .env_remove("AGENT_RELAY_PARENT_TASK_ID").env_remove("A2A_AGENTS_FILE")
        .env_remove("A2A_RELAY_WORKER_TOKEN").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}
fn text(out: &Output) -> String { format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)) }
fn run_configure_custom(bin: &Path, cwd: &Path, home: &Path, path_env: &str, registry: Option<&Path>, input: &str) -> Output {
    let mut cmd = Command::new(bin);
    cmd.args(["setup", "--configure"]).current_dir(cwd).env("PATH", path_env).env("HOME", home)
        .env_remove("AGENT_RELAY_AGENTS_FILE").env_remove("A2A_AGENTS_FILE")
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN")
        .env_remove("AGENT_RELAY_PARENT_TASK_ID").env_remove("A2A_RELAY_WORKER_TOKEN")
        .env_remove("A2A_RELAY_TEAM_TOKEN").env_remove("A2A_RELAY_PARENT_TASK_ID")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(reg) = registry { cmd.env("AGENT_RELAY_AGENTS_FILE", reg); }
    let mut child = cmd.spawn().unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

fn registry(registry: &Path) -> Value { serde_json::from_str(&fs::read_to_string(registry).unwrap()).unwrap() }
fn agent<'a>(root: &'a Value, id: &str) -> &'a Value {
    root["agents"].as_array().unwrap().iter().find(|a| a["id"] == id).unwrap_or_else(|| panic!("agent {id} missing in {root}"))
}

#[test]
fn configure_both_harnesses_multiple_providers_invalid_selection_and_idempotence() {
    let root = temp("both");
    let bin = write_fake(&root.0.join("bin"), &root.0.join("fake.log"), false);
    let other = root.0.join("other-workspace");
    fs::create_dir_all(&other).unwrap();
    let reg = root.0.join("cfg/agents.json");
    fs::create_dir_all(reg.parent().unwrap()).unwrap();
    fs::write(&reg, json!({
        "customKey": {"keep": true},
        "roles": {"reviewer": {"description": "Reviews", "prompt": "Review."}},
        "agents": [{"id": "manual", "command": "/bin/echo", "roles": ["reviewer"]}]
    }).to_string()).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin.display());
    // pi: yes, invalid 99, then 1,3 with two workspaces; opencode: yes, 2, default workspace; save.
    let input = format!("y\n99\n1,3\n\n{}\ny\n2\n\ny\n", other.display());
    let out = run_configure(&root.0, &path, &reg, &input);
    assert!(out.status.success(), "{}", text(&out));
    let shown = text(&out);
    assert!(shown.contains("invalid selection"), "{shown}");
    let saved_text = fs::read_to_string(&reg).unwrap();
    let saved = registry(&reg);
    assert_eq!(saved["customKey"], json!({"keep": true}));
    assert_eq!(agent(&saved, "manual")["roles"], json!(["reviewer"]));
    let pi = agent(&saved, "pi");
    assert_eq!(pi["harness"], "pi");
    assert_eq!(pi["args"], json!(["--print", "--provider", "local", "--model", "fast-model"]));
    assert_eq!(pi["cwd"].as_str().unwrap(), root.0.to_str().unwrap());
    assert!(pi.get("roles").is_none() && pi.get("env").is_none());
    let pi2 = agent(&saved, "pi-remote-cloud-model");
    assert_eq!(pi2["provider"], "remote");
    assert_eq!(pi2["cwd"].as_str().unwrap(), other.to_str().unwrap());
    let oc = agent(&saved, "opencode");
    assert_eq!(oc["args"], json!(["run", "--model", "remote/oc-cloud"]));
    assert!(!saved_text.contains(SECRET) && !saved_text.contains("FAKE_SECRET_ENV"), "{saved_text}");
    assert_eq!(fs::metadata(&reg).unwrap().permissions().mode() & 0o777, 0o600);
    let log = fs::read_to_string(root.0.join("fake.log")).unwrap();
    assert!(log.contains("<--list-models>") && log.contains("<models>"), "{log}");
    assert!(!log.contains("--print") && !log.contains("--provider") && !log.contains("run"), "catalog must not infer: {log}");
    // Repeated setup: same selections are existing defaults, nothing is added or written.
    let before = fs::read(&reg).unwrap();
    let mtime = fs::metadata(&reg).unwrap().modified().unwrap();
    let again = run_configure(&root.0, &path, &reg, &input);
    assert!(again.status.success(), "{}", text(&again));
    let shown2 = text(&again);
    assert!(shown2.contains("existing configured defaults:"), "{shown2}");
    assert!(shown2.contains("existing pi local/fast-model"), "{shown2}");
    assert!(shown2.contains("nothing changed"), "{shown2}");
    assert_eq!(fs::read(&reg).unwrap(), before);
    assert_eq!(fs::metadata(&reg).unwrap().modified().unwrap(), mtime);
}

#[test]
fn declining_one_harness_and_eof_write_nothing_and_never_execute_trap_on_path() {
    let root = temp("decline");
    let trap = root.0.join("trap");
    fs::create_dir_all(&trap).unwrap();
    let trap_log = root.0.join("trap.log");
    // Earlier PATH entries that must never be executed: a trap script under another
    // name, a non-executable pi, and a directory named opencode. Real pi is later.
    for name in ["trap-harness", "pi"] {
        let p = trap.join(name);
        fs::write(&p, format!("#!/bin/sh\necho ran >> '{}'\n", trap_log.display())).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(if name == "pi" { 0o644 } else { 0o755 })).unwrap();
    }
    fs::create_dir_all(trap.join("opencode")).unwrap();
    let bin = write_fake(&root.0.join("bin"), &root.0.join("fake.log"), false);
    fs::remove_file(bin.join("opencode")).unwrap();
    let reg = root.0.join("cfg/agents.json");
    fs::create_dir_all(reg.parent().unwrap()).unwrap();
    let initial = br#"{"agents":[{"id":"manual","command":"/bin/echo"}]}"#;
    fs::write(&reg, initial).unwrap();
    let mtime = fs::metadata(&reg).unwrap().modified().unwrap();
    let path = format!("{}:{}:/usr/bin:/bin", trap.display(), bin.display());
    for input in ["n\nn\n", ""] {
        let out = run_configure(&root.0, &path, &reg, input);
        assert!(out.status.success(), "{}", text(&out));
        let shown = text(&out);
        assert!(shown.contains(&format!("found pi: {}", bin.join("pi").display())), "{shown}");
        assert!(shown.contains("not found: opencode"), "{shown}");
        assert_eq!(fs::read(&reg).unwrap(), initial);
        assert_eq!(fs::metadata(&reg).unwrap().modified().unwrap(), mtime);
        assert!(!trap_log.exists(), "trap on PATH was executed");
        assert!(!root.0.join("fake.log").exists(), "decline/EOF must not run a catalog: {shown}");
    }
    // Declining with no existing registry creates not even the parent directory.
    let missing = root.0.join("no-parent/agents.json");
    let out = run_configure(&root.0, &path, &missing, "n\nn\n");
    assert!(out.status.success(), "{}", text(&out));
    assert!(!missing.parent().unwrap().exists());
}

#[test]
fn missing_harnesses_and_failed_catalog_offer_manual_fallback() {
    let root = temp("manual");
    let manual_bin = write_fake(&root.0.join("manualbin"), &root.0.join("manual.log"), false);
    let empty = root.0.join("empty");
    fs::create_dir_all(&empty).unwrap();
    let reg = root.0.join("agents.json");
    let pi_cmd = manual_bin.join("pi");
    let input = format!("y\nmanualprov\nmanual-model\n{}\n\nn\ny\n", pi_cmd.display());
    let out = run_configure(&root.0, &empty.display().to_string(), &reg, &input);
    assert!(out.status.success(), "{}", text(&out));
    let shown = text(&out);
    assert!(shown.contains("not found: pi") && shown.contains("not found: opencode"), "{shown}");
    let saved = registry(&reg);
    let pi = agent(&saved, "pi");
    assert_eq!(pi["provider"], "manualprov");
    assert_eq!(pi["command"].as_str().unwrap(), pi_cmd.display().to_string());
    assert_eq!(pi["args"], json!(["--print", "--provider", "manualprov", "--model", "manual-model"]));
    assert!(!root.0.join("manual.log").exists(), "missing-harness manual entry must not run the command");

    let root2 = temp("failcat");
    let bin = write_fake(&root2.0.join("bin"), &root2.0.join("fake.log"), true);
    fs::remove_file(bin.join("opencode")).unwrap();
    let reg2 = root2.0.join("agents.json");
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let out = run_configure(&root2.0, &path, &reg2, "y\ny\nfbprov\nfb-model\n\n\nn\ny\n");
    assert!(out.status.success(), "{}", text(&out));
    let shown = text(&out);
    assert!(shown.contains("pi catalog failed"), "{shown}");
    let saved2 = registry(&reg2);
    let pi = agent(&saved2, "pi");
    assert_eq!(pi["provider"], "fbprov");
    assert_eq!(pi["command"].as_str().unwrap(), bin.join("pi").display().to_string());
    let log = fs::read_to_string(root2.0.join("fake.log")).unwrap();
    assert!(log.contains("<--list-models>") && !log.contains("--print"), "{log}");
}

fn decode_chunked(body: &str) -> String {
    let (mut out, mut rest) = (String::new(), body);
    loop {
        let Some(end) = rest.find("\r\n") else { break };
        let Ok(size) = usize::from_str_radix(rest[..end].trim().split(';').next().unwrap_or(""), 16) else { break };
        if size == 0 { break }
        let start = end + 2;
        out.push_str(rest.get(start..start + size).unwrap_or(""));
        rest = rest.get(start + size + 2..).unwrap_or("");
    }
    out
}
fn try_http(port: u16, method: &str, path: &str, body: &str) -> Option<(u16, Value)> {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let request = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    stream.write_all(request.as_bytes()).ok()?;
    let mut bytes = Vec::new();
    let mut buf = [0u8; 8192];
    loop { match stream.read(&mut buf) { Ok(0) | Err(_) => break, Ok(n) => bytes.extend_from_slice(&buf[..n]) } }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let (head, rest) = text.split_once("\r\n\r\n")?;
    let status: u16 = head.split_whitespace().nth(1)?.parse().ok()?;
    let body = if head.to_ascii_lowercase().contains("transfer-encoding: chunked") { decode_chunked(rest) } else { rest.to_owned() };
    Some((status, serde_json::from_str(&body).unwrap_or(Value::Null)))
}
fn http(port: u16, method: &str, path: &str, body: &str) -> (u16, Value) { try_http(port, method, path, body).expect("http response") }
struct Server { child: Child, _root: Temp, port: u16 }
impl Drop for Server {
    fn drop(&mut self) { ending::end(&mut self.child, &self._root.0); }
}
fn start_server(root: Temp, reg: &Path) -> Server {
    let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    fs::create_dir_all(root.0.join("state")).unwrap();
    fs::create_dir_all(root.0.join("home")).unwrap();
    let log = fs::OpenOptions::new().create(true).write(true).truncate(true).open(root.0.join("server.log")).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_agent-relay")).arg("serve")
        .env("AGENT_RELAY_AGENTS_FILE", reg).env("AGENT_RELAY_STATE_DIR", root.0.join("state"))
        .env("AGENT_RELAY_TOKEN", TOKEN).env("AGENT_RELAY_TOKEN_FILE", root.0.join("token"))
        .env("AGENT_RELAY_PORT", port.to_string()).env("AGENT_RELAY_HOST", "127.0.0.1")
        .env("AGENT_RELAY_PREFERENCES_FILE", root.0.join("preferences.json"))
        .env("HOME", root.0.join("home")).env_remove("XDG_STATE_HOME")
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN").env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .env_remove("A2A_RELAY_WORKER_TOKEN").env_remove("A2A_RELAY_TEAM_TOKEN").env_remove("A2A_RELAY_PARENT_TASK_ID")
        .current_dir(&root.0).stdout(Stdio::from(log.try_clone().unwrap())).stderr(Stdio::from(log)).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("server exited {status}: {}", fs::read_to_string(root.0.join("server.log")).unwrap_or_default());
        }
        if matches!(try_http(port, "GET", "/healthz", ""), Some((200, _))) { break; }
        assert!(Instant::now() < deadline, "server did not start: {}", fs::read_to_string(root.0.join("server.log")).unwrap_or_default());
        std::thread::sleep(Duration::from_millis(50));
    }
    Server { child, _root: root, port }
}
fn run_task(port: u16, agent_id: &str, input: &str) -> Value {
    let (status, created) = http(port, "POST", "/v1/tasks", &json!({"agentId": agent_id, "input": input}).to_string());
    assert_eq!(status, 202, "create {agent_id}: {created}");
    let id = created["id"].as_str().unwrap().to_owned();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let (status, task) = http(port, "GET", &format!("/v1/tasks/{id}"), "");
        assert_eq!(status, 200, "{task}");
        if task["status"] == "completed" { return task; }
        assert!(task["status"] != "failed" && Instant::now() < deadline, "task {id} did not complete: {task}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn generated_profiles_launch_through_daemon_with_exact_binding_args() {
    let root = temp("launch");
    let bin = write_fake(&root.0.join("bin"), &root.0.join("fake.log"), false);
    let reg = root.0.join("agents.json");
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let out = run_configure(&root.0, &path, &reg, "y\n1\n\ny\n1\n\ny\n");
    assert!(out.status.success(), "{}", text(&out));
    // Move registry contents into the server root guard's tree (same path is fine).
    let server = start_server(root, &reg);
    let pi_task = run_task(server.port, "pi", "hello-pi-input");
    assert!(pi_task["output"].as_str().unwrap_or("").contains("fake-pi-output"), "{pi_task}");
    let oc_task = run_task(server.port, "opencode", "hello-opencode-input");
    assert!(oc_task["output"].as_str().unwrap_or("").contains("fake-opencode-output"), "{oc_task}");
    let log = fs::read_to_string(server._root.0.join("fake.log")).unwrap();
    assert!(log.contains("pi <--print> <--provider> <local> <--model> <fast-model> <hello-pi-input>"), "{log}");
    assert!(log.contains("opencode <run> <--model> <local/oc-model> <hello-opencode-input>"), "{log}");
}

#[test]
fn configure_uses_existing_checkout_registry_instead_of_shadowing_it_with_a_user_file() {
    let root = temp("checkout-reg");
    let fake_bin = write_fake(&root.0.join("bin"), &root.0.join("fake.log"), false);
    let checkout = root.0.join("checkout");
    for d in ["rust/relay", "config", "bin", "workspace", "home"] { fs::create_dir_all(checkout.join(d)).unwrap(); }
    fs::write(checkout.join("rust/relay/Cargo.toml"), "").unwrap();
    let checkout_reg = checkout.join("config/agents.json");
    let original = json!({"roles": {"worker": {"description": "Worker", "prompt": "Work."}}, "agents": [{"id": "checkout-only", "command": "/bin/echo", "cwd": root.0.to_str().unwrap(), "roles": ["worker"]}]});
    fs::write(&checkout_reg, original.to_string()).unwrap();
    let copied = checkout.join("bin/agent-relay");
    fs::copy(env!("CARGO_BIN_EXE_agent-relay"), &copied).unwrap();
    fs::set_permissions(&copied, fs::Permissions::from_mode(0o755)).unwrap();
    let path_env = format!("{}:/usr/bin:/bin", fake_bin.display());
    let out = run_configure_custom(&copied, &checkout.join("workspace"), &checkout.join("home"), &path_env, None, "y\n1\n\ny\n1\n\ny\n");
    assert!(out.status.success(), "{}", text(&out));
    let shown = text(&out);
    assert!(shown.contains(&format!("registry: {}", checkout_reg.display())), "{shown}");
    let saved = registry(&checkout_reg);
    assert_eq!(saved["roles"], original["roles"]);
    assert_eq!(agent(&saved, "checkout-only"), &original["agents"][0]);
    assert_eq!(agent(&saved, "pi")["harness"], "pi");
    assert_eq!(agent(&saved, "opencode")["harness"], "opencode");
    let user_reg = checkout.join("home/.config/agent-relay/agents.json");
    assert!(!user_reg.exists(), "configure created a higher-priority user registry that would hide checkout agents");

    // An existing user registry still wins, matching the daemon's precedence.
    fs::create_dir_all(user_reg.parent().unwrap()).unwrap();
    let user_original = json!({"agents": [{"id": "user-only", "command": "/bin/echo"}]});
    fs::write(&user_reg, user_original.to_string()).unwrap();
    let checkout_before = fs::read(&checkout_reg).unwrap();
    let picked = run_configure_custom(&copied, &checkout.join("workspace"), &checkout.join("home"), &path_env, None, "n\nn\n");
    assert!(picked.status.success(), "{}", text(&picked));
    let picked_text = text(&picked);
    assert!(picked_text.contains(&format!("registry: {}", user_reg.display())), "{picked_text}");
    assert_eq!(fs::read(&checkout_reg).unwrap(), checkout_before);
    assert_eq!(registry(&user_reg), user_original);
}
