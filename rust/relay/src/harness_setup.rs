//! Owner-confirmed local harness discovery for `setup --configure`: discovery
//! only stats `pi`/`opencode` on PATH, catalogs run only on owner request, and
//! the registry changes only after a final yes. No roles, credentials or inference.
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    io::{BufRead, Read, Write},
    os::unix::{fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt}, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const HARNESSES: [&str; 2] = ["pi", "opencode"];
const CATALOG_TIMEOUT: Duration = Duration::from_secs(10);
const CATALOG_LIMIT: u64 = 256 * 1024;
type Lines = std::io::Lines<std::io::BufReader<std::io::Stdin>>;
type Choice = (String, String, PathBuf, String); // provider, model, command, workspace

fn trimmed(agent: &Value, key: &str) -> Option<String> {
    agent.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}
fn yes(answer: &str) -> bool { matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") }
fn ask(lines: &mut Lines, prompt: &str) -> Option<String> {
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    lines.next().transpose().ok().flatten()
}
fn ask_yes(lines: &mut Lines, prompt: &str) -> bool { ask(lines, prompt).is_some_and(|a| yes(&a)) }
fn ask_required(lines: &mut Lines, prompt: &str) -> Option<String> {
    loop {
        let answer = ask(lines, prompt)?;
        if !answer.trim().is_empty() { return Some(answer.trim().to_owned()); }
    }
}
fn registry_path() -> Result<PathBuf, String> {
    if let Some(named) = crate::client::env_first(&["AGENT_RELAY_AGENTS_FILE", "A2A_AGENTS_FILE"]) {
        return Ok(PathBuf::from(named));
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute())
        .ok_or("HOME must be an absolute path to find ~/.config/agent-relay/agents.json")?;
    let user = home.join(".config/agent-relay/agents.json");
    if user.exists() {
        return Ok(user);
    }
    // Match service precedence: an existing checkout registry outranks a new
    // user file, so onboarding cannot shadow previously registered agents.
    let checkout = std::env::current_exe().ok()
        .and_then(|exe| std::fs::canonicalize(exe).ok())
        .and_then(|exe| crate::client::checkout(&exe))
        .map(|dir| dir.join("config/agents.json"))
        .filter(|path| path.exists());
    Ok(checkout.unwrap_or(user))
}
fn load(path: &Path) -> Result<Value, String> {
    if !path.exists() { return Ok(json!({"agents": []})); }
    if !path.is_file() { return Err(format!("registry {} is not a file; nothing was changed", path.display())); }
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read registry {}: {e}; nothing was changed", path.display()))?;
    let root: Value = serde_json::from_str(&text).map_err(|e| format!("registry {} is not valid JSON ({e}); nothing was changed", path.display()))?;
    if !root.is_object() { return Err(format!("registry {} is not a JSON object; nothing was changed", path.display())); }
    if root.get("agents").is_some_and(|v| !v.is_null() && !v.is_array()) {
        return Err(format!("registry {} has a non-array agents field; nothing was changed", path.display()));
    }
    Ok(root)
}
fn show_existing(agents: &[Value]) {
    let field = |a: &Value, k: &str| trimmed(a, k).unwrap_or_else(|| "-".into());
    let existing: Vec<&Value> = agents.iter().filter(|a| trimmed(a, "harness").is_some()).collect();
    if existing.is_empty() { println!("existing configured defaults: none"); return; }
    println!("existing configured defaults:");
    for agent in existing { println!("  existing {} {} {} id={} cwd={}", field(agent, "harness"), field(agent, "provider"), field(agent, "model"), field(agent, "id"), field(agent, "cwd")); }
}
/// First regular executable named `name` on PATH, canonicalized. Stats only.
fn discover(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if dir.as_os_str().is_empty() { continue; }
        let candidate = dir.join(name);
        let Ok(meta) = std::fs::metadata(&candidate) else { continue };
        if meta.is_file() && meta.permissions().mode() & 0o111 != 0 { return std::fs::canonicalize(&candidate).ok(); }
    }
    None
}
fn absolute(path: &Path, cwd: &Path) -> String {
    let joined = if path.is_absolute() { path.to_path_buf() } else { cwd.join(path) };
    std::fs::canonicalize(&joined).unwrap_or(joined).display().to_string()
}
fn command_value(input: &str, harness: &str, found: Option<&Path>, cwd: &Path) -> String {
    let input = input.trim();
    if input.is_empty() {
        if let Some(found) = found { return found.display().to_string(); }
        return discover(harness).map_or_else(|| harness.to_owned(), |p| p.display().to_string());
    }
    let path = Path::new(input);
    if path.components().count() > 1 || path.is_absolute() { return absolute(path, cwd); }
    discover(input).map_or_else(|| input.to_owned(), |p| p.display().to_string())
}
fn workspace_value(input: &str, cwd: &Path) -> String {
    if input.trim().is_empty() { cwd.display().to_string() } else { absolute(Path::new(input.trim()), cwd) }
}
fn parse_pi(text: &str) -> Vec<(String, String)> {
    text.lines().filter_map(|line| {
        let mut cols = line.split_whitespace();
        let (Some(provider), Some(model)) = (cols.next(), cols.next()) else { return None };
        if provider.eq_ignore_ascii_case("provider") && model.eq_ignore_ascii_case("model") { return None; }
        if provider == "No" { return None; }
        Some((provider.to_owned(), model.to_owned()))
    }).collect()
}
fn parse_opencode(text: &str) -> Vec<(String, String)> {
    text.lines().filter_map(|line| {
        let line = line.trim();
        let (provider, model) = line.split_once('/')?;
        let (provider, model) = (provider.trim(), model.trim());
        (!provider.is_empty() && !model.is_empty() && !line.chars().any(char::is_whitespace))
            .then(|| (provider.to_owned(), model.to_owned()))
    }).collect()
}
fn kill_group(pid: u32) {
    #[cfg(unix)]
    unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
}
fn wait_reader(reader: &std::thread::JoinHandle<Vec<u8>>, until: Instant) -> bool {
    while !reader.is_finished() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    reader.is_finished()
}
fn catalog_with_timeout(harness: &str, exe: &Path, timeout: Duration) -> Result<Vec<(String, String)>, String> {
    let args: &[&str] = if harness == "pi" { &["--list-models"] } else { &["models"] };
    let mut cmd = Command::new(exe);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0);
    let mut child = cmd.spawn().map_err(|e| format!("cannot run {}: {e}", exe.display()))?;
    let pid = child.id();
    let mut stdout = child.stdout.take().expect("piped stdout");
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.by_ref().take(CATALOG_LIMIT + 1).read_to_end(&mut bytes);
        bytes
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Ok(Some(status)) = child.try_wait() { break status; }
        if Instant::now() >= deadline {
            kill_group(pid);
            let _ = child.wait();
            return Err(format!("{harness} catalog timed out after {}s", timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if !status.success() {
        kill_group(pid);
        let _ = wait_reader(&reader, Instant::now() + Duration::from_millis(250));
        if reader.is_finished() { let _ = reader.join(); }
        return Err(format!("{harness} catalog exited with {status}"));
    }
    // The child may have exited while a descendant still holds stdout open.
    // Bound the drain by the same deadline and then kill the process group.
    if !wait_reader(&reader, deadline) {
        kill_group(pid);
        let _ = wait_reader(&reader, Instant::now() + Duration::from_millis(250));
        if reader.is_finished() { let _ = reader.join(); }
        return Err(format!("{harness} catalog timed out after {}s", timeout.as_secs()));
    }
    let bytes = reader.join().unwrap_or_default();
    if bytes.len() as u64 > CATALOG_LIMIT { return Err(format!("{harness} catalog output exceeded {} bytes", CATALOG_LIMIT)); }
    let text = String::from_utf8_lossy(&bytes);
    let models = if harness == "pi" { parse_pi(&text) } else { parse_opencode(&text) };
    if models.is_empty() { return Err(format!("{harness} catalog listed no models (unparseable or empty output)")); }
    Ok(models)
}
fn catalog(harness: &str, exe: &Path) -> Result<Vec<(String, String)>, String> {
    catalog_with_timeout(harness, exe, CATALOG_TIMEOUT)
}
fn select_models(lines: &mut Lines, harness: &str, models: &[(String, String)]) -> Vec<(String, String)> {
    loop {
        let Some(answer) = ask(lines, &format!("Select {harness} models (numbers separated by commas, 'all', or blank to skip): ")) else { return Vec::new() };
        let answer = answer.trim();
        if answer.is_empty() { return Vec::new(); }
        if answer.eq_ignore_ascii_case("all") { return models.to_vec(); }
        let mut chosen: Vec<(String, String)> = Vec::new();
        let mut valid = true;
        for token in answer.split(|c: char| c == ',' || c.is_whitespace()).filter(|t| !t.is_empty()) {
            let picked: Vec<(String, String)> = if let Ok(n) = token.parse::<usize>() {
                match models.get(n.wrapping_sub(1)).filter(|_| n >= 1).cloned().map(|m| vec![m]) { Some(v) => v, None => { valid = false; Vec::new() } }
            } else if let Some(exact) = models.iter().find(|(p, m)| token == format!("{p}/{m}")) {
                vec![exact.clone()]
            } else if models.iter().any(|(p, _)| p == token) {
                models.iter().filter(|(p, _)| p == token).cloned().collect()
            } else { valid = false; Vec::new() };
            for model in picked { if !chosen.contains(&model) { chosen.push(model); } }
        }
        if valid && !chosen.is_empty() { return chosen; }
        println!("invalid selection; try again");
    }
}
fn manual(lines: &mut Lines, harness: &str, found: Option<&Path>, cwd: &Path) -> Option<Choice> {
    let provider = ask_required(lines, &format!("provider for {harness}: "))?;
    let model = ask_required(lines, &format!("model for {harness}: "))?;
    let default = found.map_or(harness, |p| p.to_str().unwrap_or(harness));
    let entered = ask(lines, &format!("command for {harness} [{default}]: "))?;
    let command = command_value(&entered, harness, found, cwd);
    let ws_input = ask(lines, &format!("workspace for {harness} {provider}/{model} [{}]: ", cwd.display()))?;
    Some((provider, model, PathBuf::from(command), workspace_value(&ws_input, cwd)))
}
fn choices_for(lines: &mut Lines, harness: &str, found: Option<PathBuf>, cwd: &Path) -> Vec<Choice> {
    let Some(exe) = found else {
        println!("not found: {harness}");
        if !ask_yes(lines, &format!("Configure {harness} manually? [y/N] ")) { println!("skipping {harness}"); return Vec::new(); }
        return manual(lines, harness, None, cwd).into_iter().collect();
    };
    println!("found {harness}: {}", exe.display());
    if !ask_yes(lines, &format!("Configure {harness} at {}? [y/N] ", exe.display())) { println!("skipping {harness}"); return Vec::new(); }
    match catalog(harness, &exe) {
        Ok(models) => {
            println!("{harness} models:");
            for (i, (provider, model)) in models.iter().enumerate() {
                println!("  {}. {}", i + 1, if harness == "pi" { format!("{provider} {model}") } else { format!("{provider}/{model}") });
            }
            select_models(lines, harness, &models).into_iter().filter_map(|(provider, model)| {
                let ws = ask(lines, &format!("workspace for {harness} {provider}/{model} [{}]: ", cwd.display()))?;
                Some((provider, model, exe.clone(), workspace_value(&ws, cwd)))
            }).collect()
        }
        Err(reason) => {
            eprintln!("{harness} catalog failed: {reason}");
            println!("{harness} catalog failed: {reason}");
            if !ask_yes(lines, &format!("Configure {harness} manually? [y/N] ")) { println!("skipping {harness}"); return Vec::new(); }
            manual(lines, harness, Some(&exe), cwd).into_iter().collect()
        }
    }
}
fn sanitize(value: &str) -> String {
    let mut out = String::new();
    for ch in value.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() { out.push(ch); }
        else if !out.is_empty() && !out.ends_with('-') { out.push('-'); }
    }
    out.trim_end_matches('-').to_owned()
}
fn generate_id(harness: &str, provider: &str, model: &str, workspace: &str, used: &HashSet<String>) -> String {
    let pair = format!("{harness}-{}-{}", sanitize(provider), sanitize(model));
    let base_name = Path::new(workspace).file_name().and_then(|n| n.to_str()).unwrap_or("workspace");
    let with_ws = format!("{pair}-{}", sanitize(base_name));
    for candidate in [harness.to_owned(), pair.clone(), with_ws.clone()] { if !used.contains(&candidate) { return candidate; } }
    (2..).map(|n| format!("{with_ws}-{n}")).find(|c| !used.contains(c)).unwrap()
}
fn profile(harness: &str, provider: &str, model: &str, command: &Path, workspace: &str, id: String) -> Value {
    let (args, label) = if harness == "pi" {
        (json!(["--print", "--provider", provider, "--model", model]), "Pi")
    } else {
        (json!(["run", "--model", format!("{provider}/{model}")]), "OpenCode")
    };
    json!({
        "id": id, "name": format!("{label} {provider}/{model}"),
        "harness": harness, "provider": provider, "model": model,
        "command": command.display().to_string(), "args": args,
        "cwd": workspace, "communication": "poll"
    })
}
fn save(path: &Path, mut root: Value, profiles: Vec<Value>, original: Option<&[u8]>) -> Result<usize, String> {
    let count = profiles.len();
    let agents = root.get_mut("agents").filter(|v| !v.is_null()).and_then(Value::as_array_mut)
        .ok_or_else(|| "registry agents is not an array".to_owned())?;
    agents.extend(profiles);
    let text = format!("{}\n", serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?);
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(parent)
        .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let temp = parent.join(format!(".agents.json.tmp-{}-{nanos}", std::process::id()));
    let write = (|| -> Result<(), String> {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp).map_err(|e| format!("cannot write {}: {e}", temp.display()))?;
        file.write_all(text.as_bytes()).and_then(|_| file.sync_all()).map_err(|e| format!("cannot write {}: {e}", temp.display()))
    })();
    if let Err(e) = write { let _ = std::fs::remove_file(&temp); return Err(e); }
    let current = match std::fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => { let _ = std::fs::remove_file(&temp); return Err(format!("cannot re-read registry: {e}")); }
    };
    if current.as_deref() != original {
        let _ = std::fs::remove_file(&temp);
        return Err("registry changed during setup; nothing was saved, please retry".into());
    }
    std::fs::rename(&temp, path).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        format!("cannot write {}: {e}", path.display())
    })?;
    Ok(count)
}

