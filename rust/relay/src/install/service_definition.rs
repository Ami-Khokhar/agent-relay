use crate::install::service_manager::{real_file, real_folder, Definition, Job};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub(crate) const LAUNCHD: &str = "launchd";
pub(crate) const SYSTEMD: &str = "systemd";
pub(crate) const MARKER: &str = "installed by agent-relay install";
const LIMIT: u64 = 64 * 1024;
pub(crate) const RELAY_LOG: &str = "relay.log";

pub(crate) fn host_kind() -> Result<&'static str, String> {
    if cfg!(target_os = "linux") {
        Ok(SYSTEMD)
    } else if cfg!(target_os = "macos") {
        Ok(LAUNCHD)
    } else {
        Err("unsupported platform".into())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Service {
    Relay,
    SwitchedRelay,
    Artifacts,
    PythonRelay,
    PythonArtifacts,
    PythonTimer,
    PythonCheck,
}

impl Service {
    fn label(self, kind: &str) -> &'static str {
        match (self, kind == LAUNCHD) {
            (Self::Relay, true) => "com.agent-relay.native",
            (Self::Relay, false) => "agent-relay-native.service",
            (Self::SwitchedRelay, true) => "com.agent-relay.native.switched",
            (Self::SwitchedRelay, false) => "agent-relay-native-switched.service",
            (Self::Artifacts, true) => "com.agent-relay.native.artifacts",
            (Self::Artifacts, false) => "agent-relay-native-artifacts.service",
            (Self::PythonRelay, true) => "com.agent-relay",
            (Self::PythonRelay, false) => "agent-relay.service",
            (Self::PythonArtifacts, true) => "com.agent-relay.artifacts",
            (Self::PythonArtifacts, false) => "agent-relay-artifacts.service",
            (Self::PythonTimer | Self::PythonCheck, true) => "com.agent-relay.update",
            (Self::PythonTimer, false) => "agent-relay-update.timer",
            (Self::PythonCheck, false) => "agent-relay-update.service",
        }
    }
    pub(crate) fn job(self, home: &Path, kind: &str) -> Job {
        let label = self.label(kind);
        let path = if kind == LAUNCHD {
            home.join("Library/LaunchAgents").join(format!("{label}.plist"))
        } else {
            home.join(".config/systemd/user").join(label)
        };
        Job { kind: kind.into(), label: label.into(), path }
    }
}

pub(crate) fn switch_record(home: &Path) -> PathBuf {
    home.join(".local/state/agent-relay-switch/record.json")
}

fn defined(home: &Path, services: &[Service]) -> Option<Job> {
    let kind = host_kind().ok()?;
    services.iter().map(|service| service.job(home, kind)).find(|job| exists(&job.path))
}

pub(crate) fn defined_relay(home: &Path) -> Option<Job> {
    defined(home, &[Service::Relay, Service::SwitchedRelay, Service::PythonRelay])
}

pub(crate) fn python_relay(home: &Path) -> Option<Job> {
    defined(home, &[Service::PythonRelay])
}

pub(crate) fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

const RELAY_VARIABLES: [(&str, &str); 7] = [
    ("AGENT_RELAY_HOST", "127.0.0.1"),
    ("AGENT_RELAY_PORT", "{port}"),
    ("AGENT_RELAY_STATE_DIR", "{state}"),
    ("XDG_STATE_HOME", "{xdg}"),
    ("AGENT_RELAY_AGENTS_FILE", "{agents}"),
    ("AGENT_RELAY_TOKEN_FILE", "{token}"),
    ("PATH", "{search}"),
];
const ARTIFACTS_VARIABLES: [(&str, &str); 4] = [
    ("AGENT_ARTIFACTS_HOST", "127.0.0.1"),
    ("AGENT_ARTIFACTS_PORT", "{port}"),
    ("AGENT_ARTIFACTS_CONTENT_PORT", "{content}"),
    ("PATH", "{search}"),
];
const RELAY_TOKENS: [&str; 3] = ["AGENT_RELAY_TOKEN", "A2A_RELAY_TOKEN", "A2A_RELAY_TOKEN_FILE"];
const RELAY_UNSET: &str = "AGENT_RELAY_TOKEN A2A_RELAY_TOKEN A2A_RELAY_TOKEN_FILE AGENT_RELAY_WORKER_TOKEN AGENT_RELAY_TEAM_TOKEN AGENT_RELAY_PARENT_TASK_ID";
const ARTIFACTS_REMOTE: &str = "AGENT_ARTIFACTS_ALLOW_REMOTE";

