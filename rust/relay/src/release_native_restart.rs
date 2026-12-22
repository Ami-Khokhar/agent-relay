//! Revalidate and restart only the previously inspected native per-user service.
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(crate) struct NativeService {
    home: PathBuf,
    binary: PathBuf,
    receipt: Value,
}
impl NativeService {
    /// Must be called before the running executable is replaced.
    pub(crate) fn capture() -> Result<Self, String> {
        let receipt = crate::release_native_service::inspect()?;
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or("home unavailable")?;
        let binary = std::env::current_exe()
            .map_err(|_| "current executable unavailable")?
            .canonicalize()
            .map_err(|_| "current executable unavailable")?;
        let service = Self {
            home,
            binary,
            receipt,
        };
        service.verify()?;
        Ok(service)
    }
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
    pub(crate) fn binary(&self) -> &Path {
        &self.binary
    }
    pub(crate) fn home(&self) -> &Path {
        &self.home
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
            Some("systemd") if self.receipt["label"] == "agent-relay-native.service" => vec![
                "--user".into(),
                "restart".into(),
                "agent-relay-native.service".into(),
            ],
            Some("launchd") if self.receipt["label"] == "com.agent-relay.native" => vec![
                "kickstart".into(),
                "-k".into(),
                format!("gui/{uid}/com.agent-relay.native"),
            ],
            _ => return Err("invalid native service receipt".into()),
        };
        runner(&args)?;
        self.verify()
    }
    pub(crate) fn restart(&self) -> Result<(), String> {
        let systemd = self.receipt["kind"] == "systemd";
        let manager = if systemd {
            crate::release_service::manager(&["/usr/bin/systemctl", "/bin/systemctl"])?
        } else {
            crate::release_service::manager(&["/bin/launchctl", "/usr/bin/launchctl"])?
        };
        self.restart_using(|args| {
            crate::release_service::run(&manager, args, None, systemd).map(|_| ())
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
