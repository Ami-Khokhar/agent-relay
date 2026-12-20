//! Validate supported per-user service definitions without executing them.
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub(crate) const LIMIT: u64 = 64 * 1024;
pub(crate) const LABEL: &str = "com.agent-relay";

pub(crate) fn read_definition(path: &Path) -> Result<Vec<u8>, String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| "cannot open plain service definition")?;
    let meta = file
        .metadata()
        .map_err(|_| "cannot inspect service definition")?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
        return Err("service definition must be a user-owned, non-writable regular file".into());
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read service definition")?;
    if bytes.len() as u64 > LIMIT {
        return Err("service definition is oversized".into());
    }
    Ok(bytes)
}
pub(crate) fn resolve(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err("expected absolute path".into());
    }
    let mut probe = path;
    let mut tail = Vec::new();
    while !probe.exists() {
        tail.push(probe.file_name().ok_or("invalid path")?.to_os_string());
        probe = probe.parent().ok_or("invalid path")?;
    }
    let mut out = fs::canonicalize(probe).map_err(|_| "cannot resolve path")?;
    for part in tail.iter().rev() {
        out.push(part);
    }
    Ok(out)
}
fn check_env(name: &str, value: &str, root: &Path) -> Result<(), String> {
    let is_path_list = name.to_ascii_uppercase().contains("PATH");
    let values: Vec<&str> = if is_path_list {
        value.split(':').collect()
    } else {
        vec![value]
    };
    for candidate in values {
        if Path::new(candidate).is_absolute() && resolve(Path::new(candidate))?.starts_with(root) {
            return Err(format!(
                "service environment {name} resolves inside checkout"
            ));
        }
    }
    Ok(())
}