fn systemd_template(description: &str, variables: &[(&str, &str)], unset: &str) -> String {
    let environment: String = variables
        .iter()
        .map(|(name, value)| format!("Environment=\"{name}={value}\"\n"))
        .collect();
    format!(
        r#"# {MARKER}
[Unit]
Description={description}
[Service]
ExecStart="{{program}}" serve
WorkingDirectory={{home}}
{environment}UnsetEnvironment={unset}
StandardOutput=append:{{log}}
StandardError=append:{{log}}
Restart=on-failure
[Install]
WantedBy=default.target
"#
    )
}

fn launchd_template(label: &str, variables: &[(&str, &str)], blank: &[&str]) -> String {
    let environment: String = variables
        .iter()
        .copied()
        .chain(blank.iter().map(|name| (*name, "")))
        .map(|(name, value)| format!("<key>{name}</key><string>{value}</string>\n"))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- {MARKER} -->
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{label}</string>
<key>ProgramArguments</key><array><string>{{program}}</string><string>serve</string></array>
<key>WorkingDirectory</key><string>{{home}}</string>
<key>EnvironmentVariables</key><dict>
{environment}</dict>
<key>StandardOutPath</key><string>{{log}}</string>
<key>StandardErrorPath</key><string>{{log}}</string>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict></plist>
"#
    )
}

fn relay_template(kind: &str) -> String {
    if kind == SYSTEMD {
        systemd_template("Agent Relay", &RELAY_VARIABLES, RELAY_UNSET)
    } else {
        launchd_template(Service::Relay.label(kind), &RELAY_VARIABLES, &RELAY_TOKENS)
    }
}

fn artifacts_template(kind: &str) -> String {
    if kind == SYSTEMD {
        systemd_template("Agent Relay artifacts", &ARTIFACTS_VARIABLES, ARTIFACTS_REMOTE)
    } else {
        launchd_template(Service::Artifacts.label(kind), &ARTIFACTS_VARIABLES, &[ARTIFACTS_REMOTE])
    }
}

const EARLIER_RELAY_UNIT: &str = r#"# installed by agent-relay native service installer v1
[Unit]
Description=Agent Relay native service
[Service]
ExecStart="{program}" serve
Environment="AGENT_RELAY_HOST=127.0.0.1"
Environment="AGENT_RELAY_PORT={port}"
Environment="AGENT_RELAY_STATE_DIR={state}"
Environment="XDG_STATE_HOME={xdg}"
Environment="AGENT_RELAY_AGENTS_FILE={agents}"
Environment="AGENT_RELAY_TOKEN_FILE={token}"
UnsetEnvironment=AGENT_RELAY_TOKEN A2A_RELAY_TOKEN A2A_RELAY_TOKEN_FILE AGENT_RELAY_WORKER_TOKEN AGENT_RELAY_TEAM_TOKEN AGENT_RELAY_PARENT_TASK_ID
Restart=on-failure
[Install]
WantedBy=default.target
"#;
const EARLIER_RELAY_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!--
# installed by agent-relay native service installer v1
-->
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>com.agent-relay.native</string>
<key>ProgramArguments</key><array><string>{program}</string><string>serve</string></array>
<key>EnvironmentVariables</key><dict>
<key>AGENT_RELAY_HOST</key><string>127.0.0.1</string>
<key>AGENT_RELAY_PORT</key><string>{port}</string>
<key>AGENT_RELAY_STATE_DIR</key><string>{state}</string>
<key>XDG_STATE_HOME</key><string>{xdg}</string>
<key>AGENT_RELAY_AGENTS_FILE</key><string>{agents}</string>
<key>AGENT_RELAY_TOKEN_FILE</key><string>{token}</string>
<key>AGENT_RELAY_TOKEN</key><string></string><key>A2A_RELAY_TOKEN</key><string></string>
<key>A2A_RELAY_TOKEN_FILE</key><string></string>
</dict><key>RunAtLoad</key><true/><key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict></plist>
"#;
const SWITCHED_UNIT: &str = r#"# switched from the Python service by the agent-relay native installer v1
[Unit]
Description=Agent Relay native service (switched)
[Service]
WorkingDirectory={checkout}
ExecStart="{program}" serve
Environment="AGENT_RELAY_HOST=127.0.0.1"
Environment="AGENT_RELAY_PORT={port}"
Environment="AGENT_RELAY_STATE_DIR={state}"
Environment="XDG_STATE_HOME={xdg}"
Environment="AGENT_RELAY_AGENTS_FILE={agents}"
Environment="AGENT_RELAY_TOKEN_FILE={token}"
Environment="PATH={search}"
UnsetEnvironment=AGENT_RELAY_TOKEN A2A_RELAY_TOKEN A2A_RELAY_TOKEN_FILE AGENT_RELAY_WORKER_TOKEN AGENT_RELAY_TEAM_TOKEN AGENT_RELAY_PARENT_TASK_ID
Restart=on-failure
[Install]
WantedBy=default.target
"#;
const SWITCHED_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- switched from the Python service by the agent-relay native installer v1 -->
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>EnvironmentVariables</key>
	<dict>
		<key>AGENT_RELAY_AGENTS_FILE</key>
		<string>{agents}</string>
		<key>AGENT_RELAY_HOST</key>
		<string>127.0.0.1</string>
		<key>AGENT_RELAY_PORT</key>
		<string>{port}</string>
		<key>AGENT_RELAY_STATE_DIR</key>
		<string>{state}</string>
		<key>AGENT_RELAY_TOKEN_FILE</key>
		<string>{token}</string>
		<key>PATH</key>
		<string>{search}</string>
		<key>XDG_STATE_HOME</key>
		<string>{xdg}</string>
	</dict>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>Label</key>
	<string>com.agent-relay.native.switched</string>
	<key>ProgramArguments</key>
	<array>
		<string>{program}</string>
		<string>serve</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>WorkingDirectory</key>
	<string>{checkout}</string>
