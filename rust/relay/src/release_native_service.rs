//! Inspect only the native package installer's exact per-user service template.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
const MARKER: &str = "# installed by agent-relay native service installer v1";
const UNSET:&str="UnsetEnvironment=AGENT_RELAY_TOKEN A2A_RELAY_TOKEN A2A_RELAY_TOKEN_FILE AGENT_RELAY_WORKER_TOKEN AGENT_RELAY_TEAM_TOKEN AGENT_RELAY_PARENT_TASK_ID";
struct Settings {
    binary: String,
    port: String,
    state: String,
    xdg: String,
    agents: String,
    token: String,
}
fn systemd_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
}
fn systemd_unescape(s: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some(c @ ('\\' | '"')) => out.push(c),
                _ => return Err("invalid service escaping".into()),
            },
            '%' => {
                if chars.next() == Some('%') {
                    out.push('%')
                } else {
                    return Err("invalid service expansion".into());
                }
            }
            c if c.is_control() => return Err("invalid service value".into()),
            c => out.push(c),
        }
    }
    Ok(out)
}
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
fn xml_unescape(s: &str) -> Result<String, String> {
    let mut rest = s;
    let mut out = String::new();
    while let Some((before, after)) = rest.split_once('&') {
        out.push_str(before);
        let (entity, next) = after.split_once(';').ok_or("invalid XML escape")?;
        out.push(match entity {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => return Err("invalid XML escape".into()),
        });
        rest = next;
    }
    out.push_str(rest);
    if out.chars().any(char::is_control) {
        return Err("invalid service value".into());
    }
    Ok(out)
}
fn unit(settings: &Settings) -> String {
    format!(
        r#"{MARKER}
[Unit]
Description=Agent Relay native service
[Service]
ExecStart="{}" serve
Environment="AGENT_RELAY_HOST=127.0.0.1"
Environment="AGENT_RELAY_PORT={}"
Environment="AGENT_RELAY_STATE_DIR={}"
Environment="XDG_STATE_HOME={}"
Environment="AGENT_RELAY_AGENTS_FILE={}"
Environment="AGENT_RELAY_TOKEN_FILE={}"
{UNSET}
Restart=on-failure
[Install]
WantedBy=default.target
"#,
        systemd_escape(&settings.binary),
        settings.port,
        systemd_escape(&settings.state),
        systemd_escape(&settings.xdg),
        systemd_escape(&settings.agents),
        systemd_escape(&settings.token)
    )
}
fn plist(settings: &Settings) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!--
{MARKER}
-->
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>com.agent-relay.native</string>
<key>ProgramArguments</key><array><string>{}</string><string>serve</string></array>
<key>EnvironmentVariables</key><dict>
<key>AGENT_RELAY_HOST</key><string>127.0.0.1</string>
<key>AGENT_RELAY_PORT</key><string>{}</string>
<key>AGENT_RELAY_STATE_DIR</key><string>{}</string>
<key>XDG_STATE_HOME</key><string>{}</string>
<key>AGENT_RELAY_AGENTS_FILE</key><string>{}</string>
<key>AGENT_RELAY_TOKEN_FILE</key><string>{}</string>
<key>AGENT_RELAY_TOKEN</key><string></string><key>A2A_RELAY_TOKEN</key><string></string>
<key>A2A_RELAY_TOKEN_FILE</key><string></string>
</dict><key>RunAtLoad</key><true/><key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict></plist>
"#,
        xml_escape(&settings.binary),
        settings.port,
        xml_escape(&settings.state),
        xml_escape(&settings.xdg),
        xml_escape(&settings.agents),
        xml_escape(&settings.token)
    )
}
fn between<'a>(line: &'a str, prefix: &str, suffix: &str) -> Result<&'a str, String> {
    line.strip_prefix(prefix)
        .and_then(|s| s.strip_suffix(suffix))
        .ok_or_else(|| "unsupported native service definition".into())
}
fn parse(raw: &[u8], kind: &str) -> Result<Settings, String> {
    let text = std::str::from_utf8(raw).map_err(|_| "invalid service definition")?;
    let lines: Vec<_> = text.lines().collect();
    let get = |index: usize, prefix: &str, suffix: &str| -> Result<&str, String> {
        between(
            lines.get(index).ok_or("incomplete service definition")?,
            prefix,
            suffix,
        )
    };
    let settings = if kind == "systemd" {
        Settings {
            binary: systemd_unescape(get(4, "ExecStart=\"", "\" serve")?)?,
            port: get(6, "Environment=\"AGENT_RELAY_PORT=", "\"")?.into(),
            state: systemd_unescape(get(7, "Environment=\"AGENT_RELAY_STATE_DIR=", "\"")?)?,
            xdg: systemd_unescape(get(8, "Environment=\"XDG_STATE_HOME=", "\"")?)?,
            agents: systemd_unescape(get(9, "Environment=\"AGENT_RELAY_AGENTS_FILE=", "\"")?)?,
            token: systemd_unescape(get(10, "Environment=\"AGENT_RELAY_TOKEN_FILE=", "\"")?)?,
        }
    } else if kind == "launchd" {
        Settings {
            binary: xml_unescape(get(
                7,
                "<key>ProgramArguments</key><array><string>",
                "</string><string>serve</string></array>",
            )?)?,
            port: get(10, "<key>AGENT_RELAY_PORT</key><string>", "</string>")?.into(),
            state: xml_unescape(get(
                11,
                "<key>AGENT_RELAY_STATE_DIR</key><string>",
                "</string>",
            )?)?,
            xdg: xml_unescape(get(12, "<key>XDG_STATE_HOME</key><string>", "</string>")?)?,
            agents: xml_unescape(get(
                13,
                "<key>AGENT_RELAY_AGENTS_FILE</key><string>",
                "</string>",
            )?)?,
            token: xml_unescape(get(
                14,
                "<key>AGENT_RELAY_TOKEN_FILE</key><string>",
                "</string>",
            )?)?,
        }
    } else {
        return Err("unsupported service manager".into());
    };
    if text
        != if kind == "systemd" {
            unit(&settings)
        } else {
            plist(&settings)
        }
    {
        return Err("unsupported native service definition".into());
    }
    Ok(settings)
}
fn owned_file(path: &Path, private: bool, executable: bool) -> Result<File, String> {
    if !path.is_absolute() {
        return Err("service path must be absolute".into());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| "cannot open service file")?;
    let m = file.metadata().map_err(|_| "cannot inspect service file")?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & if private { 0o077 } else { 0o022 } != 0
        || (executable && m.mode() & 0o111 == 0)
        || (private && (m.len() == 0 || m.len() > 8192))
    {
        return Err("unsafe service file".into());
    }
    Ok(file)
}
#[derive(Clone)]
pub(crate) struct Config { pub kind: String, pub label: String, pub path: PathBuf, pub digest: String, pub port: u16, pub binary: PathBuf, pub state: PathBuf, pub xdg: PathBuf, pub token_file: PathBuf, pub agents: PathBuf }
impl Config {
    pub(crate) fn receipt(&self) -> Value { json!({"kind":self.kind,"label":self.label,"path":self.path.to_str().unwrap_or(""),"digest":self.digest,"port":self.port}) }
}
fn definition_path(home: &Path, kind: &str) -> Result<(PathBuf, &'static str), String> {
    if kind == "systemd" {
        Ok((
            home.join(".config/systemd/user/agent-relay-native.service"),
            "agent-relay-native.service",
        ))
    } else if kind == "launchd" {
        Ok((
            home.join("Library/LaunchAgents/com.agent-relay.native.plist"),
            "com.agent-relay.native",
        ))
    } else {
        Err("unsupported service manager".into())
    }
}

