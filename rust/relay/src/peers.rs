use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}
fn state_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("AGENT_RELAY_STATE_DIR").or_else(|| std::env::var_os("A2A_RELAY_STATE_DIR")).unwrap_or_else(|| ".".into()))
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn hmac_sha256(key: &[u8], message: &[u8]) -> Vec<u8> {
    let mut block = [0u8; 64];
    if key.len() > 64 { block[..32].copy_from_slice(&Sha256::digest(key)); } else { block[..key.len()].copy_from_slice(key); }
    let mut inner = block.iter().map(|b| b ^ 0x36).collect::<Vec<_>>();
    inner.extend_from_slice(message);
    let mut outer = block.iter().map(|b| b ^ 0x5c).collect::<Vec<_>>();
    outer.extend_from_slice(&Sha256::digest(inner));
    Sha256::digest(outer).to_vec()
}
fn random_hex() -> Result<String, String> {
    let mut buf = [0u8; 16];
    getrandom(&mut buf)?;
    Ok(hex(&buf))
}
fn getrandom(buf: &mut [u8]) -> Result<(), String> {
    use std::io::Read;
    fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(buf)).map_err(|e| e.to_string())
}
fn valid_device(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit())
}
fn private_url(url: &str) -> bool {
    url::Url::parse(url).ok().is_some_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.username().is_empty()
            && u.password().is_none()
            && u.host_str().is_some_and(|host| {
                host == "localhost"
                    || host.parse::<std::net::IpAddr>().ok().is_some_and(|ip| match ip {
                        std::net::IpAddr::V4(v) => v.is_loopback() || v.is_private() || v.octets()[0] == 100 && (v.octets()[1] & 0xc0) == 64,
                        std::net::IpAddr::V6(v) => v.is_loopback(),
                    })
            })
    })
}
fn pair_secret(nonce: &str, a: &str, b: &str) -> String {
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    hex(&hmac_sha256(nonce.as_bytes(), format!("{lo}:{hi}").as_bytes()))
}

pub fn ensure_device(dir: &Path) -> Result<String, String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join("device-id");
    match OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&path) {
        Ok(mut f) => {
            let id = random_hex()?;
            f.write_all(id.as_bytes()).map_err(|e| e.to_string())?;
            Ok(id)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => device_id(dir),
        Err(e) => Err(e.to_string()),
    }
}
pub fn device_id(dir: &Path) -> Result<String, String> {
    let id = fs::read_to_string(dir.join("device-id")).map_err(|e| e.to_string())?;
    let id = id.trim();
    if !valid_device(id) { return Err("device id is corrupt".into()); }
    Ok(id.to_owned())
}

