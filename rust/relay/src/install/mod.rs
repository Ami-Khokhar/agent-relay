pub(crate) mod service_definition;
pub(crate) mod service_manager;

use crate::{
    file_lock::FileLock,
    releases::consent::{prepare_state, prompt},
    releases::binding::{package_hashes, Target, CHECKOUT, PACKAGE_FILES, PREVIOUS},
    releases::package_files::{self as files, copy, copy_package, put, ARTIFACTD, BIN, RETIRED_INSTALLER},
    releases::package_operations::{self as update, Endpoint},
    releases::previous::{forget_programs, known_program, remember_program, KeptVersion, Version},
    releases::schema::{check_reads, last_start, CURRENT_DATA_SCHEMA},
    releases::snapshot::{self as snapshot, Data},
    install::service_definition::{self as services, exists, Artifacts, Config, Service, MARKER},
    install::service_manager::{manager, real_file, real_folder, Job, Manager, Order},
};
use serde_json::Value;
use std::{
    fmt::Display,
    fs,
    io::{self, IsTerminal, Write},
    net::TcpStream,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const PACKAGE: &str = ".local/share/agent-relay-native";
const COMMAND: &str = ".local/bin/agent-relay";
const AGENT_PROGRAMS: [&str; 4] = ["claude", "codex", "pi", "opencode"];
const EARLIER_TIMER: &str = "installed by agent-relay native default timer v1";
const EARLIER_COMMANDS: [&str; 2] = [
    "# installed by agent-relay native default installer v1",
    "# switched by agent-relay native installer",
];
const ANSWER_LIMIT: Duration = Duration::from_secs(5);
const START_LIMIT: Duration = Duration::from_secs(10);
const KEEPS_ALL: &str = "Tasks, teams, agents, token and port stay as they are.";
const STARTING: &str = "starting";
const RETURNING: &str = "returning";
const UNFINISHED: &str = "The update is not finished: run this command again. Until then the relay may start no new work.";

fn say(text: impl Display) {
    let _ = writeln!(io::stdout(), "{text}");
}

fn confirm() -> Result<(), String> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("this needs your typed yes in a terminal; nothing was changed".into());
    }
    if prompt("Type yes to continue: ")?.trim() != "yes" {
        return Err("not confirmed; nothing was changed".into());
    }
    Ok(())
}

fn uninterrupted<T>(work: impl FnOnce() -> T) -> T {
    let signals = [libc::SIGINT, libc::SIGHUP, libc::SIGTERM];
    let earlier = signals.map(|signal| unsafe { libc::signal(signal, libc::SIG_IGN) });
    let result = work();
    for (signal, handler) in signals.into_iter().zip(earlier) {
        unsafe { libc::signal(signal, handler) };
    }
    result
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

pub(crate) fn commit(revision: &Value) -> Option<&str> {
    revision["commit"].as_str()
}

pub(crate) fn describe(revision: &Value) -> String {
    let commit = commit(revision).map_or("an unnamed commit".into(), |c| format!("commit {}", short(c)));
    revision["version"].as_str().map_or(commit.clone(), |version| format!("version {version}, {commit}"))
}

pub(crate) fn moment(seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0)
        .map_or("an unknown time".into(), |time| time.with_timezone(&chrono::Local).format("%-d %b %Y %H:%M").to_string())
}

fn age(since: i64) -> String {
    let minutes = (chrono::Utc::now().timestamp() - since).max(0) / 60;
    let (count, unit) = match minutes {
        0..=119 => (minutes, "minute"),
        120..=2879 => (minutes / 60, "hour"),
        _ => (minutes / 1440, "day"),
    };
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

struct Build {
    package: PathBuf,
    revision: Value,
    data_schema: u32,
    source: &'static str,
    returns_data: bool,
}

impl Build {
    fn this() -> Result<Self, String> {
        let program = std::env::current_exe()
            .and_then(fs::canonicalize)
            .map_err(|e| format!("cannot find this program: {e}"))?;
        let package = program.parent().ok_or("cannot find this program's folder")?.to_path_buf();
        if let Some((missing, _)) = PACKAGE_FILES.iter().find(|(name, _)| !package.join(name).is_file()) {
            return Err(format!(
                "{} has no {missing}, so it is not a complete build; run scripts/install-service.sh in a checkout",
                package.display()
            ));
        }
        if crate::revision::commit().is_none() {
            return Err("this build names no commit, because its source had changes that are not committed; commit them and run scripts/install-service.sh again".into());
        }
        Ok(Self { package, revision: crate::revision::report(), data_schema: CURRENT_DATA_SCHEMA, source: CHECKOUT, returns_data: false })
    }
    fn commit(&self) -> &str {
        commit(&self.revision).unwrap_or_default()
    }
    fn artifacts(&self) -> impl Fn(Option<&str>) -> bool {
        crate::releases::artifact_service::runs(self.commit(), Some(self.source))
    }
    fn target(&self) -> Target<'_> {
        Target { source: self.source, commit: self.commit(), data_schema: self.data_schema }
    }
}