fn plistlib_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}
fn switched_path(home: &Path, kind: &str) -> Result<(PathBuf, &'static str), String> {
    match kind {
        "systemd" => Ok((home.join(".config/systemd/user/agent-relay-native-switched.service"), "agent-relay-native-switched.service")),
        "launchd" => Ok((home.join("Library/LaunchAgents/com.agent-relay.native.switched.plist"), "com.agent-relay.native.switched")),
        _ => Err("unsupported service manager".into()),
    }
}
fn exists(path: &Path) -> bool { std::fs::symlink_metadata(path).is_ok() }

// Reconstruct from the completed installer record, never from the service text.
fn switched(home: &Path, kind: &str) -> Result<(Settings, Vec<u8>), String> {
    let dir = home.join(".local/state/agent-relay-switch");
    let m = std::fs::symlink_metadata(&dir).map_err(|_| "missing switch record directory")?;
    if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 { return Err("unsafe switch record directory".into()); }
    let mut raw = Vec::new();
    owned_file(&dir.join("record.json"), true, false)?.take(8193).read_to_end(&mut raw).map_err(|_| "cannot read switch record")?;
    if raw.len() > 8192 { return Err("oversized switch record".into()); }
    let record: Value = serde_json::from_slice(&raw).map_err(|_| "invalid switch record")?;
    if record["done"] != true || !record["timer_was_on"].is_boolean() || !record["timer_disabled"].is_boolean() || !(record["cli"].is_object() || record["cli"].is_null()) || record.as_object().is_none_or(|o| o.len() != 6 || !o.contains_key("cli")) { return Err("incomplete switch record".into()); }
    let native = record["native"].as_object().ok_or("invalid switch record")?;
    if native.len() != 5 { return Err("invalid switch record".into()); }
    let get = |key: &str| -> Result<String, String> {
        let value = native.get(key).and_then(Value::as_str).ok_or("invalid switch record")?;
        if value.is_empty() || value.chars().any(char::is_control) { return Err("invalid switch record".into()); }
        Ok(value.into())
    };
    let binary = get("binary")?; let checkout = get("checkout")?; let search = get("search")?; let agents = get("registry")?; let digest = get("sha256")?;
    if ![&binary, &checkout, &agents].iter().all(|p| Path::new(p).is_absolute()) || (kind == "systemd" && binary.contains('$')) { return Err("invalid switch paths".into()); }
    let port = record["port"].as_u64().filter(|n| *n > 0 && *n <= 65535).ok_or("invalid switch port")?.to_string();
    let cfg = Settings { binary, port, state: home.join(".local/state/agent-relay").to_string_lossy().into_owned(), xdg: home.join(".local/state").to_string_lossy().into_owned(), agents, token: home.join(".config/agent-relay/token").to_string_lossy().into_owned() };
    let marker = "switched from the Python service by the agent-relay native installer v1";
    let text = if kind == "systemd" {
        let env = [("AGENT_RELAY_HOST", "127.0.0.1"), ("AGENT_RELAY_PORT", &cfg.port), ("AGENT_RELAY_STATE_DIR", &cfg.state), ("XDG_STATE_HOME", &cfg.xdg), ("AGENT_RELAY_AGENTS_FILE", &cfg.agents), ("AGENT_RELAY_TOKEN_FILE", &cfg.token), ("PATH", &search)];
        let lines: String = env.iter().map(|(k,v)| format!("Environment=\"{}={}\"\n", k, systemd_escape(v))).collect();
        format!("# {marker}\n[Unit]\nDescription=Agent Relay native service (switched)\n[Service]\nWorkingDirectory={}\nExecStart=\"{}\" serve\n{}{UNSET}\nRestart=on-failure\n[Install]\nWantedBy=default.target\n", checkout.replace('%', "%%"), systemd_escape(&cfg.binary), lines)
    } else {
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- {marker} -->\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>AGENT_RELAY_AGENTS_FILE</key>\n\t\t<string>{}</string>\n\t\t<key>AGENT_RELAY_HOST</key>\n\t\t<string>127.0.0.1</string>\n\t\t<key>AGENT_RELAY_PORT</key>\n\t\t<string>{}</string>\n\t\t<key>AGENT_RELAY_STATE_DIR</key>\n\t\t<string>{}</string>\n\t\t<key>AGENT_RELAY_TOKEN_FILE</key>\n\t\t<string>{}</string>\n\t\t<key>PATH</key>\n\t\t<string>{}</string>\n\t\t<key>XDG_STATE_HOME</key>\n\t\t<string>{}</string>\n\t</dict>\n\t<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n\t<key>Label</key>\n\t<string>com.agent-relay.native.switched</string>\n\t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>{}</string>\n\t\t<string>serve</string>\n\t</array>\n\t<key>RunAtLoad</key>\n\t<true/>\n\t<key>WorkingDirectory</key>\n\t<string>{}</string>\n</dict>\n</plist>\n", plistlib_escape(&cfg.agents), cfg.port, plistlib_escape(&cfg.state), plistlib_escape(&cfg.token), plistlib_escape(&search), plistlib_escape(&cfg.xdg), plistlib_escape(&cfg.binary), plistlib_escape(&checkout))
    };
    if format!("{:x}", Sha256::digest(text.as_bytes())) != digest { return Err("switch record digest mismatch".into()); }
    Ok((cfg, text.into_bytes()))
}
fn selected(home: &Path, kind: &str) -> Result<(PathBuf, &'static str, bool), String> {
    let (normal, nl) = definition_path(home, kind)?; let (sw, sl) = switched_path(home, kind)?;
    let record = home.join(".local/state/agent-relay-switch/record.json");
    if exists(&sw) || exists(&record) {
        if exists(&normal) || !exists(&sw) || !exists(&record) || (kind == "systemd" && exists(&PathBuf::from(format!("{}.d", sw.display())))) { return Err("conflicting or incomplete native service switch".into()); }
        Ok((sw, sl, true))
    } else { Ok((normal, nl, false)) }
}
/// Notice/consent state recorded by the native installer for this HOME.
/// Unlike `inspect_config_with`, this does not require the running binary to
/// match the service executable: a shell in another working directory still
/// has to open the same owner store the service writes.
pub(crate) fn configured_notice_state(home: &Path) -> Result<Option<PathBuf>, String> {
    if !home.is_absolute() {
        return Err("home must be an absolute owner path".into());
    }
    let kind = if cfg!(target_os = "linux") {
        "systemd"
    } else if cfg!(target_os = "macos") {
        "launchd"
    } else {
        return Ok(None);
    };
    let (path, _, is_switched) = selected(home, kind)?;
    if std::fs::symlink_metadata(&path).is_err() {
        return Ok(None);
    }
    let file = owned_file(&path, true, false)?;
    let mut raw = Vec::new();
    file.take(8193)
        .read_to_end(&mut raw)
        .map_err(|_| "cannot read service definition")?;
    if raw.len() > 8192 {
        return Err("service definition is oversized".into());
    }
    let cfg = if is_switched { let (cfg, expected) = switched(home, kind)?; if raw != expected { return Err("modified switched service".into()); } cfg } else { parse(&raw, kind)? };
    let state = home.join(if is_switched { ".local/state/agent-relay" } else { ".local/state/agent-relay-native-service" });
    if Path::new(&cfg.state) != state || Path::new(&cfg.xdg) != if is_switched { home.join(".local/state") } else { state.join("xdg") } {
        return Err("native service state differs from installer".into());
    }
    Ok(Some(PathBuf::from(cfg.xdg).join("agent-relay")))
}