</dict>
</plist>
"#;
const EARLIER_ARTIFACTS_UNIT: &str = r#"# installed by agent-relay native service installer v1
[Unit]
Description=Agent Relay native artifact service
[Service]
ExecStart="{program}" serve
Environment="AGENT_ARTIFACTS_HOST=127.0.0.1"
Environment="AGENT_ARTIFACTS_PORT={port}"
Environment="AGENT_ARTIFACTS_CONTENT_PORT={content}"
UnsetEnvironment=AGENT_ARTIFACTS_ALLOW_REMOTE
Restart=on-failure
[Install]
WantedBy=default.target
"#;
const EARLIER_ARTIFACTS_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!--
# installed by agent-relay native service installer v1
-->
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>com.agent-relay.native.artifacts</string>
<key>ProgramArguments</key><array><string>{program}</string><string>serve</string></array>
<key>EnvironmentVariables</key><dict>
<key>AGENT_ARTIFACTS_HOST</key><string>127.0.0.1</string>
<key>AGENT_ARTIFACTS_PORT</key><string>{port}</string>
<key>AGENT_ARTIFACTS_CONTENT_PORT</key><string>{content}</string>
<key>AGENT_ARTIFACTS_ALLOW_REMOTE</key><string></string>
</dict><key>RunAtLoad</key><true/><key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict></plist>
"#;

type Values = BTreeMap<String, String>;

fn slot(line: &str) -> Option<(&str, &str, &str)> {
    let (before, rest) = line.split_once('{')?;
    let (name, after) = rest.split_once('}')?;
    Some((before, name, after))
}

fn fill(template: &str, kind: &str, values: &Values) -> String {
    template
        .lines()
        .map(|line| match slot(line) {
            Some((before, name, after)) => {
                format!("{before}{}{after}\n", escape(kind, name, &values[name]))
            }
            None => format!("{line}\n"),
        })
        .collect()
}

fn read(template: &str, kind: &str, text: &str) -> Option<Values> {
    let mut values = Values::new();
    let mut lines = text.lines();
    for line in template.lines() {
        let found = lines.next()?;
        let Some((before, name, after)) = slot(line) else {
            if line != found {
                return None;
            }
            continue;
        };
        let value = unescape(kind, name, found.strip_prefix(before)?.strip_suffix(after)?)?;
        if value.chars().any(char::is_control) {
            return None;
        }
        if values.insert(name.into(), value.clone()).is_some_and(|earlier| earlier != value) {
            return None;
        }
    }
    lines.next().is_none().then_some(values)
}

fn read_exact(templates: [&str; 2], kind: &str, text: &str) -> Option<Values> {
    templates
        .iter()
        .find_map(|template| read(template, kind, text).filter(|values| fill(template, kind, values) == text))
}

fn is_unquoted(name: &str) -> bool {
    ["home", "log", "checkout"].contains(&name)
}

