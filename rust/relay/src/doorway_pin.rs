//! The owner's pin of one worker contract, equal byte for byte to `registry_pin` in
//! src/native_worker.py, and the admission rules of POST /v1/doorway-tasks.
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

/// The agent as `load_registry` in src/server.py holds it, which is what Python hashes. `raw` is
/// the entry as the registry file gives it, `loaded` the same entry after this relay checked it.
pub(crate) fn python_entry(
    raw: &Value,
    loaded: &Map<String, Value>,
    roles: &Map<String, Value>,
) -> Value {
    let mut entry = raw.as_object().cloned().unwrap_or_default();
    for key in ["type", "communication", "capabilities", "model", "tags"] {
        if let Some(value) = loaded.get(key) {
            entry.insert(key.into(), value.clone());
        }
    }
    entry.entry("args").or_insert_with(|| json!([]));
    let declared = loaded.get("roles").cloned().unwrap_or_else(|| json!([]));
    let specs: Vec<&Value> = declared
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| roles.get(r.as_str()?))
        .collect();
    entry.insert("_roles".into(), json!(specs));
    entry.insert(
        "_role".into(),
        loaded.get("_role").cloned().unwrap_or(Value::Null),
    );
    entry.insert("roles".into(), declared);
    entry.remove("role");
    Value::Object(entry)
}

fn has_float(value: &Value) -> bool {
    match value {
        Value::Number(n) => n.is_f64(),
        Value::Array(items) => items.iter().any(has_float),
        Value::Object(map) => map.values().any(has_float),
        _ => false,
    }
}

fn executable(path: &Path) -> bool {
    let Ok(name) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `name` is a NUL-terminated string that outlives the call.
    path.is_file() && unsafe { libc::access(name.as_ptr(), libc::X_OK) } == 0
}

fn identity(agent: &Value) -> Result<(Value, String), String> {
    if !matches!(agent["type"].as_str(), Some("command" | "stdio")) {
        return Err("doorway supports command and stdio agents only".into());
    }
    let command = agent["command"]
        .as_str()
        .filter(|c| !c.is_empty())
        .ok_or("agent command is missing")?;
    // As `shutil.which`: a bare name is searched on PATH, anything with a slash is taken as written.
    let found = if command.contains('/') {
        Some(PathBuf::from(command))
    } else {
        std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(command))
                .find(|p| executable(p))
        })
    };
    let path = found.ok_or("agent executable cannot be resolved")?;
    let path = std::fs::canonicalize(path)
        .map_err(|e| format!("agent executable cannot be resolved: {e}"))?;
    if !executable(&path) {
        return Err("agent executable is not an executable file".into());
    }
    let fail = |e: std::io::Error| format!("cannot read agent executable: {e}");
    let mut file = std::fs::File::open(&path).map_err(fail)?;
    let info = file.metadata().map_err(fail)?;
    let mut digest = Sha256::new();
    let mut chunk = vec![0; 1 << 20];
    loop {
        let n = file.read(&mut chunk).map_err(fail)?;
        if n == 0 {
            break;
        }
        digest.update(&chunk[..n]);
    }
    let path = path.to_str().ok_or("agent executable path is not UTF-8")?;
    let mtime = info.mtime() * 1_000_000_000 + info.mtime_nsec();
    Ok((
        json!({"sha256":format!("{:x}", digest.finalize()),"path":path,"device":info.dev(),"inode":info.ino(),"size":info.size(),"mtimeNs":mtime}),
        path.to_owned(),
    ))
}

/// The pin of a loaded agent in `cwd`, and the executable path it covers.
pub(crate) fn pin(agent: &Value, cwd: &str) -> Result<(String, String), String> {
    let real = Path::new(cwd);
    if !real.is_absolute() || !real.is_dir() {
        return Err("cwd must be an existing absolute directory".into());
    }
    let real = std::fs::canonicalize(real).map_err(|e| format!("cwd cannot be resolved: {e}"))?;
    if real == Path::new("/") {
        return Err("root is not a doorway workspace".into());
    }
    let (identity, path) = identity(agent)?;
    let mut entry = agent["_pinEntry"].clone();
    // Rust and Python print some non-integer numbers differently, so their hashes would differ.
    if has_float(&entry) {
        return Err("agent entry holds a non-integer number, which the native relay cannot pin as Python does".into());
    }
    entry["command"] = identity;
    entry["cwd"] = json!(real.to_str().ok_or("cwd is not UTF-8")?);
    Ok((
        crate::doorway_read::fingerprint(&json!({"registry":entry}))?,
        path,
    ))
}

/// Why a doorway submission is refused before its pin is compared, or None.
pub(crate) fn admission_refusal(
    agent: &Value,
    request: &Map<String, Value>,
) -> Option<&'static str> {
    const FIELDS: [&str; 8] = [
        "agentId",
        "input",
        "requestId",
        "cwd",
        "readOnly",
        "doorwayPin",
        "doorwayAuto",
        "doorwayState",
    ];
    if request.keys().any(|k| !FIELDS.contains(&k.as_str())) {
        return Some("unsupported doorway fields");
    }
    let pin = request.get("doorwayPin").and_then(Value::as_str);
    let auto = request.get("doorwayAuto").and_then(Value::as_bool);
    if !pin.is_some_and(|p| {
        p.len() == 64
            && p.bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    }) || request.get("readOnly") != Some(&json!(true))
        || !request
            .get("cwd")
            .and_then(Value::as_str)
            .is_some_and(|c| Path::new(c).is_absolute())
        || auto.is_none()
    {
        return Some(
            "doorwayPin, absolute cwd, readOnly true and boolean doorwayAuto are required",
        );
    }
    if auto != Some(true) {
        return None;
    }
    let state = std::env::var("AGENT_RELAY_DOORWAY_STATE").unwrap_or_default();
    let real = std::fs::canonicalize(&state)
        .ok()
        .filter(|p| Path::new(&state).is_absolute() && p.is_dir());
    if real.is_none()
        || real.as_deref().and_then(Path::to_str)
            != request.get("doorwayState").and_then(Value::as_str)
    {
        return Some("configure protected doorway state");
    }
    if agent["readOnly"]["sandbox"] != true {
        return Some("doorwayAuto requires a command or stdio profile with readOnly sandbox true");
    }
    Some("doorwayAuto needs a sandboxed run, which the native relay does not yet give doorway tasks")
}

/// Runs a pinned task, unless the worker changed while it was queued. It launches the resolved
/// executable the pin covered, and gives it no worker capability.
pub(crate) fn run(mut agent: Value, task: &Value, expected: &str, cancel: &AtomicBool) -> Value {
    match pin(&agent, task["cwd"].as_str().unwrap_or("")) {
        Ok((actual, path)) if actual == expected => {
            agent["command"] = json!(path);
            crate::adapter::run(&agent, task, "", cancel)
        }
        _ => {
            json!({"status":"failed","output":"","error":"doorway_policy_mismatch: registry changed while queued"})
        }
    }
}