fn ask(relay: &Config) -> Result<Option<Value>, String> {
    match Endpoint::of(relay)?.send("GET", "/v1/agents", None, ANSWER_LIMIT) {
        Ok(answer) => Ok(Some(answer["revision"].clone())),
        Err(e) if e.transport => Ok(None),
        Err(e) => Err(format!("port {} does not accept the relay's token: {}", relay.port, e.message)),
    }
}

fn shared(relay: &Config) -> PathBuf {
    real_folder(&relay.xdg.join("agent-relay"))
}

fn installed_revision(relay: &Config) -> Result<Value, String> {
    match known_program(&shared(relay), &relay.binary) {
        Some(revision) => Ok(revision),
        None => Ok(last_start(&relay.state)?.revision),
    }
}

pub(crate) fn kept(relay: &Config) -> Result<Option<Version>, String> {
    Ok(KeptVersion::previous(&shared(relay)).version()?.filter(Version::can_come_back))
}

struct Machine {
    home: PathBuf,
    kind: &'static str,
    manager: Manager,
    wait: Duration,
    backup: Option<PathBuf>,
    _only_one: FileLock,
}

pub(crate) fn install(wait: Duration) -> Result<(), String> {
    let build = Build::this()?;
    let mut machine = Machine::this(wait)?;
    machine.finish_interrupted()?;
    match machine.installed()? {
        Some(relay) => machine.update(&build, relay),
        None => machine.install_new(&build),
    }
}

pub(crate) fn rollback(wait: Duration) -> Result<(), String> {
    let mut machine = Machine::this(wait)?;
    if machine.finish_interrupted()? {
        return machine.say_what_runs();
    }
    machine.rollback()
}

pub(crate) fn uninstall() -> Result<(), String> {
    let mut machine = Machine::this(Duration::from_secs(120))?;
    machine.finish_interrupted()?;
    machine.uninstall()
}

impl Machine {
    fn this(wait: Duration) -> Result<Self, String> {
        if unsafe { libc::geteuid() } == 0 {
            return Err("run this as the relay's owner, not as root".into());
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute())
            .ok_or("HOME must be an absolute path")?;
        let kind = services::host_kind()?;
        let lock = only_one(&home)?;
        Ok(Self { home, kind, manager: manager(kind), wait, backup: None, _only_one: lock })
    }

    fn package(&self) -> PathBuf {
        real_folder(&self.home.join(PACKAGE))
    }

    fn installed(&mut self) -> Result<Option<Config>, String> {
        for service in [Service::Relay, Service::SwitchedRelay, Service::Artifacts] {
            service.job(&self.home, self.kind).is_loaded(&mut self.manager)?;
        }
        services::installed_relay(&self.home, self.kind)
    }

    fn finish_interrupted(&mut self) -> Result<bool, String> {
        if !update::is_interrupted(&self.home) {
            return self.undo_interrupted_start();
        }
        say("An earlier update was interrupted. It is finished or undone first.");
        confirm()?;
        let recovered = uninterrupted(|| update::recover_interrupted(&self.home, self.kind, self.wait))
            .map_err(|e| format!("{e}. {UNFINISHED}"))?;
        say(format!("Earlier update: {}.", recovered["phase"].as_str().unwrap_or("cleared").replace('_', " ")));
        Ok(true)
    }

    fn say_what_runs(&mut self) -> Result<(), String> {
        let relay = self.installed()?.ok_or("no relay service is installed")?;
        let running = ask(&relay)?.ok_or_else(|| format!("the relay does not answer on port {}. Log: {}", relay.port, relay.log().display()))?;
        say(format!("Running now: {} on port {}", describe(&running), relay.port));
        say("Nothing else was changed. To go back from here, run this command again.");
        Ok(())
    }

    fn undo_interrupted_start(&mut self) -> Result<bool, String> {
        let Some(relay) = services::installed_relay(&self.home, self.kind)? else { return Ok(false) };
        let shared = shared(&relay);
        let before = KeptVersion::of(&shared, STARTING);
        let Some(version) = before.version()? else { return before.remove().map(|()| false) };
        let mut running = ask(&relay)?;
        if relay.binary.exists() && !is_same_program(&relay.binary, &before.package().join(BIN)) {
            if running.is_none() {
                let _ = uninterrupted(|| relay.definition().job.order(Order::Start, &mut self.manager));
                running = wait_for_answer(&relay, START_LIMIT).ok();
            }
            match running {
                Some(revision) => {
                    let data_schema = last_start(&relay.state)?.data_schema;
                    self.complete(&Build { package: self.package(), revision, data_schema, source: CHECKOUT, returns_data: false }, &relay, &relay)?
                }
                None => before.become_previous()?,
            }
            return Ok(true);
        }
        say(format!("An earlier replacement was cut off on {}. It is undone first: {} comes back.", moment(version.replaced_at), describe(&version.revision)));
        if before.has_data() {
            say("Its data comes back too. Anything recorded since then is lost.");
        }
        confirm()?;
        wait_for_work(&relay, running)?;
        uninterrupted(|| {
            relay.definition().job.order(Order::Stop, &mut self.manager)?;
            if before.has_data() {
                let _stopped = update::hold_stopped(&relay)?;
                before.restore_data(&Data { state: &relay.state, shared: &shared, agents: &relay.agents })?;
            }
            copy_package(&before.package(), &self.package())?;
            before.remove()?;
            relay.definition().job.order(Order::Start, &mut self.manager)
        })?;
        let _ = wait_for_answer(&relay, START_LIMIT);
        Ok(true)
    }

