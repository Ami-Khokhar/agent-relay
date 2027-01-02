use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
    path::{Path, PathBuf},
    sync::OnceLock,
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
pub(crate) fn handle(s: &str) -> Result<String, String> {
    let s = s.trim().to_ascii_lowercase();
    let s = if s.is_empty() {
        "@owner".into()
    } else if s.starts_with('@') {
        s
    } else {
        format!("@{s}")
    };
    static HANDLE: OnceLock<regex::Regex> = OnceLock::new();
    if HANDLE
        .get_or_init(|| regex::Regex::new(r"^@[a-z0-9](?:[a-z0-9._-]{0,38}[a-z0-9])?$").unwrap())
        .is_match(&s)
    {
        Ok(s)
    } else {
        Err("invalid handle".into())
    }
}
fn valid(s: &str) -> bool {
    static SLUG: OnceLock<regex::Regex> = OnceLock::new();
    SLUG.get_or_init(|| regex::Regex::new(r"^[a-z0-9][a-z0-9-]{0,63}$").unwrap())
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
    for ancestor in p.ancestors().filter(|a| !a.as_os_str().is_empty()) {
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
fn load(root: &Path, slug: &str) -> Option<Value> {
    if !valid(slug) {
        return None;
    }
    let dir = root.join(slug);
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
fn all(root: &Path) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    match fs::read_dir(root) {
        Ok(entries) => {
            for e in entries {
                let e = e.map_err(|e| e.to_string())?;
                if let Some(s) = e.file_name().to_str() {
                    if let Some(v) = load(root, s) {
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
pub fn artifacts() -> Result<Vec<Value>, String> {
    let _l = lock()?;
    let mut result = all(&root())?;
    for artifact in &mut result {
        let presence = artifact["presence"].clone();
        if let Some(comments) = artifact["comments"].as_array_mut() {
            for comment in comments {
                decorate(comment, &presence);
            }
        }
    }
    Ok(result)
}
fn decorate(comment: &mut Value, presence: &Value) {
    let claims = comment["claims"]
        .as_object()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, c)| live(c))
        .collect::<serde_json::Map<_, _>>();
    let targets = comment["to"].as_array().cloned().unwrap_or_default();
    let handles: Vec<String> = if targets.is_empty() {
        claims.keys().cloned().collect()
    } else {
        targets
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect()
    };
    let mut delivery = Vec::new();
    for h in handles {
        let is_live = presence[&h]["leaseUntil"].as_f64().unwrap_or(0.0) > now();
        let native = claims.get(&h);
        let transport = &comment["deliveryClaims"][&h];
        let claim = native.or_else(|| {
            if live(transport) {
                Some(transport)
            } else {
                None
            }
        });
        let state = if targets.is_empty() {
            "claimed"
        } else if comment["status"] == "resolved" || !comment["deliveryAcks"][&h].is_null() {
            "resolved"
        } else if claim.is_some() {
            "claimed"
        } else if is_live {
            "queued"
        } else {
            "waiting"
        };
        delivery.push(json!({"handle":h,"state":state,"live":is_live,"session":claim.map(|v|v["session"].clone()),"at":claim.map(|v|v["at"].clone())}));
    }
    if let Some(obj) = comment.as_object_mut() {
        obj.remove("deliveryClaims");
        obj.remove("deliveryAcks");
        obj.insert("claims".into(), Value::Object(claims));
        obj.insert("delivery".into(), json!(delivery));
    }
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
    for a in all(&root())? {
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
    let Some(mut a) = load(&root(), slug) else {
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
    let Some(mut a) = load(&root(), slug) else {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_delivery_hides_receipts_and_reports_states() {
        let future = now() + 60.0;
        let mut c = json!({"to":["@a","@b","@c"],"status":"open",
            "claims":{"@a":{"until":future,"session":"s"},"@old":{"until":0}},
            "deliveryClaims":{"@b":{"until":future,"receiptHash":"secret"}},
            "deliveryAcks":{"@c":{"receiptHash":"secret"}}});
        decorate(&mut c, &json!({"@b":{"leaseUntil":future}}));
        assert!(c.get("deliveryClaims").is_none());
        assert!(c.get("deliveryAcks").is_none());
        assert!(c["claims"].get("@old").is_none());
        assert_eq!(c["delivery"][0]["state"], "claimed");
        assert_eq!(c["delivery"][1]["state"], "claimed");
        assert_eq!(c["delivery"][2]["state"], "resolved");
        assert!(c["delivery"][1]["live"].as_bool().unwrap());
        assert!(!c.to_string().contains("secret"));
    }

    #[test]
    fn broadcast_only_reports_live_native_claims() {
        let mut c = json!({"claims":{"@a":{"until":now()+60.0},"@b":{"until":0}}});
        decorate(&mut c, &json!({}));
        assert_eq!(c["delivery"].as_array().unwrap().len(), 1);
        assert_eq!(c["delivery"][0]["handle"], "@a");
    }
}
