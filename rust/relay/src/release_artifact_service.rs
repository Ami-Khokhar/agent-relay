//! Inspect and restart only the installer's native artifact service.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::{Duration, Instant},
};

fn template(binary: &str, kind: &str) -> Result<String, String> {
    if binary.chars().any(char::is_control) || !Path::new(binary).is_absolute() {
        return Err("invalid artifact service executable".into());
    }
    match kind {
        "systemd" => {
            if binary.contains('$') {
                return Err("unsupported artifact service expansion".into());
            }
            let binary = binary
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('%', "%%");
            Ok(format!("# installed by agent-relay native service installer v1\n[Unit]\nDescription=Agent Relay native artifact service\n[Service]\nExecStart=\"{binary}\" serve\nEnvironment=\"AGENT_ARTIFACTS_HOST=127.0.0.1\"\nEnvironment=\"AGENT_ARTIFACTS_PORT=43126\"\nEnvironment=\"AGENT_ARTIFACTS_CONTENT_PORT=43127\"\nUnsetEnvironment=AGENT_ARTIFACTS_ALLOW_REMOTE\nRestart=on-failure\n[Install]\nWantedBy=default.target\n"))
        }
        "launchd" => {
            let binary = binary
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('"', "&quot;")
                .replace('\'', "&apos;");
            Ok(format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!--\n# installed by agent-relay native service installer v1\n-->\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>com.agent-relay.native.artifacts</string>\n<key>ProgramArguments</key><array><string>{binary}</string><string>serve</string></array>\n<key>EnvironmentVariables</key><dict>\n<key>AGENT_ARTIFACTS_HOST</key><string>127.0.0.1</string>\n<key>AGENT_ARTIFACTS_PORT</key><string>43126</string>\n<key>AGENT_ARTIFACTS_CONTENT_PORT</key><string>43127</string>\n<key>AGENT_ARTIFACTS_ALLOW_REMOTE</key><string></string>\n</dict><key>RunAtLoad</key><true/><key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n</dict></plist>\n"))
        }
        _ => Err("unsupported service manager".into()),
    }
}

pub(crate) fn inspect(home: &Path, binary: &Path, kind: &str) -> Result<Option<Value>, String> {
    if !home.is_absolute() || !binary.is_absolute() {
        return Err("artifact service paths must be absolute".into());
    }
    let (relative, label) = match kind {
        "systemd" => (
            ".config/systemd/user/agent-relay-native-artifacts.service",
            "agent-relay-native-artifacts.service",
        ),
        "launchd" => (
            "Library/LaunchAgents/com.agent-relay.native.artifacts.plist",
            "com.agent-relay.native.artifacts",
        ),
        _ => return Err("unsupported service manager".into()),
    };
    let path = home.join(relative);
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("cannot inspect artifact service definition".into()),
        Ok(_) => {}
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|_| "cannot open artifact service definition")?;
    let meta = file
        .metadata()
        .map_err(|_| "cannot inspect artifact service definition")?;
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o077 != 0
        || meta.len() > 8192
    {
        return Err("unsafe artifact service definition".into());
    }
    let binary = binary
        .to_str()
        .ok_or("invalid artifact service executable")?;
    let mut raw = Vec::new();
    file.take(8193)
        .read_to_end(&mut raw)
        .map_err(|_| "cannot read artifact service definition")?;
    if raw != template(binary, kind)?.as_bytes() {
        return Err("unsupported artifact service definition".into());
    }
    Ok(Some(
        json!({"kind":kind,"label":label,"path":path.to_str().ok_or("invalid artifact service path")?,"digest":format!("{:x}", Sha256::digest(&raw))}),
    ))
}

fn restart_with(
    home: &Path,
    binary: &Path,
    receipt: &Value,
    mut run: impl FnMut(&[String]) -> Result<(), String>,
) -> Result<(), String> {
    let kind = receipt["kind"]
        .as_str()
        .ok_or("invalid artifact service receipt")?;
    if inspect(home, binary, kind)?.as_ref() != Some(receipt) {
        return Err("artifact service definition changed; recovery required".into());
    }
    let uid = unsafe { libc::geteuid() };
    if uid == 0 {
        return Err("per-user service requires a non-root owner".into());
    }
    let args = match kind {
        "systemd" => vec![
            "--user".into(),
            "restart".into(),
            "agent-relay-native-artifacts.service".into(),
        ],
        "launchd" => vec![
            "kickstart".into(),
            "-k".into(),
            format!("gui/{uid}/com.agent-relay.native.artifacts"),
        ],
        _ => return Err("unsupported service manager".into()),
    };
    run(&args)?;
    if inspect(home, binary, kind)?.as_ref() != Some(receipt) {
        return Err("artifact service definition changed; recovery required".into());
    }
    Ok(())
}

