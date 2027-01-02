//! #855 integration proof: wrapper-free `agent-relay tasks` native CLI flow
//! (preview, submit with --wait-ms 0, immediate status with --wait-ms 0,
//! bounded wait with --save-output, and explicit truncation reporting).
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TOKEN: &str = "task-cli-e2e-owner-token";
const BIN: &str = env!("CARGO_BIN_EXE_agent-relay");

fn try_healthz(port: u16) -> bool {
    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else { return false };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let req = format!("GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).is_err() { return false; }
    let mut buf = String::new();
    let _ = stream.read_to_string(&mut buf);
    buf.starts_with("HTTP/1.1 200")
}

struct Server { child: Child, dir: PathBuf, port: u16 }
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn start_server(root: &Path, registry: &Path) -> Server {
    let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    fs::create_dir_all(root.join("state")).unwrap();
    let log = root.join("server.log");
    let log_file = fs::OpenOptions::new().create(true).write(true).truncate(true).open(&log).unwrap();
    let child = Command::new(BIN)
        .arg("serve")
        .env("HOME", root)
        .env("AGENT_RELAY_AGENTS_FILE", registry)
        .env("AGENT_RELAY_STATE_DIR", root.join("state"))
        .env("AGENT_RELAY_TOKEN", TOKEN)
        .env("AGENT_RELAY_TOKEN_FILE", root.join("token"))
        .env("AGENT_RELAY_PORT", port.to_string())
        .env("AGENT_RELAY_HOST", "127.0.0.1")
        .env("AGENT_RELAY_PREFERENCES_FILE", root.join("preferences.json"))
        .stdout(Stdio::null())
        .stderr(Stdio::from(log_file))
        .spawn()
        .expect("spawn relay");
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if try_healthz(port) {
            return Server { child, dir: root.to_path_buf(), port };
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("relay did not start: {}", fs::read_to_string(&log).unwrap_or_default());
}

fn run_cli(port: u16, args: &[&str]) -> std::process::Output {
    Command::new(BIN)
        .args(args)
        .env("HOME", std::env::temp_dir())
        .env("AGENT_RELAY_URL", format!("http://127.0.0.1:{port}"))
        .env("AGENT_RELAY_TOKEN", TOKEN)
        .output()
        .expect("run agent-relay cli")
}

#[test]
fn native_cli_tasks_flow_supports_wait_ms_zero_bounded_wait_and_save_output() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("ar-855-cli-{stamp}-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let worker = root.join("worker.sh");
    fs::write(&worker, "#!/bin/sh\nsleep 0.25\necho \"cli-result:$1\"\n").unwrap();
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o755)).unwrap();

    let registry = root.join("agents.json");
    fs::write(
        &registry,
        json!({"agents": [{"id": "w", "type": "command", "command": worker, "cwd": root}]}).to_string(),
    ).unwrap();

    let server = start_server(&root, &registry);
    let port = server.port;

    // 1. Preview without launching anything.
    let pv_out = run_cli(port, &["tasks", "preview", "--agent", "w", "--input", "brief", "--json"]);
    assert!(pv_out.status.success(), "{}", String::from_utf8_lossy(&pv_out.stderr));
    let pv: Value = serde_json::from_slice(&pv_out.stdout).unwrap();
    assert_eq!(pv["canRun"], true);
    assert_eq!(pv["previewOnly"], true);

    // 2. Nonblocking submit with --wait-ms 0 (must not 400).
    let sub_out = run_cli(port, &["tasks", "submit", "--agent", "w", "--input", "hello", "--wait-ms", "0", "--json"]);
    assert!(sub_out.status.success(), "{}", String::from_utf8_lossy(&sub_out.stderr));
    let sub: Value = serde_json::from_slice(&sub_out.stdout).unwrap();
    let task_id = sub["id"].as_str().unwrap().to_owned();

    // 3. Immediate nonblocking status with --wait-ms 0 (must not 400).
    let st_out = run_cli(port, &["tasks", "status", &task_id, "--wait-ms", "0", "--json"]);
    assert!(st_out.status.success(), "{}", String::from_utf8_lossy(&st_out.stderr));

    // 4. Bounded wait + --save-output writes full output and reports truncated=false.
    let dest = root.join("saved.txt");
    let wait_out = run_cli(
        port,
        &["tasks", "wait", &task_id, "--wait-ms", "10000", "--save-output", dest.to_str().unwrap(), "--json"],
    );
    assert!(wait_out.status.success(), "{}", String::from_utf8_lossy(&wait_out.stderr));
    let waited: Value = serde_json::from_slice(&wait_out.stdout).unwrap();
    assert_eq!(waited["status"], "completed");
    assert_eq!(waited["savedOutput"]["truncated"], false);
    assert_eq!(fs::read_to_string(&dest).unwrap().trim(), "cli-result:hello");
}
