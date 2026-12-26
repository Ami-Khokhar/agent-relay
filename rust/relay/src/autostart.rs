//! `agent-relay mcp` starts the daemon on demand, under the conditions `_maybe_start_relay` in
//! `src/mcp_server.py` does. No other command does.
use crate::client::env_first;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use url::Url;

static MCP: AtomicBool = AtomicBool::new(false);
// Two daemons are kept apart by the port: the second fails to bind and exits.
static STARTING: Mutex<()> = Mutex::new(());

pub fn enable() {
    MCP.store(true, Ordering::Relaxed);
}

fn wanted() -> bool {
    let switch = env_first(&["AGENT_RELAY_AUTOSTART", "A2A_RELAY_AUTOSTART"])
        .unwrap_or_default()
        .to_lowercase();
    // A team participant also has a parent task, and Python starts the relay for it.
    let worker = std::env::var_os("AGENT_RELAY_WORKER_TOKEN").is_some()
        || (std::env::var_os("AGENT_RELAY_TEAM_TOKEN").is_none()
            && std::env::var_os("AGENT_RELAY_PARENT_TASK_ID").is_some());
    MCP.load(Ordering::Relaxed)
        && !["0", "false", "no", "off"].contains(&switch.as_str())
        && !worker
}

fn healthy(base: &Url) -> bool {
    crate::client::health(base, Duration::from_millis(500)).is_some()
}

fn spawn(base: &Url, log_path: &Path) -> std::io::Result<Child> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let state = log_path.parent().unwrap_or(&home);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(state)?;
    let log = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(log_path)?;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("serve")
        // `serve` is the owner's command and refuses a participant's variables.
        .env_remove("AGENT_RELAY_TEAM_TOKEN")
        .env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    let host = base.host_str().unwrap_or_default().trim_matches(['[', ']']);
    // The daemon listens where the request goes, whatever host this process was given.
    command.env("AGENT_RELAY_HOST", host);
    let port = base.port().unwrap_or(43124).to_string();
    for (name, value) in [("AGENT_RELAY_PORT", &port), ("A2A_RELAY_PORT", &port)] {
        if std::env::var_os(name).is_none() {
            command.env(name, value);
        }
    }
    // SAFETY: only async-signal-safe calls run between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            // The daemon outlives this process, so it must not hold any of its client's pipes.
            for fd in 3..libc::getdtablesize().min(65_536) {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            Ok(())
        });
    }
    command.spawn()
}

/// Whether the child's relay, or one that took its port first, came to answer.
fn answers(base: &Url, child: &mut Child) -> bool {
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut exited = None;
    while Instant::now() < deadline {
        if healthy(base) {
            return true;
        }
        if exited.is_none() && !matches!(child.try_wait(), Ok(None)) {
            exited = Some(Instant::now());
        }
        // The relay that beat this child to the port may not have bound it yet.
        if exited.is_some_and(|at| at.elapsed() > Duration::from_secs(1))
            && base
                .socket_addrs(|| None)
                .is_ok_and(|a| std::net::TcpStream::connect(&*a).is_err())
        {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// After a refused connection: `Ok(true)` once the relay answers and the request can be sent
/// again, `Ok(false)` to report the refusal, and an error when a daemon could not have served.
pub fn maybe_start(base: &Url) -> Result<bool, String> {
    if !wanted() {
        return Ok(false);
    }
    let _starting = STARTING.lock().unwrap_or_else(|e| e.into_inner());
    if healthy(base) {
        return Ok(true);
    }
    // Without a registry the daemon would only fail in its log.
    crate::service::load_registry()
        .map_err(|e| format!("the relay is not running and was not started: {e}"))?;
    let log = PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
        .join(".local/state/agent-relay-native/relay.log");
    let Ok(mut child) = spawn(base, &log) else {
        return Ok(false);
    };
    let answered = answers(base, &mut child);
    std::thread::spawn(move || child.wait());
    if answered {
        Ok(true)
    } else {
        Err(format!(
            "the relay was started but did not answer; see {}",
            log.display()
        ))
    }
}