pub fn run() -> Result<(), String> {
    let path = registry_path()?;
    let cwd = std::env::current_dir().map_err(|e| format!("cannot read current directory: {e}"))?;
    let cwd = std::fs::canonicalize(&cwd).unwrap_or(cwd);
    let original = match std::fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("cannot read registry {}: {e}", path.display())),
    };
    let root = load(&path)?;
    let existing = root.get("agents").and_then(Value::as_array).cloned().unwrap_or_default();
    println!("registry: {}", path.display());
    show_existing(&existing);
    let mut lines = std::io::BufReader::new(std::io::stdin()).lines();
    let mut used_ids: HashSet<String> = existing.iter().filter_map(|a| trimmed(a, "id")).collect();
    let mut taken: Vec<(String, String, String, String)> = existing.iter().filter_map(|a| Some((trimmed(a, "harness")?, trimmed(a, "provider")?, trimmed(a, "model")?, trimmed(a, "cwd").unwrap_or_default()))).collect();
    let mut profiles: Vec<Value> = Vec::new();
    for harness in HARNESSES {
        for (provider, model, command, workspace) in choices_for(&mut lines, harness, discover(harness), &cwd) {
            let is_existing = taken.iter().any(|(h, p, m, w)| h == harness && p == &provider && m == &model && !w.is_empty() && absolute(Path::new(w), &cwd) == absolute(Path::new(&workspace), &cwd));
            if is_existing {
                println!("existing {harness} {provider}/{model} in {workspace}; adding nothing");
                continue;
            }
            let id = generate_id(harness, &provider, &model, &workspace, &used_ids);
            used_ids.insert(id.clone());
            taken.push((harness.to_owned(), provider.clone(), model.clone(), workspace.clone()));
            profiles.push(profile(harness, &provider, &model, &command, &workspace, id));
        }
    }
    if profiles.is_empty() { println!("nothing changed"); return Ok(()); }
    println!("profiles to save:");
    for profile in &profiles {
        let field = |key: &str| profile[key].as_str().unwrap_or("-");
        println!("  {} {} {}/{}", field("id"), field("harness"), field("provider"), field("model"));
    }
    if !ask_yes(&mut lines, "Save these profiles? [y/N] ") { println!("not saved; nothing was changed"); return Ok(()); }
    let count = save(&path, root, profiles, original.as_deref())?;
    println!("saved {count} profile(s) to {}", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn save_refuses_registry_changed_during_setup() {
        let dir = crate::testing::temp_dir().join(format!("setup-registry-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("agents.json");
        let original = br#"{"agents":[]}"#;
        std::fs::write(&path, original).unwrap();
        let root = load(&path).unwrap();
        let changed = br#"{"agents":[{"id":"other"}]}"#;
        std::fs::write(&path, changed).unwrap();
        assert!(save(&path, root, vec![json!({"id":"new"})], Some(original)).unwrap_err().contains("changed during setup"));
        assert_eq!(std::fs::read(&path).unwrap(), changed);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn catalog_times_out_when_descendant_keeps_stdout_open() {
        let dir = crate::testing::temp_dir().join(format!("relay-catalog-hang-{}-{}", std::process::id(), Instant::now().elapsed().as_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("pi");
        std::fs::write(&script, "#!/bin/sh\n(sleep 5) &\nprintf 'provider model\\nlocal fast-model\\n'\nexit 0\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let started = Instant::now();
        let err = catalog_with_timeout("pi", &script, Duration::from_millis(300)).unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(2), "catalog blocked {:?}", started.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
