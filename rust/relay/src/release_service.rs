//! Discover and restart a validated per-user service. The caller proves quiescence.
use crate::release_definition::{plist, read_definition, resolve, systemd, LABEL, LIMIT};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::{Read, Write},
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const UNIT: &str = "agent-relay.service";
fn inspect_with(
    root: &Path,
    home: &Path,
    xdg: Option<&Path>,
    decode: impl Fn(&[u8]) -> Result<Value, String>,
) -> Result<Value, String> {
    let root = crate::release_checkout::private_dir(root)?;
    if !home.is_absolute() {
        return Err("home directory must be absolute".into());
    }
    let config = xdg
        .filter(|p| p.is_absolute())
        .unwrap_or(&home.join(".config"))
        .to_path_buf();
    let paths = [
        (
            home.join("Library/LaunchAgents/com.agent-relay.plist"),
            "launchd",
        ),
        (config.join("systemd/user/agent-relay.service"), "systemd"),
        (
            home.join(".config/systemd/user/agent-relay.service"),
            "systemd",
        ),
    ];
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for (path, kind) in paths {
        match fs::symlink_metadata(&path) {
            Ok(_) => {
                let canonical = resolve(&path)?;
                if seen.insert(canonical) {
                    found.push((path, kind));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("cannot inspect service definition".into()),
        }
    }
    if found.len() != 1 {
        return Err("missing or ambiguous per-user service definitions".into());
    }
    let (path, kind) = found.pop().unwrap();
    if resolve(&path)?.starts_with(&root) {
        return Err("service definition lives inside checkout".into());
    }
    let raw = read_definition(&path)?;
    if kind == "launchd" {
        plist(&decode(&raw)?, &root)?;
    } else {
        systemd(&raw, &root)?;
    }
    Ok(
        json!({"kind":kind,"label":if kind=="launchd" {LABEL} else {UNIT},"path":path.to_str().ok_or("invalid service path")?,"digest":format!("{:x}",Sha256::digest(&raw))}),
    )
}

// Run only fixed trusted helpers; capture bounded output and kill their process group on timeout.
pub(crate) fn run(
    exe: &Path,
    args: &[String],
    input: Option<&[u8]>,
    systemd: bool,
) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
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
    let writer = input.map(|bytes| {
        let bytes = bytes.to_vec();
        let mut stdin = child.stdin.take().unwrap();
        std::thread::spawn(move || stdin.write_all(&bytes))
    });
    let stdout = child.stdout.take().ok_or("cannot read helper output")?;
    let reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        stdout.take(LIMIT + 1).read_to_end(&mut b).map(|_| b)
    });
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
            if let Some(w) = writer {
                let _ = w.join();
            }
            let _ = reader.join();
            return Err("service helper timed out".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if let Some(w) = writer {
        w.join()
            .map_err(|_| "cannot send helper input")?
            .map_err(|_| "cannot send helper input")?;
    }
    let data = reader
        .join()
        .map_err(|_| "cannot read helper output")?
        .map_err(|_| "cannot read helper output")?;
    if !status.success() || data.len() as u64 > LIMIT {
        return Err("service helper failed or returned oversized output".into());
    }
    Ok(data)
}
pub(crate) fn manager(paths: &[&str]) -> Result<PathBuf, String> {
    paths
        .iter()
        .map(PathBuf::from)
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0))
        .ok_or("trusted service manager unavailable".into())
}
pub(crate) fn inspect(root: &Path) -> Result<Value, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("home unavailable")?;
    let xdg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    inspect_with(root, &home, xdg.as_deref(), |bytes| {
        let raw = run(
            Path::new("/usr/bin/plutil"),
            &[
                "-convert".into(),
                "json".into(),
                "-o".into(),
                "-".into(),
                "--".into(),
                "-".into(),
            ],
            Some(bytes),
            false,
        )?;
        let crate::release_manifest::Strict(value) =
            serde_json::from_slice(&raw).map_err(|_| "invalid converted property list")?;
        Ok(value)
    })
}
fn restart_using(
    receipt: &Value,
    uid: u32,
    executable: &str,
    mut runner: impl FnMut(&[String]) -> Result<(), String>,
) -> Result<(), String> {
    if uid == 0 {
        return Err("per-user service cannot be restarted as root".into());
    }
    let kind = receipt["kind"].as_str().ok_or("invalid service receipt")?;
    let label = receipt["label"].as_str().ok_or("invalid service receipt")?;
    let path = Path::new(receipt["path"].as_str().ok_or("invalid service path")?);
    if !path.is_absolute() {
        return Err("invalid service path".into());
    }
    let expected = if kind == "systemd" {
        UNIT
    } else if kind == "launchd" {
        LABEL
    } else {
        return Err("unsupported service manager".into());
    };
    if label != expected
        || receipt["digest"] != format!("{:x}", Sha256::digest(read_definition(path)?))
    {
        return Err("service definition changed since inspection".into());
    }
    if kind == "systemd" {
        runner(&[
            executable.into(),
            "--user".into(),
            "restart".into(),
            UNIT.into(),
        ])?;
    } else {
        runner(&[
            executable.into(),
            "bootout".into(),
            format!("gui/{uid}/{LABEL}"),
        ])?;
        runner(&[
            executable.into(),
            "bootstrap".into(),
            format!("gui/{uid}"),
            path.to_str().ok_or("invalid service path")?.into(),
        ])?;
    }
    Ok(())
}
#[cfg(test)]
fn restart_with(
    receipt: &Value,
    uid: u32,
    runner: impl FnMut(&[String]) -> Result<(), String>,
) -> Result<(), String> {
    let executable = if receipt["kind"] == "launchd" {
        "/bin/launchctl"
    } else {
        "/usr/bin/systemctl"
    };
    restart_using(receipt, uid, executable, runner)
}
pub(crate) fn restart(receipt: &Value) -> Result<(), String> {
    let uid = unsafe { libc::geteuid() };
    if uid == 0 {
        return Err("per-user service cannot be restarted as root".into());
    }
    let systemd = receipt["kind"] == "systemd";
    let exe = if systemd {
        manager(&["/usr/bin/systemctl", "/bin/systemctl"])?
    } else if receipt["kind"] == "launchd" {
        manager(&["/bin/launchctl", "/usr/bin/launchctl"])?
    } else {
        return Err("unsupported service manager".into());
    };
    restart_using(
        receipt,
        uid,
        exe.to_str().ok_or("invalid manager path")?,
        |args| {
            run(&exe, &args[1..], None, systemd)?;
            Ok(())
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{cell::RefCell, fs, os::unix::fs::PermissionsExt, path::PathBuf};
    struct Fixture {
        dir: PathBuf,
        home: PathBuf,
        root: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("relay-service-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            let home = dir.join("home");
            let root = dir.join("checkout");
            fs::create_dir(&home).unwrap();
            fs::create_dir(&root).unwrap();
            fs::create_dir(root.join("src")).unwrap();
            fs::write(root.join("src/server.py"), "fixture").unwrap();
            Self { dir, home, root }
        }
        fn unit(&self) -> PathBuf {
            let path = self.home.join(".config/systemd/user/agent-relay.service");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, format!("[Unit]\nDescription=Relay\n[Service]\nWorkingDirectory={}\nExecStart=/usr/bin/python3 {}/src/server.py\nEnvironment=RELAY_TOKEN=secret\nRestart=on-failure\n[Install]\nWantedBy=default.target\n", self.root.display(), self.root.display())).unwrap();
            path
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.dir).unwrap();
        }
    }
    fn no_plist(_: &[u8]) -> Result<Value, String> {
        panic!("unexpected plist")
    }
    #[test]
    fn systemd_inspection_and_restart_are_narrow_and_do_not_disclose_environment() {
        let f = Fixture::new();
        let unit = f.unit();
        let service = inspect_with(&f.root, &f.home, None, no_plist).unwrap();
        assert_eq!(service["kind"], "systemd");
        assert_eq!(service["path"], unit.to_str().unwrap());
        assert!(!service.to_string().contains("secret"));
        let calls = RefCell::new(Vec::new());
        restart_with(&service, 1234, |argv| {
            calls.borrow_mut().push(argv.to_vec());
            Ok(())
        })
        .unwrap();
        assert_eq!(
            *calls.borrow(),
            vec![vec![
                "/usr/bin/systemctl",
                "--user",
                "restart",
                "agent-relay.service"
            ]]
        );
        assert!(restart_with(&service, 0, |_| panic!("root must not run manager")).is_err());
        fs::set_permissions(&unit, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(inspect_with(&f.root, &f.home, None, no_plist).is_err());
    }
    #[test]
    fn launchd_requires_matching_program_and_uses_only_fixed_verbs() {
        let f = Fixture::new();
        let path = f.home.join("Library/LaunchAgents/com.agent-relay.plist");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"fixture plist").unwrap();
        let body = json!({"Label":"com.agent-relay","ProgramArguments":["/usr/bin/python3",f.root.join("src/server.py")],"WorkingDirectory":f.root});
        let service = inspect_with(&f.root, &f.home, None, |raw| {
            assert_eq!(raw, b"fixture plist");
            Ok(body.clone())
        })
        .unwrap();
        let calls = RefCell::new(Vec::new());
        restart_with(&service, 1234, |argv| {
            calls.borrow_mut().push(argv.to_vec());
            Ok(())
        })
        .unwrap();
        assert_eq!(
            *calls.borrow(),
            vec![
                vec![
                    "/bin/launchctl".to_string(),
                    "bootout".into(),
                    "gui/1234/com.agent-relay".into()
                ],
                vec![
                    "/bin/launchctl".to_string(),
                    "bootstrap".into(),
                    "gui/1234".into(),
                    path.to_str().unwrap().into()
                ]
            ]
        );
        let mut bad = body;
        bad["Program"] = json!("/bin/sh");
        assert!(inspect_with(&f.root, &f.home, None, |_| Ok(bad.clone())).is_err());
    }
    #[test]
    fn refuses_ambiguous_foreign_and_unsafe_definitions_before_restart() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        let unit = f.unit();
        let original = fs::read_to_string(&unit).unwrap();
        for addition in [
            "ExecStartPre=/bin/sh -c evil\n",
            "ExecStart=/bin/false\n",
            "Environment=CONFIG=/tmp/not-secret\nEnvironmentFile=/tmp/evil\n",
            "Environment=A=$HOME\n",
            "Unknown=anything\n",
        ] {
            fs::write(
                &unit,
                original.replace("[Install]", &format!("{addition}[Install]")),
            )
            .unwrap();
            assert!(
                inspect_with(&f.root, &f.home, None, no_plist).is_err(),
                "{addition}"
            );
        }
        fs::write(
            &unit,
            format!(
                "[Service]\nWorkingDirectory={}\nExecStart=/bin/sh -c {}/src/server.py\n",
                f.root.display(),
                f.root.display()
            ),
        )
        .unwrap();
        assert!(inspect_with(&f.root, &f.home, None, no_plist).is_err());
        fs::write(&unit, format!("[Service]\nWorkingDirectory={}\nExecStart=/usr/bin/python3 {}/src/server.py\nEnvironment=CONFIG={}/local.conf\n",f.root.display(),f.root.display(),f.root.display())).unwrap();
        assert!(inspect_with(&f.root, &f.home, None, no_plist).is_err());
        fs::write(&unit, &original).unwrap();
        let service = inspect_with(&f.root, &f.home, None, no_plist).unwrap();
        fs::write(&unit, format!("{original}# changed\n")).unwrap();
        assert!(restart_with(&service, 1234, |_| panic!(
            "changed service must not restart"
        ))
        .is_err());
        fs::remove_file(&unit).unwrap();
        let real = unit.with_file_name("real.service");
        fs::write(&real, &original).unwrap();
        symlink(&real, &unit).unwrap();
        assert!(inspect_with(&f.root, &f.home, None, no_plist).is_err());
        fs::remove_file(&unit).unwrap();
        fs::write(&unit, &original).unwrap();
        let plist = f.home.join("Library/LaunchAgents/com.agent-relay.plist");
        fs::create_dir_all(plist.parent().unwrap()).unwrap();
        fs::write(plist, b"plist").unwrap();
        assert!(inspect_with(&f.root, &f.home, None, no_plist).is_err());
    }
    #[test]
    fn unit_quoting_continuation_and_environment_reset_are_checked() {
        let f = Fixture::new();
        let unit = f.unit();
        fs::write(&unit,format!("[Service]\nWorkingDirectory={}\nExecStart=/usr/bin/python3 \\\n  {}/src/server.py\nEnvironment=CONFIG={}/secret\nEnvironment=\nEnvironment=PORT=43124\n",f.root.display(),f.root.display(),f.root.display())).unwrap();
        assert!(inspect_with(&f.root, &f.home, None, no_plist).is_ok());
    }
}