    fn keep(&mut self, relay: &Config, path: &Path) -> Result<(), String> {
        let folder = match &self.backup {
            Some(folder) => folder.clone(),
            None => {
                let time = chrono::Utc::now().format("%Y%m%d-%H%M%S-%f").to_string();
                let folder = real_folder(&relay.state).join("replaced").join(time);
                prepare_state(&folder)?;
                self.backup.insert(folder).clone()
            }
        };
        let name = path.file_name().ok_or("cannot name the replaced file")?;
        fs::rename(path, folder.join(name))
            .map_err(|e| format!("cannot move {} to {}: {e}", path.display(), folder.display()))
    }

    fn install_new(&mut self, build: &Build) -> Result<(), String> {
        let python = Service::PythonRelay.job(&self.home, self.kind).path;
        if exists(&python) {
            return Err(format!(
                "this machine runs the Python relay ({}); nothing was changed. Move it first, in a checkout of this repository:\n  git fetch origin\n  git checkout 3947264c\n  scripts/package-native.sh --output-dir /tmp/agent-relay-switch\n  (cd /tmp/agent-relay-switch && tar -xzf agent-relay-native-*.tar.gz && agent-relay-native-*/install-native-service.sh switch)\n  git checkout main && git pull\n  bash scripts/install-service.sh\n  ~/.local/bin/agent-relay setup\nKeep /tmp/agent-relay-switch until the last command has run.",
                python.display()
            ));
        }
        let port = crate::client::relay_port();
        let port: u16 = port.parse().ok().filter(|n| *n > 0).ok_or_else(|| format!("{port} is not a port"))?;
        if answers(port) {
            return Err(format!("something already answers on port {port}, and no service on this machine started it; stop it, then run this again. Nothing was changed."));
        }
        let token = crate::client::token_path().ok_or("cannot find a place for the relay's token")?;
        crate::client::create_token_at(&token)?;
        crate::setup::registry(&self.home)?;
        let agents = crate::service::registry_path()?;
        let real = |path: &Path| fs::canonicalize(path).map_err(|e| format!("cannot read {}: {e}", path.display()));
        let (state, xdg) = services::folders_in_use(&self.home);
        check_reads(&state, build.data_schema)?;
        if state.join(crate::stores::TASKS).exists() && last_start(&state)?.data_schema != build.data_schema {
            say(format!(
                "The data in {} changes its shape, and no installed version is there to go back to. To keep a way back, answer no and copy that folder first.",
                state.display()
            ));
            confirm()?;
        }
        prepare_state(&state)?;
        let relay = Config::new(&self.home, self.kind, port, self.package().join(BIN), state, xdg, real(&token)?, real(&agents)?, &self.search_path(None))?;
        remember_program(&shared(&relay), &build.package.join(BIN), &build.revision)?;
        self.start(build, None, &relay)?;
        self.complete(build, &relay, &relay)
    }

    fn search_path(&self, current: Option<&str>) -> String {
        let home = self.home.display();
        let standard = format!("{home}/.local/bin:{home}/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin");
        with_agent_programs(current.unwrap_or(&standard), &std::env::var("PATH").unwrap_or_default())
    }

    fn update(&mut self, build: &Build, relay: Config) -> Result<(), String> {
        check_reads(&relay.state, build.data_schema)?;
        let wanted = Config::new(
            &self.home, self.kind, relay.port, self.package().join(BIN), real_folder(&relay.state), real_folder(&relay.xdg),
            relay.token_file.clone(), relay.agents.clone(), &self.search_path(relay.search.as_deref()),
        )?;
        let running = ask(&relay)?;
        let replaces = relay.text != wanted.text
            || running.as_ref().is_none_or(|running| commit(running) != Some(build.commit()));
        let extras = self.extras(build, &relay, &wanted)?;
        if !replaces && extras.is_empty() {
            say(format!("Agent Relay already runs from commit {} on port {}. Nothing was changed.", short(build.commit()), relay.port));
            return Ok(());
        }
        say(match &running {
            Some(running) => format!("Running now: {} on port {}", describe(running), relay.port),
            None => format!("Installed on port {}, but it does not run now", relay.port),
        });
        say(format!("This build:  {}", describe(&build.revision)));
        for extra in &extras {
            say(format!("Also: {extra}"));
        }
        if running.is_some() && replaces {
            say("Running tasks finish first. A program that does not start is replaced by the one that runs now.");
        }
        say(KEEPS_ALL);
        let last = last_start(&relay.state)?;
        if last.data_schema != build.data_schema {
            say("The stored data changes its shape. `agent-relay rollback` can bring back a copy from before.");
        }
        if !is_same_program(&relay.binary, &build.package.join(BIN)) {
            if commit(&running.clone().map_or_else(|| installed_revision(&relay), Ok)?).is_none() {
                say("The version that runs now names no commit, so `agent-relay rollback` cannot bring it back.");
            } else if let Some(version) = KeptVersion::previous(&shared(&relay)).own_work()? {
                let replaced = moment(version.replaced_at);
                say(format!(
                    "This removes work: the rollback on {replaced} set the data of {} aside, and only that copy has what was recorded between {} and {replaced}.\nAnswer yes if you do not need it. To bring it back, answer no and run `agent-relay rollback`.",
                    describe(&version.revision), moment(version.own_work_since.unwrap_or(version.replaced_at))
                ));
            }
        }
        confirm()?;
        if replaces {
            remember_program(&shared(&relay), &build.package.join(BIN), &build.revision)?;
            self.replace(build, running, &relay, &wanted)?;
        }
        self.complete(build, &relay, &wanted)
    }

