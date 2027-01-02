use crate::install::service_definition::SYSTEMD;
use std::{
    fs,
    io::Read,
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const LIMIT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub(crate) struct Job {
    pub kind: String,
    pub label: String,
    pub path: PathBuf,
}

#[derive(Clone)]
pub(crate) struct Definition {
    pub job: Job,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Order {
    Start,
    Stop,
    Restart,
    Retire,
}

pub(crate) type Manager = Box<dyn FnMut(&[String]) -> Result<Option<String>, String>>;

pub(crate) fn manager(kind: &str) -> Manager {
    let systemd = kind == SYSTEMD;
    Box::new(move |args| run(&program(systemd)?, args, systemd))
}

fn run(program: &Path, args: &[String], systemd: bool) -> Result<Option<String>, String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let kept: &[&str] = if systemd { &["HOME", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] } else { &["HOME"] };
    for key in kept {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let mut child = command.spawn().map_err(|_| "cannot start the service manager")?;
    let mut stdout = child.stdout.take().ok_or("cannot read the service manager")?;
    let answer = std::thread::spawn(move || {
        let mut text = Vec::new();
        stdout.read_to_end(&mut text).map(|_| String::from_utf8_lossy(&text).into_owned())
    });
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|_| "cannot wait for the service manager")? {
            break status;
        }
        if start.elapsed() >= LIMIT {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            };
            let _ = child.wait();
            return Err("the service manager did not answer in time".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let text = answer.join().ok().and_then(Result::ok).ok_or("cannot read the service manager")?;
    Ok(status.success().then_some(text))
}

#[cfg(not(debug_assertions))]
fn program(systemd: bool) -> Result<PathBuf, String> {
    let paths = if systemd { ["/usr/bin/systemctl", "/bin/systemctl"] } else { ["/bin/launchctl", "/usr/bin/launchctl"] };
    paths
        .iter()
        .map(PathBuf::from)
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0))
        .ok_or("trusted service manager unavailable".into())
}

#[cfg(debug_assertions)]
fn program(_systemd: bool) -> Result<PathBuf, String> {
    let path = std::env::var_os("AGENT_RELAY_TEST_SERVICE_MANAGER")
        .map(PathBuf::from)
        .ok_or("a debug build reaches no real service manager; name a test one in AGENT_RELAY_TEST_SERVICE_MANAGER")?;
    let parent = path.parent().ok_or("invalid test service manager path")?;
    if !path.is_absolute() {
        return Err("test service manager must be an absolute path".into());
    }
    let meta = fs::symlink_metadata(&path).map_err(|_| "test service manager unavailable")?;
    let pmeta = fs::symlink_metadata(parent).map_err(|_| "invalid test service manager directory")?;
    let owner = unsafe { libc::geteuid() };
    if !meta.is_file()
        || meta.uid() != owner
        || meta.mode() & 0o111 == 0
        || meta.mode() & 0o022 != 0
        || !pmeta.is_dir()
        || pmeta.uid() != owner
        || pmeta.mode() & 0o022 != 0
    {
        return Err("unsafe test service manager".into());
    }
    Ok(path)
}

fn ask(manager: &mut Manager, args: &[&str]) -> Result<Option<String>, String> {
    manager(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
}

fn tell(manager: &mut Manager, args: &[&str]) -> Result<(), String> {
    ask(manager, args)?
        .map(|_| ())
        .ok_or_else(|| format!("the service manager refused \"{}\"", args.join(" ")))
}

fn domain() -> String {
    format!("gui/{}", unsafe { libc::geteuid() })
}

pub(crate) fn real_folder(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| real_file(path))
}

pub(crate) fn real_file(path: &Path) -> PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(folder), Some(name)) => real_folder(folder).join(name),
        _ => path.into(),
    }
}

