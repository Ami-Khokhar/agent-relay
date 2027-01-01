//! Revalidate and restart only the previously inspected native per-user service.
use serde_json::Value;
use std::{
    fs,
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub(crate) fn run(exe: &Path, args: &[String], systemd: bool) -> Result<(), String> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if let Some(home) = std::env::var_os("HOME") {
        cmd.env("HOME", home);
    }
    if systemd {
        for key in ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
    }
    let mut child = cmd.spawn().map_err(|_| "cannot start service helper")?;
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|_| "cannot wait for service helper")?
        {
            break status;
        }
        if start.elapsed() >= Duration::from_secs(30) {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            };
            let _ = child.wait();
            return Err("service helper timed out".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if !status.success() {
        return Err("service helper failed".into());
    }
    Ok(())
}

pub(crate) struct NativeService {
    home: PathBuf,
    binary: PathBuf,
    receipt: Value,
}
fn manager(paths: &[&str]) -> Result<PathBuf, String> {
    paths
        .iter()
        .map(PathBuf::from)
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0))
        .ok_or("trusted service manager unavailable".into())
}
pub(crate) fn manager_for(systemd: bool) -> Result<PathBuf, String> {
    #[cfg(debug_assertions)]
    if let Some(path) = test_manager()? {
        return Ok(path);
    }
    if systemd {
        manager(&["/usr/bin/systemctl", "/bin/systemctl"])
    } else {
        manager(&["/bin/launchctl", "/usr/bin/launchctl"])
    }
}
// Let integration tests simulate the manager using a private, user-owned
// executable. Release builds always use the fixed system paths.
#[cfg(debug_assertions)]
fn test_manager() -> Result<Option<PathBuf>, String> {
    let Some(value) = std::env::var_os("AGENT_RELAY_TEST_SERVICE_MANAGER") else {
        return Ok(None);
    };
    let path = PathBuf::from(value);
    let parent = path.parent().ok_or("invalid test service manager path")?;
    if !path.is_absolute() {
        return Err("test service manager must be an absolute path".into());
    }
    let meta = fs::symlink_metadata(&path).map_err(|_| "test service manager unavailable")?;
    let pmeta = fs::symlink_metadata(parent).map_err(|_| "invalid test service manager directory")?;
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o111 == 0
        || meta.mode() & 0o022 != 0
        || !pmeta.is_dir()
        || pmeta.uid() != unsafe { libc::geteuid() }
        || pmeta.mode() & 0o022 != 0
    {
        return Err("unsafe test service manager".into());
    }
    Ok(Some(path))
}
impl NativeService {
    /// Must be called before the running executable is replaced.
    pub(crate) fn capture_with(home: &Path, binary: &Path, kind: &str) -> Result<Self, String> {
        let home = home.to_path_buf();
        let binary = binary.canonicalize().map_err(|_| "current executable unavailable")?;
        let receipt = crate::release_native_service::inspect_with(&home, &binary, kind)?;
        let service = Self { home, binary, receipt };
        service.verify()?; Ok(service)
    }
    pub(crate) fn receipt(&self) -> &Value {
        &self.receipt
    }
    pub(crate) fn verify(&self) -> Result<(), String> {
        let kind = self.receipt["kind"]
            .as_str()
            .ok_or("invalid native service receipt")?;
        if crate::release_native_service::inspect_with(&self.home, &self.binary, kind)?
            != self.receipt
        {
            return Err("native service definition changed; recovery required".into());
        }
        Ok(())
    }
    fn restart_using(
        &self,
        mut runner: impl FnMut(&[String]) -> Result<(), String>,
    ) -> Result<(), String> {
        self.verify()?;
        let uid = unsafe { libc::geteuid() };
        if uid == 0 {
            return Err("per-user service requires a non-root owner".into());
        }
        let args = match self.receipt["kind"].as_str() {
            Some("systemd") if matches!(self.receipt["label"].as_str(), Some("agent-relay-native.service" | "agent-relay-native-switched.service")) => vec![
                "--user".into(),
                "restart".into(),
                self.receipt["label"].as_str().unwrap().into(),
            ],
            Some("launchd") if matches!(self.receipt["label"].as_str(), Some("com.agent-relay.native" | "com.agent-relay.native.switched")) => vec![
                "kickstart".into(),
                "-k".into(),
                format!("gui/{uid}/{}", self.receipt["label"].as_str().unwrap()),
            ],
            _ => return Err("invalid native service receipt".into()),
        };
        runner(&args)?;
        self.verify()
    }
    pub(crate) fn restart(&self) -> Result<(), String> {
        let systemd = self.receipt["kind"] == "systemd";
        let manager = manager_for(systemd)?;
        self.restart_using(|args| {
            run(&manager, args, systemd)
        })
    }
    #[cfg(test)]
    pub(crate) fn fixture(home: &Path, binary: &Path, receipt: Value) -> Self {
        Self {
            home: home.into(),
            binary: binary.canonicalize().unwrap(),
            receipt,
        }
    }
    #[cfg(test)]
    pub(crate) fn fake_restart(
        &self,
        runner: impl FnMut(&[String]) -> Result<(), String>,
    ) -> Result<(), String> {
        self.restart_using(runner)
    }
}