    fn rollback(&mut self) -> Result<(), String> {
        let relay = self.installed()?.ok_or("no relay service is installed; nothing was changed")?;
        let shared = shared(&relay);
        let previous = KeptVersion::previous(&shared);
        let version = kept(&relay)?
            .ok_or("no earlier version is kept, so there is nothing to go back to; nothing was changed. Each install and update keeps the version that it replaces.")?;
        let other_shape = version.data_schema != last_start(&relay.state)?.data_schema;
        let returns_data = other_shape || version.own_work_since.is_some();
        if returns_data && !previous.has_data() {
            return Err(format!("{} cannot read the data that is stored now, and no copy from before is kept; nothing was changed", describe(&version.revision)));
        }
        let running = ask(&relay)?;
        say(match &running {
            Some(running) => format!("Running now: {} on port {}", describe(running), relay.port),
            None => format!("Installed on port {}, but it does not run now", relay.port),
        });
        say(format!("Goes back to: {}, replaced on {}", describe(&version.revision), moment(version.replaced_at)));
        if running.is_some() {
            say("Running tasks finish first. A program that does not start is replaced by the one that runs now.");
        }
        say(if returns_data {
            format!(
                "{} {} comes back with it. It is {} old.\nWork recorded since then is lost: tasks, teams, messages, decisions, comments on artifacts, paired machines and changes to {}.\nFiles in worktrees, the token and the port stay. The data of now is kept, and a second rollback brings it back.",
                if other_shape { "That version cannot read the data that is stored now, so a copy from" } else { "The data that was set aside on" },
                moment(version.replaced_at), age(version.replaced_at), relay.agents.display()
            )
        } else {
            KEEPS_ALL.into()
        });
        confirm()?;
        wait_for_work(&relay, running.clone())?;
        let package = KeptVersion::of(&shared, RETURNING).package();
        uninterrupted(|| copy_package(&previous.package(), &package))?;
        remember_program(&shared, &package.join(BIN), &version.revision)?;
        let build = Build { package, revision: version.revision, data_schema: version.data_schema, source: PREVIOUS, returns_data };
        let result = self.replace(&build, running, &relay, &relay).and_then(|()| self.complete(&build, &relay, &relay));
        KeptVersion::of(&shared, RETURNING).remove().and(result)
    }

    fn replace(&mut self, build: &Build, running: Option<Value>, relay: &Config, wanted: &Config) -> Result<(), String> {
        let other_program = !is_same_program(&relay.binary, &build.package.join(BIN));
        if running.as_ref().is_some_and(|running| commit(running).is_some()) && !relay.runs_behind_a_link() && other_program {
            return self.replace_running(build, relay, wanted);
        }
        let revision = match &running {
            Some(running) => running.clone(),
            None => installed_revision(relay)?,
        };
        wait_for_work(relay, running)?;
        self.start(build, Some((relay, revision)), wanted)
    }

    fn extras(&self, build: &Build, relay: &Config, wanted: &Config) -> Result<Vec<String>, String> {
        let mut extras = Vec::new();
        let artifacts = self.wanted_artifacts(wanted)?;
        if !self.artifacts_run(&artifacts, build)? {
            extras.push("the artifact service is installed or renewed".into());
        }
        if fs::read_to_string(self.home.join(COMMAND)).ok().as_ref() != Some(&command_text(wanted)) && self.command_is_ours(relay) {
            extras.push(format!("the command ~/{COMMAND} is written"));
        }
        let mut leftovers: Vec<_> = self.leftovers(relay).into_iter().map(|job| job.label).collect();
        if exists(&services::switch_record(&self.home)) {
            leftovers.push("the record of the switch from Python".into());
        }
        if !leftovers.is_empty() {
            extras.push(format!("moved to a backup folder: {}", leftovers.join(", ")));
        }
        Ok(extras)
    }

    fn replace_running(&mut self, build: &Build, relay: &Config, wanted: &Config) -> Result<(), String> {
        wait_until_idle(relay)?;
        let moves = relay.binary != wanted.binary;
        let package = if moves { self.package() } else { relay.xdg.join("agent-relay/update/candidate") };
        let kept = moves && self.set_aside(relay, &package)?;
        let result = copy_package(&build.package, &package)
            .and_then(|()| wanted.check(&self.home))
            .and_then(|()| self.hand_over(build, relay, wanted, &package));
        let needed = update::is_interrupted(&self.home) || (moves && result.is_ok());
        result.and(if needed { Ok(()) } else { self.put_back(&package, kept) })
    }