impl Job {
    fn target(&self) -> String {
        format!("{}/{}", domain(), self.label)
    }
    fn loaded_from(&self, manager: &mut Manager) -> Result<Option<PathBuf>, String> {
        if self.kind == SYSTEMD {
            let shown = ask(manager, &["--user", "show", &self.label, "--property=LoadState", "--property=FragmentPath"])?
                .ok_or("cannot ask systemd for this user's services; nothing was changed")?;
            let value = |key: &str| shown.lines().find_map(|line| line.strip_prefix(key)).unwrap_or("");
            return Ok((value("LoadState=") != "not-found").then(|| value("FragmentPath=").into()));
        }
        if let Some(shown) = ask(manager, &["print", &self.target()])? {
            return shown
                .lines()
                .find_map(|line| line.trim().strip_prefix("path = "))
                .map(|path| Some(path.into()))
                .ok_or_else(|| format!("launchd does not say where {} comes from; nothing was changed", self.label));
        }
        ask(manager, &["print", &domain()])?
            .map(|_| None)
            .ok_or_else(|| "cannot ask launchd for this user's services; nothing was changed".into())
    }
    pub(crate) fn is_loaded(&self, manager: &mut Manager) -> Result<bool, String> {
        match self.loaded_from(manager)? {
            None => Ok(false),
            Some(path) if real_file(&path) == real_file(&self.path) => Ok(true),
            Some(path) => Err(format!(
                "the running service {} comes from {}, not from {}; it was left alone",
                self.label,
                path.display(),
                self.path.display()
            )),
        }
    }
    pub(crate) fn order(&self, order: Order, manager: &mut Manager) -> Result<(), String> {
        if unsafe { libc::geteuid() } == 0 {
            return Err("per-user service requires a non-root owner".into());
        }
        let loaded = self.is_loaded(manager)?;
        match order {
            Order::Stop | Order::Retire if !loaded => Ok(()),
            Order::Retire if self.kind == SYSTEMD => tell(manager, &["--user", "disable", "--now", &self.label]),
            Order::Stop | Order::Retire => self.stop(manager),
            Order::Restart if loaded && self.kind == SYSTEMD => tell(manager, &["--user", "restart", &self.label]),
            Order::Restart if loaded => tell(manager, &["kickstart", "-k", &self.target()]),
            Order::Start | Order::Restart => self.start(loaded, manager),
        }
    }
    pub(crate) fn forget(&self, manager: &mut Manager) -> Result<(), String> {
        if self.kind == SYSTEMD {
            tell(manager, &["--user", "daemon-reload"])?;
        }
        Ok(())
    }
    fn stop(&self, manager: &mut Manager) -> Result<(), String> {
        if self.kind == SYSTEMD {
            return tell(manager, &["--user", "stop", &self.label]);
        }
        let told = tell(manager, &["bootout", &self.target()]);
        let start = Instant::now();
        while self.is_loaded(manager)? {
            if start.elapsed() >= LIMIT {
                return told.and(Err(format!("{} did not stop in time", self.label)));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }
    fn start(&self, loaded: bool, manager: &mut Manager) -> Result<(), String> {
        if self.kind == SYSTEMD {
            tell(manager, &["--user", "daemon-reload"])?;
            if !self.is_loaded(manager)? {
                return Err(format!("systemd does not read {}", self.path.display()));
            }
            tell(manager, &["--user", "enable", &self.label])?;
            return tell(manager, &["--user", "restart", &self.label]);
        }
        if loaded {
            self.stop(manager)?;
        }
        tell(manager, &["enable", &self.target()])?;
        tell(manager, &["bootstrap", &domain(), &self.path.to_string_lossy()])
    }
}

fn remove(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("cannot remove {}: {e}", path.display())),
        _ => Ok(()),
    }
}