pub(crate) fn restart(home: &Path, binary: &Path, receipt: &Value) -> Result<(), String> {
    let systemd = receipt["kind"] == "systemd";
    let manager = crate::release_native_restart::manager_for(systemd)?;
    restart_with(home, binary, receipt, |args| {
        crate::release_service::run(&manager, args, None, systemd).map(|_| ())
    })
}

fn check(url: &str, commit: Option<&str>, timeout: Duration) -> Result<(), String> {
    let agent = ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .redirects(0)
        .timeout(timeout)
        .max_idle_connections(0)
        .build();
    let response = agent
        .get(url)
        .call()
        .map_err(|_| "artifact health check unavailable")?;
    if response.status() != 200 {
        return Err("artifact health check unavailable".into());
    }
    let mut raw = Vec::new();
    response
        .into_reader()
        .take(8193)
        .read_to_end(&mut raw)
        .map_err(|_| "invalid artifact health response")?;
    if raw.len() > 8192 {
        return Err("invalid artifact health response".into());
    }
    let crate::release_manifest::Strict(value) =
        serde_json::from_slice(&raw).map_err(|_| "invalid artifact health response")?;
    if commit.is_some_and(|c| value["revision"]["commit"].as_str() != Some(c))
        || value["ok"] != true
    {
        return Err("artifact service revision or health differs".into());
    }
    Ok(())
}

pub(crate) fn prior_revision() -> Option<String> {
    let agent = ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .redirects(0)
        .timeout(Duration::from_secs(1))
        .build();
    let response = agent.get("http://127.0.0.1:43126/healthz").call().ok()?;
    let mut raw = Vec::new();
    response
        .into_reader()
        .take(8193)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() > 8192 {
        return None;
    }
    let crate::release_manifest::Strict(value) = serde_json::from_slice(&raw).ok()?;
    if value["ok"] != true {
        return None;
    }
    value["revision"]["commit"]
        .as_str()
        .filter(|s| {
            s.len() == 40
                && s.bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })
        .map(str::to_owned)
}

pub(crate) fn healthy(commit: &str, timeout: Duration) -> Result<(), String> {
    wait_health(Some(commit), timeout)
}
pub(crate) fn wait_health(commit: Option<&str>, timeout: Duration) -> Result<(), String> {
    if commit.is_some_and(|commit| {
        commit.len() != 40
            || !commit
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    }) {
        return Err("invalid artifact target revision".into());
    }
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("artifact service did not become healthy with the target revision".into());
        }
        if check(
            "http://127.0.0.1:43126/healthz",
            commit,
            remaining.min(Duration::from_secs(1)),
        )
        .is_ok()
        {
            return Ok(());
        }
        std::thread::sleep(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(50)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::{Read, Write},
        net::TcpListener,
        os::unix::fs::{symlink, PermissionsExt},
        thread,
    };

    #[test]
    fn inspection_accepts_only_the_unchanged_installer_template() {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("artifact-service-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let binary = root.join("package/artifactd");
        for kind in ["systemd", "launchd"] {
            assert!(inspect(&root, &binary, kind).unwrap().is_none());
            let path = if kind == "systemd" {
                root.join(".config/systemd/user/agent-relay-native-artifacts.service")
            } else {
                root.join("Library/LaunchAgents/com.agent-relay.native.artifacts.plist")
            };
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let definition = template(binary.to_str().unwrap(), kind).unwrap();
            fs::write(&path, &definition).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let receipt = inspect(&root, &binary, kind).unwrap().unwrap();
            assert!(inspect(&root, &root.join("elsewhere"), kind).is_err());
            if unsafe { libc::geteuid() } != 0 {
                let mut invoked = false;
                assert!(restart_with(&root, &binary, &receipt, |_| {
                    invoked = true;
                    fs::write(&path, format!("{definition}# changed\n")).unwrap();
                    Ok(())
                })
                .is_err());
                assert!(invoked);
            }
            fs::write(&path, &definition).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(inspect(&root, &binary, kind).is_err());
            fs::remove_file(&path).unwrap();
            symlink(&binary, &path).unwrap();
            assert!(inspect(&root, &binary, kind).is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn health_requires_success_and_the_expected_revision() {
        fn response(body: &str, status: &str, commit: &str) -> bool {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let message = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 1024];
                let _ = stream.read(&mut request);
                stream.write_all(message.as_bytes()).unwrap();
            });
            let result = check(
                &format!("http://{addr}/healthz"),
                Some(commit),
                Duration::from_secs(2),
            )
            .is_ok();
            server.join().unwrap();
            result
        }
        let commit = "a".repeat(40);
        let good = format!(r#"{{"ok":true,"revision":{{"commit":"{commit}"}}}}"#);
        assert!(response(&good, "200 OK", &commit));
        assert!(!response(&good, "200 OK", &"b".repeat(40)));
        assert!(!response(&good, "302 Found", &commit));
        assert!(!response(r#"{"ok":true,"ok":true}"#, "200 OK", &commit));
    }
}