    fn set_aside(&mut self, relay: &Config, package: &Path) -> Result<bool, String> {
        let present = exists(package);
        if present {
            self.keep(relay, package)?;
        }
        Ok(present)
    }

    fn put_back(&mut self, package: &Path, kept: bool) -> Result<(), String> {
        let failed = |e: io::Error| format!("cannot change {}: {e}", package.display());
        if exists(package) {
            fs::remove_dir_all(package).map_err(failed)?;
        }
        if let (true, Some(folder)) = (kept, self.backup.take()) {
            fs::rename(folder.join(package.file_name().unwrap_or_default()), package).map_err(failed)?;
            let _ = fs::remove_dir(folder);
        }
        Ok(())
    }

    fn hand_over(&self, build: &Build, relay: &Config, wanted: &Config, package: &Path) -> Result<(), String> {
        loop {
            let result = uninterrupted(|| {
                update::replace(&self.home, relay, wanted, &build.target(), package, self.wait).or_else(|failure| {
                    if update::is_interrupted(&self.home) {
                        update::recover_interrupted(&self.home, self.kind, self.wait).map_err(|e| format!("{failure}; {e}"))?;
                    }
                    Err(failure)
                })
            });
            let Err(failure) = result else { return Ok(()) };
            if failure == update::DEFERRED {
                wait_until_idle(relay)?;
                continue;
            }
            let unfinished = update::is_interrupted(&self.home);
            let running = match ask(wanted) {
                Ok(Some(running)) if !unfinished && wanted.definition().is_in_place() && commit(&running) == Some(build.commit()) => {
                    say(format!("The new relay runs, but: {failure}"));
                    return Ok(());
                }
                Ok(Some(running)) => describe(&running),
                Ok(None) => "nothing".into(),
                Err(e) => format!("not known, because {e}"),
            };
            return Err(format!(
                "the new relay was not installed: {failure}. Running now: {running}. Log: {}{}",
                wanted.log().display(),
                if unfinished { format!("\n{UNFINISHED}") } else { String::new() }
            ));
        }
    }

    fn start(&mut self, build: &Build, earlier: Option<(&Config, Value)>, relay: &Config) -> Result<(), String> {
        let package = self.package();
        let copies = build.package != package;
        let shared = shared(relay);
        let data = Data { state: &relay.state, shared: &shared, agents: &relay.agents };
        let before = KeptVersion::of(&shared, STARTING);
        let mut set_aside = false;
        let result = uninterrupted(|| {
            if let Some((earlier, revision)) = &earlier {
                if build.returns_data || last_start(&relay.state)?.data_schema != build.data_schema {
                    let returning = KeptVersion::previous(&shared).data();
                    let also = [build.package.as_path(), &build.package, &returning];
                    snapshot::check_room(&data, if build.source == PREVIOUS { &also } else { &also[..2] })?;
                }
                earlier.definition().job.order(Order::Stop, &mut self.manager)?;
                let _stopped = update::hold_stopped(earlier)?;
                self.keep_version(&before, build, earlier, revision, &data)?;
            }
            if copies {
                set_aside = self.set_aside(relay, &package)?;
                copy_package(&build.package, &package)?;
            }
            relay.check(&self.home)?;
            match &earlier {
                Some((earlier, _)) => earlier.definition().replace_with(&relay.definition(), &mut self.manager)?,
                None => relay.definition().place(&mut self.manager)?,
            }
            prove(relay, build, self.wait)
        });
        let Err(failure) = result else {
            let program_is_kept = before.exists() && earlier.is_some_and(|(earlier, _)| earlier.binary.parent() == Some(&package));
            if let (true, true, Some(folder)) = (set_aside, program_is_kept, &self.backup) {
                fs::remove_dir_all(folder).map_err(|e| format!("cannot remove {}: {e}", folder.display()))?;
                self.backup = None;
            }
            return Ok(());
        };
        let undone = uninterrupted(|| {
            relay.definition().job.order(Order::Stop, &mut self.manager)?;
            if before.has_data() {
                let _stopped = update::hold_stopped(relay)?;
                before.restore_data(&data)?;
            }
            if copies {
                self.put_back(&package, set_aside)?;
            }
            before.remove()?;
            match &earlier {
                Some((earlier, _)) => relay.definition().replace_with(&earlier.definition(), &mut self.manager),
                None if relay.definition().is_in_place() => relay.definition().withdraw(&mut self.manager),
                None => Ok(()),
            }
        });
        let failure = undone.err().map_or(failure.clone(), |e| format!("{failure}; the earlier state is not back: {e}"));
        Err(format!("the relay was not installed: {failure}. Log: {}", relay.log().display()))
    }

    fn keep_version(&self, before: &KeptVersion, build: &Build, earlier: &Config, revision: &Value, data: &Data) -> Result<(), String> {
        let folder = earlier.binary.parent().ok_or("cannot find the relay's program")?;
        if !build.returns_data && is_same_program(&earlier.binary, &build.package.join(BIN)) {
            return Ok(());
        }
        let data_schema = last_start(data.state)?.data_schema;
        before.save_program(folder, revision, data_schema, build.source == PREVIOUS)?;
        if build.returns_data || data_schema != build.data_schema {
            before.save_data(data)?;
            if build.source == PREVIOUS {
                KeptVersion::previous(data.shared).restore_data(data)?;
            }
        }
        Ok(())
    }