impl Definition {
    pub(crate) fn is_in_place(&self) -> bool {
        fs::read(&self.job.path).is_ok_and(|text| text == self.text.as_bytes())
    }
    fn write(&self) -> Result<(), String> {
        let folder = self.job.path.parent().ok_or("invalid service definition path")?;
        fs::create_dir_all(folder).map_err(|e| format!("cannot create {}: {e}", folder.display()))?;
        crate::releases::consent::atomic_write(&self.job.path, self.text.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", self.job.path.display()))
    }
    pub(crate) fn place(&self, manager: &mut Manager) -> Result<(), String> {
        self.job.is_loaded(manager)?;
        self.write()?;
        self.job.order(Order::Start, manager)
    }
    pub(crate) fn withdraw(&self, manager: &mut Manager) -> Result<(), String> {
        self.job.order(Order::Retire, manager)?;
        remove(&self.job.path)?;
        self.job.forget(manager)
    }
    pub(crate) fn replace_with(&self, wanted: &Self, manager: &mut Manager) -> Result<(), String> {
        wanted.job.is_loaded(manager)?;
        if self.job.label != wanted.job.label {
            self.job.order(Order::Retire, manager)?;
            wanted.write()?;
            remove(&self.job.path)?;
        }
        wanted.place(manager)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::service_definition::LAUNCHD;
    use std::{cell::RefCell, rc::Rc};

    fn job(kind: &str) -> Job {
        Job { kind: kind.into(), label: "relay".into(), path: "/home/me/relay".into() }
    }

    fn asked(kind: &str, order: Order, loaded: Option<&str>) -> (Result<(), String>, Vec<String>) {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let (seen, mut path) = (calls.clone(), loaded.map(str::to_owned));
        let mut manager: Manager = Box::new(move |args| {
            let call = args.join(" ");
            let reads = call.starts_with("print") || call.contains(" show ");
            if !reads {
                seen.borrow_mut().push(call.clone());
            }
            if call.starts_with("bootout") {
                path = None;
            }
            if call.ends_with("daemon-reload") {
                path.get_or_insert("/home/me/relay".into());
            }
            Ok(match (&path, call.contains("relay")) {
                (Some(path), true) if reads => Some(format!("\tpath = {path}\nLoadState=loaded\nFragmentPath={path}\n")),
                (None, true) if call.starts_with("print") => None,
                (None, true) if reads => Some("LoadState=not-found\nFragmentPath=\n".into()),
                _ => Some(String::new()),
            })
        });
        let result = job(kind).order(order, &mut manager);
        let calls = calls.borrow().iter().map(|call| call.replace(&domain(), "gui")).collect();
        (result, calls)
    }

    #[test]
    fn a_service_loaded_from_another_definition_is_never_touched() {
        for kind in [LAUNCHD, SYSTEMD] {
            for order in [Order::Start, Order::Stop, Order::Restart, Order::Retire] {
                let (result, calls) = asked(kind, order, Some("/home/owner/relay"));
                assert!(result.unwrap_err().contains("/home/owner/relay, not from /home/me/relay"));
                assert_eq!(calls, Vec::<String>::new());
            }
        }
    }

    #[test]
    fn orders_follow_what_is_loaded() {
        let ours = Some("/home/me/relay");
        for (kind, order, loaded, expected) in [
            (LAUNCHD, Order::Restart, ours, vec!["kickstart -k gui/relay"]),
            (LAUNCHD, Order::Start, ours, vec!["bootout gui/relay", "enable gui/relay", "bootstrap gui /home/me/relay"]),
            (LAUNCHD, Order::Restart, None, vec!["enable gui/relay", "bootstrap gui /home/me/relay"]),
            (LAUNCHD, Order::Stop, ours, vec!["bootout gui/relay"]),
            (LAUNCHD, Order::Stop, None, vec![]),
            (SYSTEMD, Order::Restart, ours, vec!["--user restart relay"]),
            (SYSTEMD, Order::Start, None, vec!["--user daemon-reload", "--user enable relay", "--user restart relay"]),
            (LAUNCHD, Order::Retire, ours, vec!["bootout gui/relay"]),
            (SYSTEMD, Order::Stop, ours, vec!["--user stop relay"]),
            (SYSTEMD, Order::Retire, ours, vec!["--user disable --now relay"]),
            (SYSTEMD, Order::Stop, None, vec![]),
        ] {
            let (result, calls) = asked(kind, order, loaded);
            result.unwrap();
            assert_eq!(calls, expected);
        }
    }

    #[test]
    fn a_service_that_needs_time_to_stop_is_waited_for() {
        let mut shown = 0;
        let mut manager: Manager = Box::new(move |args| {
            shown += 1;
            Ok(match args[0].as_str() {
                "bootout" => None,
                _ if args[1].ends_with("/relay") => (shown < 5).then(|| "path = /home/me/relay\n".into()),
                _ => Some(String::new()),
            })
        });
        job(LAUNCHD).order(Order::Stop, &mut manager).unwrap();
    }

    #[test]
    fn a_replaced_service_has_a_definition_at_every_moment() {
        for kind in [LAUNCHD, SYSTEMD] {
            let home = crate::testing::temp_dir().join(format!("relay-manager-{}", uuid::Uuid::new_v4()));
            let definition = |label: &str| {
                let job = Job { kind: kind.into(), label: label.into(), path: home.join(label) };
                Definition { job, text: label.into() }
            };
            let (earlier, wanted) = (definition("earlier"), definition("wanted"));
            earlier.write().unwrap();
            let (folder, calls) = (home.clone(), Rc::new(RefCell::new(0)));
            let seen = calls.clone();
            let mut manager: Manager = Box::new(move |args| {
                *seen.borrow_mut() += 1;
                assert_eq!(fs::read_dir(&folder).unwrap().count(), 1, "{args:?}");
                let label = args.iter().find_map(|arg| ["earlier", "wanted"].into_iter().find(|label| arg.ends_with(label)));
                let shown = label.map(|label| format!("LoadState=loaded\nFragmentPath={}\n", folder.join(label).display()));
                Ok(if args[0] == "print" && label.is_some() { None } else { shown.or(Some(String::new())) })
            });
            earlier.replace_with(&wanted, &mut manager).unwrap();
            assert!(*calls.borrow() > 4);
            assert!(wanted.is_in_place() && !earlier.job.path.exists());
            fs::remove_dir_all(home).unwrap();
        }
    }

    #[test]
    fn a_manager_that_cannot_be_asked_stops_the_order() {
        for kind in [LAUNCHD, SYSTEMD] {
            let mut silent: Manager = Box::new(|_| Ok(None));
            assert!(job(kind).order(Order::Start, &mut silent).unwrap_err().contains("nothing was changed"));
        }
    }

    #[test]
    fn a_debug_build_never_reaches_the_real_manager() {
        if std::env::var_os("AGENT_RELAY_TEST_SERVICE_MANAGER").is_none() {
            assert!(manager(LAUNCHD)(&[]).unwrap_err().contains("debug build"));
        }
    }
}