fn validate_args(args: &[String], working: &str, root: &Path) -> Result<(), String> {
    if working.trim_end_matches('/')
        != root
            .to_str()
            .ok_or("invalid checkout path")?
            .trim_end_matches('/')
    {
        return Err("service working directory differs from checkout".into());
    }
    if args.is_empty()
        || args.len() > 2
        || args.iter().any(|a| {
            a.is_empty()
                || a.contains("sudo")
                || a == "-c"
                || ["sh", "bash", "dash", "zsh", "ksh", "csh", "tcsh", "fish"].contains(
                    &Path::new(a)
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_lowercase()
                        .as_str(),
                )
        })
    {
        return Err("unsupported service command or wrapper".into());
    }
    let script = root.join("src/server.py");
    let supplied = Path::new(args.last().unwrap());
    if !supplied.is_absolute() || resolve(supplied)? != script {
        return Err("service does not run this checkout's relay script".into());
    }
    if args.len() == 2 {
        let interpreter = Path::new(&args[0]);
        if !interpreter.is_absolute()
            || !interpreter
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase()
                .contains("python")
        {
            return Err("service requires an absolute Python interpreter".into());
        }
        let meta = fs::metadata(interpreter).map_err(|_| "cannot inspect Python interpreter")?;
        if !meta.is_file() || meta.mode() & 0o111 == 0 || resolve(interpreter)?.starts_with(root) {
            return Err("unsafe Python interpreter".into());
        }
    }
    Ok(())
}
// Parse the quoting accepted for this restricted command and environment subset.
fn split_words(input: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut chars = input.chars();
    let mut quote = None;
    let mut started = false;
    while let Some(ch) = chars.next() {
        if ch.is_control() {
            return None;
        }
        match (quote, ch) {
            (None, '\\') => {
                word.push(chars.next()?);
                started = true;
            }
            (None, '\'' | '"') => {
                quote = Some(ch);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            (Some(q), c) if q == c => quote = None,
            (Some('"'), '\\') => {
                let next = chars.next()?;
                if next != '"' && next != '\\' {
                    word.push('\\');
                }
                word.push(next);
            }
            (_, c) => {
                word.push(c);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    if started {
        words.push(word);
    }
    Some(words)
}
pub(crate) fn systemd(raw: &[u8], root: &Path) -> Result<(), String> {
    let text = std::str::from_utf8(raw).map_err(|_| "unit is not UTF-8")?;
    let mut sections = HashSet::new();
    let mut section = String::new();
    let mut values = HashMap::new();
    let mut env = Vec::new();
    let mut pending = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !pending.is_empty() {
                return Err("empty continuation line".into());
            }
            continue;
        }
        if trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        let joined = format!("{pending}{line}");
        if let Some(part) = joined.strip_suffix('\\') {
            pending = format!("{part} ");
            continue;
        }
        pending.clear();
        let line = joined.trim();
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].to_string();
            if !["Unit", "Service", "Install"].contains(&section.as_str())
                || !sections.insert(section.clone())
            {
                return Err("unsupported or duplicate unit section".into());
            }
            continue;
        }
        let (key, value) = line.split_once('=').ok_or("invalid unit directive")?;
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        let allowed = match section.as_str() {
            "Service" => [
                "execstart",
                "workingdirectory",
                "environment",
                "restart",
                "restartsec",
                "type",
            ]
            .contains(&key.as_str()),
            "Unit" => ["description", "after"].contains(&key.as_str()),
            "Install" => key == "wantedby",
            _ => false,
        };
        if !allowed {
            return Err("unsupported service directive".into());
        }
        if section == "Service" && key == "environment" {
            if value.is_empty() {
                env.clear();
            } else {
                env.push(value.to_string());
            }
            continue;
        }
        if values
            .insert((section.clone(), key), value.to_string())
            .is_some()
        {
            return Err("duplicate service directive".into());
        }
    }
    if !pending.is_empty() {
        return Err("unfinished unit continuation".into());
    }
    let get = |key: &str| {
        values
            .get(&("Service".to_owned(), key.to_owned()))
            .map(String::as_str)
            .ok_or("missing service directive")
    };
    let args = split_words(get("execstart")?).ok_or("invalid service command")?;
    let working = get("workingdirectory")?;
    if args.iter().any(|arg| arg.contains(['$', '%'])) || working.contains(['$', '%']) {
        return Err("systemd command contains unsupported expansion".into());
    }
    validate_args(&args, working, root)?;
    for assignment in env {
        if assignment.contains(['$', '%']) {
            return Err("systemd environment contains unsupported expansion".into());
        }
        for token in split_words(&assignment).ok_or("invalid service environment")? {
            let (name, value) = token
                .split_once('=')
                .ok_or("invalid service environment assignment")?;
            check_env(name, value, root)?;
        }
    }
    Ok(())
}
pub(crate) fn plist(value: &Value, root: &Path) -> Result<(), String> {
    let obj = value.as_object().ok_or("invalid property list")?;
    if obj.keys().any(|key| {
        ![
            "Label",
            "Program",
            "ProgramArguments",
            "WorkingDirectory",
            "EnvironmentVariables",
            "RunAtLoad",
            "KeepAlive",
            "StandardOutPath",
            "StandardErrorPath",
            "ProcessType",
        ]
        .contains(&key.as_str())
    }) || value["Label"] != LABEL
    {
        return Err("unsupported launchd definition".into());
    }
    let args = match obj.get("ProgramArguments") {
        Some(v) => v
            .as_array()
            .ok_or("invalid ProgramArguments")?
            .iter()
            .map(|v| {
                v.as_str()
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
                    .ok_or("invalid program argument")
            })
            .collect::<Result<Vec<_>, _>>()?,
        None => vec![value["Program"]
            .as_str()
            .ok_or("missing launchd program")?
            .to_owned()],
    };
    if let Some(program) = obj.get("Program") {
        if program.as_str() != args.first().map(String::as_str)
            || !Path::new(program.as_str().unwrap_or("")).is_absolute()
        {
            return Err("launchd Program does not match arguments".into());
        }
    }
    validate_args(
        &args,
        value["WorkingDirectory"]
            .as_str()
            .ok_or("missing working directory")?,
        root,
    )?;
    if let Some(env) = obj.get("EnvironmentVariables") {
        for (key, value) in env.as_object().ok_or("invalid launchd environment")? {
            let val = value.as_str().ok_or("invalid launchd environment")?;
            let upper = key.to_uppercase();
            if upper.contains("PATH") || upper.contains("CONFIG") || upper.contains("RELAY") {
                check_env(key, val, root)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, os::unix::fs::PermissionsExt};
    #[test]
    fn validates_systemd_and_launchd_without_exposing_environment() {
        let root = std::env::temp_dir().join(format!("relay-definition-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/server.py"), "fixture").unwrap();
        let unit=format!("[Service]\nWorkingDirectory={}\nExecStart=/usr/bin/python3 {}/src/server.py\nEnvironment=TOKEN=secret\n",root.display(),root.display());
        assert!(systemd(unit.as_bytes(), &root).is_ok());
        assert!(systemd(format!("{unit}ExecStartPre=/bin/false\n").as_bytes(), &root).is_err());
        assert!(systemd(
            format!("{unit}Environment=CONFIG={}/secret\n", root.display()).as_bytes(),
            &root
        )
        .is_err());
        let definition = json!({"Label":"com.agent-relay","ProgramArguments":["/usr/bin/python3",root.join("src/server.py")],"WorkingDirectory":root,"EnvironmentVariables":{"RELAY_TOKEN":"secret"}});
        assert!(plist(&definition, &root).is_ok());
        let mut invalid = definition;
        invalid["Program"] = json!("/bin/sh");
        assert!(plist(&invalid, &root).is_err());
        let file = root.join("service");
        fs::write(&file, unit).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(read_definition(&file).is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn word_parser_handles_quotes_and_rejects_unfinished_input() {
        assert_eq!(
            split_words("one 'two three' \"four five\""),
            Some(vec!["one".into(), "two three".into(), "four five".into()])
        );
        assert!(split_words("'unterminated").is_none());
    }
}