    fn complete(&mut self, build: &Build, earlier: &Config, relay: &Config) -> Result<(), String> {
        prove(relay, build, self.wait)?;
        say(format!("Agent Relay {} runs on port {} and answers with its token.", describe(&build.revision), relay.port));
        let mut problems = Vec::new();
        for step in [
            self.complete_package(build, relay),
            self.install_artifacts(build, relay),
            self.write_command(earlier, relay),
            self.retire_leftovers(earlier),
            KeptVersion::of(&shared(relay), STARTING).become_previous(),
        ] {
            problems.extend(step.err());
        }
        if let Some(version) = kept(relay)? {
            let knows_the_command = crate::revision::commit() == Some(build.commit());
            let program = if knows_the_command { "agent-relay".into() } else { KeptVersion::previous(&shared(relay)).package().join(BIN).display().to_string() };
            say(format!("Kept: {}. To go back to it, run: {program} rollback", describe(&version.revision)));
        }
        if let Some(backup) = &self.backup {
            say(format!("Replaced files were moved to {}", backup.display()));
        }
        say(format!("State: {}\nAgents: {}\nLog: {}", relay.state.display(), relay.agents.display(), relay.log().display()));
        if problems.is_empty() {
            Ok(())
        } else {
            Err(format!("the relay runs, but {}", problems.join("; and ")))
        }
    }

    fn complete_package(&mut self, build: &Build, relay: &Config) -> Result<(), String> {
        let package = self.package();
        let same = |name: &str| fs::read(build.package.join(name)).ok() == fs::read(package.join(name)).ok();
        if !exists(&package.join(ARTIFACTD)) {
            copy(&build.package.join(ARTIFACTD), &package.join(ARTIFACTD), 0o755)?;
            files::sync_checksums(&package, ARTIFACTD, &package_hashes(&build.package)?[ARTIFACTD])?;
        }
        for (name, _) in PACKAGE_FILES.iter().filter(|(_, mode)| *mode == "100644") {
            if same(BIN) && same(ARTIFACTD) && !same(name) {
                copy(&build.package.join(name), &package.join(name), 0o644)?;
            }
        }
        for name in [RETIRED_INSTALLER, ".default-install"] {
            if exists(&package.join(name)) {
                self.keep(relay, &package.join(name))?;
            }
        }
        Ok(())
    }

    fn wanted_artifacts(&self, relay: &Config) -> Result<Artifacts, String> {
        let (port, content_port) = match services::installed_artifacts(&self.home, self.kind)? {
            Some(installed) => (installed.port, installed.content_port),
            None => {
                let port = artifacts_port("AGENT_ARTIFACTS_PORT", crate::development_build::port(43126))?;
                (port, artifacts_port("AGENT_ARTIFACTS_CONTENT_PORT", port.saturating_add(1))?)
            }
        };
        Artifacts::new(&self.home, relay, &self.package().join(ARTIFACTD), port, content_port)
    }

    fn artifacts_run(&self, wanted: &Artifacts, build: &Build) -> Result<bool, String> {
        Ok(wanted.definition().is_in_place()
            && crate::releases::artifact_service::wait_health(wanted.port, build.artifacts(), Duration::from_secs(1)).is_ok())
    }

    fn install_artifacts(&mut self, build: &Build, relay: &Config) -> Result<(), String> {
        let wanted = self.wanted_artifacts(relay)?;
        if !exists(&build.package.join(ARTIFACTD)) || self.artifacts_run(&wanted, build)? {
            return Ok(());
        }
        let earlier = services::installed_artifacts(&self.home, self.kind)?;
        let python = Service::PythonArtifacts.job(&self.home, self.kind);
        let replaces_python = exists(&python.path);
        let manager = &mut self.manager;
        let started = uninterrupted(|| {
            if replaces_python {
                python.order(Order::Stop, manager)?;
            }
            if let Some(port) = [wanted.port, wanted.content_port].into_iter().find(|port| earlier.is_none() && answers(*port)) {
                return Err(format!("another program uses port {port}"));
            }
            match &earlier {
                Some(earlier) => earlier.definition().replace_with(&wanted.definition(), manager)?,
                None => wanted.definition().place(manager)?,
            }
            crate::releases::artifact_service::wait_health(wanted.port, build.artifacts(), Duration::from_secs(10))
        });
        if let Err(failure) = started {
            if wanted.definition().is_in_place() {
                wanted.definition().withdraw(manager)?;
            }
            if let Some(earlier) = earlier {
                earlier.definition().place(manager)?;
            }
            if replaces_python {
                python.order(Order::Start, manager)?;
            }
            return Err(format!("the artifact service was not installed: {failure}"));
        }
        say(format!("The artifact service runs on port {}.", wanted.port));
        if replaces_python { self.retire(relay, &python) } else { Ok(()) }
    }

