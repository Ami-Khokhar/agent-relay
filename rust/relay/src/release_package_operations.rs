//! Locked owner-authenticated activation of a verified native package update.
#![allow(dead_code)]
use crate::release_coordinator::Operations;
use crate::release_identity::binding::{self, Host};
use crate::release_native_restart::NativeService;
use crate::release_native_service::Config as NativeConfig;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs::{self, File, OpenOptions}, os::unix::{fs::{MetadataExt, OpenOptionsExt, PermissionsExt}, io::AsRawFd}, path::{Path, PathBuf}, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};

const JOURNAL: &str = "agent-relay.update-transaction/v1";
const BARRIER: &str = "agent-relay.update-barrier/v1";
const DRAIN: &str = "/v1/admin/update/drain";
const STATE: &str = "/v1/admin/update/state";
const TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(test)]
type TestRequest = Box<dyn FnMut(&str, &str, Option<&Value>, Duration) -> Result<Value, crate::client::RequestError>>;
struct Endpoint { base: url::Url, token: String, state: PathBuf, #[cfg(test)] request: Option<TestRequest> }
impl Endpoint {
    fn from_env() -> Result<Self, String> {
        Ok(Self { base: crate::client::base_url()?, token: crate::client::token()?, state: crate::release_consent::state_dir()?, #[cfg(test)] request: None })
    }
    fn verify(&self, c: &NativeConfig) -> Result<(), String> {
        let expected = url::Url::parse(&format!("http://127.0.0.1:{}/", c.port)).map_err(|_| "invalid installed service URL")?;
        if self.base != expected { return Err("owner endpoint URL does not match the installed native service".into()); }
        if self.state != c.xdg.join("agent-relay") { return Err("owner endpoint state root does not match the installed native service".into()); }
        let bytes = crate::release_status::read(&c.token_file, 8192)?.ok_or("installed native service token file is missing")?;
        let token = std::str::from_utf8(&bytes).map_err(|_| "installed native service token is invalid")?.trim();
        if token.is_empty() || self.token != token { return Err("owner endpoint token does not match the installed native service".into()); }
        Ok(())
    }
    fn send(&mut self, method: &str, path: &str, body: Option<&Value>, timeout: Duration) -> Result<Value, crate::client::RequestError> {
        #[cfg(test)]
        if let Some(request) = self.request.as_mut() { return request(method, path, body, timeout); }
        crate::client::owner_request(method, path, body, timeout)
    }
}
struct Context { host: Host, home: PathBuf, installed: PathBuf, endpoint: Endpoint, deadline: Duration }
impl Context {
    fn from_env(deadline: Duration) -> Result<Self, String> {
        Ok(Self { host: binding::host()?, home: std::env::var_os("HOME").map(PathBuf::from).ok_or("home unavailable")?,
            installed: std::env::current_exe().and_then(|p| p.canonicalize()).map_err(|_| "current executable unavailable")?, endpoint: Endpoint::from_env()?, deadline })
    }
}
pub(crate) struct PackageOperations {
    host: Host, home: PathBuf, installed: PathBuf, state: PathBuf, installation: PathBuf, candidate: PathBuf,
    binding: Value, config: NativeConfig, boundary: NativeService, endpoint: Endpoint, deadline: Duration, _lock: File,
    #[cfg(test)] restart_fake: Option<Box<dyn FnMut(&[String]) -> Result<(), String>>>,
}
fn endpoint_revision(endpoint: &mut Endpoint) -> Result<String, String> {
    match endpoint.send("GET", "/v1/agents", None, TIMEOUT) {
        Ok(v) => v["revision"]["commit"].as_str().filter(|c| c.len() == 40).map(str::to_owned).ok_or_else(|| "owner endpoint reported no verified revision".into()),
        Err(e) if e.transport => Err("owner endpoint is unreachable before any side effect".into()),
        Err(e) => Err(format!("owner endpoint revision check failed: {}", e.message)),
    }
}
fn device_binding(state: &Path, create: bool) -> Result<Value, String> {
    let path = state.join("device-id");
    if crate::release_status::read(&path, 128)?.is_none() {
        if !create { return Err("missing device id; prepare the transaction first".into()); }
        crate::release_consent::atomic_write(&path, crate::release_consent::random_hex()?.as_bytes())?;
    }
    let bytes = crate::release_status::read(&path, 128)?.ok_or("missing device id")?;
    let device = std::str::from_utf8(&bytes).map_err(|_| "invalid device id")?.trim();
    if device.len() != 32 || !device.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) { return Err("invalid device id".into()); }
    Ok(json!({"device":device, "root":format!("{:x}", Sha256::digest(state.to_str().ok_or("invalid state path")?.as_bytes()))}))
}
fn inspect(home: &Path, installed: &Path, kind: &str) -> Result<(Value, NativeConfig), String> { crate::release_native_service::inspect_config_with(home, installed, kind) }
impl PackageOperations {
    fn open_with(ctx: Context, binding: Value, create_device: bool) -> Result<Self, String> {
        binding::verify(&binding, &ctx.host)?;
        let kind = binding["service"]["kind"].as_str().ok_or("native binding has no service kind")?;
        let (receipt, config) = inspect(&ctx.home, &ctx.installed, kind)?;
        if receipt != binding["service"] { return Err("native service definition differs from the binding".into()); }
        ctx.endpoint.verify(&config)?;
        let prior = binding["priorCommit"].as_str().ok_or("invalid prior commit")?;
        let mut endpoint = ctx.endpoint;
        if endpoint_revision(&mut endpoint)? != prior { return Err("owner endpoint revision does not match the bound prior commit".into()); }
        binding::verify_installed(&binding, &ctx.host, &ctx.installed, Some(prior))?;
        let candidate = PathBuf::from(binding["packagePath"].as_str().ok_or("invalid package path")?);
        binding::verify_candidate(&binding, &candidate)?;
        let boundary = NativeService::capture_with(&ctx.home, &ctx.installed, kind)?;
        if boundary.receipt() != &binding["service"] { return Err("captured native service differs from the binding".into()); }
        let state = config.xdg.join("agent-relay");
        crate::release_consent::prepare_state(&state)?;
        let state = crate::release_checkout::private_dir(&state)?;
        let update = crate::release_consent::prepare_state(&state.join("update")).and_then(|_| crate::release_checkout::private_dir(&state.join("update")))?;
        device_binding(&state, create_device)?;
        let lock = OpenOptions::new().read(true).write(true).create(true).mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(update.join("transaction.lock")).map_err(|_| "cannot open transaction lock")?;
        let meta = lock.metadata().map_err(|_| "cannot inspect transaction lock")?;
        if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } { return Err("transaction lock must be a user-owned regular file".into()); }
        lock.set_permissions(fs::Permissions::from_mode(0o600)).map_err(|_| "cannot secure transaction lock")?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 { return Err("another updater owns the transaction lock".into()); }
        let installation = config.binary.parent().ok_or("installed executable has no package directory")?.to_path_buf();
        Ok(Self { host: ctx.host, home: ctx.home, installed: ctx.installed, state, installation, candidate, binding, config, boundary, endpoint, deadline: ctx.deadline, _lock: lock, #[cfg(test)] restart_fake: None })
    }
    fn read_checked(&self) -> Result<Option<Value>, String> {
        let update = self.state.join("update");
        let record = crate::release_status::record(&update.join("transaction.json"), JOURNAL)?;
        let barrier = crate::release_status::record(&update.join("admission-barrier.json"), BARRIER)?;
        if record.is_none() && barrier.is_none() { return Ok(None); }
        let binding = device_binding(&self.state, false)?;
        for item in [&record, &barrier].into_iter().flatten() { if item["binding"] != binding { return Err("update state binding differs; recovery required".into()); } }
        let record = record.ok_or("barrier without transaction; recovery required")?;
        let target = &record["target"]; let native = &target["nativeBinding"];
        if native["bindingDigest"] != target["nativeBindingDigest"] || native["identityDigest"] != target["identityDigest"] || native["identity"] != target["identity"] { return Err("persisted native binding differs; recovery required".into()); }
        binding::verify(native, &self.host).map_err(|e| format!("persisted native binding differs: {e}; recovery required"))?;
        if record["phase"] == "recovery_required" && barrier.is_none() { return Err("missing recovery barrier; recovery required".into()); }
        if let Some(barrier) = barrier {
            if ["transactionId", "revision", "binding"].iter().any(|k| record[*k] != barrier[*k]) || (!["activated", "rolled_back"].contains(&record["phase"].as_str().unwrap_or("")) && record["phase"] != barrier["phase"]) { return Err("journal and barrier disagree; recovery required".into()); }
        }
        Ok(Some(record))
    }
    fn drain_parts(record: &Value) -> Result<(String, String, String), String> {
        let id = record["transactionId"].as_str().ok_or("missing transaction")?.to_owned();
        let revision = record["revision"].as_str().ok_or("missing revision")?.to_owned();
        let drain = &record["drain"];
        let capability = drain["capability"].as_str().filter(|v| !v.is_empty()).ok_or("missing drain capability")?.to_owned();
        if drain["revision"] != revision.as_str() || (!drain["transactionId"].is_null() && drain["transactionId"] != id.as_str()) { return Err("drain ownership differs; recovery required".into()); }
        Ok((id, revision, capability))
    }
    fn drain_query(id: &str, revision: &str, capability: &str) -> String {
        let query = url::form_urlencoded::Serializer::new(String::new()).append_pair("transactionId", id).append_pair("revision", revision).append_pair("capability", capability).finish(); format!("{DRAIN}?{query}")
    }
    fn drain_status(&mut self, record: &Value, allow_absent: bool) -> Result<bool, String> {
        let (id, revision, capability) = Self::drain_parts(record)?;
        match self.endpoint.send("GET", &Self::drain_query(&id, &revision, &capability), None, TIMEOUT) {
            Ok(v) => crate::release_drain::state(&v, &id, &revision),
            Err(e) if allow_absent && e.code.as_deref() == Some("drain_not_held") => Ok(true),
            Err(e) if e.code.as_deref() == Some("drain_not_held") => Err("drain is not held by this transaction; recovery required".into()),
            Err(_) => Err("cannot prove owned drain; recovery required".into()),
        }
    }
    fn wait_quiescent(&mut self, record: &Value, limit: Duration) -> Result<(), String> {
        let deadline = Instant::now() + limit;
        let (id, revision, capability) = Self::drain_parts(record)?;
        let path = Self::drain_query(&id, &revision, &capability);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() { return Err("server stayed busy; drain is not quiescent before deadline".into()); }
            match self.endpoint.send("GET", &path, None, TIMEOUT.min(remaining)) {
                Ok(v) => match crate::release_drain::state(&v, &id, &revision) {
                    Ok(true) => return Ok(()),
                    Ok(false) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20).min(remaining)),
                    Ok(false) => return Err("server stayed busy; drain is not quiescent before deadline".into()),
                    Err(_) => return Err("drain ownership differs; recovery required".into()),
                },
                Err(e) if e.transport && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20).min(remaining)),
                Err(e) if e.code.as_deref() == Some("drain_not_held") => return Err("drain is not held by this transaction; recovery required".into()),
                Err(_) => return Err("cannot prove owned drain; recovery required".into()),
            }
        }
    }
    fn acquire_drain(&mut self, id: &str, revision: &str) -> Result<Value, String> {
        let health = self.endpoint.send("GET", "/healthz", None, TIMEOUT).map_err(|_| "drain health check failed")?;
        let running = health["revision"]["commit"].as_str().or_else(|| health["revision"].as_str()).ok_or("relay revision unknown")?;
        if running != revision { return Err("running relay revision does not match the bound prior commit".into()); }
        let body = json!({"transactionId":id, "revision":revision, "requestId":uuid::Uuid::new_v4().simple().to_string()});
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut ambiguous = false;
        let acquired = loop {
            let t = deadline.saturating_duration_since(Instant::now()).min(Duration::from_secs(5)).max(Duration::from_millis(1));
            match self.endpoint.send("POST", DRAIN, Some(&body), t) {
                Ok(v) => break v,
                Err(e) if (e.transport || e.code.as_deref() == Some("drain_held")) && Instant::now() < deadline => { ambiguous |= e.transport; std::thread::sleep(Duration::from_millis(20)); }
                Err(_) => return Err("acquire failed; an existing hold was left in place".into()),
            }
        };
        let ownership = (acquired["reacquired"].as_bool(), acquired["recovered"].as_bool());
        if ownership != (Some(false), Some(false)) && !(ambiguous && ownership == (Some(true), Some(true))) { return Err("acquire did not establish a new hold; existing hold left in place".into()); }
        if !acquired["capability"].as_str().is_some_and(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))) { return Err("acquire returned invalid capability".into()); }
        if acquired["transactionId"] != id || acquired["revision"] != revision || acquired["held"] != true { return Err("acquire returned invalid ownership".into()); }
        let mut acquired = acquired; acquired["createdHere"] = json!(true); Ok(acquired)
    }
    fn confirm_barrier(&mut self, id: &str) -> Result<(), String> {
        let state = self.endpoint.send("POST", STATE, None, TIMEOUT).map_err(|_| "admission refresh failed; recovery required")?;
        if state["admissionClosed"] != true || state["barrier"]["transactionId"] != id { return Err("relay did not confirm this transaction's admission barrier".into()); }
        Ok(())
    }
    fn revalidate_service(&self) -> Result<Value, String> {
        let (receipt, config) = inspect(&self.home, &self.installed, self.config.kind.as_str()).map_err(|e| format!("native service definition changed before replacement: {e}"))?;
        if receipt != self.binding["service"] { return Err("native service definition changed before replacement".into()); }
        self.endpoint.verify(&config)?;
        Ok(receipt)
    }
    fn revalidate_live(&mut self, revision: &str) -> Result<Value, String> {
        let receipt = self.revalidate_service()?;
        if endpoint_revision(&mut self.endpoint)? != revision { return Err("running revision differs from prepared revision".into()); }
        binding::verify_installed(&self.binding, &self.host, &self.installed, Some(revision))?;
        binding::verify_candidate(&self.binding, &self.candidate)?;
        Ok(receipt)
    }
    fn remove_own_prepared(&self) -> Result<(), String> {
        let update = self.state.join("update");
        for name in ["admission-barrier.json", "transaction.json"] {
            match fs::remove_file(update.join(name)) { Ok(()) => {}, Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}, Err(_) => return Err("cannot clean prepared update state".into()) }
        }
        File::open(&update).and_then(|f| f.sync_all()).map_err(|_| "cannot sync update directory".into())
    }
}
impl Operations for PackageOperations {
    fn read(&mut self) -> Result<Option<Value>, String> { self.read_checked() }
    fn preflight(&mut self, record: &Value) -> Result<Value, String> {
        if unsafe { libc::geteuid() } == 0 { return Err("activation requires an unprivileged service owner".into()); }
        self.read_checked()?.ok_or("missing prepared transaction")?;
        let id = record["transactionId"].as_str().ok_or("missing transaction")?;
        let revision = record["revision"].as_str().ok_or("missing revision")?;
        let receipt = self.revalidate_live(revision)?;
        let barrier = crate::release_status::record(&self.state.join("update/admission-barrier.json"), BARRIER)?.ok_or("missing admission barrier; refusing activation")?;
        if barrier["transactionId"] != id || barrier["revision"] != revision { return Err("admission barrier belongs to another transaction".into()); }
        self.wait_quiescent(record, self.deadline)?; self.confirm_barrier(id)?; Ok(receipt)
    }
    fn transition(&mut self, id: &str, from: &str, to: &str, evidence: Value) -> Result<(), String> {
        crate::release_transition::transition(&self.state, id, from, to, evidence).map(|_| ())
    }
    fn note(&mut self, id: &str, evidence: Value) -> Result<(), String> {
        let mut record = self.read_checked()?.ok_or("missing recovery journal")?;
        if record["transactionId"] != id || record["phase"] != "recovery_required" { return Err("recovery journal differs".into()); }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| "invalid clock")?.as_secs_f64();
        let mut entry = evidence.as_object().ok_or("invalid recovery evidence")?.clone();
        entry.insert("phase".into(), json!("recovery_required")); entry.insert("at".into(), json!(now));
        record["evidence"].as_array_mut().ok_or("invalid journal evidence")?.push(Value::Object(entry)); record["updatedAt"] = json!(now);
        crate::release_consent::atomic_write(&self.state.join("update/transaction.json"), record.to_string().as_bytes())
    }
    fn activate_source(&mut self, record: &Value) -> Result<(), String> {
        let id = record["transactionId"].as_str().ok_or("missing transaction")?;
        let current = self.read_checked()?.ok_or("missing activation journal")?;
        if current["transactionId"] != id || current["phase"] != "activating" { return Err("transaction is not activating; refusing replacement".into()); }
        let revision = record["revision"].as_str().ok_or("missing revision")?;
        self.revalidate_live(revision)?;
        self.wait_quiescent(&current, self.deadline)?;
        let barrier = crate::release_status::record(&self.state.join("update/admission-barrier.json"), BARRIER)?.ok_or("missing admission barrier; refusing replacement")?;
        if barrier["transactionId"] != id || barrier["revision"] != revision || barrier["phase"] != current["phase"] { return Err("admission barrier is not this transaction's persisted barrier".into()); }
        self.confirm_barrier(id)?;
        let old = self.binding["priorExecutableSha256"].as_str().ok_or("invalid prior executable digest")?;
        let new = self.binding["targetExecutableSha256"].as_str().ok_or("invalid target executable digest")?;
        let swap = crate::release_package_swap::Swap::open(&self.installation, old, new)?;
        swap.prepare(&self.candidate.join(crate::release_package_files::BIN))?;
        self.revalidate_service()?; binding::verify_candidate(&self.binding, &self.candidate)?; swap.activate()
    }
    fn restart(&mut self, _service: &Value) -> Result<(), String> {
        let (receipt, _) = inspect(&self.home, &self.installed, self.config.kind.as_str())?;
        if receipt != self.binding["service"] { return Err("native service definition changed; refusing restart".into()); }
        #[cfg(test)]
        if self.restart_fake.is_some() { let Self { boundary, restart_fake, .. } = self; let fake = restart_fake.as_mut().unwrap(); return boundary.fake_restart(|args| fake(args)); }
        self.boundary.restart()
    }
    fn prove_activated(&mut self, id: &str, target: &str) -> Result<(), String> {
        let deadline = self.deadline; let endpoint = &mut self.endpoint;
        crate::release_proof::prove_with(id, target, deadline, |m, p, b, t| endpoint.send(m, p, b, t)).map(|_| ())
    }
    fn refresh_open(&mut self) -> Result<(), String> {
        let result = self.endpoint.send("POST", STATE, None, TIMEOUT).map_err(|_| "admission refresh failed; recovery required")?;
        if result["admissionClosed"] != false { return Err("admission remains closed; recovery required".into()); } Ok(())
    }
    fn prove_references(&mut self, record: &Value) -> Result<(), String> {
        let native = record["target"]["nativeBinding"].clone();
        if record["target"]["nativeBindingDigest"] != native["bindingDigest"] || record["target"]["identity"] != native["identity"] || record["target"]["identityDigest"] != native["identityDigest"] { return Err("persisted native binding differs; recovery required".into()); }
        binding::verify(&native, &self.host)?; binding::verify_candidate(&native, &self.candidate)?;
        let (receipt, config) = inspect(&self.home, &self.installed, self.config.kind.as_str())?;
        if receipt != native["service"] { return Err("native service definition changed; recovery required".into()); }
        self.endpoint.verify(&config)
    }
    fn prove_recovery_drain(&mut self, record: &Value) -> Result<(), String> {
        if self.drain_status(record, true)? { Ok(()) } else { Err("drain is not quiescent; recovery required".into()) }
    }
    fn restore_source(&mut self, record: &Value) -> Result<bool, String> {
        let native = record["target"]["nativeBinding"].clone();
        binding::verify(&native, &self.host)?;
        let (receipt, config) = inspect(&self.home, &self.installed, self.config.kind.as_str())?;
        if receipt != native["service"] { return Err("native service definition changed; recovery required".into()); }
        binding::verify_candidate(&native, &self.candidate)?;
        let old = native["priorExecutableSha256"].as_str().ok_or("invalid prior executable digest")?;
        let new = native["targetExecutableSha256"].as_str().ok_or("invalid target executable digest")?;
        let installation = config.binary.parent().ok_or("installed executable has no package directory")?;
        let mut installed = crate::release_package_files::open_file(&config.binary, true)?;
        let current = crate::release_package_files::hash(&mut installed)?;
        let tx = installation.join(crate::release_package_files::SWAP);
        if current == old {
            if crate::release_package_files::exists(&tx)? { crate::release_package_swap::Swap::open(installation, old, new)?.rollback()?; }
            return Ok(false);
        }
        if current != new { return Err("installed executable changed; recovery required".into()); }
        crate::release_package_swap::Swap::open(installation, old, new)?.rollback()?; Ok(true)
    }
    fn running_revision(&mut self, revision: &str) -> Result<bool, String> {
        match self.endpoint.send("GET", "/v1/agents", None, TIMEOUT) {
            Ok(v) => Ok(v["revision"]["commit"].as_str() == Some(revision)),
            Err(e) if e.transport => Ok(false),
            Err(_) => Err("authenticated revision probe failed; recovery required".into()),
        }
    }
    fn await_revision(&mut self, revision: &str) -> Result<(), String> {
        let deadline = Instant::now() + self.deadline;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() { return Err("restored revision not verified before deadline; recovery required".into()); }
            match self.endpoint.send("GET", "/v1/agents", None, remaining.min(TIMEOUT)) {
                Ok(v) if v["revision"]["commit"].as_str() == Some(revision) => return Ok(()),
                Ok(_) => {}
                Err(e) if e.transport => {}
                Err(_) => return Err("authenticated revision request failed; recovery required".into()),
            }
            std::thread::sleep(Duration::from_millis(20).min(deadline.saturating_duration_since(Instant::now())));
        }
    }
    fn release_drain(&mut self, record: &Value) -> Result<(), String> {
        let (id, revision, capability) = Self::drain_parts(record)?;
        let body = json!({"transactionId":id, "revision":revision, "capability":capability});
        match self.endpoint.send("DELETE", DRAIN, Some(&body), TIMEOUT) {
            Ok(v) if v["released"] == true && v["transactionId"] == id.as_str() => {} Err(e) if e.code.as_deref() == Some("drain_not_held") => {}
            _ => return Err("drain release failed; recovery required".into()),
        }
        match self.endpoint.send("GET", &Self::drain_query(&id, &revision, &capability), None, TIMEOUT) {
            Err(e) if e.code.as_deref() == Some("drain_not_held") => Ok(()), _ => Err("cannot prove drain is released; recovery required".into()),
        }
    }
    fn clear(&mut self, id: &str) -> Result<(), String> {
        let record = self.read_checked()?.ok_or("missing terminal journal")?;
        let phase = record["phase"].as_str().unwrap_or("");
        if record["transactionId"] != id || !["activated", "rolled_back"].contains(&phase) { return Err("refusing to clear nonterminal journal".into()); }
        let update = self.state.join("update");
        match fs::symlink_metadata(update.join("admission-barrier.json")) {
            Ok(_) => return Err("refusing to clear while barrier exists".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("cannot inspect barrier; refusing to clear".into()),
        }
        if phase == "activated" {
            let tx = self.installation.join(crate::release_package_files::SWAP); let done = self.installation.join(crate::release_package_files::DONE);
            if crate::release_package_files::exists(&tx)? || crate::release_package_files::exists(&done)? {
                let old = self.binding["priorExecutableSha256"].as_str().ok_or("invalid prior executable digest")?;
                let new = self.binding["targetExecutableSha256"].as_str().ok_or("invalid target executable digest")?;
                crate::release_package_swap::Swap::open(&self.installation, old, new)?.commit()?;
            }
        }
        fs::remove_file(update.join("transaction.json")).map_err(|_| "cannot clear terminal journal")?;
        File::open(update).and_then(|f| f.sync_all()).map_err(|_| "cannot sync update directory".into())
    }
}
fn prepare_with(ctx: Context, binding: &Value) -> Result<Value, String> {
    let mut ops = PackageOperations::open_with(ctx, binding.clone(), true)?;
    let update = ops.state.join("update");
    for name in ["transaction.json", "admission-barrier.json"] {
        match fs::symlink_metadata(update.join(name)) {
            Ok(_) => return Err(format!("{name} already exists; recover it before preparing")), Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}, Err(_) => return Err(format!("cannot inspect {name}")),
        }
    }
    let id = format!("update-{}", uuid::Uuid::new_v4().simple());
    let revision = ops.binding["priorCommit"].as_str().ok_or("invalid prior commit")?.to_owned();
    let acquired = ops.acquire_drain(&id, &revision)?;
    let prepared = (|| -> Result<Value, String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| "invalid clock")?.as_secs_f64();
        let fingerprint = device_binding(&ops.state, false)?;
        let record = json!({
            "schema": JOURNAL, "transactionId": id, "phase": "prepared", "revision": revision,
            "target": {"identity": ops.binding["identity"], "identityDigest": ops.binding["identityDigest"], "nativeBinding": ops.binding, "nativeBindingDigest": ops.binding["bindingDigest"]},
            "inventory": {"sourceRoot": ops.installation.to_str().ok_or("invalid installation path")?, "sourceCommit": revision},
            "state": [], "drain": acquired, "binding": fingerprint,
            "createdAt": now, "updatedAt": now, "evidence": [],
        });
        ops.wait_quiescent(&record, ops.deadline)?;
        let barrier = json!({"schema": BARRIER, "transactionId": id, "phase": "prepared", "revision": revision, "binding": fingerprint});
        crate::release_consent::atomic_write(&update.join("transaction.json"), record.to_string().as_bytes())?;
        crate::release_consent::atomic_write(&update.join("admission-barrier.json"), barrier.to_string().as_bytes())?;
        ops.confirm_barrier(&id)?;
        Ok(json!({"transactionId": id, "phase": "prepared", "revision": revision, "bindingDigest": ops.binding["bindingDigest"]}))
    })();
    if prepared.is_err() { let _ = ops.remove_own_prepared(); let _ = ops.release_drain(&json!({"transactionId": id, "revision": revision, "drain": acquired})); }
    prepared
}
pub(crate) fn prepare(binding: &Value, deadline: Duration) -> Result<Value, String> { prepare_with(Context::from_env(deadline)?, binding) }
pub(crate) fn open(binding: &Value, deadline: Duration) -> Result<PackageOperations, String> { PackageOperations::open_with(Context::from_env(deadline)?, binding.clone(), false) }
pub(crate) fn activate(transaction: &str, binding: &Value, deadline: Duration) -> Result<Value, String> {
    let mut ops = open(binding, deadline)?;
    match crate::release_coordinator::activate(&mut ops, transaction)? {
        crate::release_coordinator::Outcome::Activated => Ok(json!({"transactionId": transaction, "phase": "activated"})),
        crate::release_coordinator::Outcome::RolledBack => Err("activation failed; the prior executable was restored".into()),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::RequestError;
    use crate::release_identity::binding::{self, host};
    use std::{cell::RefCell, os::unix::fs::PermissionsExt, rc::Rc};
    const TAG: &str = "1.2.3";
    const PRIOR: &str = "1111111111111111111111111111111111111111";
    const TARGET: &str = "2222222222222222222222222222222222222222";
    fn write(p: &Path, b: &[u8], m: u32) { fs::write(p, b).unwrap(); fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap(); }
    fn sum(bin: &[u8]) -> Vec<u8> {
        [("agent-relay", bin.to_vec()), ("LICENSE", b"license\n".to_vec()), ("README.txt", b"readme\n".to_vec()), ("install-native-service.sh", b"#!/bin/sh\n".to_vec())]
            .iter().map(|(n, b)| format!("{:x}  {n}\n", Sha256::digest(b))).collect::<String>().into_bytes()
    }
    fn manifest(candidate: &Path, platform: &str, arch: &str) -> String {
        let files: Vec<Value> = [("agent-relay", "100755"), ("LICENSE", "100644"), ("README.txt", "100644"), ("install-native-service.sh", "100755"), ("SHA256SUMS", "100644")].iter().map(|(n, m)| {
            json!({"path":format!("native/{platform}-{arch}/{n}"), "mode":m, "sha256":format!("{:x}", Sha256::digest(fs::read(candidate.join(n)).unwrap()))})
        }).collect();
        json!({"schema":"agent-relay.update/v1","repository":"Ami-Khokhar/agent-relay","version":TAG,"tag":TAG,"commit":TARGET,"files":files}).to_string()
    }
    struct F { base: PathBuf, home: PathBuf, binary: PathBuf, candidate: PathBuf, state: PathBuf, port: u16, token: String, binding: Value }
    impl Drop for F { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.base); } }
    fn fixture() -> F {
        let base = std::env::temp_dir().canonicalize().unwrap().join(format!("pkg-ops-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir(&base).unwrap(); fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
        let home = base.join("home"); fs::create_dir(&home).unwrap(); fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        let install = home.join("install"); fs::create_dir(&install).unwrap(); fs::set_permissions(&install, fs::Permissions::from_mode(0o700)).unwrap();
        let binary = install.join("agent-relay"); write(&binary, b"prior binary", 0o755);
        let candidate = base.join("candidate"); fs::create_dir(&candidate).unwrap(); fs::set_permissions(&candidate, fs::Permissions::from_mode(0o700)).unwrap();
        for (n, b, m) in [("agent-relay", &b"target binary"[..], 0o755), ("LICENSE", b"license\n", 0o644), ("README.txt", b"readme\n", 0o644), ("install-native-service.sh", b"#!/bin/sh\n", 0o755)] { write(&candidate.join(n), b, m); }
        write(&candidate.join("SHA256SUMS"), &sum(b"target binary"), 0o644);
        let token_file = home.join("token"); write(&token_file, b"tok", 0o600);
        let agents = home.join("agents.json"); write(&agents, b"{}", 0o600);
        let port = 43125;
        let service = crate::release_native_service::fixture_definition(&home, &binary, port, &token_file, &agents).unwrap();
        let h = host().unwrap();
        let raw = manifest(&candidate, h.platform, h.architecture);
        let prior = format!("{:x}", Sha256::digest(b"prior binary"));
        let binding = binding::bind_with(TAG, |p: &str, _| Ok(if p.contains("/releases/tags/") { json!({"tag_name":TAG,"draft":false,"prerelease":false,"html_url":format!("https://github.com/Ami-Khokhar/agent-relay/releases/tag/{TAG}"),"id":1,"published_at":"now","assets":[{"name":"agent-relay-manifest.json","id":2,"updated_at":"now"}]}).to_string().into_bytes() } else if p.contains("/git/ref/") { json!({"object":{"type":"commit","sha":TARGET}}).to_string().into_bytes() } else { raw.clone().into_bytes() }), &h, Some(PRIOR), &binary, &prior, &candidate, &service).unwrap();
        F { base, home: home.clone(), binary, candidate, state: home.join(".local/state/agent-relay-native-service/xdg/agent-relay"), port, token: "tok".into(), binding }
    }
    struct Fake { rev: String, busy: bool, held: bool, tx: Option<String>, posts: usize, on_post: Option<Box<dyn FnMut(usize)>> }
    fn new_fake() -> Rc<RefCell<Fake>> { Rc::new(RefCell::new(Fake { rev: PRIOR.into(), busy: false, held: false, tx: None, posts: 0, on_post: None })) }
    fn endpoint(f: &F, fake: Rc<RefCell<Fake>>) -> Endpoint {
        let barrier = f.state.join("update/admission-barrier.json");
        Endpoint { base: url::Url::parse(&format!("http://127.0.0.1:{}/", f.port)).unwrap(), token: f.token.clone(), state: f.state.clone(), request: Some(Box::new(move |method, path, body, _| {
            let mut s = fake.borrow_mut();
            let reply = || { let id = fs::read_to_string(&barrier).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v["transactionId"].as_str().map(str::to_owned)); if let Some(id) = id { json!({"admissionClosed":true,"barrier":{"transactionId":id}}) } else { json!({"admissionClosed":false,"barrier":null}) } };
            if method == "GET" && (path == "/healthz" || path == "/v1/agents") { return Ok(json!({"revision":{"commit":s.rev}})); }
            if method == "POST" && path == DRAIN { let tx = body.unwrap()["transactionId"].as_str().unwrap().to_owned(); s.tx = Some(tx.clone()); s.held = true; return Ok(json!({"transactionId":tx,"revision":s.rev,"held":true,"capability":"a".repeat(64),"reacquired":false,"recovered":false})); }
            if method == "DELETE" && path == DRAIN { s.held = false; return Ok(json!({"released":true,"transactionId":body.unwrap()["transactionId"]})); }
            if method == "GET" && path.starts_with(DRAIN) { if !s.held { return Err(RequestError { code: Some("drain_not_held".into()), transport: false, message: "absent".into() }); } let b = s.busy; return Ok(json!({"transactionId":s.tx.clone().unwrap(),"revision":s.rev,"held":true,"quiesced":!b,"active":b as u8,"queued":0,"workflows":0})); }
            if path == STATE { if method == "POST" { s.posts += 1; let n = s.posts; if let Some(cb) = s.on_post.as_mut() { cb(n); } } return Ok(reply()); }
            Err(RequestError::from("unexpected request"))
        })) }
    }
    fn ctx(f: &F, fake: Rc<RefCell<Fake>>) -> Context { Context { host: host().unwrap(), home: f.home.clone(), installed: f.binary.clone(), endpoint: endpoint(f, fake), deadline: Duration::from_millis(120) } }
    fn prep(f: &F, fake: Rc<RefCell<Fake>>) -> Result<Value, String> { prepare_with(ctx(f, fake), &f.binding) }
    fn open_ops(f: &F, fake: Rc<RefCell<Fake>>, create: bool) -> Result<PackageOperations, String> { PackageOperations::open_with(ctx(f, fake), f.binding.clone(), create) }
    #[test]
    fn prepare_and_activate_persists_binding_and_swaps_installed_binary() {
        let f = fixture(); let fake = new_fake();
        let prepared = prep(&f, fake.clone()).unwrap();
        let tx = prepared["transactionId"].as_str().unwrap().to_owned();
        let update = f.state.join("update");
        let journal: Value = serde_json::from_slice(&fs::read(update.join("transaction.json")).unwrap()).unwrap();
        assert_eq!(journal["target"]["nativeBindingDigest"], f.binding["bindingDigest"]);
        assert_eq!(journal["transactionId"], tx.as_str());
        assert!(update.join("admission-barrier.json").exists());
        let mut ops = open_ops(&f, fake.clone(), false).unwrap();
        let (inner, path, tid) = (fake.clone(), update.clone(), tx.clone());
        ops.restart_fake = Some(Box::new(move |args| {
            assert!(args.iter().any(|a| a.contains("restart") || a.contains("kickstart")));
            let rec: Value = serde_json::from_slice(&fs::read(path.join("transaction.json")).unwrap()).unwrap();
            assert_eq!(rec["transactionId"], tid);
            inner.borrow_mut().rev = TARGET.into(); Ok(())
        }));
        assert_eq!(crate::release_coordinator::activate(&mut ops, &tx).unwrap(), crate::release_coordinator::Outcome::Activated);
        drop(ops);
        assert_eq!(fs::read(&f.binary).unwrap(), b"target binary");
        assert!(!update.join("transaction.json").exists() && !update.join("admission-barrier.json").exists());
    }
    #[test]
    fn competing_updater_lock_refuses_without_side_effects() {
        let f = fixture(); let fake = new_fake();
        prep(&f, fake.clone()).unwrap();
        let _held = open_ops(&f, fake.clone(), false).unwrap();
        let err = open_ops(&f, fake.clone(), false).err().unwrap();
        assert!(err.contains("lock"), "{err}");
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
    }
    #[test]
    fn endpoint_mismatch_refuses_before_side_effects() {
        let f = fixture(); let fake = new_fake();
        for i in 0..3 {
            let mut c = ctx(&f, fake.clone());
            if i == 0 { c.endpoint.base = url::Url::parse("http://127.0.0.1:1/").unwrap(); }
            if i == 1 { c.endpoint.token = "bad".into(); }
            if i == 2 { c.endpoint.state = f.state.join("other"); }
            let err = prepare_with(c, &f.binding).err().unwrap();
            assert!(err.contains("owner endpoint"), "{err}");
        }
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        assert!(!f.state.exists());
    }
    #[test]
    fn changed_service_definition_before_switch_leaves_executable_untouched() {
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let def = f.home.join(if cfg!(target_os = "linux") { ".config/systemd/user/agent-relay-native.service" } else { "Library/LaunchAgents/com.agent-relay.native.plist" });
        fake.borrow_mut().on_post = Some(Box::new(move |n| if n == 2 { let mut b = fs::read(&def).unwrap(); b.push(b'\n'); fs::write(&def, b).unwrap(); }));
        let mut ops = open_ops(&f, fake.clone(), false).unwrap();
        let err = crate::release_coordinator::activate(&mut ops, &tx).err().unwrap();
        assert!(err.contains("changed before replacement"), "{err}");
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
    }
    #[test]
    fn busy_server_refuses_prepare_and_releases_drain() {
        let f = fixture(); let fake = new_fake(); fake.borrow_mut().busy = true;
        let err = prep(&f, fake.clone()).err().unwrap();
        assert!(err.contains("busy"), "{err}");
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        assert!(!f.state.join("update/transaction.json").exists());
        assert!(!fake.borrow().held);
    }
    #[test]
    fn modified_candidate_refuses_before_replacement() {
        let f = fixture(); let fake = new_fake();
        prep(&f, fake.clone()).unwrap();
        write(&f.candidate.join("agent-relay"), b"tampered", 0o755);
        write(&f.candidate.join("SHA256SUMS"), &sum(b"tampered"), 0o644);
        let err = open_ops(&f, fake.clone(), false).err().unwrap();
        assert!(err.contains("candidate"), "{err}");
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
    }
    #[test]
    fn stale_install_refuses_before_replacement() {
        let f = fixture(); let fake = new_fake();
        prep(&f, fake.clone()).unwrap();
        write(&f.binary, b"stale binary", 0o755);
        let err = open_ops(&f, fake.clone(), false).err().unwrap();
        assert!(err.contains("stale install"), "{err}");
        assert_eq!(fs::read(&f.binary).unwrap(), b"stale binary");
    }
    #[test]
    fn binding_mismatch_refuses_before_replacement() {
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let update = f.state.join("update");
        let (journal, barrier) = (update.join("transaction.json"), update.join("admission-barrier.json"));
        let (orig_j, orig_b) = (fs::read(&journal).unwrap(), fs::read(&barrier).unwrap());
        let mut j: Value = serde_json::from_slice(&orig_j).unwrap();
        j["target"]["nativeBindingDigest"] = json!("0".repeat(64)); write(&journal, j.to_string().as_bytes(), 0o600);
        let mut ops = open_ops(&f, fake.clone(), false).unwrap();
        let err = crate::release_coordinator::activate(&mut ops, &tx).err().unwrap();
        assert!(err.contains("persisted native binding"), "{err}");
        drop(ops); write(&journal, &orig_j, 0o600);
        let mut b: Value = serde_json::from_slice(&orig_b).unwrap();
        b["binding"]["device"] = json!("b".repeat(32)); write(&barrier, b.to_string().as_bytes(), 0o600);
        let mut ops = open_ops(&f, fake.clone(), false).unwrap();
        let err = crate::release_coordinator::activate(&mut ops, &tx).err().unwrap();
        assert!(err.contains("binding differs"), "{err}");
        drop(ops);
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
    }
}