pub struct Store {
    db: Mutex<Connection>,
}
impl Store {
    pub fn open(dir: &Path) -> Result<Self, String> {
        let path = dir.join("peers.sqlite3");
        OpenOptions::new().create(true).truncate(false).custom_flags(libc::O_NOFOLLOW).write(true).mode(0o600).open(&path).map_err(|e| e.to_string())?;
        let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NOFOLLOW).map_err(|e| e.to_string())?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS offers (nonce TEXT PRIMARY KEY, expires_at REAL NOT NULL); CREATE TABLE IF NOT EXISTS peers (device_id TEXT PRIMARY KEY, url TEXT NOT NULL, secret TEXT NOT NULL, permissions TEXT NOT NULL, projects TEXT NOT NULL, confirmed INTEGER NOT NULL DEFAULT 0, remote_confirmed INTEGER NOT NULL DEFAULT 0, revoked_at REAL, paired_at REAL);").map_err(|e| e.to_string())?;
        Ok(Self { db: Mutex::new(db) })
    }
    pub fn offer(&self) -> Result<Value, String> {
        let nonce = random_hex()?;
        let expires = now() + 300.0;
        self.db.lock().map_err(|e| e.to_string())?.execute("INSERT INTO offers (nonce, expires_at) VALUES (?1,?2)", params![nonce, expires]).map_err(|e| e.to_string())?;
        Ok(json!({"deviceId": device_id(&state_dir())?, "nonce": nonce, "expiresAt": expires}))
    }
    fn take_offer(&self, nonce: &str) -> Result<bool, String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let expires: Option<f64> = db.query_row("SELECT expires_at FROM offers WHERE nonce=?1", [nonce], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
        Ok(expires.is_some_and(|t| t > now()))
    }
    pub fn remember(&self, device: &str, url: &str, nonce: &str, permissions: &Value, projects: &Value, confirmed: bool) -> Result<(), String> {
        if !valid_device(device) { return Err("invalid_device".into()); }
        let secret = pair_secret(nonce, &device_id(&state_dir())?, device);
        self.db.lock().map_err(|e| e.to_string())?.execute(
            "INSERT INTO peers (device_id, url, secret, permissions, projects, confirmed, remote_confirmed, paired_at) VALUES (?1,?2,?3,?4,?5,?6,0,?7) ON CONFLICT(device_id) DO UPDATE SET url=excluded.url, secret=excluded.secret, permissions=excluded.permissions, projects=excluded.projects, confirmed=MAX(peers.confirmed, excluded.confirmed), revoked_at=NULL",
            params![device, url, secret, permissions.to_string(), projects.to_string(), confirmed as i64, now()],
        ).map_err(|e| e.to_string())?;
        Ok(())
    }
    pub fn confirm(&self, device: &str) -> Result<Value, String> {
        let n = self.db.lock().map_err(|e| e.to_string())?.execute("UPDATE peers SET confirmed=1 WHERE device_id=?1 AND revoked_at IS NULL", [device]).map_err(|e| e.to_string())?;
        if n == 0 { return Err("not_found".into()); }
        self.view(device)
    }
    pub fn mark_remote(&self, device: &str) -> Result<(), String> {
        self.db.lock().map_err(|e| e.to_string())?.execute("UPDATE peers SET remote_confirmed=1 WHERE device_id=?1", [device]).map_err(|e| e.to_string())?;
        Ok(())
    }
    pub fn revoke(&self, device: &str) -> Result<bool, String> {
        self.db.lock().map_err(|e| e.to_string())?.execute("UPDATE peers SET revoked_at=?1, confirmed=0 WHERE device_id=?2", params![now(), device]).map(|n| n > 0).map_err(|e| e.to_string())
    }
    pub fn view(&self, device: &str) -> Result<Value, String> {
        self.db.lock().map_err(|e| e.to_string())?.query_row("SELECT device_id, url, permissions, projects, confirmed, remote_confirmed, revoked_at FROM peers WHERE device_id=?1", [device], |r| {
            Ok(json!({"deviceId": r.get::<_, String>(0)?, "url": r.get::<_, String>(1)?, "permissions": serde_json::from_str::<Value>(&r.get::<_, String>(2)?).unwrap_or(json!([])), "projects": serde_json::from_str::<Value>(&r.get::<_, String>(3)?).unwrap_or(json!([])), "confirmed": r.get::<_, i64>(4)? != 0, "remoteConfirmed": r.get::<_, i64>(5)? != 0, "revoked": r.get::<_, Option<f64>>(6)?.is_some()}))
        }).map_err(|e| e.to_string())
    }
    pub fn list(&self) -> Result<Vec<Value>, String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let mut stmt = db.prepare("SELECT device_id FROM peers ORDER BY paired_at").map_err(|e| e.to_string())?;
        let ids = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
        drop(stmt);
        drop(db);
        ids.into_iter().map(|id| self.view(&id)).collect()
    }
    pub fn authenticate(&self, device: &str, mac: &str, method: &str, path: &str, body: &str) -> Result<Value, String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        let row: Option<(String, String, String, i64, i64, Option<f64>)> = db.query_row("SELECT secret, permissions, projects, confirmed, remote_confirmed, revoked_at FROM peers WHERE device_id=?1", [device], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))).optional().map_err(|e| e.to_string())?;
        let Some((secret, permissions, projects, confirmed, remote, revoked)) = row else { return Err("unauthorized".into()); };
        if revoked.is_some() || confirmed == 0 || remote == 0 { return Err("unauthorized".into()); }
        let expect = hex(&hmac_sha256(secret.as_bytes(), format!("{method}\n{path}\n{body}").as_bytes()));
        if expect != mac { return Err("unauthorized".into()); }
        Ok(json!({"deviceId": device, "permissions": serde_json::from_str::<Value>(&permissions).unwrap_or(json!([])), "projects": serde_json::from_str::<Value>(&projects).unwrap_or(json!([]))}))
    }
    pub fn allows(peer: &Value, permission: &str, project: Option<&str>) -> bool {
        let permitted = peer["permissions"].as_array().is_some_and(|rows| rows.iter().any(|v| v.as_str() == Some(permission)));
        let scoped = match project {
            None => true,
            Some(project) => peer["projects"].as_array().is_some_and(|rows| rows.iter().any(|v| v.as_str() == Some(project))),
        };
        permitted && scoped
    }
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);
pub fn store() -> Result<std::sync::MutexGuard<'static, Option<Store>>, String> {
    let mut guard = STORE.lock().map_err(|e| e.to_string())?;
    if guard.is_none() { *guard = Some(Store::open(&state_dir())?); }
    Ok(guard)
}