    fn command_is_ours(&self, earlier: &Config) -> bool {
        let command = self.home.join(COMMAND);
        if let Ok(target) = fs::read_link(&command) {
            return target == earlier.binary || target == self.package().join(BIN);
        }
        !exists(&command) || is_installed_command(&command) || crate::setup::python_wrapper(&command)
    }

    fn write_command(&mut self, earlier: &Config, relay: &Config) -> Result<(), String> {
        let command = self.home.join(COMMAND);
        if !self.command_is_ours(earlier) {
            say(format!("Left {}: it belongs to something else. The relay's program is {}", command.display(), relay.binary.display()));
            return Ok(());
        }
        let folder = command.parent().ok_or("cannot find the command's folder")?;
        fs::create_dir_all(folder).map_err(|e| format!("cannot create {}: {e}", folder.display()))?;
        put(&command, 0o755, |path| fs::write(path, command_text(relay)))?;
        say(format!("Command: {}", command.display()));
        crate::setup::warn_about_path(folder);
        Ok(())
    }

    fn ran_python(&self, relay: &Config) -> bool {
        relay.is_switched() || exists(&services::switch_record(&self.home))
    }

    fn leftovers(&self, earlier: &Config) -> Vec<Job> {
        let taken_over = self.ran_python(earlier);
        let mut jobs: Vec<Job> = Vec::new();
        for service in [Service::PythonRelay, Service::PythonTimer, Service::PythonCheck] {
            let job = service.job(&self.home, self.kind);
            let timer = || fs::read_to_string(&job.path).is_ok_and(|text| text.contains(EARLIER_TIMER));
            if exists(&job.path) && !jobs.iter().any(|known| known.path == job.path) && (taken_over || timer()) {
                jobs.push(job);
            }
        }
        jobs
    }

    fn retire(&mut self, relay: &Config, job: &Job) -> Result<(), String> {
        job.order(Order::Retire, &mut self.manager)?;
        self.keep(relay, &job.path)?;
        job.forget(&mut self.manager)
    }

    fn retire_leftovers(&mut self, relay: &Config) -> Result<(), String> {
        for job in self.leftovers(relay) {
            self.retire(relay, &job)?;
        }
        let record = services::switch_record(&self.home);
        if exists(&record) {
            self.keep(relay, &record)?;
        }
        Ok(())
    }

    fn uninstall(&mut self) -> Result<(), String> {
        let relay = self.installed()?;
        let artifacts = services::installed_artifacts(&self.home, self.kind)?;
        let python = Service::PythonRelay.job(&self.home, self.kind).path;
        let Some(relay) = relay else {
            return Err(match exists(&python) {
                true => format!("this machine runs the Python relay ({}), which this command does not remove; nothing was changed", python.display()),
                false => "no relay service is installed; nothing was changed".into(),
            });
        };
        let running = ask(&relay)?;
        let shared = shared(&relay);
        let previous = KeptVersion::previous(&shared);
        let own_work = previous.own_work()?;
        let version = if own_work.is_none() { " and the version kept for a rollback" } else { "" };
        say(format!("This stops and removes the relay on port {}, the artifact service, the command, the program{version}.", relay.port));
        say("Running tasks finish first. Tasks, teams, token and agents are kept.");
        if let Some(version) = &own_work {
            say(format!("{} stays too, with the data that the last rollback set aside.", describe(&version.revision)));
        }
        confirm()?;
        wait_for_work(&relay, running)?;
        let command = self.home.join(COMMAND);
        let ours = exists(&command) && self.command_is_ours(&relay);
        uninterrupted(|| {
            relay.definition().job.order(Order::Stop, &mut self.manager)?;
            if let Some(artifacts) = artifacts {
                artifacts.definition().withdraw(&mut self.manager)?;
            }
            let python = Service::PythonArtifacts.job(&self.home, self.kind);
            if self.ran_python(&relay) && exists(&python.path) {
                self.retire(&relay, &python)?;
            }
            self.retire_leftovers(&relay)?;
            if ours {
                fs::remove_file(&command).map_err(|e| format!("cannot remove {}: {e}", command.display()))?;
            }
            for name in [RETURNING, STARTING, "candidate"] {
                KeptVersion::of(&shared, name).remove()?;
            }
            if own_work.is_none() {
                previous.remove()?;
            }
            forget_programs(&shared);
            self.put_back(&self.package(), false)?;
            relay.definition().withdraw(&mut self.manager)
        })
        .map_err(|e| format!("{e}. Not everything is removed: run this command again"))?;
        say("Agent Relay was removed.");
        if let Some(backup) = &self.backup {
            say(format!("Earlier service files: {}", backup.display()));
        }
        if real_file(&relay.binary) != self.package().join(BIN) {
            say(format!("Left the program this relay ran: {}", relay.binary.display()));
        }
        say(format!("Kept: state {}\n      token {}\n      agents {}", relay.state.display(), relay.token_file.display(), relay.agents.display()));
        if own_work.is_some() {
            say(format!("      set aside by the last rollback {}", previous.folder().display()));
        }
        Ok(())
    }
}