fn escape(kind: &str, name: &str, value: &str) -> String {
    if kind == LAUNCHD {
        return value
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;");
    }
    let value = value.replace('%', "%%");
    if is_unquoted(name) {
        return value;
    }
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn unescape(kind: &str, name: &str, value: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = value;
    while let Some(at) = rest.find(['&', '%', '\\']) {
        let (plain, special) = rest.split_at(at);
        out.push_str(plain);
        let pairs: &[(&str, &str)] = if kind == LAUNCHD {
            &[("&amp;", "&"), ("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&apos;", "'"), ("%", "%"), ("\\", "\\")]
        } else if is_unquoted(name) {
            &[("%%", "%"), ("\\", "\\"), ("&", "&")]
        } else {
            &[("%%", "%"), ("\\\\", "\\"), ("\\\"", "\""), ("&", "&")]
        };
        let (escaped, plain) = pairs.iter().find(|(escaped, _)| special.starts_with(escaped))?;
        out.push_str(plain);
        rest = &special[escaped.len()..];
    }
    out.push_str(rest);
    Some(out)
}

fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn foreign(path: &Path) -> String {
    format!(
        "{} differs from what Agent Relay writes, so it was left alone. Put its earlier text back, or stop that service and delete the file, then run this again",
        path.display()
    )
}

fn undo_switch(path: &Path, problem: &str) -> String {
    format!(
        "{}: {problem}; it was left alone. Undo the switch from Python first: run ./install-native-service.sh switch-back in the folder where it was started, with the checkout at 3947264c",
        path.display()
    )
}

fn definition_file(path: &Path) -> Result<Option<String>, String> {
    if !exists(path) {
        return Ok(None);
    }
    let mut raw = String::new();
    owned_file(path, true, false)?
        .take(LIMIT + 1)
        .read_to_string(&mut raw)
        .map_err(|_| "cannot read service definition")?;
    if raw.len() as u64 > LIMIT {
        return Err("service definition is oversized".into());
    }
    Ok(Some(raw))
}

fn owned_file(path: &Path, private: bool, executable: bool) -> Result<File, String> {
    if !path.is_absolute() {
        return Err("service path must be absolute".into());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| format!("cannot open service file {}: {e}", path.display()))?;
    let m = file.metadata().map_err(|_| "cannot inspect service file")?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & if private { 0o077 } else { 0o022 } != 0
        || (executable && m.mode() & 0o111 == 0)
        || (private && (m.len() == 0 || m.len() > LIMIT))
    {
        return Err(format!("unsafe service file {}", path.display()));
    }
    Ok(file)
}

fn path_line(path: &Path) -> Result<String, String> {
    path.to_str()
        .filter(|text| path.is_absolute() && !text.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(|| format!("{} cannot be named in a service definition", path.display()))
}

#[derive(Clone)]
pub(crate) struct Config {
    pub kind: String,
    pub label: String,
    pub path: PathBuf,
    pub digest: String,
    pub text: String,
    pub port: u16,
    pub binary: PathBuf,
    pub state: PathBuf,
    pub xdg: PathBuf,
    pub token_file: PathBuf,
    pub agents: PathBuf,
    pub search: Option<String>,
}

impl Config {
    pub(crate) fn receipt(&self) -> Value {
        json!({"kind":self.kind,"label":self.label,"path":self.path.to_str().unwrap_or(""),"digest":self.digest,"port":self.port})
    }
    pub(crate) fn definition(&self) -> Definition {
        let job = Job { kind: self.kind.clone(), label: self.label.clone(), path: self.path.clone() };
        Definition { job, text: self.text.clone() }
    }
    pub(crate) fn log(&self) -> PathBuf {
        self.state.join(RELAY_LOG)
    }
    pub(crate) fn runs_behind_a_link(&self) -> bool {
        real_folder(&self.state) != self.state || real_folder(&self.xdg) != self.xdg || real_file(&self.binary) != self.binary
    }
    pub(crate) fn is_switched(&self) -> bool {
        self.label == Service::SwitchedRelay.label(&self.kind)
    }
    pub(crate) fn new(home: &Path, kind: &str, port: u16, binary: PathBuf, state: PathBuf, xdg: PathBuf, token_file: PathBuf, agents: PathBuf, search: &str) -> Result<Self, String> {
        let job = Service::Relay.job(home, kind);
        let mut values = Values::from([("port".into(), port.to_string()), ("search".into(), search.into())]);
        for (name, path) in [
            ("program", binary.as_path()),
            ("state", &state),
            ("xdg", &xdg),
            ("agents", &agents),
            ("token", &token_file),
            ("home", home),
            ("log", &state.join(RELAY_LOG)),
        ] {
            values.insert(name.into(), path_line(path)?);
        }
        let text = fill(&relay_template(kind), kind, &values);
        Self::read(home, job, text)
    }
    fn read(home: &Path, job: Job, text: String) -> Result<Self, String> {
        let launchd = job.kind == LAUNCHD;
        let switched = job.label == Service::SwitchedRelay.label(&job.kind);
        let found = if switched {
            read(if launchd { SWITCHED_PLIST } else { SWITCHED_UNIT }, &job.kind, &text)
        } else {
            let earlier = if launchd { EARLIER_RELAY_PLIST } else { EARLIER_RELAY_UNIT };
            read_exact([&relay_template(&job.kind), earlier], &job.kind, &text)
        };
        let mut values = found.ok_or_else(|| foreign(&job.path))?;
        let port = values.remove("port").unwrap_or_default();
        let mut path = |name: &str| PathBuf::from(values.remove(name).unwrap_or_default());
        let config = Self {
            port: port.parse().ok().filter(|n: &u16| n.to_string() == port && *n > 0).ok_or("invalid native service port")?,
            binary: path("program"),
            state: path("state"),
            xdg: path("xdg"),
            token_file: path("token"),
            agents: path("agents"),
            search: values.remove("search"),
            digest: digest(&text),
            kind: job.kind,
            label: job.label,
            path: job.path,
            text,
        };
        config.check_state(home)?;
        Ok(config)
    }
    fn check_state(&self, home: &Path) -> Result<(), String> {
        if !state_folders(home).contains(&(real_folder(&self.state), real_folder(&self.xdg))) {
            return Err("native service state differs from installer".into());
        }
        Ok(())
    }
    pub(crate) fn check(&self, home: &Path) -> Result<(), String> {
        self.check_state(home)?;
        if self.kind == SYSTEMD && self.binary.to_string_lossy().contains('$') {
            return Err("systemd would expand the $ in the program's path; use another folder".into());
        }
        owned_file(&self.binary, false, true)?;
        owned_file(&self.agents, false, false)?;
        owned_file(&self.token_file, true, false)?;
        if fs::canonicalize(&self.binary).ok().as_ref() != Some(&self.binary) {
            return Err("the service program must be named by its real path".into());
        }
        Ok(())
    }
}

pub(crate) fn state_folders(home: &Path) -> [(PathBuf, PathBuf); 3] {
    let base = real_folder(&home.join(".local/state"));
    let beside = |name: &str| real_folder(&base.join(name));
    let separate = beside("agent-relay-native-service");
    [
        (beside("agent-relay"), base.clone()),
        (beside("agent-relay-native"), base.clone()),
        (separate.clone(), real_folder(&separate.join("xdg"))),
    ]
}

pub(crate) fn folders_in_use(home: &Path) -> (PathBuf, PathBuf) {
    let last_start = |folder: &Path| fs::metadata(folder.join(crate::stores::DATA_SCHEMA)).and_then(|m| m.modified()).ok();
    let folders = state_folders(home);
    let in_use = folders.iter().filter(|(state, _)| last_start(state).is_some()).max_by_key(|(state, _)| last_start(state));
    in_use.unwrap_or(&folders[0]).clone()
}

fn recorded_switch(home: &Path) -> Result<Option<String>, String> {
    let path = switch_record(home);
    if !exists(&path) {
        return Ok(None);
    }
    let folder = path.parent().ok_or("missing switch record directory")?;
    let m = fs::symlink_metadata(folder).map_err(|_| "missing switch record directory")?;
    if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
        return Err("unsafe switch record directory".into());
    }
    let record: Value = serde_json::from_reader(owned_file(&path, true, false)?.take(LIMIT))
        .map_err(|_| "invalid switch record")?;
    if record["done"] != true {
        return Err("incomplete switch record".into());
    }
    record["native"]["sha256"].as_str().map(|digest| Some(digest.to_owned())).ok_or_else(|| "invalid switch record".into())
}

pub(crate) fn relay_from(home: &Path, job: Job, text: &str) -> Result<Config, String> {
    Config::read(home, job, text.to_owned())
}

pub(crate) fn installed_relay(home: &Path, kind: &str) -> Result<Option<Config>, String> {
    if !home.is_absolute() {
        return Err("home must be an absolute owner path".into());
    }
    let (normal, switched) = (Service::Relay.job(home, kind), Service::SwitchedRelay.job(home, kind));
    let record = exists(&switch_record(home));
    match (exists(&normal.path), exists(&switched.path)) {
        (true, true) => Err(format!(
            "two relay services are defined, {} and {}; remove the one that you do not use",
            normal.path.display(),
            switched.path.display()
        )),
        (false, false) if record => Err(undo_switch(&switch_record(home), "the switch was interrupted")),
        (false, false) => Ok(None),
        (true, false) => {
            let text = definition_file(&normal.path)?.ok_or("service definition disappeared")?;
            Config::read(home, normal, text).map(Some)
        }
        (false, true) => {
            let dropins = PathBuf::from(format!("{}.d", switched.path.display()));
            let text = definition_file(&switched.path)?.ok_or("service definition disappeared")?;
            let recorded = recorded_switch(home).map_err(|e| undo_switch(&switch_record(home), &e))?;
            if (kind == SYSTEMD && exists(&dropins)) || recorded.is_some_and(|recorded| recorded != digest(&text)) {
                return Err(undo_switch(&switched.path, "it differs from the record of the switch"));
            }
            Config::read(home, switched, text).map(Some)
        }
    }
}

pub(crate) fn configured_notice_state(home: &Path) -> Result<Option<PathBuf>, String> {
    let Ok(kind) = host_kind() else { return Ok(None) };
    Ok(installed_relay(home, kind)?.map(|relay| relay.xdg.join("agent-relay")))
}

pub(crate) fn inspect_config_with(home: &Path, exe: &Path, kind: &str) -> Result<(Value, Config), String> {
    let config = installed_relay(home, kind)?.ok_or("no native service is installed")?;
    config.check(home)?;
    if fs::canonicalize(exe).ok().as_ref() != Some(&config.binary) {
        return Err("service executable differs from this binary".into());
    }
    Ok((config.receipt(), config))
}

#[derive(Clone)]
pub(crate) struct Artifacts {
    pub job: Job,
    pub text: String,
    pub program: PathBuf,
    pub port: u16,
    pub content_port: u16,
}

impl Artifacts {
    pub(crate) fn receipt(&self) -> Value {
        json!({"kind":self.job.kind,"label":self.job.label,"path":self.job.path.to_str().unwrap_or(""),"digest":digest(&self.text)})
    }
    pub(crate) fn definition(&self) -> Definition {
        Definition { job: self.job.clone(), text: self.text.clone() }
    }
    pub(crate) fn new(home: &Path, relay: &Config, program: &Path, port: u16, content_port: u16) -> Result<Self, String> {
        if relay.kind == SYSTEMD && program.to_string_lossy().contains('$') {
            return Err("systemd would expand the $ in the program's path; use another folder".into());
        }
        let values = Values::from([
            ("program".into(), path_line(program)?),
            ("port".into(), port.to_string()),
            ("content".into(), content_port.to_string()),
            ("search".into(), relay.search.clone().unwrap_or_default()),
            ("home".into(), path_line(home)?),
            ("log".into(), path_line(&relay.state.join("artifacts.log"))?),
        ]);
        let text = fill(&artifacts_template(&relay.kind), &relay.kind, &values);
        Ok(Self { job: Service::Artifacts.job(home, &relay.kind), text, program: program.into(), port, content_port })
    }
}

pub(crate) fn installed_artifacts(home: &Path, kind: &str) -> Result<Option<Artifacts>, String> {
    let job = Service::Artifacts.job(home, kind);
    let Some(text) = definition_file(&job.path)? else { return Ok(None) };
    let earlier = if kind == LAUNCHD { EARLIER_ARTIFACTS_PLIST } else { EARLIER_ARTIFACTS_UNIT };
    let mut values = read_exact([&artifacts_template(kind), earlier], kind, &text)
        .ok_or_else(|| foreign(&job.path))?;
    let mut number = |name: &str| values.remove(name).and_then(|n| n.parse().ok()).ok_or("invalid artifact service port");
    let (port, content_port) = (number("port")?, number("content")?);
    let program = PathBuf::from(values.remove("program").unwrap_or_default());
    Ok(Some(Artifacts { job, text, program, port, content_port }))
}

#[cfg(test)]
pub(crate) fn fixture_definition(home: &Path, binary: &Path, port: u16, token: &Path, agents: &Path) -> Result<Value, String> {
    use std::os::unix::fs::PermissionsExt;
    let (state, xdg) = state_folders(home)[2].clone();
    let config = Config::new(home, host_kind()?, port, binary.into(), state, xdg, token.into(), agents.into(), "/usr/bin:/bin")?;
    fs::create_dir_all(config.path.parent().unwrap())
        .and_then(|_| fs::write(&config.path, &config.text))
        .and_then(|_| fs::set_permissions(&config.path, fs::Permissions::from_mode(0o600)))
        .map_err(|_| "cannot write definition")?;
    inspect_config_with(home, binary, &config.kind).map(|(receipt, _)| receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    struct Home(PathBuf);
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    impl Home {
        fn new() -> Self {
            let name = format!("service & 100% 'quoted\" \\home-{}", uuid::Uuid::new_v4());
            let home = Self(crate::testing::temp_dir().canonicalize().unwrap().join(name));
            home.write("package/agent-relay", "program", 0o755);
            home.write("token", "secret-token", 0o600);
            home.write("agents.json", "{}", 0o600);
            home
        }
        fn write(&self, name: &str, text: &str, mode: u32) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let _ = fs::remove_file(&path);
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            path
        }
        fn values(&self, state: usize) -> Values {
            let (folder, xdg) = state_folders(&self.0)[state].clone();
            [
                ("port", PathBuf::from("43512")),
                ("program", self.0.join("package/agent-relay")),
                ("state", folder),
                ("xdg", xdg),
                ("agents", self.0.join("agents.json")),
                ("token", self.0.join("token")),
                ("search", "/opt/tools:/usr/bin".into()),
                ("checkout", self.0.join("checkout")),
                ("content", "43513".into()),
            ]
            .map(|(name, value)| (name.to_owned(), value.to_str().unwrap().to_owned()))
            .into()
        }
        fn place(&self, service: Service, kind: &str, text: &str) -> PathBuf {
            let path = service.job(&self.0, kind).path;
            self.write(path.strip_prefix(&self.0).unwrap().to_str().unwrap(), text, 0o600)
        }
        fn record(&self, text: &str) {
            let record = json!({"done": true, "native": {"sha256": digest(text)}});
            let path = self.write(".local/state/agent-relay-switch/record.json", &record.to_string(), 0o600);
            fs::set_permissions(path.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
        }
    }

    fn earlier(kind: &str) -> [(Service, &'static str, usize); 2] {
        if kind == LAUNCHD {
            [(Service::Relay, EARLIER_RELAY_PLIST, 2), (Service::SwitchedRelay, SWITCHED_PLIST, 0)]
        } else {
            [(Service::Relay, EARLIER_RELAY_UNIT, 2), (Service::SwitchedRelay, SWITCHED_UNIT, 0)]
        }
    }

    #[test]
    fn definitions_of_earlier_installers_are_read_and_renewed_with_the_same_settings() {
        for kind in [LAUNCHD, SYSTEMD] {
            for (service, template, state) in earlier(kind) {
                let home = Home::new();
                let text = fill(template, kind, &home.values(state));
                home.place(service, kind, &text);
                if service == Service::SwitchedRelay {
                    home.record(&text);
                }
                let relay = installed_relay(&home.0, kind).unwrap().unwrap();
                relay.check(&home.0).unwrap();
                assert_eq!((relay.port, relay.is_switched()), (43512, service == Service::SwitchedRelay));
                let renewed = Config::new(
                    &home.0, kind, relay.port, relay.binary.clone(), relay.state.clone(), relay.xdg.clone(),
                    relay.token_file.clone(), relay.agents.clone(), "/opt/tools:/usr/bin",
                )
                .unwrap();
                assert_eq!(renewed.path, Service::Relay.job(&home.0, kind).path);
                assert_eq!(
                    (&renewed.binary, &renewed.state, &renewed.xdg, &renewed.token_file, &renewed.agents),
                    (&relay.binary, &relay.state, &relay.xdg, &relay.token_file, &relay.agents)
                );
                assert_eq!(renewed.search.as_deref(), Some("/opt/tools:/usr/bin"));
                assert!(!renewed.text.contains("secret-token"));
            }
        }
    }

    #[test]
    fn a_changed_or_unsafe_definition_is_refused() {
        for kind in [LAUNCHD, SYSTEMD] {
            let home = Home::new();
            let text = fill(&relay_template(kind), kind, &{
                let mut values = home.values(2);
                values.insert("home".into(), home.0.to_str().unwrap().into());
                values.insert("log".into(), home.0.join("relay.log").to_str().unwrap().into());
                values
            });
            let program = home.0.join("package/agent-relay");
            let inspected = || inspect_config_with(&home.0, &program, kind);
            let path = home.place(Service::Relay, kind, &text);
            let receipt = inspected().unwrap().0.to_string();
            assert!(!receipt.contains("secret-token") && !receipt.contains("token"));
            assert!(inspect_config_with(&home.0, &home.write("other", "program", 0o755), kind).is_err());
            for changed in [
                format!("{text}ExecStartPre=/bin/false\n"),
                text.replacen("43512", "043512", 1),
                text.replacen("43512", "0", 1),
                text.replacen("agent-relay-native-service", "elsewhere", 1),
                text.replacen("127.0.0.1", "0.0.0.0", 1),
            ] {
                home.place(Service::Relay, kind, &changed);
                assert!(inspected().is_err(), "{changed}");
            }
            home.place(Service::Relay, kind, &text);
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(inspected().is_err());
            fs::remove_file(&path).unwrap();
            symlink(&program, &path).unwrap();
            assert!(inspected().is_err());
            home.place(Service::Relay, kind, &text);
            fs::set_permissions(home.0.join("token"), fs::Permissions::from_mode(0o644)).unwrap();
            assert!(inspected().is_err());
        }
    }

    #[test]
    fn a_switched_definition_must_match_its_record() {
        for kind in [LAUNCHD, SYSTEMD] {
            let home = Home::new();
            let (service, template, state) = earlier(kind)[1];
            let text = fill(template, kind, &home.values(state));
            home.place(service, kind, &text);
            home.record("another definition");
            assert!(installed_relay(&home.0, kind).err().unwrap().contains("switch-back"));
            fs::remove_dir_all(switch_record(&home.0).parent().unwrap()).unwrap();
            assert!(installed_relay(&home.0, kind).unwrap().is_some(), "its text tells enough when the record is lost");
            home.place(service, kind, &text.replacen("127.0.0.1", "0.0.0.0", 1));
            assert!(installed_relay(&home.0, kind).is_err());
            home.place(service, kind, &text);
            home.record(&text);
            assert!(installed_relay(&home.0, kind).unwrap().is_some());
            let normal = home.place(Service::Relay, kind, "foreign");
            assert!(installed_relay(&home.0, kind).is_err());
            fs::remove_file(normal).unwrap();
            fs::remove_file(service.job(&home.0, kind).path).unwrap();
            assert!(installed_relay(&home.0, kind).is_err(), "only the record is left of an interrupted switch");
        }
    }

    #[test]
    fn the_artifact_service_keeps_its_ports_and_refuses_changes() {
        for kind in [LAUNCHD, SYSTEMD] {
            let home = Home::new();
            assert!(installed_artifacts(&home.0, kind).unwrap().is_none());
            let earlier = if kind == LAUNCHD { EARLIER_ARTIFACTS_PLIST } else { EARLIER_ARTIFACTS_UNIT };
            home.place(Service::Artifacts, kind, &fill(earlier, kind, &home.values(2)));
            let found = installed_artifacts(&home.0, kind).unwrap().unwrap();
            assert_eq!((found.port, found.content_port), (43512, 43513));
            let (state, xdg) = state_folders(&home.0)[2].clone();
            let relay = Config::new(
                &home.0, kind, 43124, home.0.join("package/agent-relay"), state, xdg, home.0.join("token"),
                home.0.join("agents.json"), "/opt/tools",
            )
            .unwrap();
            let renewed = Artifacts::new(&home.0, &relay, &found.program, found.port, found.content_port).unwrap();
            home.place(Service::Artifacts, kind, &renewed.text);
            assert_eq!(installed_artifacts(&home.0, kind).unwrap().unwrap().receipt(), renewed.receipt());
            home.place(Service::Artifacts, kind, &format!("{}# changed\n", renewed.text));
            assert!(installed_artifacts(&home.0, kind).is_err());
        }
    }

    #[test]
    fn notices_are_kept_where_the_installed_relay_keeps_them() {
        let home = Home::new();
        assert_eq!(configured_notice_state(&home.0).unwrap(), None);
        fixture_definition(&home.0, &home.0.join("package/agent-relay"), 43125, &home.0.join("token"), &home.0.join("agents.json")).unwrap();
        let expected = home.0.join(".local/state/agent-relay-native-service/xdg/agent-relay");
        assert_eq!(configured_notice_state(&home.0).unwrap(), Some(expected));
    }
}