pub(crate) fn inspect_config_with(home: &Path, exe: &Path, kind: &str) -> Result<(Value, Config), String> {
    if !home.is_absolute() || !exe.is_absolute() {
        return Err("service paths must be absolute".into());
    }
    let (path, label, is_switched) = selected(home, kind)?;
    let file = owned_file(&path, true, false)?;
    let mut raw = Vec::new();
    file.take(8193)
        .read_to_end(&mut raw)
        .map_err(|_| "cannot read service definition")?;
    if raw.len() > 8192 {
        return Err("service definition is oversized".into());
    }
    let cfg = if is_switched { let (cfg, expected) = switched(home, kind)?; if raw != expected { return Err("modified switched service".into()); } cfg } else { parse(&raw, kind)? };
    let port = cfg
        .port
        .parse::<u16>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or("invalid native service port")?;
    if port.to_string() != cfg.port {
        return Err("invalid native service port".into());
    }
    let state = home.join(if is_switched { ".local/state/agent-relay" } else { ".local/state/agent-relay-native-service" });
    if Path::new(&cfg.state) != state || Path::new(&cfg.xdg) != if is_switched { home.join(".local/state") } else { state.join("xdg") } {
        return Err("native service state differs from installer".into());
    }
    if kind == "systemd" && cfg.binary.contains('$') {
        return Err("unsupported service command expansion".into());
    }
    owned_file(Path::new(&cfg.binary), false, true)?;
    owned_file(Path::new(&cfg.agents), false, false)?;
    owned_file(Path::new(&cfg.token), true, false)?;
    let service_exe =
        std::fs::canonicalize(&cfg.binary).map_err(|_| "cannot resolve service executable")?;
    if Path::new(&cfg.binary) != service_exe
        || service_exe
            != std::fs::canonicalize(exe).map_err(|_| "cannot resolve current executable")?
    {
        return Err("service executable differs from this binary".into());
    }
    let config = Config { kind: kind.into(), label: label.into(), path, digest: format!("{:x}", Sha256::digest(&raw)), port, binary: PathBuf::from(cfg.binary), state: PathBuf::from(cfg.state), xdg: PathBuf::from(cfg.xdg), token_file: PathBuf::from(cfg.token), agents: PathBuf::from(cfg.agents) };
    let receipt = config.receipt(); Ok((receipt, config))
}
pub(crate) fn inspect_with(home: &Path, exe: &Path, kind: &str) -> Result<Value, String> {
    inspect_config_with(home, exe, kind).map(|(receipt, _)| receipt)
}
pub(crate) fn inspect() -> Result<Value, String> {
    if unsafe { libc::geteuid() } == 0 {
        return Err("per-user service requires a non-root owner".into());
    }
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .ok_or("home unavailable")?;
    let exe = std::env::current_exe().map_err(|_| "current executable unavailable")?;
    #[cfg(target_os = "linux")]
    {
        let live =
            std::fs::metadata("/proc/self/exe").map_err(|_| "cannot inspect running executable")?;
        let disk = std::fs::metadata(&exe).map_err(|_| "cannot inspect current executable")?;
        if live.dev() != disk.dev() || live.ino() != disk.ino() {
            return Err("current executable was replaced".into());
        }
    }
    let kind = if cfg!(target_os = "linux") {
        "systemd"
    } else if cfg!(target_os = "macos") {
        "launchd"
    } else {
        return Err("unsupported platform".into());
    };
    inspect_with(&home, &exe, kind)
}