fn only_one(home: &Path) -> Result<FileLock, String> {
    let folder = home.join(".local/state");
    let path = folder.join("agent-relay-install.lock");
    let file = fs::create_dir_all(&folder)
        .and_then(|()| fs::File::options().create(true).append(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&path))
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    FileLock::try_new(file).map_err(|_| "another install or uninstall of Agent Relay runs now; wait until it ends. Nothing was changed.".into())
}

fn is_same_program(one: &Path, other: &Path) -> bool {
    fs::read(one).ok() == fs::read(other).ok()
}

fn answers(port: u16) -> bool {
    TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(1)).is_ok()
}

fn artifacts_port(name: &str, default: u16) -> Result<u16, String> {
    let Some(text) = crate::client::env_first(&[name]) else { return Ok(default) };
    text.parse().ok().filter(|port| *port > 0).ok_or_else(|| format!("{name}={text} is not a port"))
}

fn with_agent_programs(search: &str, mine: &str) -> String {
    AGENT_PROGRAMS.iter().fold(search.to_owned(), |search, program| match (find(&search, program), find(mine, program)) {
        (None, Some(folder)) => format!("{search}:{folder}"),
        _ => search,
    })
}

fn find(search: &str, program: &str) -> Option<String> {
    search.split(':').filter(|folder| folder.starts_with('/')).find_map(|folder| {
        let file = fs::metadata(Path::new(folder).join(program)).ok()?;
        (file.is_file() && file.permissions().mode() & 0o111 != 0).then(|| folder.to_owned())
    })
}

fn wait_for_answer(relay: &Config, wait: Duration) -> Result<Value, String> {
    let deadline = Instant::now() + wait;
    loop {
        if let Some(revision) = ask(relay)? {
            return Ok(revision);
        }
        if Instant::now() >= deadline {
            return Err(format!("it did not answer on port {} within {} seconds", relay.port, wait.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn prove(relay: &Config, build: &Build, wait: Duration) -> Result<(), String> {
    if wait_for_answer(relay, wait)? != build.revision {
        return Err(format!("another build answers on port {}", relay.port));
    }
    Ok(())
}

fn wait_for_work(relay: &Config, running: Option<Value>) -> Result<(), String> {
    match running {
        Some(_) => wait_until_idle(relay),
        None => update::hold_stopped(relay).map(|_| ()),
    }
}

fn wait_until_idle(relay: &Config) -> Result<(), String> {
    let mut endpoint = Endpoint::of(relay)?;
    let mut told = false;
    loop {
        match endpoint.send("GET", update::IDLE, None, ANSWER_LIMIT) {
            Ok(answer) if answer["idle"] == true => return Ok(()),
            Ok(answer) if !told => {
                let count = |key: &str| answer[key].as_u64().unwrap_or(0);
                say(format!(
                    "Waiting for {} running and {} queued tasks and {} workflows to finish. Ctrl-C stops waiting and changes nothing.",
                    count("active"), count("queued"), count("workflows")
                ));
                told = true;
            }
            Ok(_) => {}
            Err(e) if e.code.as_deref() == Some("not_found") => {
                return Err("the running relay is too old to say whether a task runs; stop it when none does, then run this again. Nothing was changed.".into())
            }
            Err(e) => return Err(format!("the running relay stopped answering: {}; nothing was changed", e.message)),
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn command_text(relay: &Config) -> String {
    let quote = |path: &Path| crate::releases::download::quote(&path.to_string_lossy());
    let port = relay.port;
    format!(
        "#!/bin/sh\n# {MARKER}\nexec env AGENT_RELAY_PORT={port} AGENT_RELAY_TOKEN_FILE={} AGENT_RELAY_AGENTS_FILE={} AGENT_RELAY_STATE_DIR={} XDG_STATE_HOME={} {} \"$@\"\n",
        quote(&relay.token_file), quote(&relay.agents), quote(&relay.state), quote(&relay.xdg), quote(&relay.binary)
    )
}

pub(crate) fn is_installed_command(command: &Path) -> bool {
    let text = fs::read_to_string(command).unwrap_or_default();
    let second = text.lines().nth(1).unwrap_or_default();
    second.strip_prefix("# ") == Some(MARKER) || EARLIER_COMMANDS.contains(&second)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_programs_of_the_installing_shell_join_the_service_path_once() {
        let root = crate::testing::temp_dir().join(format!("relay-install-{}", uuid::Uuid::new_v4()));
        let folder = |name: &str, programs: &[&str]| {
            let folder = root.join(name);
            fs::create_dir_all(&folder).unwrap();
            for program in programs {
                fs::write(folder.join(program), "").unwrap();
                fs::set_permissions(folder.join(program), fs::Permissions::from_mode(0o755)).unwrap();
            }
            folder.to_str().unwrap().to_owned()
        };
        let (standard, shell) = (folder("standard", &["codex"]), folder("shell", &["claude", "codex", "pi"]));
        fs::write(root.join("standard/claude"), "not executable").unwrap();
        let joined = with_agent_programs(&standard, &format!("relative:{shell}"));
        assert_eq!(joined, format!("{standard}:{shell}"));
        assert_eq!(with_agent_programs(&joined, &shell), joined);
        assert_eq!(with_agent_programs(&standard, "/nowhere"), standard);
        fs::remove_dir_all(root).unwrap();
    }
}