fn peer_post(url: &str, path: &str, body: &Value) -> Result<Value, String> {
    let target = format!("{}{path}", url.trim_end_matches('/'));
    ureq::post(&target).set("Content-Type", "application/json").send_string(&body.to_string()).map_err(|e| e.to_string()).and_then(|r| r.into_json().map_err(|e| e.to_string()))
}

pub fn sign(secret: &str, method: &str, path: &str, body: &str) -> String {
    hex(&hmac_sha256(secret.as_bytes(), format!("{method}\n{path}\n{body}").as_bytes()))
}

pub fn route_owner(method: &str, path: &str, body: &Value, is_owner: bool) -> (u16, Value) {
    if !is_owner { return (403, json!({"error":"forbidden"})); }
    let Ok(guard) = store() else { return (500, json!({"error":"peers_unavailable"})); };
    let Some(store) = guard.as_ref() else { return (500, json!({"error":"peers_unavailable"})); };
    if path == "/v1/peers/offers" && method == "POST" {
        match store.offer() { Ok(v) => (200, v), Err(e) => (500, json!({"error":"peers_unavailable","message":e})) }
    } else if path == "/v1/peers" && method == "GET" {
        match store.list() { Ok(peers) => (200, json!({"deviceId": device_id(&state_dir()).ok(), "peers": peers})), Err(e) => (500, json!({"error":"peers_unavailable","message":e})) }
    } else if path == "/v1/peers/join" && method == "POST" {
        let peer_url = body.get("peerUrl").and_then(Value::as_str).unwrap_or("");
        let nonce = body.get("nonce").and_then(Value::as_str).unwrap_or("");
        if !private_url(peer_url) || nonce.len() != 32 { return (400, json!({"error":"invalid_request","message":"peerUrl must be a private or loopback address"})); }
        let permissions = body.get("permissions").cloned().unwrap_or(json!(["events.read"]));
        let projects = body.get("projects").cloned().unwrap_or(json!([]));
        let local = match device_id(&state_dir()) { Ok(id) => id, Err(e) => return (500, json!({"error":e})) };
        let local_url = body.get("localUrl").and_then(Value::as_str).unwrap_or("");
        match peer_post(peer_url, "/v1/peer/pair", &json!({"nonce": nonce, "deviceId": local, "url": local_url, "permissions": permissions, "projects": projects})) {
            Ok(remote) => {
                let remote_id = remote["deviceId"].as_str().unwrap_or("");
                if let Err(e) = store.remember(remote_id, peer_url, nonce, &permissions, &projects, false) {
                    return (400, json!({"error": e}));
                }
                (200, json!({"peer": store.view(remote_id).ok(), "remote": remote}))
            }
            Err(e) => (502, json!({"error":"peer_unreachable","message":e})),
        }
    } else if let Some(id) = path.strip_prefix("/v1/peers/").and_then(|p| p.strip_suffix("/confirm")) {
        match store.confirm(id) {
            Ok(view) => {
                let url = view["url"].as_str().unwrap_or("");
                let local = device_id(&state_dir()).unwrap_or_default();
                let raw = json!({"deviceId": local}).to_string();
                if let Ok(secret) = store.db.lock().map_err(|e| e.to_string()).and_then(|db| db.query_row("SELECT secret FROM peers WHERE device_id=?1", [id], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())) {
                    let mac = sign(&secret, "POST", "/v1/peer/confirm", &raw);
                    let _ = ureq::post(&format!("{}/v1/peer/confirm", url.trim_end_matches('/'))).set("Content-Type", "application/json").set("Authorization", &format!("Peer {local}:{mac}")).send_string(&raw);
                }
                let _ = store.mark_remote(id);
                (200, store.view(id).unwrap_or(view))
            }
            Err(_) => (404, json!({"error":"not_found"})),
        }
    } else if let Some(id) = path.strip_prefix("/v1/peers/").and_then(|p| p.strip_suffix("/revoke")) {
        match store.revoke(id) {
            Ok(true) => (200, json!({"ok":true,"deviceId":id,"revoked":true})),
            Ok(false) => (404, json!({"error":"not_found"})),
            Err(e) => (500, json!({"error":"peers_unavailable","message":e})),
        }
    } else {
        (404, json!({"error":"not_found"}))
    }
}