#[cfg(test)]
pub(crate) fn fixture_definition(home: &Path, binary: &Path, port: u16, token: &Path, agents: &Path) -> Result<Value, String> {
    use std::os::unix::fs::PermissionsExt;
    let kind = if cfg!(target_os = "linux") { "systemd" } else if cfg!(target_os = "macos") { "launchd" } else { return Err("unsupported platform".into()); };
    let state = home.join(".local/state/agent-relay-native-service");
    let settings = Settings { binary: binary.to_str().ok_or("binary path")?.into(), port: port.to_string(),
        state: state.to_str().ok_or("state path")?.into(), xdg: state.join("xdg").to_str().ok_or("xdg path")?.into(),
        agents: agents.to_str().ok_or("agents path")?.into(), token: token.to_str().ok_or("token path")?.into() };
    let (path, text) = if kind == "systemd" { (home.join(".config/systemd/user/agent-relay-native.service"), unit(&settings)) }
        else { (home.join("Library/LaunchAgents/com.agent-relay.native.plist"), plist(&settings)) };
    std::fs::create_dir_all(path.parent().unwrap()).and_then(|_| std::fs::write(&path, text)).and_then(|_| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))).map_err(|_| "cannot write definition")?;
    inspect_with(home, binary, kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{symlink, PermissionsExt},
        path::PathBuf,
        process::Command,
    };

    fn write_exe(path: &Path, text: &str) {
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[test]
    fn switched_definition_requires_completed_record_and_exact_template() {
        let root = std::env::temp_dir().join(format!("switch-{}", uuid::Uuid::new_v4()));
        let home = root.join("home"); let dir = home.join(".local/state/agent-relay-switch");
        fs::create_dir_all(&dir).unwrap(); fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let binary = root.join("relay"); let agents = root.join("agents"); let token = home.join(".config/agent-relay/token");
        fs::create_dir_all(token.parent().unwrap()).unwrap(); write_exe(&binary, "binary"); fs::write(&agents, "{}").unwrap(); fs::write(&token, "token").unwrap(); fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
        let state = home.join(".local/state/agent-relay"); let xdg = home.join(".local/state");
        let template = format!("# switched from the Python service by the agent-relay native installer v1\n[Unit]\nDescription=Agent Relay native service (switched)\n[Service]\nWorkingDirectory={}\nExecStart=\"{}\" serve\nEnvironment=\"AGENT_RELAY_HOST=127.0.0.1\"\nEnvironment=\"AGENT_RELAY_PORT=43125\"\nEnvironment=\"AGENT_RELAY_STATE_DIR={}\"\nEnvironment=\"XDG_STATE_HOME={}\"\nEnvironment=\"AGENT_RELAY_AGENTS_FILE={}\"\nEnvironment=\"AGENT_RELAY_TOKEN_FILE={}\"\nEnvironment=\"PATH=/usr/bin\"\n{UNSET}\nRestart=on-failure\n[Install]\nWantedBy=default.target\n", root.display(), binary.display(), state.display(), xdg.display(), agents.display(), token.display());
        let (path, _) = switched_path(&home, "systemd").unwrap(); fs::create_dir_all(path.parent().unwrap()).unwrap(); fs::write(&path, &template).unwrap(); fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut record = json!({"done":true,"port":43125,"timer_was_on":false,"timer_disabled":false,"cli":null,"native":{"binary":binary,"checkout":root,"search":"/usr/bin","registry":agents,"sha256":format!("{:x}", Sha256::digest(template.as_bytes()))}});
        let rp = dir.join("record.json"); let save = |r: &Value| { fs::write(&rp, r.to_string()).unwrap(); fs::set_permissions(&rp, fs::Permissions::from_mode(0o600)).unwrap(); };
        save(&record); let (receipt, cfg) = inspect_config_with(&home, &binary, "systemd").unwrap(); assert_eq!(receipt["label"], "agent-relay-native-switched.service"); assert_eq!(cfg.xdg, xdg);
        record["done"] = json!(false); save(&record); assert!(inspect_with(&home, &binary, "systemd").is_err()); record["done"] = json!(true); save(&record);
        fs::write(&path, format!("{template}# changed\n")).unwrap(); assert!(inspect_with(&home, &binary, "systemd").is_err());
        fs::write(&path, &template).unwrap(); let (normal, _) = definition_path(&home, "systemd").unwrap(); fs::write(normal, "foreign").unwrap(); assert!(inspect_with(&home, &binary, "systemd").is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn switched_launchd_matches_python_installer_plist() {
        let home = std::env::temp_dir().join(format!("switch-plist-{} & quote'\"", uuid::Uuid::new_v4()));
        let dir = home.join(".local/state/agent-relay-switch"); fs::create_dir_all(&dir).unwrap(); fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let binary = home.join("relay"); let registry = home.join("agents"); let checkout = home.join("checkout");
        let script = r#"import plistlib,sys
from pathlib import Path
h=Path(sys.argv[1]); b=sys.argv[2]; r=sys.argv[3]; c=sys.argv[4]
env={'AGENT_RELAY_HOST':'127.0.0.1','AGENT_RELAY_PORT':'43125','AGENT_RELAY_STATE_DIR':str(h/'.local/state/agent-relay'),'XDG_STATE_HOME':str(h/'.local/state'),'AGENT_RELAY_AGENTS_FILE':r,'AGENT_RELAY_TOKEN_FILE':str(h/'.config/agent-relay/token'),'PATH':'/usr/bin'}
data=plistlib.dumps({'Label':'com.agent-relay.native.switched','ProgramArguments':[b,'serve'],'WorkingDirectory':c,'EnvironmentVariables':env,'RunAtLoad':True,'KeepAlive':{'SuccessfulExit':False}})
sys.stdout.buffer.write(data.replace(b'?>\n',b'?>\n<!-- switched from the Python service by the agent-relay native installer v1 -->\n',1))"#;
        let output = Command::new("python3").arg("-c").arg(script).arg(&home).arg(&binary).arg(&registry).arg(&checkout).output().unwrap(); assert!(output.status.success());
        let record = json!({"done":true,"port":43125,"timer_was_on":false,"timer_disabled":false,"cli":null,"native":{"binary":binary,"checkout":checkout,"search":"/usr/bin","registry":registry,"sha256":format!("{:x}", Sha256::digest(&output.stdout))}});
        let path = dir.join("record.json"); fs::write(&path, record.to_string()).unwrap(); fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let (_, actual) = switched(&home, "launchd").unwrap(); assert_eq!(actual, output.stdout);
        fs::remove_dir_all(home).unwrap();
    }
    #[test]
    fn validates_actual_installer_templates_and_rejects_tampering() {
        let root = std::env::temp_dir().join(format!("native-service-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/install-native-service.sh");
        for (os, kind) in [("Linux", "systemd"), ("Darwin", "launchd")] {
            let base = root.join(format!("{os} & percent%"));
            let home = base.join("home");
            let package = base.join("package");
            let fake = base.join("fake");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&package).unwrap();
            fs::create_dir_all(&fake).unwrap();
            let token = home.join("private token");
            let agents = home.join("agents.json");
            let binary = package.join("agent-relay");
            fs::write(&token, "synthetic-secret").unwrap();
            fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
            fs::write(&agents, "{} ").unwrap();
            write_exe(&binary, "#!/bin/sh\nexit 0\n");
            fs::copy(&script, package.join("install-native-service.sh")).unwrap();
            write_exe(&fake.join("uname"), &format!("#!/bin/sh\necho {os}\n"));
            write_exe(
                &fake.join("systemctl"),
                "#!/bin/sh\ncase \"$*\" in *\" show \"*) echo not-found;; esac\nexit 0\n",
            );
            write_exe(
                &fake.join("launchctl"),
                "#!/bin/sh\ncase \"$*\" in *\"/com.agent-relay.native\") exit 1;; esac\nexit 0\n",
            );
            // The installer probes the port: silent before the definition, then healthy.
            write_exe(&fake.join("curl"), "#!/bin/sh\nfor f in \"$HOME\"/.config/systemd/user/agent-relay-native.service \"$HOME\"/Library/LaunchAgents/com.agent-relay.native.plist; do [ ! -e \"$f\" ] || exit 0; done\nexit 7\n");
            if cfg!(target_os = "linux") && os == "Darwin" {
                write_exe(&fake.join("stat"),"#!/bin/sh\ncase \"$2\" in %u) exec /usr/bin/stat -c %u \"$3\";; %Lp) exec /usr/bin/stat -c %a \"$3\";; %z) exec /usr/bin/stat -c %s \"$3\";; esac\nexit 1\n");
            } else if cfg!(target_os = "macos") && os == "Linux" {
                write_exe(&fake.join("stat"),"#!/bin/sh\ncase \"$2\" in %u) exec /usr/bin/stat -f %u \"$3\";; %a) exec /usr/bin/stat -f %Lp \"$3\";; %s) exec /usr/bin/stat -f %z \"$3\";; esac\nexit 1\n");
            }
            let status = Command::new(package.join("install-native-service.sh"))
                .args(["install", "--token-file"])
                .arg(&token)
                .arg("--agents-file")
                .arg(&agents)
                .args(["--port", "43512"])
                .env("HOME", &home)
                .env(
                    "PATH",
                    format!(
                        "{}:{}",
                        fake.display(),
                        std::env::var("PATH").unwrap_or_default()
                    ),
                )
                .env_remove("AGENT_RELAY_WORKER_TOKEN")
                .env_remove("AGENT_RELAY_TEAM_TOKEN")
                .env_remove("AGENT_RELAY_PARENT_TASK_ID")
                .output()
                .unwrap();
            assert!(
                status.status.success(),
                "{}",
                String::from_utf8_lossy(&status.stderr)
            );
            let value = inspect_with(&home, &binary, kind).unwrap();
            assert_eq!(value["kind"], kind);
            assert_eq!(value["port"], 43512);
            let boundary = crate::release_native_restart::NativeService::fixture(
                &home,
                &binary,
                value.clone(),
            );
            let mut calls = Vec::new();
            boundary
                .fake_restart(|args| {
                    calls.push(args.to_vec());
                    Ok(())
                })
                .unwrap();
            if kind == "systemd" {
                assert_eq!(
                    calls[0],
                    ["--user", "restart", "agent-relay-native.service"]
                );
            } else {
                assert_eq!(calls[0][0..2], ["kickstart", "-k"]);
                assert!(calls[0][2].ends_with("/com.agent-relay.native"));
            }
            let serialized = value.to_string();
            assert!(!serialized.contains("synthetic-secret"));
            assert!(!serialized.contains(token.to_str().unwrap()));
            let path = PathBuf::from(value["path"].as_str().unwrap());
            let original = fs::read(&path).unwrap();
            fs::write(
                &path,
                [original.as_slice(), b"ExecStartPre=/bin/false\n"].concat(),
            )
            .unwrap();
            assert!(inspect_with(&home, &binary, kind).is_err());
            let mut invoked = false;
            assert!(boundary
                .fake_restart(|_| {
                    invoked = true;
                    Ok(())
                })
                .is_err());
            assert!(!invoked);
            fs::write(&path, &original).unwrap();
            let foreign = package.join("foreign");
            write_exe(&foreign, "#!/bin/sh\nexit 0\n");
            assert!(inspect_with(&home, &foreign, kind).is_err());
            fs::set_permissions(&token, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(inspect_with(&home, &binary, kind).is_err());
            fs::remove_file(&token).unwrap();
            symlink(&agents, &token).unwrap();
            assert!(inspect_with(&home, &binary, kind).is_err());
            fs::remove_file(&path).unwrap();
            symlink(&agents, &path).unwrap();
            assert!(inspect_with(&home, &binary, kind).is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn configured_notice_state_reads_installer_xdg_without_matching_binary() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!("notice-state-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let home = root.join("home");
        fs::create_dir(&home).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(configured_notice_state(&home).unwrap(), None);
        let binary = home.join("agent-relay");
        write_exe(&binary, "#!/bin/sh\nexit 0\n");
        let token = home.join("token");
        fs::write(&token, "tok").unwrap();
        fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
        let agents = home.join("agents.json");
        fs::write(&agents, "{}").unwrap();
        fixture_definition(&home, &binary, 43125, &token, &agents).unwrap();
        let expected = home.join(".local/state/agent-relay-native-service/xdg/agent-relay");
        assert_eq!(configured_notice_state(&home).unwrap(), Some(expected));
        fs::remove_dir_all(root).unwrap();
    }
}
