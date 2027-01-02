//! `agent-relay setup`. It asks, starts and contacts nothing, never replaces a file, and can be
//! run again.
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{symlink, DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const EXAMPLE: &str = include_str!("../../../config/agents.example.json");

fn failed(path: &Path, e: std::io::Error) -> String {
    format!("cannot write {}: {e}", path.display())
}

/// Creates a file that is not there yet. `false` when something already has its name.
fn create(path: &Path, text: &str, mode: u32) -> Result<bool, String> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path);
    match file {
        Ok(mut file) => file.write_all(text.as_bytes()).map_err(|e| {
            let _ = std::fs::remove_file(path);
            failed(path, e)
        })?,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => return Err(failed(path, e)),
    }
    Ok(true)
}

pub(crate) fn registry(home: &Path) -> Result<bool, String> {
    let found = crate::service::registry_path();
    if let Some(path) = found.as_ref().ok().filter(|path| path.exists()) {
        let named = crate::client::env_first(&["AGENT_RELAY_AGENTS_FILE", "A2A_AGENTS_FILE"]);
        let how = named.map_or("present", |_| "named by the environment");
        println!("registry {how}: {}", path.display());
        return Ok(false);
    }
    let path = found.unwrap_or_else(|_| home.join(".config/agent-relay/agents.json"));
    let folder = path.parent().unwrap_or(home);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)
        .map_err(|e| failed(folder, e))?;
    let created = create(&path, EXAMPLE, 0o600)?;
    if created {
        println!(
            "created {} from the example (edit it before starting)",
            path.display()
        );
    } else {
        println!("left {}: it is not a readable registry", path.display());
    }
    Ok(created)
}

/// The command that the Python installer wrote, told apart from a stranger's file.
pub(crate) fn python_wrapper(command: &Path) -> bool {
    let text = std::fs::read_to_string(command).unwrap_or_default();
    let mut lines = text.lines();
    lines.next() == Some("#!/bin/sh")
        && lines.next().is_some_and(|line| {
            line == "# installed by agent-relay scripts/install-service.sh"
                || (line.starts_with("exec ") && line.contains("src/cli.py"))
        })
}

/// A link: an update replaces the binary at its own path, which the link keeps naming (D047, D048).
fn command(home: &Path, executable: &Path) -> Result<bool, String> {
    let folder = home.join(".local/bin");
    let command = folder.join("agent-relay");
    let shown = command.display();
    let mut changed = false;
    if std::fs::canonicalize(&command).is_ok_and(|target| target == executable) {
        println!("command present: {shown}");
    } else if crate::install::is_installed_command(&command) {
        println!("command present: {shown} (written by agent-relay install)");
    } else if std::fs::symlink_metadata(&command).is_ok() {
        let what = if python_wrapper(&command) {
            "it is the Python relay's command"
        } else {
            "it is not this binary's link"
        };
        println!("left {shown}: {what}. To switch, remove it and run setup again");
        return Ok(false);
    } else {
        std::fs::create_dir_all(&folder).map_err(|e| failed(&folder, e))?;
        symlink(executable, &command).map_err(|e| failed(&command, e))?;
        println!("command installed: {shown} -> {}", executable.display());
        changed = true;
    }
    warn_about_path(&folder);
    Ok(changed)
}

pub(crate) fn warn_about_path(folder: &Path) {
    let path = std::env::var_os("PATH").unwrap_or_default();
    if !std::env::split_paths(&path).any(|entry| entry == folder) {
        println!(
            "warning: {} is not on your PATH; add it with:\n  export PATH=\"{}:$PATH\"",
            folder.display(),
            folder.display()
        );
    }
}

/// Copies the skill this binary embeds into each client's skill folder, file by file.
fn skill(home: &Path) -> Result<bool, String> {
    let mut changed = false;
    for root in [".claude", ".codex", ".agents"] {
        let folder = home.join(root).join("skills/agent-relay");
        if std::fs::symlink_metadata(&folder).is_ok_and(|m| !m.is_dir()) {
            println!("left {}: it is not a folder", folder.display());
            continue;
        }
        for (name, text) in crate::mcp::skills::FILES {
            let path = folder.join(name);
            let parent = path.parent().unwrap_or(&folder);
            std::fs::create_dir_all(parent).map_err(|e| failed(parent, e))?;
            if create(&path, text, 0o644)? {
                println!("installed skill file: {}", path.display());
                changed = true;
            } else if std::fs::read_to_string(&path).ok().as_deref() != Some(text) {
                println!(
                    "left {}: it differs; remove it and run setup again",
                    path.display()
                );
            }
        }
    }
    Ok(changed)
}

/// The entries for each harness, each starting this binary by its absolute path.
fn registrations(executable: &str, url: &str) {
    // A JSON string is also a TOML basic string.
    let exe = serde_json::json!(executable);
    let shell = format!("'{}'", executable.replace('\'', r"'\''"));
    let server = format!(
        r#"{{ "mcpServers": {{ "agent-relay": {{ "command": {exe}, "args": ["mcp"], "env": {{ "A2A_RELAY_URL": "{url}" }} }} }} }}"#
    );
    println!(
        r#"
Register the MCP server (the relay starts on demand):
  Claude Code:
    claude mcp add --scope user agent-relay -e A2A_RELAY_URL={url} -- {shell} mcp
  Codex (~/.codex/config.toml):
    [mcp_servers.agent-relay]
    command = {exe}
    args = ["mcp"]
    env_vars = ["AGENT_RELAY_URL", "AGENT_RELAY_WORKER_TOKEN", "AGENT_RELAY_PARENT_TASK_ID", "AGENT_RELAY_TEAM_TOKEN", "AGENT_RELAY_PROJECT_TOKEN"]
    env = {{ A2A_RELAY_URL = "{url}" }}
  OpenCode (opencode.json):
    {{ "mcp": {{ "agent-relay": {{ "type": "local", "command": [{exe}, "mcp"],
      "environment": {{ "A2A_RELAY_URL": "{url}" }}, "enabled": true }} }} }}
  Pi / generic JSON:
    {server}
  omp (~/.omp/agent/mcp.json):
    {server}

Next steps:
  register your target harnesses in the registry above
  {shell} preferences configure   # delegation preferences
  {shell} serve                   # or let the first MCP call start it"#
    );
}

pub fn run(install_skill: bool) -> Result<(), String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or("HOME must be an absolute path")?;
    let executable = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|e| format!("cannot find this binary: {e}"))?;
    let name = executable
        .to_str()
        .ok_or("this binary's path is not UTF-8")?;
    // Refused here, before anything is written, as every client would refuse it.
    let url = crate::client::base_url()?;
    let mut changed = registry(&home)?;
    changed |= command(&home, &executable)?;
    if install_skill {
        changed |= skill(&home)?;
    }
    if !changed {
        println!("nothing changed");
    }
    registrations(name, url.as_str().trim_end_matches('/'));
    Ok(())
}
