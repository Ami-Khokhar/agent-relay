use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

fn root() -> PathBuf {
    let raw = std::env::var("AGENT_ARTIFACTS_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::var("A2A_ARTIFACTS_DIR")
                .ok()
                .filter(|s| !s.is_empty())
        });
    match raw {
        Some(s) if s == "~" => PathBuf::from(std::env::var("HOME").unwrap_or_default()),
        Some(s) if s.starts_with("~/") => {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(&s[2..])
        }
        Some(s) => s.into(),
        None => PathBuf::from(std::env::var("XDG_STATE_HOME").unwrap_or_else(|_| {
            format!("{}/.local/state", std::env::var("HOME").unwrap_or_default())
        }))
        .join("agent-relay/artifacts"),
    }
}
fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn stamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}
fn handle(s: &str) -> Result<String, String> {
    let s = s.trim().to_ascii_lowercase();
    let s = if s.is_empty() {
        "@owner".into()
    } else if s.starts_with('@') {
        s
    } else {
        format!("@{s}")
    };
    if regex::Regex::new(r"^@[a-z0-9](?:[a-z0-9._-]{0,38}[a-z0-9])?$")
        .unwrap()
        .is_match(&s)
    {
        Ok(s)
    } else {
        Err("invalid handle".into())
    }
}
fn valid(s: &str) -> bool {
    regex::Regex::new(r"^[a-z0-9][a-z0-9-]{0,63}$")
        .unwrap()
        .is_match(s)
}
struct Lock(std::fs::File);
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
fn lock() -> Result<Lock, String> {
    let p = root();
    fs::create_dir_all(&p).map_err(|e| e.to_string())?;
    for ancestor in p.ancestors() {
        if fs::symlink_metadata(ancestor)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_symlink()
        {
            return Err("artifact root contains a symlink".into());
        }
    }
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(p.join(".lock"))
        .map_err(|e| e.to_string())?;
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(Lock(f))
}
fn load(slug: &str) -> Option<Value> {
    if !valid(slug) {
        return None;
    }
    let dir = root().join(slug);
    let p = dir.join("artifact.json");
    if fs::symlink_metadata(&dir).ok()?.file_type().is_symlink()
        || fs::symlink_metadata(&p).ok()?.file_type().is_symlink()
    {
        return None;
    }
    let v: Value = serde_json::from_slice(&fs::read(p).ok()?).ok()?;
    if v["slug"] != slug || v["versions"].as_array().is_none_or(|a| a.is_empty()) {
        return None;
    }
    Some(v)
}
fn all() -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    match fs::read_dir(root()) {
        Ok(entries) => {
            for e in entries {
                let e = e.map_err(|e| e.to_string())?;
                if let Some(s) = e.file_name().to_str() {
                    if let Some(v) = load(s) {
                        out.push(v)
                    }
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    };
    out.sort_by(|a, b| {
        b["updated"]
            .as_str()
            .unwrap_or("")
            .cmp(a["updated"].as_str().unwrap_or(""))
    });
    Ok(out)
}
fn save(v: &mut Value) -> Result<(), String> {
    v["updated"] = json!(stamp());
    let slug = v["slug"].as_str().ok_or("missing slug")?;
    let dir = root().join(slug);
    let tmp = dir.join(format!(".artifact.{}.tmp", uuid::Uuid::new_v4()));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)
        .map_err(|e| e.to_string())?;
    let result = (|| {
        serde_json::to_writer_pretty(&mut f, &v).map_err(|e| e.to_string())?;
        f.write_all(b"\n").map_err(|e| e.to_string())?;
        fs::rename(&tmp, dir.join("artifact.json")).map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
fn event(c: &Value) -> &Value {
    c["replies"].as_array().and_then(|a| a.last()).unwrap_or(c)
}
fn addressed(c: &Value, h: &str) -> bool {
    c["to"].as_array().is_some_and(|a| a.iter().any(|v| v == h))
}
fn live(v: &Value) -> bool {
    v["until"].as_f64().unwrap_or(0.0) > now()
}
fn hash(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}
pub fn items(h: &str) -> Result<Vec<Value>, String> {
    let h = handle(h)?;
    let _l = lock()?;
    let mut out = vec![];
    for a in all()? {
        for c in a["comments"].as_array().into_iter().flatten() {
            if c["status"] == "resolved" || !addressed(c, &h) {
                continue;
            }
            let e = event(c);
            let ack = &c["deliveryAcks"][&h];
            if ack["eventId"] == e["id"] && !ack.is_null() || !ack.is_null() && e["author"] == h {
                continue;
            }
            let claim = &c["deliveryClaims"][&h];
            let active = (claim["eventId"] == e["id"] && live(claim)) || live(&c["claims"][&h]);
            let created = e["created"]
                .as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|d| d.timestamp_millis() as f64 / 1000.0)
                .unwrap_or(0.0);
            let reply = !std::ptr::eq(e, c);
            out.push(json!({"surface":"artifact","id":e["id"],"threadId":c["id"],"replyTo":if reply {c["id"].clone()} else {Value::Null},"author":e["author"],"body":e["body"],"created":created,"recipients":c["to"],"kind":if reply {"reply"} else {"comment"},"context":{"slug":a["slug"],"version":c["version"],"anchor":c["anchor"]},"status":"open","state":if active {"claimed"} else {"pending"},"replies":c["replies"].as_array().cloned().unwrap_or_default(),"commentId":c["id"]}));
        }
    }
    Ok(out)
}
pub fn claim(slug: &str, id: &str, h: &str, lease: u64) -> Result<Option<String>, String> {
    let h = handle(h)?;
    let _l = lock()?;
    let Some(mut a) = load(slug) else {
        return Ok(None);
    };
    for c in a["comments"].as_array_mut().into_iter().flatten() {
        if c["status"] == "resolved" || !addressed(c, &h) || event(c)["id"] != id {
            continue;
        }
        if !c["deliveryAcks"][&h].is_null()
            || live(&c["claims"][&h])
            || live(&c["deliveryClaims"][&h])
        {
            return Ok(None);
        }
        let receipt = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        if !c["deliveryClaims"].is_object() {
            c["deliveryClaims"] = json!({});
        }
        c["deliveryClaims"][&h] = json!({"eventId":id,"receiptHash":hash(&receipt),"until":now()+lease.clamp(2,300) as f64});
        save(&mut a)?;
        return Ok(Some(receipt));
    }
    Ok(None)
}
pub fn finish(slug: &str, id: &str, h: &str, receipt: &str, action: &str) -> Result<bool, String> {
    let h = handle(h)?;
    if action != "ack" && action != "release" {
        return Ok(false);
    }
    let digest = hash(receipt);
    let _l = lock()?;
    let Some(mut a) = load(slug) else {
        return Ok(false);
    };
    for c in a["comments"].as_array_mut().into_iter().flatten() {
        if event(c)["id"] != id || !addressed(c, &h) {
            continue;
        }
        let ack = &c["deliveryAcks"][&h];
        if action == "ack" && ack["eventId"] == id && ack["receiptHash"] == digest {
            return Ok(true);
        }
        let claim = &c["deliveryClaims"][&h];
        if claim["eventId"] != id || !live(claim) || claim["receiptHash"] != digest {
            return Ok(false);
        }
        c["deliveryClaims"].as_object_mut().unwrap().remove(&h);
        if action == "ack" {
            if !c["deliveryAcks"].is_object() {
                c["deliveryAcks"] = json!({})
            }
            c["deliveryAcks"][&h] = json!({"eventId":id,"receiptHash":digest});
        }
        save(&mut a)?;
        return Ok(true);
    }
    Ok(false)
}