pub fn route_peer(method: &str, path: &str, body: &Value, auth_header: Option<&str>, raw: &str, engine: &std::sync::Arc<crate::engine::Engine>) -> (u16, Value) {
    let Ok(guard) = store() else { return (500, json!({"error":"peers_unavailable"})); };
    let Some(store) = guard.as_ref() else { return (500, json!({"error":"peers_unavailable"})); };
    if path == "/v1/peer/pair" && method == "POST" {
        let nonce = body.get("nonce").and_then(Value::as_str).unwrap_or("");
        let device = body.get("deviceId").and_then(Value::as_str).unwrap_or("");
        let url = body.get("url").and_then(Value::as_str).unwrap_or("");
        if !store.take_offer(nonce).unwrap_or(false) { return (401, json!({"error":"unauthorized"})); }
        let permissions = body.get("permissions").cloned().unwrap_or(json!(["events.read"]));
        let projects = body.get("projects").cloned().unwrap_or(json!([]));
        if store.remember(device, url, nonce, &permissions, &projects, false).is_err() {
            return (400, json!({"error":"invalid_device"}));
        }
        return (200, json!({"deviceId": device_id(&state_dir()).ok()}));
    }
    if path == "/v1/peer/confirm" && method == "POST" {
        let Some(header) = auth_header.and_then(|h| h.strip_prefix("Peer ")) else { return (401, json!({"error":"unauthorized"})); };
        let Some((device, mac)) = header.split_once(':') else { return (401, json!({"error":"unauthorized"})); };
        let secret: Result<String, _> = store.db.lock().map_err(|e| e.to_string()).and_then(|db| db.query_row("SELECT secret FROM peers WHERE device_id=?1 AND revoked_at IS NULL", [device], |r| r.get(0)).map_err(|e| e.to_string()));
        if secret.ok().filter(|secret| sign(secret, method, path, raw) == mac).is_none() {
            return (401, json!({"error":"unauthorized"}));
        }
        let _ = store.mark_remote(device);
        return (200, json!({"ok":true}));
    }
    let Some(header) = auth_header.and_then(|h| h.strip_prefix("Peer ")) else { return (401, json!({"error":"unauthorized"})); };
    let Some((device, mac)) = header.split_once(':') else { return (401, json!({"error":"unauthorized"})); };
    let authenticated = store.authenticate(device, mac, method, path, raw);
    drop(guard);
    match authenticated {
        Ok(peer) => {
            if path == "/v1/peer/ping" && method == "POST" {
                (200, json!({"ok":true,"deviceId": device_id(&state_dir()).ok(), "peer": peer["deviceId"]}))
            } else if path == "/v1/peer/deliver" && method == "POST" {
                crate::peer_delivery::deliver(&peer, body)
            } else if path == "/v1/peer/tasks" && method == "POST" {
                crate::remote_tasks::accept_peer_task(engine, &peer, body)
            } else if path == "/v1/peer/cancel" && method == "POST" {
                crate::remote_tasks::accept_cancel(engine, body)
            } else if path == "/v1/peer/events" && method == "POST" {
                let project = body.get("projectId").and_then(Value::as_str);
                if !Store::allows(&peer, "events.read", project) {
                    (403, json!({"error":"forbidden"}))
                } else {
                    (200, json!({"ok":true,"projectId": project}))
                }
            } else {
                (404, json!({"error":"not_found"}))
            }
        }
        Err(_) => (401, json!({"error":"unauthorized"})),
    }
}

pub fn peer_secret(device: &str) -> Result<String, String> {
    let guard = store()?;
    let store = guard.as_ref().ok_or("peers_unavailable")?;
    let secret = store.db.lock().map_err(|e| e.to_string())?.query_row("SELECT secret FROM peers WHERE device_id=?1 AND revoked_at IS NULL AND confirmed=1 AND remote_confirmed=1", [device], |r| r.get(0)).map_err(|e| e.to_string())?;
    Ok(secret)
}


#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn revoked_or_unconfirmed_peer_cannot_authenticate() {
        let dir = std::env::temp_dir().join(format!("relay-peers-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        std::env::set_var("AGENT_RELAY_STATE_DIR", &dir);
        ensure_device(&dir).unwrap();
        let store = Store::open(&dir).unwrap();
        let local = device_id(&dir).unwrap();
        store.remember("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "http://127.0.0.1:9", "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", &json!(["events.read"]), &json!(["alpha"]), true).unwrap();
        store.mark_remote("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
        let secret = pair_secret("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", &local, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let mac = sign(&secret, "POST", "/v1/peer/ping", "{}");
        assert!(store.authenticate("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", &mac, "POST", "/v1/peer/ping", "{}").is_ok());
        store.revoke("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
        assert!(store.authenticate("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", &mac, "POST", "/v1/peer/ping", "{}").is_err());
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn project_scope_denies_other_projects() {
        let peer = json!({"permissions":["events.read"],"projects":["alpha"]});
        assert!(Store::allows(&peer, "events.read", Some("alpha")));
        assert!(!Store::allows(&peer, "events.read", Some("beta")));
    }
}
