//! Locked owner-authenticated activation of a verified native package update.
use crate::file_lock::FileLock;
use crate::releases::coordinator::{Operations, Outcome};
use crate::releases::binding::{self, Host, Target};
use crate::releases::previous::KeptVersion;
use crate::releases::snapshot::{self as snapshot, Data};
use crate::install::service_definition::Config as NativeConfig;
use crate::install::service_manager::{Job, Manager, Order};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs::{self, File, OpenOptions}, os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt}, path::{Path, PathBuf}, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};

const JOURNAL: &str = "agent-relay.update-transaction/v1";
const BARRIER: &str = "agent-relay.update-barrier/v1";
const INTENT: &str = "agent-relay.update-acquisition-intent/v1";
const INTENT_FILE: &str = "acquisition-intent.json";
// 64 KiB matches the release identity and service-definition record bounds. It
// stays far above PATH_MAX-derived bindings (a long nested package path yields
// a ~4.4 KiB intent) and bounds both writing and reading through one policy.
pub(crate) const INTENT_LIMIT: u64 = 64 * 1024;
const DRAIN: &str = "/v1/admin/update/drain";
pub(crate) const IDLE: &str = "/v1/admin/update/idle";
const STATE: &str = "/v1/admin/update/state";
/// Deferred activation: the relay stayed busy, nothing was interrupted, and
/// no hold is kept. The caller may retry when the relay is idle.
pub(crate) const DEFERRED: &str = "deferred: relay stayed busy; no work was interrupted";
const TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(test)]
type TestRequest = Box<dyn FnMut(&str, &str, Option<&Value>, Duration) -> Result<Value, crate::client::RequestError>>;
pub(crate) struct Endpoint { base: url::Url, token: String, state: PathBuf, #[cfg(test)] request: Option<TestRequest> }
impl Endpoint {
    pub(crate) fn of(c: &NativeConfig) -> Result<Self, String> {
        let base = url::Url::parse(&format!("http://127.0.0.1:{}/", c.port)).map_err(|_| "invalid installed service URL")?;
        Ok(Self { base, token: service_token(c)?, state: c.xdg.join("agent-relay"), #[cfg(test)] request: None })
    }
    fn from_env_at(state: PathBuf) -> Result<Self, String> {
        Ok(Self { base: crate::client::base_url()?, token: crate::client::token()?, state, #[cfg(test)] request: None })
    }
    fn verify(&self, c: &NativeConfig) -> Result<(), String> {
        let expected = url::Url::parse(&format!("http://127.0.0.1:{}/", c.port)).map_err(|_| "invalid installed service URL")?;
        if self.base != expected { return Err("owner endpoint URL does not match the installed native service".into()); }
        if self.state != c.xdg.join("agent-relay") { return Err("owner endpoint state root does not match the installed native service".into()); }
        if self.token != service_token(c)? { return Err("owner endpoint token does not match the installed native service".into()); }
        Ok(())
    }
    pub(crate) fn send(&mut self, method: &str, path: &str, body: Option<&Value>, timeout: Duration) -> Result<Value, crate::client::RequestError> {
        #[cfg(test)]
        if let Some(request) = self.request.as_mut() { return request(method, path, body, timeout); }
        crate::client::owner_request_to(&self.base, &self.token, method, path, body, timeout)
    }
}
fn service_token(c: &NativeConfig) -> Result<String, String> {
    let bytes = crate::releases::status::read(&c.token_file, 8192)?.ok_or("installed native service token file is missing")?;
    let token = std::str::from_utf8(&bytes).map_err(|_| "installed native service token is invalid")?.trim();
    if token.is_empty() { return Err("installed native service token is empty".into()); }
    Ok(token.to_owned())
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Approval { SignedRelease, TypedYes }
struct Context { host: Host, home: PathBuf, installed: PathBuf, port: u16, endpoint: Endpoint, deadline: Duration, approval: Approval, manager: Manager }
fn inspect_service() -> Result<(PathBuf, PathBuf, Value, NativeConfig), String> {
    let home = std::env::var_os("HOME").map(PathBuf::from).ok_or("home unavailable")?;
    let installed = std::env::current_exe().and_then(|p| p.canonicalize()).map_err(|_| "current executable unavailable")?;
    let (receipt, config) = inspect(&home, &installed, crate::install::service_definition::host_kind()?)?;
    Ok((home, installed, receipt, config))
}
impl Context {
    fn from_env(deadline: Duration) -> Result<Self, String> {
        let (_, _, _, config) = inspect_service()?;
        Context::with_config(config, deadline)
    }
    fn with_config(config: NativeConfig, deadline: Duration) -> Result<Self, String> {
        let home = std::env::var_os("HOME").map(PathBuf::from).ok_or("home unavailable")?;
        let installed = std::env::current_exe().and_then(|p| p.canonicalize()).map_err(|_| "current executable unavailable")?;
        Ok(Self { host: binding::host()?, home, installed, port: config.port, endpoint: Endpoint::from_env_at(config.xdg.join("agent-relay"))?, deadline, approval: Approval::SignedRelease, manager: crate::install::service_manager::manager(&config.kind) })
    }
    fn of(home: &Path, config: &NativeConfig, deadline: Duration) -> Result<Self, String> {
        Ok(Self { host: binding::host()?, home: home.into(), installed: config.binary.clone(), port: config.port, endpoint: Endpoint::of(config)?, deadline, approval: Approval::TypedYes, manager: crate::install::service_manager::manager(&config.kind) })
    }
}
pub(crate) struct PackageOperations {
    host: Host, home: PathBuf, installed: PathBuf, state: PathBuf, installation: PathBuf, candidate: PathBuf,
    binding: Value, config: NativeConfig, replacement: Option<NativeConfig>, going_back: bool, endpoint: Endpoint, deadline: Duration, _lock: FileLock,
    exclusion: Option<FileLock>, approval: Approval, manager: Manager,
}
fn endpoint_revision(endpoint: &mut Endpoint) -> Result<String, String> {
    match endpoint.send("GET", "/v1/agents", None, TIMEOUT) {
        Ok(v) => v["revision"]["commit"].as_str().filter(|c| c.len() == 40).map(str::to_owned).ok_or_else(|| "owner endpoint reported no verified revision".into()),
        Err(e) if e.transport => Err("owner endpoint is unreachable before any side effect".into()),
        Err(e) => Err(format!("owner endpoint revision check failed: {}", e.message)),
    }
}
fn drain_quiesced(v: &Value, transaction: &str, revision: &str) -> Result<bool, String> {
    let q = v["quiesced"].as_bool().ok_or("invalid drain state")?;
    let mut idle = true;
    for key in ["active", "queued", "workflows"] {
        idle &= v[key].as_u64().ok_or("invalid drain counts")? == 0;
    }
    if v["transactionId"] != transaction
        || v["revision"] != revision
        || v["held"] != true
        || q != idle
    {
        return Err("invalid drain state".into());
    }
    Ok(q)
}
fn daemon_lock(state: &Path) -> Result<FileLock, String> {
    let path = state.join("executions.lock");
    let file = OpenOptions::new().read(true).write(true).create(true).mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&path)
        .map_err(|_| "cannot open daemon execution lock; recovery required; retry recovery".to_string())?;
    let meta = file.metadata().map_err(|_| "cannot inspect daemon execution lock; recovery required; retry recovery".to_string())?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
        return Err("daemon execution lock must be a regular file that only its owner writes; refusing recovery; retry recovery".into());
    }
    FileLock::try_new(file).map_err(|_| "daemon still holds the execution lock; refusing recovery without an owned drain; retry recovery after stopping the daemon".into())
}
pub(crate) fn hold_stopped(relay: &NativeConfig) -> Result<FileLock, String> {
    daemon_lock(&relay.state).map_err(|_| format!(
        "a relay holds {} but does not answer on port {}, so its work cannot be checked. Its log: {}. Nothing was changed.",
        relay.state.display(), relay.port, relay.log().display()
    ))
}
fn device_binding(state: &Path, create: bool) -> Result<Value, String> {
    let path = state.join("device-id");
    if crate::releases::status::read(&path, 128)?.is_none() {
        if !create { return Err("missing device id; prepare the transaction first".into()); }
        crate::releases::consent::atomic_write(&path, crate::releases::consent::random_hex()?.as_bytes())?;
    }
    let bytes = crate::releases::status::read(&path, 128)?.ok_or("missing device id")?;
    let device = std::str::from_utf8(&bytes).map_err(|_| "invalid device id")?.trim();
    if device.len() != 32 || !device.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) { return Err("invalid device id".into()); }
    Ok(json!({"device":device, "root":format!("{:x}", Sha256::digest(state.to_str().ok_or("invalid state path")?.as_bytes()))}))
}
fn inspect(home: &Path, installed: &Path, kind: &str) -> Result<(Value, NativeConfig), String> { crate::install::service_definition::inspect_config_with(home, installed, kind) }
fn replaced_services(home: &Path, binding: &Value) -> Result<Option<(NativeConfig, NativeConfig)>, String> {
    let Some(replacement) = binding.get("replacement") else { return Ok(None) };
    let text = |v: &Value| v.as_str().map(str::to_owned).ok_or("invalid service replacement");
    let service = &binding["service"];
    let relay = |place: &Value, written: &Value| {
        let job = Job { kind: text(&service["kind"])?, label: text(&place["label"])?, path: text(&place["path"])?.into() };
        crate::install::service_definition::relay_from(home, job, &text(written)?)
    };
    Ok(Some((relay(service, &replacement["priorText"])?, relay(replacement, &replacement["text"])?)))
}
fn load_intent(state: &Path, host: &Host) -> Result<Option<Value>, String> {
    let path = state.join("update").join(INTENT_FILE);
    let bytes = crate::releases::status::read(&path, INTENT_LIMIT).map_err(|e| {
        if e == "update state exceeds size limit" {
            format!("acquisition intent exceeds the {INTENT_LIMIT}-byte limit; shorten the package or service paths and retry")
        } else {
            format!("invalid acquisition intent: {e}")
        }
    })?;
    let Some(bytes) = bytes else { return Ok(None); };
    let intent: Value = serde_json::from_slice(&bytes).map_err(|_| "invalid acquisition intent JSON".to_string())?;
    PackageOperations::validate_intent(&intent, host)?;
    let binding = device_binding(state, false).map_err(|e| format!("invalid acquisition intent: {e}"))?;
    if intent["binding"] != binding {
        return Err("acquisition intent differs from this installation; refusing recovery".into());
    }
    Ok(Some(intent))
}
pub(crate) fn intent_for_status(state: &Path) -> Result<Option<Value>, String> {
    let host = binding::host()?;
    load_intent(state, &host).map_err(|e| format!("{e}; inspect update state manually"))
}
impl PackageOperations {
    fn open_with(ctx: Context, binding: Value, create_device: bool) -> Result<Self, String> {
        Self::open_mode(ctx, binding, create_device, true)
    }
    fn open_recovery_with(ctx: Context, binding: Value) -> Result<Self, String> {
        Self::open_mode(ctx, binding, false, false)
    }
    fn open_mode(ctx: Context, binding: Value, create_device: bool, prepared: bool) -> Result<Self, String> {
        binding::verify(&binding, &ctx.host)?;
        let kind = binding["service"]["kind"].as_str().ok_or("native binding has no service kind")?;
        let (prior, replacement) = replaced_services(&ctx.home, &binding)?.unzip();
        let (receipt, config) = match prior {
            Some(prior) if !prepared => (prior.receipt(), prior),
            _ => inspect(&ctx.home, &ctx.installed, kind)?,
        };
        if receipt != binding["service"] { return Err("native service definition differs from the binding".into()); }
        ctx.endpoint.verify(&config)?;
        let mut endpoint = ctx.endpoint;
        if prepared {
            let prior = binding["priorCommit"].as_str().ok_or("invalid prior commit")?;
            if endpoint_revision(&mut endpoint)? != prior { return Err("owner endpoint revision does not match the bound prior commit".into()); }
            binding::verify_installed(&binding, &ctx.host, &ctx.installed, Some(prior))?;
        }
        let candidate = PathBuf::from(binding["packagePath"].as_str().ok_or("invalid package path")?);
        if prepared { binding::verify_candidate(&binding, &candidate)?; }
        let state = config.xdg.join("agent-relay");
        let update = state.join("update");
        if prepared { crate::releases::consent::prepare_state(&state)?; crate::releases::consent::prepare_state(&update)?; }
        let state = crate::releases::status::private_dir(&state)?;
        let update = crate::releases::status::private_dir(&update)?;
        device_binding(&state, create_device)?;
        let lock = OpenOptions::new().read(true).write(true).create(true).mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(update.join("transaction.lock")).map_err(|_| "cannot open transaction lock")?;
        let meta = lock.metadata().map_err(|_| "cannot inspect transaction lock")?;
        if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } { return Err("transaction lock must be a user-owned regular file".into()); }
        lock.set_permissions(fs::Permissions::from_mode(0o600)).map_err(|_| "cannot secure transaction lock")?;
        let lock = FileLock::try_new(lock).map_err(|_| "another updater owns the transaction lock")?;
        let installation = config.binary.parent().ok_or("installed executable has no package directory")?.to_path_buf();
        Ok(Self { host: ctx.host, home: ctx.home, installed: ctx.installed, state, installation, candidate, binding, config, replacement, going_back: false, endpoint, deadline: ctx.deadline, _lock: lock, exclusion: None, approval: ctx.approval, manager: ctx.manager })
    }
    fn check_approval(&self) -> Result<(), String> {
        if self.approval == Approval::TypedYes && binding::is_local(&self.binding) { return Ok(()); }
        crate::releases::activation::check_approval_for_binding(&self.state, &self.binding)
    }
    fn bound_service(&self) -> Result<NativeConfig, String> {
        let Some(replacement) = &self.replacement else {
            let (receipt, config) = inspect(&self.home, &self.installed, &self.config.kind)?;
            if receipt != self.binding["service"] { return Err("native service definition changed; recovery required".into()); }
            return Ok(config);
        };
        let ours = [self.config.definition(), replacement.definition()];
        for path in ours.iter().map(|d| &d.job.path) {
            if crate::install::service_definition::exists(path) && !ours.iter().any(|d| &d.job.path == path && d.is_in_place()) {
                return Err(format!("{} changed during the update; recovery required", path.display()));
            }
        }
        Ok(self.config.clone())
    }
    fn running_schema(&mut self) -> Result<u32, String> {
        let health = self.endpoint.send("GET", "/healthz", None, TIMEOUT).map_err(|_| "running relay health check failed")?;
        health["schema"].as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| "running relay reports no data schema".into())
    }
    fn is_replaced(&self) -> bool {
        self.replacement.as_ref().is_some_and(|r| r.definition().is_in_place())
    }
    fn changes_program(&self) -> bool {
        self.binding["priorExecutableSha256"] != self.binding["targetExecutableSha256"]
    }
    fn swaps_program(&self) -> bool {
        self.changes_program() && self.replacement.as_ref().is_none_or(|r| r.binary == self.config.binary)
    }
    fn kept(&self, id: &str) -> KeptVersion {
        KeptVersion::of(&self.state, id)
    }
    fn data(&self) -> Data<'_> {
        Data { state: &self.config.state, shared: &self.state, agents: &self.config.agents }
    }
    fn running_revision_report(&mut self) -> Result<Value, String> {
        let answer = self.endpoint.send("GET", "/v1/agents", None, TIMEOUT).map_err(|e| format!("running revision check failed: {}", e.message))?;
        Ok(answer["revision"].clone())
    }
    fn read_intent(&self) -> Result<Option<Value>, String> {
        let Some(intent) = load_intent(&self.state, &self.host)? else { return Ok(None); };
        if intent["bindingDigest"] != self.binding["bindingDigest"] {
            return Err("acquisition intent differs from this installation; refusing recovery".into());
        }
        Ok(Some(intent))
    }
    fn validate_intent(intent: &Value, host: &Host) -> Result<(), String> {
        let id = intent["transactionId"].as_str().unwrap_or("");
        let revision = intent["revision"].as_str().unwrap_or("");
        let request = intent["requestId"].as_str().unwrap_or("");
        if intent["schema"] != INTENT || !Self::valid_id(id) || !Self::valid_id(request)
            || revision.len() != 40 || !revision.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            || !intent["binding"].is_object() || !intent["bindingDigest"].is_string() {
            return Err("invalid acquisition intent".into());
        }
        let native = &intent["nativeBinding"];
        if !native.is_object() {
            return Err("incomplete acquisition intent: native binding is missing".into());
        }
        binding::verify(native, host).map_err(|e| format!("incomplete acquisition intent: invalid native binding: {e}"))?;
        if native["bindingDigest"] != intent["bindingDigest"] || native["priorCommit"] != intent["revision"] {
            return Err("inconsistent acquisition intent: native binding differs from intent".into());
        }
        Ok(())
    }
    fn valid_id(value: &str) -> bool {
        !value.is_empty() && value.len() <= 128 && value.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.~-".contains(&c))
    }
    fn remove_intent(&self) -> Result<(), String> {
        let update = self.state.join("update");
        match fs::remove_file(update.join(INTENT_FILE)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err("cannot remove acquisition intent; retry recovery".into()),
        }
        File::open(&update).and_then(|f| f.sync_all()).map_err(|_| "cannot sync update directory".into())
    }
    fn write_barrier(&self, record: &Value, phase: &str) -> Result<(), String> {
        let barrier = json!({"schema": BARRIER, "transactionId": record["transactionId"], "phase": phase, "revision": record["revision"], "binding": record["binding"]});
        crate::releases::consent::atomic_write(&self.state.join("update/admission-barrier.json"), barrier.to_string().as_bytes())
    }
    fn read_checked(&self) -> Result<Option<Value>, String> {
        let update = self.state.join("update");
        let record = crate::releases::status::record(&update.join("transaction.json"), JOURNAL)?;
        let barrier = crate::releases::status::record(&update.join("admission-barrier.json"), BARRIER)?;
        let intent = self.read_intent()?;
        if record.is_none() && barrier.is_none() {
            if intent.is_some() { return Err("interrupted acquisition intent; recovery required".into()); }
            return Ok(None);
        }
        if intent.is_some() { return Err("acquisition intent outlived prepared state; recovery required".into()); }
        let binding = device_binding(&self.state, false)?;
        for item in [&record, &barrier].into_iter().flatten() { if item["binding"] != binding { return Err("update state binding differs; recovery required".into()); } }
        let record = record.ok_or("barrier without transaction; recovery required")?;
        let target = &record["target"]; let native = &target["nativeBinding"];
        if native["bindingDigest"] != target["nativeBindingDigest"] || native["bindingDigest"] != self.binding["bindingDigest"] || native["identityDigest"] != target["identityDigest"] || native["identity"] != target["identity"] || record["revision"] != native["priorCommit"] { return Err("persisted native binding differs; recovery required".into()); }
        binding::verify(native, &self.host).map_err(|e| format!("persisted native binding differs: {e}; recovery required"))?;
        let phase = record["phase"].as_str().unwrap_or("");
        let terminal = ["activated", "rolled_back"].contains(&phase);
        if let Some(barrier) = barrier {
            if ["transactionId", "revision", "binding"].iter().any(|k| record[*k] != barrier[*k]) { return Err("journal and barrier disagree; recovery required".into()); }
            let barrier_phase = barrier["phase"].as_str().unwrap_or("");
            if barrier_phase != phase {
                // Proven durable-write intermediates for this exact transaction,
                // revision and binding: a live journal one step ahead of its
                // barrier, or recovery_required beside the previous live barrier.
                // A terminal journal may only finish removal of its own
                // recovery_required barrier. Anything else stays refused.
                if phase == "rolled_back" && barrier_phase == "recovery_required" {
                    fs::remove_file(update.join("admission-barrier.json")).map_err(|_| "cannot finish terminal barrier removal; retry recovery")?;
                    File::open(&update).and_then(|f| f.sync_all()).map_err(|_| "cannot sync update directory; retry recovery")?;
                } else if phase == "recovery_required" && ["prepared", "draining", "quiescent", "activating", "restarted"].contains(&barrier_phase) {
                    self.write_barrier(&record, phase)?;
                } else if Self::previous_live(phase) == Some(barrier_phase) {
                    self.write_barrier(&record, phase)?;
                } else {
                    return Err("journal and barrier disagree; recovery required".into());
                }
            }
        } else if phase == "recovery_required" {
            return Err("missing recovery barrier; recovery required".into());
        } else if !terminal {
            // A live journal alone holds admission closed; restore its matching barrier.
            self.write_barrier(&record, phase)?;
        }
        Ok(Some(record))
    }
    fn previous_live(phase: &str) -> Option<&'static str> {
        match phase {
            "draining" => Some("prepared"),
            "quiescent" => Some("draining"),
            "activating" => Some("quiescent"),
            "restarted" => Some("activating"),
            _ => None,
        }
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
    fn drain_status(&mut self, record: &Value) -> Result<bool, String> {
        let (id, revision, capability) = Self::drain_parts(record)?;
        match self.endpoint.send("GET", &Self::drain_query(&id, &revision, &capability), None, TIMEOUT) {
            Ok(v) => drain_quiesced(&v, &id, &revision),
            Err(e) if e.code.as_deref() == Some("drain_not_held") => Err("drain is not held by this transaction; recovery required".into()),
            Err(_) => Err("cannot prove owned drain; recovery required".into()),
        }
    }
    /// Poll the read-only idle probe without holding admission closed.
    /// A daemon predating the idle route answers 404; fall back to the
    /// legacy acquire-then-wait path for that daemon only.
    fn wait_idle(&mut self, revision: &str, limit: Duration) -> Result<(), String> {
        let deadline = Instant::now() + limit;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() { return Err(DEFERRED.into()); }
            match self.endpoint.send("GET", IDLE, None, TIMEOUT.min(remaining)) {
                Ok(v) => {
                    if v["idle"] == true {
                        if let Some(commit) = v["revision"]["commit"].as_str() {
                            if commit != revision { return Err("idle probe revision differs from the bound prior commit".into()); }
                        }
                        return Ok(());
                    }
                    std::thread::sleep(Duration::from_millis(20).min(remaining));
                }
                Err(e) if e.code.as_deref() == Some("not_found") => return Ok(()),
                Err(e) if e.transport => std::thread::sleep(Duration::from_millis(20).min(remaining)),
                Err(_) => std::thread::sleep(Duration::from_millis(20).min(remaining)),
            }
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
                Ok(v) => match drain_quiesced(&v, &id, &revision) {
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
    fn acquire_drain(&mut self, id: &str, revision: &str, request_id: &str) -> Result<Value, (String, bool)> {
        let health = self.endpoint.send("GET", "/healthz", None, TIMEOUT).map_err(|_| ("drain health check failed".to_string(), false))?;
        let running = health["revision"]["commit"].as_str().or_else(|| health["revision"].as_str()).ok_or(("relay revision unknown".to_string(), false))?;
        if running != revision { return Err(("running relay revision does not match the bound prior commit".into(), false)); }
        let body = json!({"transactionId":id, "revision":revision, "requestId":request_id});
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut ambiguous = false;
        let acquired = loop {
            let t = deadline.saturating_duration_since(Instant::now()).min(Duration::from_secs(5)).max(Duration::from_millis(1));
            match self.endpoint.send("POST", DRAIN, Some(&body), t) {
                Ok(v) => break v,
                Err(e) if (e.transport || e.code.as_deref() == Some("drain_held")) && Instant::now() < deadline => { ambiguous |= e.transport; std::thread::sleep(Duration::from_millis(20)); }
                Err(e) => return Err(("acquire failed; an existing hold was left in place".into(), ambiguous || e.transport)),
            }
        };
        let ownership = (acquired["reacquired"].as_bool(), acquired["recovered"].as_bool());
        if ownership != (Some(false), Some(false)) && !(ambiguous && ownership == (Some(true), Some(true))) { return Err(("acquire did not establish a new hold; existing hold left in place".into(), true)); }
        if !acquired["capability"].as_str().is_some_and(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))) { return Err(("acquire returned invalid capability".into(), true)); }
        if acquired["transactionId"] != id || acquired["revision"] != revision || acquired["held"] != true { return Err(("acquire returned invalid ownership".into(), true)); }
        let mut acquired = acquired; acquired["createdHere"] = json!(true); Ok(acquired)
    }
    fn release_intent_hold(&mut self, id: &str, revision: &str, capability: &str) -> Result<(), String> {
        let body = json!({"transactionId": id, "revision": revision, "capability": capability});
        match self.endpoint.send("DELETE", DRAIN, Some(&body), TIMEOUT) {
            Ok(v) if v["released"] == true && v["transactionId"] == id => {}
            Err(e) if e.code.as_deref() == Some("drain_not_held") => {}
            _ => return Err("cannot release own interrupted acquisition; retry recovery".into()),
        }
        match self.endpoint.send("GET", &Self::drain_query(id, revision, capability), None, TIMEOUT) {
            Err(e) if e.code.as_deref() == Some("drain_not_held") => Ok(()),
            _ => Err("cannot prove own interrupted acquisition is released; retry recovery".into()),
        }
    }
    fn reconcile_intent_hold(&mut self, id: &str, revision: &str, request_id: &str) -> Result<(), String> {
        let body = json!({"transactionId": id, "revision": revision, "requestId": request_id});
        let deadline = Instant::now() + Duration::from_secs(5).min(self.deadline.max(Duration::from_millis(50)));
        let response = loop {
            match self.endpoint.send("POST", DRAIN, Some(&body), TIMEOUT) {
                Ok(v) => break v,
                Err(e) if e.code.as_deref() == Some("drain_held") => return Err("foreign drain is held; refusing recovery and leaving it untouched; retry recovery after the foreign hold ends".into()),
                Err(e) if e.transport && Instant::now() < deadline => { std::thread::sleep(Duration::from_millis(20)); }
                Err(e) if e.transport => {
                    // The old daemon may have exited with its in-memory pause.
                    // Prove exclusion with the daemon lifetime lock before
                    // clearing the intent; a live unresponsive daemon keeps it.
                    self.prove_exclusion().map_err(|err| format!("cannot reconcile interrupted acquisition: {err}"))?;
                    self.remove_intent()?;
                    return Ok(());
                }
                Err(_) => return Err("cannot reconcile interrupted acquisition; retry recovery".into()),
            }
        };
        if response["transactionId"] != id || response["revision"] != revision || response["held"] != true {
            return Err("cannot prove owned interrupted acquisition; retry recovery".into());
        }
        let reacquired = response["reacquired"].as_bool();
        let recovered = response["recovered"].as_bool();
        let capability = response["capability"].as_str().filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))).map(str::to_owned);
        match (reacquired, recovered, capability) {
            (Some(false), Some(false), Some(cap)) | (Some(true), Some(true), Some(cap)) => {
                self.release_intent_hold(id, revision, &cap)?;
                self.remove_intent()
            }
            (Some(true), Some(false), _) => Err("drain is held for this transaction but not by the recorded request; capability unavailable; retry recovery after the owning updater releases it".into()),
            _ => Err("cannot prove ownership of interrupted acquisition; refusing to release; retry recovery".into()),
        }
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
    fn prove_exclusion(&mut self) -> Result<(), String> {
        if self.exclusion.is_some() { return Ok(()); }
        self.exclusion = Some(daemon_lock(&self.config.state)?);
        Ok(())
    }
    fn stop_service(&mut self) -> Result<(), String> {
        if self.exclusion.is_some() { return Ok(()); }
        if self.endpoint.send("GET", IDLE, None, TIMEOUT).is_ok_and(|v| v["idle"] == false) {
            return Err("the relay still runs work, so it was not stopped; retry recovery when that work is done".into());
        }
        self.bound_service()?;
        for service in [Some(&self.config), self.replacement.as_ref()].into_iter().flatten() {
            service.definition().job.order(Order::Stop, &mut self.manager)?;
        }
        self.prove_exclusion()
    }
    fn new_relay_answers(&mut self, record: &Value) -> bool {
        let (Some(id), Some(target)) = (record["transactionId"].as_str(), record["target"]["identity"]["commit"].as_str()) else { return false };
        self.approval == Approval::TypedYes && record["phase"] == "restarted"
            && self.replacement.as_ref().is_none_or(|next| next.definition().is_in_place() && !self.config.definition().is_in_place())
            && self.drain_status(record).is_err()
            && self.running_revision(target) == Ok(true)
            && self.prove_activated(id, target).is_ok()
    }
}
impl PackageOperations {
    fn record_snapshot_requirement(&self, id: &str, required: bool) -> Result<(), String> {
        let path = self.state.join("update/transaction.json");
        let mut record = crate::releases::status::record(&path, JOURNAL)?
            .ok_or("missing prepared transaction for snapshot decision")?;
        if record["transactionId"] != id {
            return Err("snapshot decision transaction differs; recovery required".into());
        }
        match record["snapshotRequired"].as_bool() {
            Some(true) if !required => {
                return Err("journal requires a snapshot but the candidate now looks compatible; refusing to weaken rollback protection".into());
            }
            Some(existing) if existing == required => return Ok(()),
            _ => {}
        }
        record["snapshotRequired"] = json!(required);
        crate::releases::consent::atomic_write(&path, record.to_string().as_bytes())
    }
}
impl Operations for PackageOperations {
    fn read(&mut self) -> Result<Option<Value>, String> { self.read_checked() }
    fn preflight(&mut self, record: &Value) -> Result<Value, String> {
        if unsafe { libc::geteuid() } == 0 { return Err("activation requires an unprivileged service owner".into()); }
        self.read_checked()?.ok_or("missing prepared transaction")?;
        self.bound_service()?.definition().job.is_loaded(&mut self.manager)?;
        let id = record["transactionId"].as_str().ok_or("missing transaction")?;
        let revision = record["revision"].as_str().ok_or("missing revision")?;
        let receipt = self.revalidate_live(revision)?;
        let barrier = crate::releases::status::record(&self.state.join("update/admission-barrier.json"), BARRIER)?.ok_or("missing admission barrier; refusing activation")?;
        if barrier["transactionId"] != id || barrier["revision"] != revision || barrier["phase"] != record["phase"] { return Err("admission barrier belongs to another transaction or phase".into()); }
        // Re-authorize at activation time, then require quiescence now.
        // Busy here defers without any phase transition or interruption;
        // the coordinator leaves the transaction prepared.
        self.check_approval()?;
        match self.drain_status(record)? {
            true => {}
            false => return Err(DEFERRED.into()),
        }
        // A candidate needs a snapshot unless it both reads and writes the
        // current schema: a new write schema is unreadable by the prior
        // release even when the candidate can read the old data.
        let approved = crate::releases::activation::approved_signed_candidate(&self.state, &self.binding);
        let current = self.running_schema()?;
        let candidate_schema = self.binding["dataSchema"].as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .or_else(|| approved.as_ref().map(|c| c.data_schema))
            .unwrap_or(current);
        let candidate_reads: Vec<u32> = self.binding["readsDataSchemas"].as_array()
            .map(|values| values.iter().filter_map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok())).collect())
            .or_else(|| approved.as_ref().map(|c| c.reads_data_schemas.clone()))
            .unwrap_or_else(|| vec![candidate_schema]);
        let by_rollback = binding::brings_data_back(&self.binding);
        let snapshot_required = crate::releases::schema::requires_snapshot(candidate_schema, &candidate_reads, current)
            || (by_rollback && KeptVersion::previous(&self.state).own_work()?.is_some());
        if snapshot_required {
            let returning = KeptVersion::previous(&self.state).data();
            let also: &[&Path] = if by_rollback { &[&self.installation, &returning] } else { &[&self.installation] };
            snapshot::check_room(&self.data(), also)?;
        }
        if self.changes_program() {
            let prior = self.running_revision_report()?;
            self.kept(id).save_program(&self.installation, &prior, current, by_rollback)?;
        }
        self.record_snapshot_requirement(id, snapshot_required)?;
        self.confirm_barrier(id)?; Ok(receipt)
    }
    fn transition(&mut self, id: &str, from: &str, to: &str, evidence: Value) -> Result<(), String> {
        crate::releases::transition::transition(&self.state, id, from, to, evidence).map(|_| ())
    }
    fn note(&mut self, id: &str, evidence: Value) -> Result<(), String> {
        let mut record = self.read_checked()?.ok_or("missing recovery journal")?;
        if record["transactionId"] != id || record["phase"] != "recovery_required" { return Err("recovery journal differs".into()); }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| "invalid clock")?.as_secs_f64();
        let mut entry = evidence.as_object().ok_or("invalid recovery evidence")?.clone();
        entry.insert("phase".into(), json!("recovery_required")); entry.insert("at".into(), json!(now));
        record["evidence"].as_array_mut().ok_or("invalid journal evidence")?.push(Value::Object(entry)); record["updatedAt"] = json!(now);
        crate::releases::consent::atomic_write(&self.state.join("update/transaction.json"), record.to_string().as_bytes())
    }
    fn activate_source(&mut self, record: &Value) -> Result<(), String> {
        let id = record["transactionId"].as_str().ok_or("missing transaction")?;
        let current = self.read_checked()?.ok_or("missing activation journal")?;
        if current["transactionId"] != id || current["phase"] != "activating" { return Err("transaction is not activating; refusing replacement".into()); }
        let revision = record["revision"].as_str().ok_or("missing revision")?;
        self.revalidate_live(revision)?;
        self.check_approval()?;
        self.wait_quiescent(&current, self.deadline)?;
        let barrier = crate::releases::status::record(&self.state.join("update/admission-barrier.json"), BARRIER)?.ok_or("missing admission barrier; refusing replacement")?;
        if barrier["transactionId"] != id || barrier["revision"] != revision || barrier["phase"] != current["phase"] { return Err("admission barrier is not this transaction's persisted barrier".into()); }
        self.confirm_barrier(id)?;
        let required = current["snapshotRequired"].as_bool().unwrap_or(false);
        if required {
            self.stop_service()?;
            self.kept(id).save_data(&self.data())?;
        }
        if !self.swaps_program() { return Ok(()); }
        let old = self.binding["priorExecutableSha256"].as_str().ok_or("invalid prior executable digest")?;
        let new = self.binding["targetExecutableSha256"].as_str().ok_or("invalid target executable digest")?;
        let swap = crate::releases::package_swap::Swap::open(&self.installation, old, new)?;
        swap.prepare(&self.candidate.join(crate::releases::package_files::BIN))?;
        self.revalidate_service()?; binding::verify_candidate(&self.binding, &self.candidate)?; swap.activate()?;
        if required && binding::brings_data_back(&self.binding) { KeptVersion::previous(&self.state).restore_data(&self.data())?; }
        Ok(())
    }
    fn restart(&mut self, _service: &Value) -> Result<(), String> {
        let prior = self.bound_service()?.definition();
        // Release the daemon lifetime lock before the service manager starts the replacement.
        self.exclusion = None;
        match self.replacement.as_ref().map(NativeConfig::definition) {
            None => prior.job.order(Order::Restart, &mut self.manager)?,
            Some(next) if self.going_back => next.replace_with(&prior, &mut self.manager)?,
            Some(next) => prior.replace_with(&next, &mut self.manager)?,
        }
        self.bound_service().map(|_| ())
    }
    fn prove_activated(&mut self, id: &str, target: &str) -> Result<(), String> {
        let current = self.read_checked()?.ok_or("missing activation journal")?;
        if current["transactionId"] != id || current["phase"] != "restarted" || current["target"]["identity"]["commit"] != target { return Err("activation journal is not ready to commit the target revision; recovery required".into()); }
        let barrier = crate::releases::status::record(&self.state.join("update/admission-barrier.json"), BARRIER)?.ok_or("missing admission barrier; refusing commit")?;
        if barrier["transactionId"] != id || barrier["phase"] != "restarted" || barrier["revision"] != current["revision"] { return Err("admission barrier does not belong to this restarted transaction; refusing commit".into()); }
        let deadline = self.deadline; let endpoint = &mut self.endpoint;
        // Verify exact revision, declared data schema, and readiness
        // (authenticated 200s) before the coordinator commits `activated`.
        let expected_schema = self.binding["dataSchema"].as_u64()
            .or_else(|| crate::releases::activation::approved_signed_candidate(&self.state, &self.binding).map(|c| u64::from(c.data_schema)))
            .and_then(|n| u32::try_from(n).ok());
        match expected_schema {
            Some(schema) => crate::releases::proof::prove_with_schema(id, target, schema, deadline, |m, p, b, t| endpoint.send(m, p, b, t)).map(|_| ()),
            None => crate::releases::proof::prove_with(id, target, deadline, |m, p, b, t| endpoint.send(m, p, b, t)).map(|_| ()),
        }
    }
    fn refresh_open(&mut self) -> Result<(), String> {
        let result = self.endpoint.send("POST", STATE, None, TIMEOUT).map_err(|_| "admission refresh failed; recovery required")?;
        if result["admissionClosed"] != false { return Err("admission remains closed; recovery required".into()); } Ok(())
    }
    fn prove_references(&mut self, record: &Value) -> Result<(), String> {
        let native = record["target"]["nativeBinding"].clone();
        if record["target"]["nativeBindingDigest"] != native["bindingDigest"] || native["bindingDigest"] != self.binding["bindingDigest"] || record["target"]["identity"] != native["identity"] || record["target"]["identityDigest"] != native["identityDigest"] { return Err("persisted native binding differs; recovery required".into()); }
        binding::verify(&native, &self.host)?;
        let config = self.bound_service()?;
        self.endpoint.verify(&config)
    }
    fn prove_recovery_drain(&mut self, record: &Value) -> Result<(), String> {
        let (id, revision, capability) = Self::drain_parts(record)?;
        let answer = self.endpoint.send("GET", &Self::drain_query(&id, &revision, &capability), None, TIMEOUT);
        if self.approval == Approval::TypedYes && !answer.as_ref().is_ok_and(|v| drain_quiesced(v, &id, &revision).is_ok()) {
            return self.stop_service();
        }
        match answer {
            Ok(v) => match drain_quiesced(&v, &id, &revision) {
                Ok(true) => Ok(()),
                Ok(false) => Err("drain is not quiescent; recovery required; retry recovery".into()),
                Err(_) => Err("drain ownership differs; recovery required; retry recovery".into()),
            },
            Err(e) if e.transport => {
                // A transport failure is not proof the daemon exited: a live but
                // unresponsive daemon returns one too. Prove exclusion with the
                // daemon lifetime lock and hold it across destructive steps.
                self.prove_exclusion()
            }
            Err(e) if e.code.as_deref() == Some("drain_not_held") => Err("drain is not held and the owner endpoint is reachable; refusing recovery without exclusive ownership; retry recovery".into()),
            Err(_) => Err("cannot prove owned drain or an exited daemon; recovery required; retry recovery".into()),
        }
    }
    fn restore_source(&mut self, record: &Value) -> Result<bool, String> {
        let native = record["target"]["nativeBinding"].clone();
        if record["target"]["nativeBindingDigest"] != native["bindingDigest"] || native["bindingDigest"] != self.binding["bindingDigest"] || record["target"]["identity"] != native["identity"] || record["target"]["identityDigest"] != native["identityDigest"] { return Err("persisted native binding differs; recovery required".into()); }
        binding::verify(&native, &self.host)?;
        let config = self.bound_service()?;
        let tx_id = record["transactionId"].as_str().unwrap_or("");
        let required = record["snapshotRequired"].as_bool().unwrap_or(false);
        let kept = self.kept(tx_id);
        let snapshot_present = kept.has_data();
        let old = native["priorExecutableSha256"].as_str().ok_or("invalid prior executable digest")?;
        let new = native["targetExecutableSha256"].as_str().ok_or("invalid target executable digest")?;
        let installation = config.binary.parent().ok_or("installed executable has no package directory")?;
        let mut installed = crate::releases::package_files::open_file(&config.binary, true)?;
        let current = crate::releases::package_files::hash(&mut installed)?;
        let tx = installation.join(crate::releases::package_files::SWAP);
        let backup = tx.join("old");
        if crate::releases::package_files::exists(&backup)? {
            crate::releases::package_files::checked(&backup, old).map_err(|_| "swap backup digest mismatch; recovery required; retry recovery after inspecting the backup")?;
        }
        let restored = if current == old { false } else if current == new {
            if !crate::releases::package_files::exists(&backup)? { return Err("rollback backup missing; recovery required; retry recovery after inspecting swap state".into()); }
            true
        } else { return Err("installed executable changed; recovery required; retry recovery".into()); };
        // Never put the prior executable back beside data it may not read. While
        // it is still installed nothing has been migrated, and none is needed.
        let candidate_ran = restored || self.is_replaced();
        if candidate_ran && required && !snapshot_present {
            return Err("snapshot manifest is missing for a transaction that required backup; refusing rollback without restoring database state; recovery required".into());
        }
        // Restore only this transaction's verified snapshot when required or
        // present. Committed user work is never touched here: this path runs
        // only before a durable terminal phase. Only an installed candidate can
        // have changed the data, so this comes before the swap, and a retry
        // after the swap keeps what the prior relay has written since. A prior
        // relay that is still running never gave up its databases; otherwise
        // hold the daemon's lifetime lock so that no daemon has them open.
        let revision = record["revision"].as_str().ok_or("missing revision")?;
        if candidate_ran && snapshot_present && !self.running_revision(revision)? {
            self.prove_exclusion()?;
            kept.restore_data(&self.data())?;
        }
        if restored || crate::releases::package_files::exists(&tx)? { crate::releases::package_swap::Swap::open(installation, old, new)?.rollback()?; }
        binding::verify_installed(&native, &self.host, &self.installed, Some(revision))?;
        self.going_back = true;
        Ok(candidate_ran)
    }
    fn running_revision(&mut self, revision: &str) -> Result<bool, String> {
        if self.exclusion.is_some() || (self.going_back && self.is_replaced()) { return Ok(false); }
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
        let attempted = record["evidence"].as_array().is_some_and(|e| e.iter().any(|entry| entry["phase"] == "draining"));
        let mut artifact_failed = false;
        if phase == "activated" {
            let tx = self.installation.join(crate::releases::package_files::SWAP); let done = self.installation.join(crate::releases::package_files::DONE);
            if crate::releases::package_files::exists(&tx)? || crate::releases::package_files::exists(&done)? {
                let old = self.binding["priorExecutableSha256"].as_str().ok_or("invalid prior executable digest")?;
                let new = self.binding["targetExecutableSha256"].as_str().ok_or("invalid target executable digest")?;
                crate::releases::package_swap::Swap::open(&self.installation, old, new)?.commit()?;
            }
        }
        if phase == "activated" && self.replacement.as_ref().is_none_or(|r| r.binary == self.config.binary) {
            artifact_failed = crate::releases::artifact_update::finish(&self.state, &self.installation, &self.candidate, &self.home, &self.binding, id)?;
        }
        if phase == "activated" && self.changes_program() { self.kept(id).become_previous()?; } else { self.kept(id).remove()?; }
        // A prepared transaction that was only cancelled keeps its approval.
        // The journal stays until the outcome is stored, so recovery retries it.
        if attempted {
            let outcome = if phase == "activated" { "activated" } else { "failed" };
            crate::releases::notices::record_outcome(
                &self.state,
                &crate::releases::notices::installation_id(&self.installation)?,
                self.binding["identity"]["manifestDigest"].as_str().unwrap_or(""),
                self.binding["targetCommit"].as_str().unwrap_or(""),
                outcome,
                crate::releases::notices::release_now(),
            )
            .map_err(|e| format!("update is {phase}, but its outcome could not be recorded: {e}; fix the release notice store and run `release recover-native {id}`"))?;
        }
        fs::remove_file(update.join("transaction.json")).map_err(|_| "cannot clear terminal journal")?;
        File::open(update).and_then(|f| f.sync_all()).map_err(|_| "cannot sync update directory".to_string())?;
        if artifact_failed { return Err("artifactd update failed; previous artifactd restored and relay remains updated".into()); }
        Ok(())
    }
}
fn serialize_intent(intent: &Value) -> Result<Vec<u8>, String> {
    let bytes = serde_json::to_vec(intent)
        .map_err(|e| format!("cannot serialize acquisition intent: {e}"))?;
    if bytes.len() as u64 > INTENT_LIMIT {
        return Err(format!("acquisition intent is {} bytes, exceeding the {INTENT_LIMIT}-byte limit; shorten the package or service paths and retry", bytes.len()));
    }
    Ok(bytes)
}
fn template_intent(binding: &Value) -> Value {
    json!({"schema": INTENT, "transactionId": format!("update-{}", "0".repeat(32)), "revision": binding["priorCommit"], "requestId": "0".repeat(32), "binding": {"device": "0".repeat(32), "root": "0".repeat(64)}, "bindingDigest": binding["bindingDigest"], "nativeBinding": binding})
}
fn prepare_with(ctx: Context, binding: &Value) -> Result<Value, String> {
    serialize_intent(&template_intent(binding))?;
    let mut ops = PackageOperations::open_with(ctx, binding.clone(), true)?;
    let previous = KeptVersion::previous(&ops.state);
    if ops.approval == Approval::SignedRelease && ops.changes_program() && previous.own_work()?.is_some() {
        return Err(format!(
            "the last rollback set work aside that no other copy has, and this update would remove it. Nothing was changed. `agent-relay rollback` brings it back. To give it up, delete {}",
            previous.folder().display()
        ));
    }
    let update = ops.state.join("update");
    for name in ["transaction.json", "admission-barrier.json", INTENT_FILE] {
        match fs::symlink_metadata(update.join(name)) {
            Ok(_) => return Err(format!("{name} already exists; recover it before preparing")), Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}, Err(_) => return Err(format!("cannot inspect {name}")),
        }
    }
    let id = format!("update-{}", uuid::Uuid::new_v4().simple());
    let revision = ops.binding["priorCommit"].as_str().ok_or("invalid prior commit")?.to_owned();
    let request_id = uuid::Uuid::new_v4().simple().to_string();
    let fingerprint = device_binding(&ops.state, false)?;
    let intent = json!({"schema": INTENT, "transactionId": id, "revision": revision, "requestId": request_id, "binding": fingerprint, "bindingDigest": ops.binding["bindingDigest"], "nativeBinding": ops.binding});
    let intent_bytes = serialize_intent(&intent)?;
    crate::releases::consent::atomic_write(&update.join(INTENT_FILE), &intent_bytes)?;
    // Stage only after approval, then wait for idle WITHOUT holding
    // admission.
    if let Err(e) = ops.check_approval() {
        let _ = ops.remove_intent();
        return Err(e);
    }
    if let Err(e) = ops.wait_idle(&revision, ops.deadline) {
        let _ = ops.remove_intent();
        return Err(e);
    }
    let acquired = match ops.acquire_drain(&id, &revision, &request_id) {
        Ok(acquired) => acquired,
        Err((message, keep_intent)) => {
            if !keep_intent { let _ = ops.remove_intent(); }
            return Err(message);
        }
    };
    // A task that won the race between the idle probe and acquiring the
    // drain leaves the relay non-quiescent: release the hold at once and
    // defer. Admission was closed only for this instant, nothing ran, and
    // no journal or barrier was written.
    if acquired["quiesced"] != true {
        let _ = ops.release_drain(&json!({"transactionId": id, "revision": revision, "drain": acquired}));
        let _ = ops.remove_intent();
        return Err(DEFERRED.into());
    }
    let prepared = (|| -> Result<Value, String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| "invalid clock")?.as_secs_f64();
        let record = json!({
            "schema": JOURNAL, "transactionId": id, "phase": "prepared", "revision": revision,
            "target": {"identity": ops.binding["identity"], "identityDigest": ops.binding["identityDigest"], "nativeBinding": ops.binding, "nativeBindingDigest": ops.binding["bindingDigest"]},
            "inventory": {"sourceRoot": ops.installation.to_str().ok_or("invalid installation path")?, "sourceCommit": revision},
            "state": [], "drain": acquired, "binding": fingerprint,
            "createdAt": now, "updatedAt": now, "evidence": [],
        });
        ops.wait_quiescent(&record, ops.deadline)?;
        let barrier = json!({"schema": BARRIER, "transactionId": id, "phase": "prepared", "revision": revision, "binding": fingerprint});
        crate::releases::consent::atomic_write(&update.join("transaction.json"), record.to_string().as_bytes())?;
        crate::releases::consent::atomic_write(&update.join("admission-barrier.json"), barrier.to_string().as_bytes())?;
        ops.confirm_barrier(&id)?;
        ops.remove_intent()?;
        Ok(json!({"transactionId": id, "phase": "prepared", "revision": revision, "bindingDigest": ops.binding["bindingDigest"]}))
    })();
    if prepared.is_err() {
        let cleared = ops.remove_own_prepared().is_ok();
        let released = ops.release_drain(&json!({"transactionId": id, "revision": revision, "drain": acquired})).is_ok();
        if cleared && released { let _ = ops.remove_intent(); }
    }
    prepared
}
fn recover_with(ctx: Context, binding: &Value, id: &str) -> Result<Value, String> {
    if !PackageOperations::valid_id(id) { return Err("invalid transaction ID".into()); }
    let state = ctx.endpoint.state.clone();
    let host = ctx.host;
    // Validate any acquisition intent without in-memory state before opening
    // the transaction or mutating anything.
    let intent = load_intent(&state, &host).map_err(|e| format!("{e}; retry recovery after inspecting update state"))?;
    let update_path = state.join("update");
    let journal_before = crate::releases::status::record(&update_path.join("transaction.json"), JOURNAL).map_err(|e| format!("{e}; retry recovery after inspecting update state"))?;
    if journal_before.is_none() && crate::releases::status::record(&update_path.join("admission-barrier.json"), BARRIER)?.is_some() {
        return Err(if intent.is_some() {
            "acquisition intent with barrier but no journal; recovery required; retry recovery after inspecting update state".into()
        } else {
            "admission barrier without a transaction; recovery required; retry recovery after inspecting update state".into()
        });
    }
    if let Some(intent) = &intent {
        if intent["transactionId"] != id { return Err("transaction ID differs; refusing recovery".into()); }
        if journal_before.is_none() {
            let mut ops = PackageOperations::open_recovery_with(ctx, intent["nativeBinding"].clone()).map_err(|e| format!("cannot establish exclusive recovery: {e}; retry recovery when the transaction lock is available"))?;
            let current = ops.read_intent().map_err(|e| format!("{e}; retry recovery after inspecting update state"))?.ok_or("acquisition intent disappeared; retry recovery after inspecting update state")?;
            if &current != intent { return Err("acquisition intent changed; retry recovery after inspecting update state".into()); }
            let update = ops.state.join("update");
            if crate::releases::status::record(&update.join("transaction.json"), JOURNAL)?.is_some() {
                return Err("transaction journal appeared; retry recovery after inspecting update state".into());
            }
            if crate::releases::status::record(&update.join("admission-barrier.json"), BARRIER)?.is_some() {
                return Err("acquisition intent with barrier but no journal; recovery required; retry recovery after inspecting update state".into());
            }
            let revision = intent["revision"].as_str().ok_or("invalid acquisition intent; retry recovery after inspecting update state")?;
            let request_id = intent["requestId"].as_str().ok_or("invalid acquisition intent; retry recovery after inspecting update state")?;
            ops.reconcile_intent_hold(id, revision, request_id)?;
            return Ok(json!({"transactionId": id, "phase": "reconciled", "recovered": true, "redone": false}));
        }
    }
    let mut ops = PackageOperations::open_recovery_with(ctx, binding.clone()).map_err(|e| format!("cannot establish exclusive recovery: {e}; retry recovery when the transaction lock is available"))?;
    let update = ops.state.join("update");
    let intent = ops.read_intent().map_err(|e| format!("{e}; retry recovery after inspecting update state"))?;
    let record_raw = match journal_before {
        Some(record) => Some(record),
        None => crate::releases::status::record(&update.join("transaction.json"), JOURNAL).map_err(|e| format!("{e}; retry recovery after inspecting update state"))?,
    };
    let mut finished = false;
    if let Some(record_raw) = &record_raw {
        if record_raw["transactionId"] != id { return Err("transaction ID differs; refusing recovery".into()); }
        let raw_phase = record_raw["phase"].as_str().ok_or("invalid transaction phase")?;
        finished = ops.new_relay_answers(record_raw);
        if !finished && !["activated", "rolled_back"].contains(&raw_phase) {
            // Prove exclusion before any barrier repair, intent removal or
            // journal transition so refused recovery leaves all state untouched.
            ops.prove_recovery_drain(record_raw)?;
        }
    }
    if let Some(intent) = intent {
        let Some(record_raw) = &record_raw else {
            return Err("acquisition intent changed during recovery; retry recovery after inspecting update state".into());
        };
        if intent["revision"] != record_raw["revision"] || intent["binding"] != record_raw["binding"] || record_raw["target"]["nativeBindingDigest"] != intent["bindingDigest"] {
            return Err("acquisition intent differs from transaction; refusing recovery; retry recovery after inspecting update state".into());
        }
        ops.remove_intent().map_err(|e| format!("{e}; retry recovery"))?;
    }
    let Some(record) = ops.read_checked().map_err(|e| format!("{e}; retry recovery after inspecting update state"))? else {
        return Ok(json!({"transactionId": id, "phase": "cleared", "recovered": true, "redone": false}));
    };
    if record["transactionId"] != id { return Err("transaction ID differs; refusing recovery".into()); }
    let mut phase = record["phase"].as_str().ok_or("invalid transaction phase")?.to_owned();
    if finished {
        ops.transition(id, &phase, "activated", json!({"reason": "the new relay answers"})).map_err(|e| format!("{e}; retry recovery"))?;
        phase = "activated".into();
    }
    if ["activated", "rolled_back"].contains(&phase.as_str()) {
        remove_own_terminal_barrier(&ops, &record, id)?;
        if phase == "rolled_back" { ops.release_drain(&record).map_err(|e| format!("{e}; retry recovery"))?; }
        ops.refresh_open().map_err(|e| format!("{e}; retry recovery"))?;
        ops.clear(id).map_err(|e| format!("{e}; retry recovery"))?;
        return Ok(json!({"transactionId": id, "phase": phase, "recovered": true, "redone": false}));
    }
    if phase != "recovery_required" {
        ops.transition(id, &phase, "recovery_required", json!({"reason": "interrupted activation recovery"})).map_err(|e| format!("{e}; retry recovery"))?;
    }
    crate::releases::coordinator::rollback(&mut ops, id, &json!({})).map_err(|e| format!("{e}; retry recovery after exclusive ownership is proven"))?;
    ops.clear(id).map_err(|e| format!("{e}; retry recovery"))?;
    Ok(json!({"transactionId": id, "phase": "rolled_back", "recovered": true, "redone": false}))
}
pub(crate) fn prepare_native(tag: &str, package: &Path, metadata: Option<(Value, Vec<u8>)>, deadline: Duration) -> Result<Value, String> {
    let (_, installed, service, config) = inspect_service()?;
    crate::releases::notices::require_approved_tag(&config.xdg.join("agent-relay"), &crate::releases::notices::default_installation()?, tag)?;
    let mut ctx = Context::with_config(config.clone(), deadline)?;
    ctx.endpoint.verify(&config)?;
    let revision = endpoint_revision(&mut ctx.endpoint)?;
    let mut file = crate::releases::package_files::open_file(&installed, true)?;
    let prior_sha = crate::releases::package_files::hash(&mut file)?;
    let manifest_raw = metadata.as_ref().map(|(_, manifest)| manifest.clone());
    let binding = match metadata {
        Some((identity, manifest)) => binding::bind_validated(tag, &identity, &manifest, &ctx.host, Some(&revision), &installed, &prior_sha, package, &service)?,
        None => binding::bind(tag, &ctx.host, Some(&revision), &installed, &prior_sha, package, &service)?,
    };
    // Manifest and artifact bytes must match the approved signed candidate
    // before any transaction is created.
    let artifact_bytes = crate::releases::activation::signed_artifact_bytes(&ctx.endpoint.state, &binding, package)?;
    crate::releases::activation::verify_signed_stage_bytes(
        &ctx.endpoint.state,
        &binding,
        manifest_raw.as_deref(),
        Some(&artifact_bytes),
    )?;
    prepare(&binding, deadline)
}
fn stored_binding(state: &Path, port: u16) -> Result<Option<(Value, Value)>, String> {
    let record = crate::releases::status::record(&state.join("update/transaction.json"), JOURNAL)?;
    let Some(record) = record else { return Ok(None) };
    let binding = record["target"]["nativeBinding"].clone();
    if !binding.is_object() { return Err(format!("the Python updater has to finish the recorded transaction; run `{}`", crate::releases::status::recovery_command(&record, port))); }
    Ok(Some((record, binding)))
}
fn recover_native_at(state: &Path, transaction: &str, ctx: Context) -> Result<Value, String> {
    if !PackageOperations::valid_id(transaction) { return Err("invalid transaction ID".into()); }
    let host = ctx.host;
    if let Some((record, binding)) = stored_binding(state, ctx.port)? {
        if record["transactionId"] != transaction { return Err("transaction ID differs; refusing recovery".into()); }
        return recover_with(ctx, &binding, transaction);
    }
    let intent = load_intent(state, &host).map_err(|e| format!("{e}; retry recovery after inspecting update state"))?;
    if let Some(intent) = intent {
        if intent["transactionId"] != transaction { return Err("transaction ID differs; refusing recovery".into()); }
        return recover_with(ctx, &intent["nativeBinding"], transaction);
    }
    if crate::releases::status::record(&state.join("update/admission-barrier.json"), BARRIER)?.is_some() {
        return Err("admission barrier without a transaction; refusing recovery; retry recovery after inspecting update state".into());
    }
    Ok(json!({"transactionId": transaction, "phase": "cleared", "recovered": true, "redone": false}))
}
pub(crate) fn recover_native(transaction: &str, deadline: Duration) -> Result<Value, String> {
    if !PackageOperations::valid_id(transaction) { return Err("invalid transaction ID".into()); }
    let (_, _, _, config) = inspect_service()?;
    let state = config.xdg.join("agent-relay");
    let ctx = Context::with_config(config, deadline)?;
    recover_native_at(&state, transaction, ctx)
}
pub(crate) fn activate_native(transaction: &str, deadline: Duration) -> Result<Value, String> {
    let (_, _, _, config) = inspect_service()?;
    let state = config.xdg.join("agent-relay");
    let (record, binding) = stored_binding(&state, config.port)?.ok_or("no prepared native transaction is recorded")?;
    if record["transactionId"] != transaction { return Err("transaction ID differs from the recorded journal; refusing apply".into()); }
    // A transaction prepared without an approval can only be cancelled.
    crate::releases::activation::check_approval_for_binding(&state, &binding)
        .map_err(|e| format!("{e}. To cancel this transaction, run `agent-relay release recover-native {transaction}`."))?;
    activate(transaction, &binding, deadline)
}
pub(crate) fn status_native() -> Result<Value, String> {
    let (_, _, _, config) = inspect_service()?;
    crate::releases::status::status_native(&config.xdg.join("agent-relay"), config.port)
}
pub(crate) fn prepare(binding: &Value, deadline: Duration) -> Result<Value, String> { prepare_with(Context::from_env(deadline)?, binding) }
pub(crate) const ROLLED_BACK: &str = "activation failed; the prior executable was restored";
pub(crate) fn activate(transaction: &str, binding: &Value, deadline: Duration) -> Result<Value, String> {
    match activate_with(Context::from_env(deadline)?, transaction, binding)? {
        Outcome::Activated => Ok(json!({"transactionId": transaction, "phase": "activated"})),
        Outcome::RolledBack(_) => Err(ROLLED_BACK.into()),
    }
}
fn activate_with(ctx: Context, transaction: &str, binding: &Value) -> Result<Outcome, String> {
    let mut ops = PackageOperations::open_with(ctx, binding.clone(), false)?;
    crate::releases::coordinator::activate(&mut ops, transaction)
}
pub(crate) fn replace(home: &Path, prior: &NativeConfig, next: &NativeConfig, target: &Target, package: &Path, deadline: Duration) -> Result<(), String> {
    let revision = endpoint_revision(&mut Endpoint::of(prior)?)?;
    let replacement = (prior.text != next.text)
        .then(|| json!({"label": next.label, "path": next.path, "text": next.text, "priorText": prior.text}));
    let binding = binding::bind_local(target, replacement, &binding::host()?, &revision, &prior.binary, package, &prior.receipt())?;
    let prepared = prepare_with(Context::of(home, prior, deadline)?, &binding)?;
    let id = prepared["transactionId"].as_str().ok_or("missing transaction")?;
    match activate_with(Context::of(home, prior, deadline)?, id, &binding)? {
        Outcome::Activated => Ok(()),
        Outcome::RolledBack(failure) => Err(format!("{failure}; the earlier relay was put back")),
    }
}
fn interrupted(home: &Path) -> Option<(PathBuf, &'static str)> {
    crate::install::service_definition::state_folders(home).into_iter().find_map(|(_, xdg)| {
        let state = xdg.join("agent-relay");
        let name = ["transaction.json", INTENT_FILE].into_iter().find(|name| state.join("update").join(name).exists())?;
        Some((state, name))
    })
}
pub(crate) fn is_interrupted(home: &Path) -> bool { interrupted(home).is_some() }
pub(crate) fn recover_interrupted(home: &Path, kind: &str, deadline: Duration) -> Result<Value, String> {
    let (state, name) = interrupted(home).ok_or("no update was interrupted")?;
    let bytes = crate::releases::status::read(&state.join("update").join(name), 4 * INTENT_LIMIT)?.ok_or("update state disappeared")?;
    let record: Value = serde_json::from_slice(&bytes).map_err(|_| "invalid update state JSON")?;
    let binding = if name == INTENT_FILE { &record["nativeBinding"] } else { &record["target"]["nativeBinding"] };
    let relay = match replaced_services(home, binding)? {
        Some((prior, _)) => prior,
        None => crate::install::service_definition::installed_relay(home, kind)?.ok_or("an update did not finish, and no service definition is left to finish it with")?,
    };
    let id = record["transactionId"].as_str().ok_or("invalid update state")?;
    recover_native_at(&state, id, Context::of(home, &relay, deadline)?)
}
fn remove_own_terminal_barrier(ops: &PackageOperations, record: &Value, id: &str) -> Result<(), String> {
    let update = ops.state.join("update");
    let Some(barrier) = crate::releases::status::record(&update.join("admission-barrier.json"), BARRIER)? else { return Ok(()); };
    if barrier["transactionId"] != id || barrier["revision"] != record["revision"] || barrier["binding"] != record["binding"] {
        return Err("foreign admission barrier; recovery refused; retry recovery after inspecting update state".into());
    }
    fs::remove_file(update.join("admission-barrier.json")).map_err(|_| "cannot remove own terminal barrier; retry recovery")?;
    File::open(&update).and_then(|f| f.sync_all()).map_err(|_| "cannot sync update state; retry recovery".into())
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;
    use crate::client::RequestError;
    use crate::releases::binding::{self, host};
    use std::{cell::{Cell, RefCell}, os::unix::fs::PermissionsExt, rc::Rc};
    const TAG: &str = "1.2.3";
    const PRIOR: &str = "1111111111111111111111111111111111111111";
    const TARGET: &str = "2222222222222222222222222222222222222222";
    fn write(p: &Path, b: &[u8], m: u32) { fs::write(p, b).unwrap(); fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap(); }
    fn sum(bin: &[u8]) -> Vec<u8> {
        [("agent-relay", bin.to_vec()), ("LICENSE", b"license\n".to_vec()), ("README.txt", b"readme\n".to_vec())]
            .iter().map(|(n, b)| format!("{:x}  {n}\n", Sha256::digest(b))).collect::<String>().into_bytes()
    }
    fn manifest(candidate: &Path, platform: &str, arch: &str) -> String {
        let files: Vec<Value> = [("agent-relay", "100755"), ("LICENSE", "100644"), ("README.txt", "100644"), ("SHA256SUMS", "100644")].iter().map(|(n, m)| {
            json!({"path":format!("native/{platform}-{arch}/{n}"), "mode":m, "sha256":format!("{:x}", Sha256::digest(fs::read(candidate.join(n)).unwrap()))})
        }).collect();
        json!({"schema":"agent-relay.update/v1","repository":"Ami-Khokhar/agent-relay","version":TAG,"tag":TAG,"commit":TARGET,"files":files}).to_string()
    }
    struct F { base: PathBuf, home: PathBuf, binary: PathBuf, candidate: PathBuf, state: PathBuf, port: u16, token: String, binding: Value }
    impl Drop for F { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.base); } }
    fn fixture() -> F {
        let base = crate::testing::temp_dir().canonicalize().unwrap().join(format!("pkg-ops-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir(&base).unwrap(); fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
        let home = base.join("home"); fs::create_dir(&home).unwrap(); fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        let install = home.join("install"); fs::create_dir(&install).unwrap(); fs::set_permissions(&install, fs::Permissions::from_mode(0o700)).unwrap();
        let binary = install.join("agent-relay"); write(&binary, b"prior binary", 0o755);
        for (n, b, m) in [("LICENSE", &b"license\n"[..], 0o644), ("README.txt", b"readme\n", 0o644)] { write(&install.join(n), b, m); }
        write(&install.join("SHA256SUMS"), &sum(b"prior binary"), 0o644);
        let candidate = base.join("candidate"); fs::create_dir(&candidate).unwrap(); fs::set_permissions(&candidate, fs::Permissions::from_mode(0o700)).unwrap();
        for (n, b, m) in [("agent-relay", &b"target binary"[..], 0o755), ("LICENSE", b"license\n", 0o644), ("README.txt", b"readme\n", 0o644)] { write(&candidate.join(n), b, m); }
        write(&candidate.join("SHA256SUMS"), &sum(b"target binary"), 0o644);
        let token_file = home.join("token"); write(&token_file, b"tok", 0o600);
        let agents = home.join("agents.json"); write(&agents, b"{}", 0o600);
        let daemon_state = home.join(".local/state/agent-relay-native-service");
        fs::create_dir_all(&daemon_state).unwrap();
        fs::set_permissions(&daemon_state, fs::Permissions::from_mode(0o700)).unwrap();
        write(&daemon_state.join("executions.lock"), b"", 0o600);
        {
            let db = rusqlite::Connection::open(daemon_state.join("executions.sqlite3")).unwrap();
            db.execute_batch("CREATE TABLE IF NOT EXISTS t(id TEXT PRIMARY KEY, v TEXT); INSERT OR IGNORE INTO t VALUES ('id-1','before');").unwrap();
        }
        fs::write(daemon_state.join("app-schema.json"), b"{\"schema\":1}\n").unwrap();
        let port = 43125;
        let service = crate::install::service_definition::fixture_definition(&home, &binary, port, &token_file, &agents).unwrap();
        let h = host().unwrap();
        let raw = manifest(&candidate, h.platform, h.architecture);
        let prior = format!("{:x}", Sha256::digest(b"prior binary"));
        let binding = binding::bind_with(TAG, |p: &str, _| Ok(if p.contains("/releases/tags/") { json!({"tag_name":TAG,"draft":false,"prerelease":false,"html_url":format!("https://github.com/Ami-Khokhar/agent-relay/releases/tag/{TAG}"),"id":1,"published_at":"now","assets":[{"name":"agent-relay-manifest.json","id":2,"updated_at":"now"}]}).to_string().into_bytes() } else if p.contains("/git/ref/") { json!({"object":{"type":"commit","sha":TARGET}}).to_string().into_bytes() } else { raw.clone().into_bytes() }), &h, Some(PRIOR), &binary, &prior, &candidate, &service).unwrap();
        let f = F { base, home: home.clone(), binary, candidate, state: home.join(".local/state/agent-relay-native-service/xdg/agent-relay"), port, token: "tok".into(), binding };
        let schema = crate::releases::schema::CURRENT_DATA_SCHEMA;
        approve(&f, schema, vec![schema]);
        f
    }
    struct Fake {
        rev: String, drain_rev: String, busy: bool, held: bool, tx: Option<String>,
        request_id: Option<String>, capability: String, request_ids: Vec<String>, deletes: usize,
        posts: usize, requests: usize, on_post: Option<Box<dyn FnMut(usize)>>,
        intent_path: Option<PathBuf>, intent_seen: Option<Value>,
        panic_after_accept: bool, lost_first_response: bool,
        down: bool, fail_post_at: Option<usize>, state_tx_override: Option<String>, idle_then_busy: bool,
    }
    fn new_fake() -> Rc<RefCell<Fake>> {
        Rc::new(RefCell::new(Fake {
            rev: PRIOR.into(), drain_rev: PRIOR.into(), busy: false, held: false, tx: None,
            request_id: None, capability: "a".repeat(64), request_ids: Vec::new(), deletes: 0,
            posts: 0, requests: 0, on_post: None, intent_path: None, intent_seen: None,
            panic_after_accept: false, lost_first_response: false,
            down: false, fail_post_at: None, state_tx_override: None, idle_then_busy: false,
        }))
    }
    fn endpoint(f: &F, fake: Rc<RefCell<Fake>>) -> Endpoint {
        let barrier = f.state.join("update/admission-barrier.json");
        Endpoint { base: url::Url::parse(&format!("http://127.0.0.1:{}/", f.port)).unwrap(), token: f.token.clone(), state: f.state.clone(), request: Some(Box::new(move |method, path, body, _| {
            let mut s = fake.borrow_mut();
            s.requests += 1;
            if s.down { return Err(RequestError { code: None, transport: true, message: "injected unreachable daemon".into(), reply: None }); }
            let reply = |s: &Fake| { if let Some(tx) = &s.state_tx_override { return json!({"admissionClosed":true,"barrier":{"transactionId":tx}}); } let id = fs::read_to_string(&barrier).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v["transactionId"].as_str().map(str::to_owned)); if let Some(id) = id { json!({"admissionClosed":true,"barrier":{"transactionId":id}}) } else { json!({"admissionClosed":false,"barrier":null}) } };
            if method == "GET" && (path == "/healthz" || path == "/v1/agents") { return Ok(json!({"revision":{"commit":s.rev},"schema":crate::releases::schema::CURRENT_DATA_SCHEMA})); }
            if method == "POST" && path == DRAIN {
                let b = body.unwrap();
                let tx = b["transactionId"].as_str().unwrap().to_owned();
                let rev = b["revision"].as_str().unwrap().to_owned();
                let req = b["requestId"].as_str().unwrap().to_owned();
                s.request_ids.push(req.clone());
                if let Some(p) = &s.intent_path { s.intent_seen = fs::read(p).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()); }
                if s.held {
                    if s.tx.as_deref() != Some(tx.as_str()) { return Err(RequestError { code: Some("drain_held".into()), transport: false, message: format!("held by {}", s.tx.clone().unwrap_or_default()), reply: None }); }
                    if s.drain_rev != rev { return Err(RequestError { code: Some("revision_mismatch".into()), transport: false, message: "revision".into(), reply: None }); }
                    let recovered = s.request_id.as_deref() == Some(req.as_str());
                    let mut v = json!({"transactionId":tx,"revision":rev,"held":true,"quiesced":!s.busy,"active":s.busy as u8,"queued":0,"workflows":0,"reacquired":true,"recovered":recovered});
                    if recovered { v["capability"] = json!(s.capability); }
                    return Ok(v);
                }
                s.tx = Some(tx.clone()); s.drain_rev = rev.clone(); s.held = true; s.request_id = Some(req);
                if s.panic_after_accept { panic!("killed after the relay accepted the drain request"); }
                if s.lost_first_response { s.lost_first_response = false; return Err(RequestError { code: None, transport: true, message: "lost response".into(), reply: None }); }
                return Ok(json!({"transactionId":tx,"revision":rev,"held":true,"quiesced":!s.busy,"active":s.busy as u8,"queued":0,"workflows":0,"capability":s.capability,"reacquired":false,"recovered":false}));
            }
            if method == "DELETE" && path == DRAIN {
                let b = body.unwrap();
                if !s.held { return Err(RequestError { code: Some("drain_not_held".into()), transport: false, message: "absent".into(), reply: None }); }
                if b["capability"].as_str() != Some(s.capability.as_str()) || b["transactionId"].as_str() != s.tx.as_deref() || b["revision"].as_str() != Some(s.drain_rev.as_str()) {
                    return Err(RequestError { code: Some("capability_mismatch".into()), transport: false, message: "refused".into(), reply: None });
                }
                s.held = false; s.deletes += 1;
                return Ok(json!({"released":true,"transactionId":b["transactionId"]}));
            }
            if method == "GET" && path.starts_with(DRAIN) {
                if !s.held { return Err(RequestError { code: Some("drain_not_held".into()), transport: false, message: "absent".into(), reply: None }); }
                let query = path.split_once('?').map_or("", |(_, q)| q);
                let mut cap = String::new(); let mut tx = String::new(); let mut rev = String::new();
                for (k, v) in url::form_urlencoded::parse(query.as_bytes()) { let value = v.into_owned(); match k.as_ref() { "capability" => cap = value, "transactionId" => tx = value, "revision" => rev = value, _ => {} } }
                if cap != s.capability || tx != s.tx.clone().unwrap_or_default() || rev != s.drain_rev { return Err(RequestError { code: Some("capability_mismatch".into()), transport: false, message: "refused".into(), reply: None }); }
                let b = s.busy;
                return Ok(json!({"transactionId":s.tx.clone().unwrap(),"revision":s.drain_rev,"held":true,"quiesced":!b,"active":b as u8,"queued":0,"workflows":0,"capability":s.capability}));
            }
            if method == "GET" && path == IDLE { let idle = if s.idle_then_busy { s.idle_then_busy = false; s.busy = true; true } else { !s.busy }; let b = s.busy; return Ok(json!({"idle":idle,"revision":{"commit":s.rev},"active":b as u8,"queued":0,"workflows":0,"durableQueued":0,"held":s.held})); }
            if path == STATE { if method == "POST" { s.posts += 1; let n = s.posts; if let Some(cb) = s.on_post.as_mut() { cb(n); } if s.fail_post_at == Some(n) { return Err(RequestError { code: Some("unavailable".into()), transport: false, message: "injected state failure".into(), reply: None }); } } return Ok(reply(&s)); }
            Err(RequestError::from("unexpected request"))
        })) }
    }
    fn told(f: &F, mut orders: Box<dyn FnMut(&[String]) -> Result<(), String>>) -> Manager {
        let path = f.binding["service"]["path"].as_str().unwrap().to_owned();
        Box::new(move |args| match args.iter().any(|a| a == "print" || a == "show") {
            true => Ok(Some(format!("path = {path}\nLoadState=loaded\nFragmentPath={path}\n"))),
            false => orders(args).map(|()| Some(String::new())),
        })
    }
    fn ctx(f: &F, fake: Rc<RefCell<Fake>>) -> Context { Context { host: host().unwrap(), home: f.home.clone(), installed: f.binary.clone(), port: f.port, endpoint: endpoint(f, fake), deadline: Duration::from_millis(120), approval: Approval::SignedRelease, manager: told(f, Box::new(|_| Err("no order was expected".into()))) } }
    fn prep(f: &F, fake: Rc<RefCell<Fake>>) -> Result<Value, String> { prepare_with(ctx(f, fake), &f.binding) }
    fn open_ops(f: &F, fake: Rc<RefCell<Fake>>, create: bool) -> Result<PackageOperations, String> { PackageOperations::open_with(ctx(f, fake), f.binding.clone(), create) }
    fn open_recovery_ops(f: &F, fake: Rc<RefCell<Fake>>) -> Result<PackageOperations, String> { PackageOperations::open_recovery_with(ctx(f, fake), f.binding.clone()) }
    /// Where the daemon keeps its databases, unlike the updater's `f.state`.
    fn data(f: &F) -> PathBuf { f.home.join(".local/state/agent-relay-native-service") }
    fn save_data(f: &F, tx: &str) {
        let agents = f.home.join("agents.json");
        KeptVersion::of(&f.state, tx).save_data(&Data { state: &data(f), shared: &f.state, agents: &agents }).unwrap();
    }
    fn task_db(f: &F, sql: &str) -> rusqlite::Connection {
        let db = rusqlite::Connection::open(data(f).join("executions.sqlite3")).unwrap();
        db.execute_batch(sql).unwrap(); db
    }
    #[test]
    fn drain_status_requires_matching_ownership_and_complete_consistent_counts() {
        let good = json!({"transactionId":"t", "revision":"r", "held":true, "quiesced":true, "active":0, "queued":0, "workflows":0});
        assert_eq!(drain_quiesced(&good, "t", "r"), Ok(true));
        for key in [
            "active",
            "queued",
            "workflows",
            "quiesced",
            "held",
            "revision",
            "transactionId",
        ] {
            let mut malformed = good.clone();
            malformed.as_object_mut().unwrap().remove(key);
            assert!(drain_quiesced(&malformed, "t", "r").is_err(), "{key}");
        }
        let mut inconsistent = good;
        inconsistent["active"] = json!(1);
        assert!(drain_quiesced(&inconsistent, "t", "r").is_err());
    }
    fn approve_new_schema(f: &F) {
        fs::remove_file(crate::releases::notices::store_path(&f.state)).unwrap();
        approve(f, 2, vec![1, 2]);
    }
    fn approve(f: &F, data_schema: u32, reads_data_schemas: Vec<u32>) {
        use crate::releases::notices::{approve_verified, store_candidate, Candidate, Surface};
        let installation = crate::releases::notices::default_installation().unwrap();
        let now = crate::releases::notices::release_now();
        let cand = Candidate {
            repository: "Ami-Khokhar/agent-relay".into(),
            version: "1.3.0".into(), tag: "v1.3.0".into(), commit: TARGET.into(),
            platform: host().unwrap().platform.into(),
            severity: "routine".into(), category: "feature".into(), sequence: 12,
            metadata_digest: "d".repeat(64), identity_digest: "e".repeat(64),
            artifact_sha256: "b".repeat(64),
            manifest_digest: f.binding["identity"]["manifestDigest"].as_str().unwrap().into(),
            notes: "notes".into(), expires_at: now + 3600,
            affected_versions: vec![], data_schema, reads_data_schemas,
            artifact_name: "agent-relay-native-linux-x86_64.tar.gz".into(), artifact_size: 10,
        };
        store_candidate(&f.state, &installation, "1.2.0", &cand, now).unwrap();
        approve_verified(&f.state, &installation, &cand, Surface::Cli, now).unwrap();
    }
    fn intent_path(f: &F) -> PathBuf { f.state.join("update").join(INTENT_FILE) }
    fn daemon_lock_path(f: &F) -> PathBuf { f.home.join(".local/state/agent-relay-native-service/executions.lock") }
    fn try_daemon_lock(path: &Path) -> Result<File, String> {
        let file = OpenOptions::new().read(true).write(true).create(true).mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).map_err(|e| e.to_string())?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 { return Err("daemon execution lock is held".into()); }
        Ok(file)
    }
    fn hold_daemon_lock(f: &F) -> File { try_daemon_lock(&daemon_lock_path(f)).unwrap() }
    fn seed_intent(f: &F, fake: Rc<RefCell<Fake>>, id: &str, request: &str) {
        let _ = open_ops(f, fake, true).unwrap();
        let fingerprint = device_binding(&f.state, false).unwrap();
        let intent = json!({"schema": INTENT, "transactionId": id, "revision": PRIOR, "requestId": request, "binding": fingerprint, "bindingDigest": f.binding["bindingDigest"], "nativeBinding": f.binding});
        crate::releases::consent::atomic_write(&intent_path(f), intent.to_string().as_bytes()).unwrap();
    }
    fn rehash_binding(mut binding: Value, package_path: String) -> Value {
        binding["packagePath"] = json!(package_path);
        binding.as_object_mut().unwrap().remove("bindingDigest");
        let digest = crate::releases::consent::digest(&binding);
        binding["bindingDigest"] = json!(digest);
        binding
    }
    fn binding_for_intent_size(
        binding: &Value,
        fingerprint: &Value,
        target_size: usize,
    ) -> (Value, String) {
        let mut path = "/a".to_owned();
        let candidate = rehash_binding(binding.clone(), path.clone());
        let size = serialize_intent(&intent_value(&candidate, fingerprint))
            .unwrap()
            .len();
        let padding = target_size
            .checked_sub(size)
            .expect("minimal package path must fit the target intent size");
        path.push_str(&"a".repeat(padding));
        (rehash_binding(binding.clone(), path.clone()), path)
    }
    fn long_path_intent(f: &F, fake: Rc<RefCell<Fake>>) -> (Value, Vec<u8>) {
        let _ = open_ops(f, fake, true).unwrap();
        let fingerprint = device_binding(&f.state, false).unwrap();
        let (binding, _) = binding_for_intent_size(&f.binding, &fingerprint, 4396);
        assert_eq!(
            binding["identityDigest"],
            json!(crate::releases::consent::digest(&binding["identity"]))
        );
        let intent = intent_value(&binding, &fingerprint);
        let bytes = serialize_intent(&intent).unwrap();
        assert_eq!(bytes.len(), 4396);
        assert!(bytes.len() > 4096);
        write(&intent_path(f), &bytes, 0o600);
        (intent, bytes)
    }
    fn intent_value(binding: &Value, fingerprint: &Value) -> Value {
        json!({"schema": INTENT, "transactionId": "update-0123456789abcdef0123456789abcdef", "revision": PRIOR, "requestId": "0123456789abcdef0123456789abcdef", "binding": fingerprint, "bindingDigest": binding["bindingDigest"], "nativeBinding": binding})
    }
    fn valid_intent(binding: &Value, pad: &str) -> Value {
        let mut intent = intent_value(
            binding,
            &json!({"device": "0".repeat(32), "root": "0".repeat(64)}),
        );
        intent["pad"] = json!(pad);
        intent
    }
    fn set_phase(f: &F, name: &str, phase: &str) {
        let path = f.state.join("update").join(name);
        let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        value["phase"] = json!(phase);
        write(&path, value.to_string().as_bytes(), 0o600);
    }
    fn activate_target(f: &F) -> PathBuf {
        let install = f.binary.parent().unwrap().to_path_buf();
        let old = f.binding["priorExecutableSha256"].as_str().unwrap();
        let new = f.binding["targetExecutableSha256"].as_str().unwrap();
        let swap = crate::releases::package_swap::Swap::open(&install, old, new).unwrap();
        swap.prepare(&f.candidate.join(crate::releases::package_files::BIN)).unwrap();
        swap.activate().unwrap();
        install.join(crate::releases::package_files::SWAP)
    }
    fn recovery_required_with_target(f: &F, fake: Rc<RefCell<Fake>>) -> PathBuf {
        let swap = activate_target(f);
        set_phase(f, "transaction.json", "recovery_required");
        set_phase(f, "admission-barrier.json", "recovery_required");
        let mut s = fake.borrow_mut();
        s.held = false; s.down = true; s.rev = TARGET.into();
        swap
    }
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
        ops.manager = told(&f, Box::new(move |args| {
            assert!(args.iter().any(|a| a.contains("restart") || a.contains("kickstart")));
            let rec: Value = serde_json::from_slice(&fs::read(path.join("transaction.json")).unwrap()).unwrap();
            assert_eq!(rec["transactionId"], tid);
            inner.borrow_mut().rev = TARGET.into(); Ok(())
        }));
        assert_eq!(crate::releases::coordinator::activate(&mut ops, &tx).unwrap(), crate::releases::coordinator::Outcome::Activated);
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
        fs::remove_dir_all(&f.state).unwrap(); // the fixture's approval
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
        let err = crate::releases::coordinator::activate(&mut ops, &tx).err().unwrap();
        assert!(err.contains("changed before replacement"), "{err}");
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
    }
    #[test]
    fn changed_candidate_before_switch_leaves_executable_untouched() {
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let candidate = f.candidate.join(crate::releases::package_files::BIN);
        // The third write is the last barrier confirmation before the switch.
        fake.borrow_mut().on_post = Some(Box::new(move |n| if n == 3 { fs::write(&candidate, b"other binary").unwrap(); }));
        let mut ops = open_ops(&f, fake.clone(), false).unwrap();
        // The fake restart also proves the switch never happened: only a switch restarts.
        ops.manager = told(&f, Box::new(|_| panic!("restarted after the candidate changed")));
        assert_eq!(crate::releases::coordinator::activate(&mut ops, &tx).unwrap(), Outcome::RolledBack("swap file digest mismatch".into()));
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
    }
    #[test]
    fn idle_race_defers_without_journal_and_releases_hold() {
        let f = fixture(); let fake = new_fake(); fake.borrow_mut().idle_then_busy = true;
        let err = prep(&f, fake.clone()).err().unwrap();
        assert!(err.contains("deferred"), "{err}");
        assert!(!fake.borrow().held);
        assert!(!f.state.join("update/transaction.json").exists());
        assert!(!intent_path(&f).exists());
    }
    #[test]
    fn busy_at_apply_preflight_defers_and_keeps_prepared_phase() {
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        fake.borrow_mut().busy = true;
        let mut ops = open_ops(&f, fake.clone(), false).unwrap();
        let err = crate::releases::coordinator::activate(&mut ops, &tx).err().unwrap();
        assert!(err.contains("deferred"), "{err}");
        let j: Value = serde_json::from_slice(&fs::read(f.state.join("update/transaction.json")).unwrap()).unwrap();
        assert_eq!(j["phase"], "prepared");
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
    }
    #[test]
    fn rollback_restores_this_transactions_snapshot_data() {
        use crate::releases::coordinator::Operations as _;
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let data = f.home.join(".local/state/agent-relay-native-service");
        let db_path = data.join("executions.sqlite3");
        save_data(&f, &tx);
        assert!(f.state.join("update").join(&tx).join("snapshot/manifest.json").exists());
        {
            let db = rusqlite::Connection::open(&db_path).unwrap();
            db.execute("UPDATE t SET v='migrated' WHERE id='id-1'", []).unwrap();
        }
        activate_target(&f);
        fake.borrow_mut().down = true; // the migrated build crashed
        let mut ops = open_recovery_ops(&f, fake.clone()).unwrap();
        let record = ops.read().unwrap().unwrap();
        assert!(ops.restore_source(&record).unwrap());
        let db = rusqlite::Connection::open(&db_path).unwrap();
        let v: String = db.query_row("SELECT v FROM t WHERE id='id-1'", [], |r| r.get(0)).unwrap();
        assert_eq!(v, "before");
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
    }
    #[test]
    fn preflight_keeps_the_program_that_runs_and_records_that_the_data_must_be_saved() {
        use crate::releases::coordinator::Operations as _;
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        approve_new_schema(&f);
        let mut ops = open_ops(&f, fake.clone(), false).unwrap();
        let record = ops.read().unwrap().unwrap();
        ops.preflight(&record).unwrap();
        let journal: Value = serde_json::from_slice(&fs::read(f.state.join("update/transaction.json")).unwrap()).unwrap();
        assert_eq!(journal["snapshotRequired"], json!(true), "a schema 2 writer that still reads schema 1 leaves data that the prior release cannot read");
        let kept = KeptVersion::of(&f.state, &tx);
        assert_eq!(kept.version().unwrap().unwrap().revision["commit"], PRIOR);
        assert_eq!(fs::read(kept.package().join("agent-relay")).unwrap(), b"prior binary");
        assert!(!kept.has_data(), "the relay still writes");
    }
    #[test]
    fn a_signed_update_never_removes_work_that_only_a_rollback_kept() {
        let f = fixture(); let fake = new_fake();
        let previous = KeptVersion::previous(&f.state);
        let agents = f.home.join(".config/agent-relay/agents.json");
        let keep = |by_rollback: bool| {
            previous.save_program(f.binary.parent().unwrap(), &json!({"commit": "c".repeat(40)}), 2, by_rollback).unwrap();
            previous.save_data(&Data { state: &data(&f), shared: &f.state, agents: &agents }).unwrap();
        };
        keep(false);
        keep(true);
        let refused = prep(&f, fake.clone()).unwrap_err();
        assert!(refused.contains("no other copy has") && refused.contains("update/previous"), "{refused}");
        assert!(!is_interrupted(&f.home) && fake.borrow().posts == 0);
        keep(false);
        prep(&f, fake.clone()).unwrap();
    }
    #[test]
    fn rollback_leaves_the_databases_of_a_prior_relay_that_never_stopped() {
        use crate::releases::coordinator::Operations as _;
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let live = task_db(&f, "CREATE TABLE w(v TEXT);");
        save_data(&f, &tx);
        activate_target(&f); // installed, but the restart never happened
        let mut ops = open_recovery_ops(&f, fake.clone()).unwrap();
        let record = ops.read().unwrap().unwrap();
        ops.restore_source(&record).unwrap();
        live.execute("INSERT INTO w VALUES ('after')", []).unwrap();
        drop(live);
        let kept: i64 = task_db(&f, "").query_row("SELECT count(*) FROM w", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, 1, "the running relay must keep writing to the file it has open");
    }
    #[test]
    fn rollback_never_replaces_databases_another_process_still_holds() {
        use crate::releases::coordinator::Operations as _;
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        task_db(&f, "CREATE TABLE w(v TEXT);");
        save_data(&f, &tx);
        task_db(&f, "INSERT INTO w VALUES ('candidate')");
        let held = File::open(data(&f).join("executions.lock")).unwrap();
        assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
        fake.borrow_mut().rev = TARGET.into();
        activate_target(&f);
        let mut ops = open_recovery_ops(&f, fake.clone()).unwrap();
        let record = ops.read().unwrap().unwrap();
        let err = ops.restore_source(&record).unwrap_err();
        assert!(err.contains("execution lock"), "{err}");
        assert_eq!(fs::read(&f.binary).unwrap(), b"target binary", "with the prior executable back, a retry would skip the data");
        let kept: i64 = task_db(&f, "").query_row("SELECT count(*) FROM w", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, 1);
    }
    #[test]
    fn a_retried_rollback_keeps_what_the_restored_relay_wrote() {
        use crate::releases::coordinator::Operations as _;
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        task_db(&f, "CREATE TABLE w(v TEXT);");
        save_data(&f, &tx);
        activate_target(&f);
        fake.borrow_mut().down = true;
        let mut ops = open_recovery_ops(&f, fake.clone()).unwrap();
        let record = ops.read().unwrap().unwrap();
        assert!(ops.restore_source(&record).unwrap());
        task_db(&f, "INSERT INTO w VALUES ('acknowledged by the prior relay')");
        assert!(!ops.restore_source(&record).unwrap());
        let kept: i64 = task_db(&f, "").query_row("SELECT count(*) FROM w", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, 1);
    }
    #[test]
    fn an_interrupted_candidate_copy_recovers_without_the_candidate() {
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let install = f.binary.parent().unwrap();
        let old = f.binding["priorExecutableSha256"].as_str().unwrap();
        let new = f.binding["targetExecutableSha256"].as_str().unwrap();
        crate::releases::package_swap::Swap::open(install, old, new).unwrap().prepare(&f.candidate.join(crate::releases::package_files::BIN)).unwrap();
        // Leave the swap as a kill or a full disk during the candidate copy would.
        let swap = install.join(crate::releases::package_files::SWAP);
        fs::rename(swap.join("new"), swap.join("new.partial")).unwrap();
        fs::remove_dir_all(&f.candidate).unwrap();
        set_phase(&f, "transaction.json", "activating");
        set_phase(&f, "admission-barrier.json", "activating");
        assert_eq!(recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap()["phase"], "rolled_back");
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        assert!(!swap.exists());
        assert!(!f.state.join("update/transaction.json").exists() && !f.state.join("update/admission-barrier.json").exists());
        assert!(!fake.borrow().held);
    }
    #[test]
    fn a_failed_snapshot_can_be_recovered() {
        use crate::releases::coordinator::Operations as _;
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        approve_new_schema(&f);
        fs::remove_file(data(&f).join("executions.sqlite3")).unwrap();
        {
            let mut ops = open_ops(&f, fake.clone(), false).unwrap();
            let record = ops.read().unwrap().unwrap();
            let err = ops.preflight(&record).unwrap_err();
            assert!(err.contains("executions.sqlite3 not found"), "{err}");
        }
        assert_eq!(recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap()["phase"], "rolled_back");
        assert!(!f.state.join("update/transaction.json").exists());
    }
    #[test]
    fn clearing_a_finished_update_deletes_its_snapshot() {
        use crate::releases::coordinator::Operations as _;
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        task_db(&f, "CREATE TABLE w(v TEXT);");
        save_data(&f, &tx);
        let journal = f.state.join("update/transaction.json");
        let mut record: Value = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
        record["phase"] = json!("rolled_back");
        write(&journal, record.to_string().as_bytes(), 0o600);
        fs::remove_file(f.state.join("update/admission-barrier.json")).unwrap();
        open_recovery_ops(&f, fake.clone()).unwrap().clear(&tx).unwrap();
        assert!(!journal.exists());
        assert!(!f.state.join("update").join(&tx).exists(), "it holds a copy of every task database");
    }
    #[test]
    fn rollback_refuses_missing_required_snapshot_manifest() {
        use crate::releases::coordinator::Operations as _;
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let data = f.home.join(".local/state/agent-relay-native-service");
        let db_path = data.join("executions.sqlite3");
        save_data(&f, &tx);
        // Simulate the journaled decision preflight writes for a schema-changing release.
        let journal = f.state.join("update/transaction.json");
        let mut record: Value = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
        record["snapshotRequired"] = json!(true);
        write(&journal, record.to_string().as_bytes(), 0o600);
        fs::remove_file(f.state.join("update").join(&tx).join("snapshot/manifest.json")).unwrap();
        {
            let db = rusqlite::Connection::open(&db_path).unwrap();
            db.execute("UPDATE t SET v='migrated' WHERE id='id-1'", []).unwrap();
        }
        activate_target(&f);
        fake.borrow_mut().down = true;
        let mut ops = open_recovery_ops(&f, fake.clone()).unwrap();
        let record = ops.read().unwrap().unwrap();
        let err = ops.restore_source(&record).unwrap_err();
        assert!(err.contains("snapshot manifest is missing"), "{err}");
        assert_eq!(fs::read(&f.binary).unwrap(), b"target binary");
        let db = rusqlite::Connection::open(&db_path).unwrap();
        let v: String = db.query_row("SELECT v FROM t WHERE id='id-1'", [], |r| r.get(0)).unwrap();
        assert_eq!(v, "migrated");
    }
    #[test]
    fn a_failed_second_snapshot_can_be_recovered() {
        use crate::releases::coordinator::Operations as _;
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        approve_new_schema(&f);
        {
            let mut ops = open_ops(&f, fake.clone(), false).unwrap();
            let record = ops.read().unwrap().unwrap();
            ops.preflight(&record).unwrap();
            fs::remove_file(data(&f).join("executions.sqlite3")).unwrap();
            ops.preflight(&record).unwrap_err();
        }
        assert_eq!(recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap()["phase"], "rolled_back");
    }
    #[test]
    fn busy_server_refuses_prepare_and_releases_drain() {
        let f = fixture(); let fake = new_fake(); fake.borrow_mut().busy = true;
        let err = prep(&f, fake.clone()).err().unwrap();
        assert!(err.contains("busy"), "{err}");
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        assert!(!f.state.join("update/transaction.json").exists());
        assert!(!fake.borrow().held);
        assert!(!intent_path(&f).exists());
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
        let err = crate::releases::coordinator::activate(&mut ops, &tx).err().unwrap();
        assert!(err.contains("persisted native binding"), "{err}");
        drop(ops); write(&journal, &orig_j, 0o600);
        let mut b: Value = serde_json::from_slice(&orig_b).unwrap();
        b["binding"]["device"] = json!("b".repeat(32)); write(&barrier, b.to_string().as_bytes(), 0o600);
        let mut ops = open_ops(&f, fake.clone(), false).unwrap();
        let err = crate::releases::coordinator::activate(&mut ops, &tx).err().unwrap();
        assert!(err.contains("binding differs"), "{err}");
        drop(ops);
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
    }
    #[test]
    fn intent_is_persisted_before_pause_and_lost_response_retries_same_request() {
        let f = fixture(); let fake = new_fake();
        fake.borrow_mut().lost_first_response = true;
        fake.borrow_mut().intent_path = Some(intent_path(&f));
        let prepared = prep(&f, fake.clone()).unwrap();
        let tx = prepared["transactionId"].as_str().unwrap();
        let seen = fake.borrow().intent_seen.clone().unwrap();
        assert_eq!(seen["transactionId"], tx);
        assert_eq!(seen["revision"], PRIOR);
        assert_eq!(seen["binding"], device_binding(&f.state, false).unwrap());
        assert_eq!(seen["bindingDigest"], f.binding["bindingDigest"]);
        assert_eq!(seen["nativeBinding"], f.binding);
        assert_eq!(seen["nativeBinding"]["bindingDigest"], seen["bindingDigest"]);
        let mut keys: Vec<&str> = seen.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, ["binding", "bindingDigest", "nativeBinding", "requestId", "revision", "schema", "transactionId"]);
        let ids = fake.borrow().request_ids.clone();
        assert!(ids.len() >= 2 && ids.iter().all(|r| r == &ids[0]), "{ids:?}");
        assert_eq!(seen["requestId"], ids[0]);
        assert!(!intent_path(&f).exists());
        assert!(f.state.join("update/transaction.json").exists());
        assert!(fake.borrow().held);
    }
    #[test]
    fn incomplete_or_mismatched_intent_native_binding_is_refused() {
        let f = fixture(); let fake = new_fake();
        let base = || json!({"schema": INTENT, "transactionId": "update-bad", "revision": PRIOR, "requestId": "req-bad",
            "binding": device_binding(&f.state, false).unwrap(), "bindingDigest": f.binding["bindingDigest"], "nativeBinding": f.binding});
        let write_intent = |intent: &Value| crate::releases::consent::atomic_write(&intent_path(&f), intent.to_string().as_bytes()).unwrap();
        let _ = open_ops(&f, fake.clone(), true).unwrap();
        write_intent(&base());
        assert_eq!(open_ops(&f, fake.clone(), false).unwrap().read_intent().unwrap().unwrap()["nativeBinding"], f.binding);
        let refuse = |intent: Value, expected: &str| {
            write_intent(&intent);
            let err = open_ops(&f, fake.clone(), false).unwrap().read_intent().unwrap_err();
            assert!(err.contains(expected), "{err}");
            let err = recover_with(ctx(&f, fake.clone()), &f.binding, "update-bad").unwrap_err();
            assert!(err.contains(expected), "{err}");
            assert!(intent_path(&f).exists());
        };
        let mut missing = base();
        missing.as_object_mut().unwrap().remove("nativeBinding");
        refuse(missing, "incomplete acquisition intent");
        let mut shape = base();
        shape["nativeBinding"] = json!({"schema": "bad"});
        refuse(shape, "incomplete acquisition intent");
        let mut digest = base();
        digest["bindingDigest"] = json!("0".repeat(64));
        refuse(digest, "inconsistent acquisition intent");
        let mut revision = base();
        revision["revision"] = json!(TARGET);
        refuse(revision, "inconsistent acquisition intent");
        assert!(!fake.borrow().held);
        assert_eq!(fake.borrow().deletes, 0);
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
    }
    #[test]
    fn recovery_reconciles_killed_acquisition_and_refuses_foreign_or_mismatched_holds() {
        let f = fixture(); let fake = new_fake();
        fake.borrow_mut().panic_after_accept = true;
        let path = intent_path(&f);
        let killed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| { let _ = prep(&f, fake.clone()); }));
        assert!(killed.is_err());
        let intent: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let tx = intent["transactionId"].as_str().unwrap().to_owned();
        assert!(fake.borrow().held);
        assert_eq!(fake.borrow().tx.as_deref(), Some(tx.as_str()));
        assert!(!f.state.join("update/transaction.json").exists());
        let out = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(out["recovered"], true);
        assert!(!path.exists());
        assert!(!fake.borrow().held);
        assert_eq!(fake.borrow().deletes, 1);
        let requests = fake.borrow().requests;
        let again = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(again["redone"], false);
        assert_eq!(fake.borrow().requests, requests);

        let f = fixture(); let fake = new_fake();
        seed_intent(&f, fake.clone(), "update-nohold", "req-nohold");
        let out = recover_with(ctx(&f, fake.clone()), &f.binding, "update-nohold").unwrap();
        assert_eq!(out["phase"], "reconciled");
        assert!(!fake.borrow().held);
        assert_eq!(fake.borrow().deletes, 1);
        assert!(!intent_path(&f).exists());

        let f = fixture(); let fake = new_fake();
        seed_intent(&f, fake.clone(), "update-foreign", "req-foreign");
        { let mut s = fake.borrow_mut(); s.held = true; s.tx = Some("foreign-tx".into()); s.drain_rev = PRIOR.into(); s.request_id = Some("foreign-req".into()); s.capability = "b".repeat(64); }
        let err = recover_with(ctx(&f, fake.clone()), &f.binding, "update-foreign").unwrap_err();
        assert!(err.contains("foreign drain") && err.contains("retry recovery"), "{err}");
        assert!(fake.borrow().held);
        assert_eq!(fake.borrow().tx.as_deref(), Some("foreign-tx"));
        assert_eq!(fake.borrow().capability, "b".repeat(64));
        assert_eq!(fake.borrow().deletes, 0);
        assert!(intent_path(&f).exists());

        let f = fixture(); let fake = new_fake();
        seed_intent(&f, fake.clone(), "update-mismatch", "req-ours");
        { let mut s = fake.borrow_mut(); s.held = true; s.tx = Some("update-mismatch".into()); s.drain_rev = PRIOR.into(); s.request_id = Some("req-other".into()); s.capability = "c".repeat(64); }
        let err = recover_with(ctx(&f, fake.clone()), &f.binding, "update-mismatch").unwrap_err();
        assert!(err.contains("recorded request") && err.contains("retry recovery"), "{err}");
        assert!(fake.borrow().held);
        assert_eq!(fake.borrow().tx.as_deref(), Some("update-mismatch"));
        assert_eq!(fake.borrow().capability, "c".repeat(64));
        assert_eq!(fake.borrow().deletes, 0);
        assert!(intent_path(&f).exists());
    }
    #[test]
    fn repairs_proven_journal_barrier_states_only_for_same_identity() {
        let f = fixture(); let fake = new_fake(); prep(&f, fake.clone()).unwrap();
        let update = f.state.join("update");
        let journal = update.join("transaction.json");
        let barrier = update.join("admission-barrier.json");
        for (jp, bp) in [("draining", "prepared"), ("quiescent", "draining"), ("activating", "quiescent"), ("restarted", "activating"), ("recovery_required", "prepared"), ("recovery_required", "restarted")] {
            set_phase(&f, "transaction.json", "prepared"); set_phase(&f, "admission-barrier.json", "prepared");
            set_phase(&f, "transaction.json", jp); set_phase(&f, "admission-barrier.json", bp);
            let ops = open_ops(&f, fake.clone(), false).unwrap();
            let out = ops.read_checked().unwrap().unwrap();
            assert_eq!(out["phase"], jp);
            let b: Value = serde_json::from_slice(&fs::read(&barrier).unwrap()).unwrap();
            assert_eq!(b["phase"], jp);
            assert_eq!(b["transactionId"], out["transactionId"]);
            assert_eq!(b["revision"], out["revision"]);
            assert_eq!(b["binding"], out["binding"]);
        }
        set_phase(&f, "admission-barrier.json", "activating");
        set_phase(&f, "transaction.json", "restarted");
        fs::remove_file(&barrier).unwrap();
        let ops = open_ops(&f, fake.clone(), false).unwrap();
        assert_eq!(ops.read_checked().unwrap().unwrap()["phase"], "restarted");
        let b: Value = serde_json::from_slice(&fs::read(&barrier).unwrap()).unwrap();
        assert_eq!(b["phase"], "restarted");
        drop(ops);
        set_phase(&f, "transaction.json", "rolled_back");
        set_phase(&f, "admission-barrier.json", "recovery_required");
        let ops = open_ops(&f, fake.clone(), false).unwrap();
        assert_eq!(ops.read_checked().unwrap().unwrap()["phase"], "rolled_back");
        assert!(!barrier.exists() && journal.exists());
        drop(ops);
        set_phase(&f, "transaction.json", "activated");
        let ops = open_ops(&f, fake.clone(), false).unwrap();
        assert_eq!(ops.read_checked().unwrap().unwrap()["phase"], "activated");
        assert!(!barrier.exists());
        drop(ops);
        set_phase(&f, "transaction.json", "quiescent");
        let record: Value = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
        let base_barrier = json!({"schema": BARRIER, "transactionId": record["transactionId"], "phase": "draining", "revision": record["revision"], "binding": record["binding"]});
        let mut b = base_barrier.clone();
        b["transactionId"] = json!("other");
        write(&barrier, b.to_string().as_bytes(), 0o600);
        let before = fs::read(&barrier).unwrap();
        let ops = open_ops(&f, fake.clone(), false).unwrap();
        assert!(ops.read_checked().unwrap_err().contains("disagree"));
        assert_eq!(fs::read(&barrier).unwrap(), before);
        let mut b = base_barrier.clone();
        b["binding"]["device"] = json!("b".repeat(32));
        write(&barrier, b.to_string().as_bytes(), 0o600);
        let before = fs::read(&barrier).unwrap();
        assert!(ops.read_checked().unwrap_err().contains("binding differs"));
        assert_eq!(fs::read(&barrier).unwrap(), before);
        let mut gap = base_barrier;
        gap["phase"] = json!("prepared");
        write(&barrier, gap.to_string().as_bytes(), 0o600);
        let before = fs::read(&barrier).unwrap();
        assert!(ops.read_checked().unwrap_err().contains("disagree"));
        assert_eq!(fs::read(&barrier).unwrap(), before);
    }
    #[test]
    fn intent_size_limit_is_measured_in_bytes_with_actionable_error() {
        let f = fixture();
        let base = valid_intent(&f.binding, "");
        let base_len = serde_json::to_vec(&base).unwrap().len();
        let pad_len = INTENT_LIMIT as usize - base_len;

        let mut exact = base.clone();
        exact["pad"] = json!("a".repeat(pad_len));
        assert_eq!(serialize_intent(&exact).unwrap().len() as u64, INTENT_LIMIT);

        let mut over = base.clone();
        over["pad"] = json!("a".repeat(pad_len + 1));
        let err = serialize_intent(&over).unwrap_err();
        assert_eq!(err, format!("acquisition intent is {} bytes, exceeding the {INTENT_LIMIT}-byte limit; shorten the package or service paths and retry", INTENT_LIMIT + 1));

        // A 3-byte character keeps the char count below the limit while byte length decides.
        let mut utf8_exact = base.clone();
        let pad = format!("{}{}", "€".repeat(pad_len / 3), "a".repeat(pad_len % 3));
        assert!(pad.chars().count() < pad_len);
        utf8_exact["pad"] = json!(pad);
        assert_eq!(
            serialize_intent(&utf8_exact).unwrap().len() as u64,
            INTENT_LIMIT
        );

        let mut utf8_over = base;
        let pad = "€".repeat(pad_len / 3 + 1);
        assert!(pad.chars().count() < pad_len);
        let expected = base_len + pad.len();
        assert!(expected > INTENT_LIMIT as usize);
        utf8_over["pad"] = json!(pad);
        let err = serialize_intent(&utf8_over).unwrap_err();
        assert_eq!(err, format!("acquisition intent is {expected} bytes, exceeding the {INTENT_LIMIT}-byte limit; shorten the package or service paths and retry"));
    }
    #[test]
    fn oversized_binding_is_rejected_before_any_state_or_pause() {
        let f = fixture();
        fs::remove_dir_all(&f.state).unwrap(); // the fixture's approval
        let fake = new_fake();
        let binding = rehash_binding(f.binding.clone(), format!("/{}", "a/".repeat(40_000)));
        let err = prepare_with(ctx(&f, fake.clone()), &binding).unwrap_err();
        assert!(
            err.contains("acquisition intent is")
                && err.contains("exceeding the 65536-byte limit")
                && err.contains("shorten the package or service paths and retry"),
            "{err}"
        );
        assert_eq!(fake.borrow().requests, 0);
        assert!(!f.state.exists());
        let update = f.state.join("update");
        assert!(!update.exists());
        for name in [
            INTENT_FILE,
            "transaction.json",
            "admission-barrier.json",
            "transaction.lock",
        ] {
            assert!(!update.join(name).exists(), "{name} exists");
        }
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
    }
    #[test]
    fn long_path_intent_above_4096_bytes_is_readable() {
        let f = fixture();
        let fake = new_fake();
        let mut ops = open_ops(&f, fake.clone(), true).unwrap();
        let fingerprint = device_binding(&f.state, false).unwrap();
        let (binding, path) = binding_for_intent_size(&f.binding, &fingerprint, 4396);
        let intent = intent_value(&binding, &fingerprint);
        let bytes = serialize_intent(&intent).unwrap();
        assert_eq!(bytes.len(), 4396);
        assert!(bytes.len() > 4096);
        crate::releases::consent::atomic_write(&intent_path(&f), &bytes).unwrap();
        ops.binding = binding;
        let read = ops.read_intent().unwrap().unwrap();
        assert_eq!(read, intent);
        assert_eq!(read["nativeBinding"]["packagePath"], json!(path));
    }
    #[test]
    fn long_path_intent_above_4096_bytes_is_readable_and_recoverable() {
        let f = fixture();
        let fake = new_fake();
        let (intent, bytes) = long_path_intent(&f, fake.clone());
        assert_eq!(bytes.len(), 4396);
        let update = f.state.join("update");
        assert!(!update.join("transaction.json").exists());
        assert!(!update.join("admission-barrier.json").exists());
        let host = host().unwrap();
        let read = load_intent(&f.state, &host).unwrap().unwrap();
        assert_eq!(read, intent);
        assert_eq!(read["nativeBinding"], intent["nativeBinding"]);
        {
            let mut ops = open_ops(&f, fake.clone(), false).unwrap();
            ops.binding = intent["nativeBinding"].clone();
            assert_eq!(ops.read_intent().unwrap().unwrap(), intent);
        }

        let tx = intent["transactionId"].as_str().unwrap().to_owned();
        let request = intent["requestId"].as_str().unwrap().to_owned();
        {
            let mut s = fake.borrow_mut();
            s.held = true;
            s.tx = Some(tx.clone());
            s.drain_rev = PRIOR.into();
            s.request_id = Some(request);
            s.capability = "a".repeat(64);
        }
        let out = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(out["phase"], "reconciled");
        assert_eq!(out["recovered"], true);
        assert!(!fake.borrow().held);
        assert_eq!(fake.borrow().deletes, 1);
        assert!(!intent_path(&f).exists());
        let requests = fake.borrow().requests;
        let again = recover_native_at(&f.state, &tx, ctx(&f, fake.clone())).unwrap();
        assert_eq!(again["phase"], "cleared");
        assert_eq!(again["redone"], false);
        assert_eq!(fake.borrow().requests, requests);
        assert_eq!(fake.borrow().deletes, 1);
    }
    #[test]
    fn recovery_leaves_a_transaction_of_another_updater_alone_and_names_who_can_finish_it() {
        let f = fixture(); let fake = new_fake();
        let id = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let path = f.state.join("update/transaction.json");
        let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        record["target"].as_object_mut().unwrap().remove("nativeBinding");
        record["inventory"] = json!({"sourceRoot": "/checkout"});
        write(&path, record.to_string().as_bytes(), 0o600);
        let requests = fake.borrow().requests;
        let error = recover_native_at(&f.state, &id, ctx(&f, fake.clone())).unwrap_err();
        assert!(error.contains(&format!("`git -C '/checkout' checkout 3947264c && python3 '/checkout/src/safe_update.py' recover-abort --base-url http://127.0.0.1:{} -- '{id}'`", f.port)), "{error}");
        assert_eq!(fake.borrow().requests, requests);
        assert_eq!(fs::read(&path).unwrap(), record.to_string().into_bytes());
    }
    #[test]
    fn long_path_intent_recovery_unreachable_daemon_clears_with_free_lock() {
        let f = fixture();
        let fake = new_fake();
        let (intent, bytes) = long_path_intent(&f, fake.clone());
        assert!(bytes.len() > 4096);
        fake.borrow_mut().down = true;
        let tx = intent["transactionId"].as_str().unwrap().to_owned();
        let out = recover_native_at(&f.state, &tx, ctx(&f, fake.clone())).unwrap();
        assert_eq!(out["phase"], "reconciled");
        assert_eq!(out["recovered"], true);
        assert!(!intent_path(&f).exists());
        assert!(!f.state.join("update/transaction.json").exists());
        assert!(
            try_daemon_lock(&daemon_lock_path(&f)).is_ok(),
            "exclusion lock must be released after clearing intent"
        );
        let requests = fake.borrow().requests;
        let again = recover_native_at(&f.state, &tx, ctx(&f, fake.clone())).unwrap();
        assert_eq!(again["phase"], "cleared");
        assert_eq!(again["redone"], false);
        assert_eq!(fake.borrow().requests, requests);
    }
    #[test]
    fn reader_limit_boundary_accepts_exact_limit_and_rejects_limit_plus_one() {
        let f = fixture();
        let fake = new_fake();
        let _ = open_ops(&f, fake.clone(), true).unwrap();
        let fingerprint = device_binding(&f.state, false).unwrap();
        let mut base = intent_value(&f.binding, &fingerprint);
        base["pad"] = json!("");
        let base_len = serde_json::to_vec(&base).unwrap().len();
        let pad_len = INTENT_LIMIT as usize - base_len;

        let mut exact = base.clone();
        exact["pad"] = json!("a".repeat(pad_len));
        let exact_bytes = serialize_intent(&exact).unwrap();
        assert_eq!(exact_bytes.len() as u64, INTENT_LIMIT);
        write(&intent_path(&f), &exact_bytes, 0o600);
        let host = host().unwrap();
        assert_eq!(load_intent(&f.state, &host).unwrap().unwrap(), exact);
        let ops = open_ops(&f, fake.clone(), false).unwrap();
        assert_eq!(ops.read_intent().unwrap().unwrap(), exact);

        let mut over = base;
        over["pad"] = json!("a".repeat(pad_len + 1));
        let over_bytes = serde_json::to_vec(&over).unwrap();
        assert_eq!(over_bytes.len() as u64, INTENT_LIMIT + 1);
        write(&intent_path(&f), &over_bytes, 0o600);
        let err = load_intent(&f.state, &host).unwrap_err();
        assert!(
            err.contains(&format!("acquisition intent exceeds the {INTENT_LIMIT}-byte limit"))
                && err.contains("shorten the package or service paths and retry"),
            "{err}"
        );
        let requests = fake.borrow().requests;
        let err = recover_native_at(&f.state, "update-0123456789abcdef0123456789abcdef", ctx(&f, fake.clone())).unwrap_err();
        assert!(
            err.contains(&format!("acquisition intent exceeds the {INTENT_LIMIT}-byte limit"))
                && err.contains("retry recovery after inspecting update state"),
            "{err}"
        );
        assert_eq!(fs::read(intent_path(&f)).unwrap(), over_bytes);
        assert!(!f.state.join("update/transaction.json").exists());
        assert!(!f.state.join("update/admission-barrier.json").exists());
        assert_eq!(fake.borrow().requests, requests);
        assert_eq!(fake.borrow().deletes, 0);
    }
    #[test]
    fn oversized_intent_is_refused_without_side_effects_and_leaves_foreign_pause_untouched() {
        let f = fixture();
        let fake = new_fake();
        let _ = open_ops(&f, fake.clone(), true).unwrap();
        let fingerprint = device_binding(&f.state, false).unwrap();
        let mut intent = intent_value(&f.binding, &fingerprint);
        intent["pad"] = json!("");
        let base_len = serde_json::to_vec(&intent).unwrap().len();
        intent["pad"] = json!("a".repeat(INTENT_LIMIT as usize - base_len + 42));
        let bytes = serde_json::to_vec(&intent).unwrap();
        assert_eq!(bytes.len() as u64, INTENT_LIMIT + 42);
        write(&intent_path(&f), &bytes, 0o600);
        {
            let mut s = fake.borrow_mut();
            s.held = true;
            s.tx = Some("foreign-tx".into());
            s.drain_rev = PRIOR.into();
            s.request_id = Some("foreign-req".into());
            s.capability = "b".repeat(64);
        }
        let host = host().unwrap();
        let err = load_intent(&f.state, &host).unwrap_err();
        assert!(
            err.contains(&format!("acquisition intent exceeds the {INTENT_LIMIT}-byte limit"))
                && err.contains("shorten the package or service paths and retry"),
            "{err}"
        );
        let tx = intent["transactionId"].as_str().unwrap().to_owned();
        let requests = fake.borrow().requests;
        for err in [
            recover_native_at(&f.state, &tx, ctx(&f, fake.clone())).unwrap_err(),
            recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap_err(),
        ] {
            assert!(
                err.contains(&format!("acquisition intent exceeds the {INTENT_LIMIT}-byte limit"))
                    && err.contains("retry recovery after inspecting update state"),
                "{err}"
            );
            assert_eq!(fs::read(intent_path(&f)).unwrap(), bytes);
            assert!(!f.state.join("update/transaction.json").exists());
            assert!(!f.state.join("update/admission-barrier.json").exists());
            let s = fake.borrow();
            assert!(s.held);
            assert_eq!(s.tx.as_deref(), Some("foreign-tx"));
            assert_eq!(s.request_id.as_deref(), Some("foreign-req"));
            assert_eq!(s.capability, "b".repeat(64));
            assert_eq!(s.deletes, 0);
            assert_eq!(s.requests, requests);
        }
    }
    #[test]
    fn normal_prepare_intent_is_within_limit_and_readable_through_read_intent() {
        let f = fixture();
        let fake = new_fake();
        fake.borrow_mut().intent_path = Some(intent_path(&f));
        let prepared = prep(&f, fake.clone()).unwrap();
        let seen = fake.borrow().intent_seen.clone().unwrap();
        let bytes = serialize_intent(&seen).unwrap();
        assert!(bytes.len() as u64 <= INTENT_LIMIT);
        assert_eq!(seen["transactionId"], prepared["transactionId"]);
        assert!(!intent_path(&f).exists());
        crate::releases::consent::atomic_write(&intent_path(&f), &bytes).unwrap();
        let ops = open_ops(&f, fake.clone(), false).unwrap();
        assert_eq!(ops.read_intent().unwrap().unwrap(), seen);
    }
    #[test]
    fn repeated_recovery_repairs_interrupted_writes_without_duplicate_activation() {
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let update = f.state.join("update");
        set_phase(&f, "transaction.json", "draining");
        set_phase(&f, "admission-barrier.json", "prepared");
        fake.borrow_mut().busy = true;
        let err = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap_err();
        assert!(err.contains("quiescent") || err.contains("recovery"), "{err}");
        let j: Value = serde_json::from_slice(&fs::read(update.join("transaction.json")).unwrap()).unwrap();
        assert_eq!(j["phase"], "draining");
        let b: Value = serde_json::from_slice(&fs::read(update.join("admission-barrier.json")).unwrap()).unwrap();
        assert_eq!(b["phase"], "prepared");
        assert!(fake.borrow().held);
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        fake.borrow_mut().busy = false;
        let out = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(out["phase"], "rolled_back");
        assert!(!update.join("transaction.json").exists() && !update.join("admission-barrier.json").exists());
        assert!(!fake.borrow().held);
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        let requests = fake.borrow().requests;
        let deletes = fake.borrow().deletes;
        let again = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(again["redone"], false);
        assert_eq!(fake.borrow().requests, requests);
        assert_eq!(fake.borrow().deletes, deletes);
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");

        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let install = f.binary.parent().unwrap().to_path_buf();
        let old = f.binding["priorExecutableSha256"].as_str().unwrap().to_owned();
        let new = f.binding["targetExecutableSha256"].as_str().unwrap().to_owned();
        {
            let swap = crate::releases::package_swap::Swap::open(&install, &old, &new).unwrap();
            swap.prepare(&f.candidate.join(crate::releases::package_files::BIN)).unwrap();
            swap.activate().unwrap();
        }
        assert_eq!(fs::read(&f.binary).unwrap(), b"target binary");
        set_phase(&f, "transaction.json", "restarted");
        set_phase(&f, "admission-barrier.json", "activating");
        let out = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(out["phase"], "rolled_back");
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        assert!(!install.join(crate::releases::package_files::SWAP).exists());
        assert!(!f.state.join("update/transaction.json").exists() && !f.state.join("update/admission-barrier.json").exists());
        assert!(!fake.borrow().held);
        let requests = fake.borrow().requests;
        let again = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(again["redone"], false);
        assert_eq!(fake.borrow().requests, requests);
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");

        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let install = f.binary.parent().unwrap().to_path_buf();
        let old = f.binding["priorExecutableSha256"].as_str().unwrap().to_owned();
        let new = f.binding["targetExecutableSha256"].as_str().unwrap().to_owned();
        {
            let swap = crate::releases::package_swap::Swap::open(&install, &old, &new).unwrap();
            swap.prepare(&f.candidate.join(crate::releases::package_files::BIN)).unwrap();
            swap.activate().unwrap();
        }
        fake.borrow_mut().rev = TARGET.into();
        fake.borrow_mut().held = false;
        set_phase(&f, "transaction.json", "activated");
        fs::remove_file(f.state.join("update/admission-barrier.json")).unwrap();
        let out = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(out["phase"], "activated");
        assert_eq!(fs::read(&f.binary).unwrap(), b"target binary");
        assert!(!install.join(crate::releases::package_files::SWAP).exists());
        assert!(!f.state.join("update/transaction.json").exists());
        let requests = fake.borrow().requests;
        let deletes = fake.borrow().deletes;
        let again = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(again["redone"], false);
        assert_eq!(fake.borrow().requests, requests);
        assert_eq!(fake.borrow().deletes, deletes);
        assert_eq!(fs::read(&f.binary).unwrap(), b"target binary");

        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        set_phase(&f, "transaction.json", "rolled_back");
        set_phase(&f, "admission-barrier.json", "recovery_required");
        let out = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(out["phase"], "rolled_back");
        assert!(!f.state.join("update/transaction.json").exists() && !f.state.join("update/admission-barrier.json").exists());
        assert!(!fake.borrow().held);
        assert_eq!(fake.borrow().deletes, 1);
        let requests = fake.borrow().requests;
        let again = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(again["redone"], false);
        assert_eq!(fake.borrow().requests, requests);
    }
    #[test]
    fn activation_requires_proven_target_and_own_barrier_before_commit() {
        for mode in ["wrong-revision", "foreign-barrier"] {
            let f = fixture(); let fake = new_fake();
            let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
            let mut ops = open_ops(&f, fake.clone(), false).unwrap();
            let (inner, count) = (fake.clone(), Rc::new(Cell::new(0usize)));
            let restarted = count.clone();
            ops.manager = told(&f, Box::new(move |_| {
                let n = restarted.get(); restarted.set(n + 1);
                let mut s = inner.borrow_mut();
                if n == 0 {
                    if mode == "wrong-revision" { s.rev = "3".repeat(40); }
                    else { s.rev = TARGET.into(); s.state_tx_override = Some("foreign".into()); }
                } else { s.rev = PRIOR.into(); s.state_tx_override = None; }
                Ok(())
            }));
            let Outcome::RolledBack(reason) = crate::releases::coordinator::activate(&mut ops, &tx).unwrap() else { panic!("{mode}") };
            assert!(reason.contains(if mode == "wrong-revision" { "its last answer came from commit 3333" } else { "admission barrier" }), "{reason}");
            drop(ops);
            assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary", "{mode}");
            assert!(!f.state.join("update/transaction.json").exists(), "{mode}");
            assert!(!f.binary.parent().unwrap().join(crate::releases::package_files::SWAP).exists(), "{mode}");
            assert_eq!(count.get(), 2, "{mode}: rollback restarts once to verify prior");
        }
    }
    #[test]
    fn lost_pause_and_unreachable_daemon_refuse_before_replacement_and_recover() {
        for mode in ["lost-pause", "unreachable"] {
            let f = fixture(); let fake = new_fake();
            let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
            let mut ops = open_ops(&f, fake.clone(), false).unwrap();
            if mode == "lost-pause" { fake.borrow_mut().held = false; } else { fake.borrow_mut().down = true; }
            let err = crate::releases::coordinator::activate(&mut ops, &tx).unwrap_err();
            if mode == "lost-pause" { assert!(err.contains("drain is not held"), "{err}"); }
            else { assert!(err.contains("unreachable before any side effect"), "{err}"); }
            drop(ops);
            let update = f.state.join("update");
            let journal: Value = serde_json::from_slice(&fs::read(update.join("transaction.json")).unwrap()).unwrap();
            assert_eq!(journal["phase"], "prepared", "{mode}");
            assert!(update.join("admission-barrier.json").exists(), "{mode}");
            assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary", "{mode}");
            assert!(!f.binary.parent().unwrap().join(crate::releases::package_files::SWAP).exists(), "{mode}");
            if mode == "lost-pause" {
                // A reachable daemon without our drain is still unsafe; stop it first.
                let refused = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap_err();
                assert!(refused.contains("drain is not held") && refused.contains("retry recovery"), "{refused}");
                assert!(update.join("transaction.json").exists() && update.join("admission-barrier.json").exists());
                fake.borrow_mut().down = true;
            }
            let restarts = Rc::new(Cell::new(0usize)); let r = restarts.clone();
            let inner = fake.clone();
            let mut c = ctx(&f, fake.clone());
            c.manager = told(&f, Box::new(move |_| { r.set(r.get() + 1); let mut s = inner.borrow_mut(); s.down = false; s.rev = PRIOR.into(); Ok(()) }));
            let out = recover_with(c, &f.binding, &tx).unwrap();
            assert_eq!(out["phase"], "rolled_back", "{mode}");
            assert_eq!(restarts.get(), 1, "{mode}");
            assert!(!update.join("transaction.json").exists() && !update.join("admission-barrier.json").exists(), "{mode}");
            assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary", "{mode}");
        }
    }
    #[test]
    fn failed_startup_restores_prior_when_exclusive_pause_is_still_held() {
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let mut ops = open_ops(&f, fake.clone(), false).unwrap();
        let restarts = Rc::new(Cell::new(0usize)); let r = restarts.clone();
        ops.manager = told(&f, Box::new(move |_| { r.set(r.get() + 1); Err("startup failed".into()) }));
        assert_eq!(crate::releases::coordinator::activate(&mut ops, &tx).unwrap(), Outcome::RolledBack("startup failed".into()));
        drop(ops);
        let update = f.state.join("update");
        assert_eq!(restarts.get(), 1);
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        assert!(!f.binary.parent().unwrap().join(crate::releases::package_files::SWAP).exists());
        assert!(!update.join("transaction.json").exists() && !update.join("admission-barrier.json").exists());
        assert!(!fake.borrow().held);
    }
    #[test]
    fn lost_pause_on_restart_retains_backup_until_exclusive_recovery_then_repeats_without_work() {
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let update = f.state.join("update"); let swap = f.binary.parent().unwrap().join(crate::releases::package_files::SWAP);
        let mut ops = open_ops(&f, fake.clone(), false).unwrap();
        let (inner, count) = (fake.clone(), Rc::new(Cell::new(0usize)));
        let restarted = count.clone();
        ops.manager = told(&f, Box::new(move |_| {
            let n = restarted.get(); restarted.set(n + 1); let mut s = inner.borrow_mut();
            if n == 0 { s.held = false; Err("startup failed".into()) }
            else { s.rev = PRIOR.into(); Ok(()) }
        }));
        let err = crate::releases::coordinator::activate(&mut ops, &tx).unwrap_err();
        assert!(err.contains("automatic rollback failed") && err.contains("retry recovery"), "{err}");
        drop(ops);
        assert_eq!(fs::read(&f.binary).unwrap(), b"target binary");
        assert!(swap.join("old").exists());
        let journal: Value = serde_json::from_slice(&fs::read(update.join("transaction.json")).unwrap()).unwrap();
        assert_eq!(journal["phase"], "restarted");
        assert!(update.join("admission-barrier.json").exists());
        let refused = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap_err();
        assert!(refused.contains("drain is not held") && refused.contains("retry recovery"), "{refused}");
        assert!(swap.join("old").exists());
        assert_eq!(fs::read(&f.binary).unwrap(), b"target binary");
        assert_eq!(serde_json::from_slice::<Value>(&fs::read(update.join("transaction.json")).unwrap()).unwrap()["phase"], "restarted");
        // The old daemon exited with its in-memory pause; do not fake a pause back.
        fake.borrow_mut().down = true;
        let recovery_restarts = Rc::new(Cell::new(0usize)); let rr = recovery_restarts.clone();
        let inner = fake.clone();
        let mut c = ctx(&f, fake.clone());
        c.manager = told(&f, Box::new(move |_| { rr.set(rr.get() + 1); let mut s = inner.borrow_mut(); s.down = false; s.rev = PRIOR.into(); Ok(()) }));
        let out = recover_with(c, &f.binding, &tx).unwrap();
        assert_eq!(out["phase"], "rolled_back");
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        assert!(!swap.exists() && !update.join("transaction.json").exists() && !update.join("admission-barrier.json").exists());
        assert_eq!(count.get(), 1);
        assert_eq!(recovery_restarts.get(), 1);
        let requests = fake.borrow().requests;
        let again = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(again["redone"], false);
        assert_eq!(fake.borrow().requests, requests);
        assert_eq!(count.get(), 1);
        assert_eq!(recovery_restarts.get(), 1);
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
    }
    #[test]
    fn failure_after_replacement_before_restart_resumes_interrupted_journal_once() {
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let update = f.state.join("update"); let swap = f.binary.parent().unwrap().join(crate::releases::package_files::SWAP);
        let dir = update.clone();
        fake.borrow_mut().on_post = Some(Box::new(move |n| if n == 3 { fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap(); }));
        let mut ops = open_ops(&f, fake.clone(), false).unwrap();
        let err = crate::releases::coordinator::activate(&mut ops, &tx).unwrap_err();
        fs::set_permissions(&update, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(err.contains("recovery required") && err.contains("retry recovery"), "{err}");
        drop(ops);
        assert_eq!(fs::read(&f.binary).unwrap(), b"target binary");
        assert!(swap.join("old").exists());
        assert_eq!(serde_json::from_slice::<Value>(&fs::read(update.join("transaction.json")).unwrap()).unwrap()["phase"], "activating");
        assert!(update.join("admission-barrier.json").exists());
        let out = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(out["phase"], "rolled_back");
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        assert!(!swap.exists() && !update.join("transaction.json").exists() && !update.join("admission-barrier.json").exists());
        let requests = fake.borrow().requests;
        let again = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(again["redone"], false);
        assert_eq!(fake.borrow().requests, requests);
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
    }
    #[test]
    fn rollback_failure_keeps_backup_and_retry_restores_once() {
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let update = f.state.join("update"); let swap = f.binary.parent().unwrap().join(crate::releases::package_files::SWAP);
        let backup = swap.join("old");
        let mut ops = open_ops(&f, fake.clone(), false).unwrap();
        let (inner, count) = (fake.clone(), Rc::new(Cell::new(0usize)));
        let (restarted, backup_path) = (count.clone(), backup.clone());
        ops.manager = told(&f, Box::new(move |_| {
            let n = restarted.get(); restarted.set(n + 1);
            if n == 0 { fs::set_permissions(&backup_path, fs::Permissions::from_mode(0o700)).unwrap(); Err("startup failed".into()) }
            else { inner.borrow_mut().rev = PRIOR.into(); Ok(()) }
        }));
        let err = crate::releases::coordinator::activate(&mut ops, &tx).unwrap_err();
        assert!(err.contains("automatic rollback failed") && err.contains("retry recovery"), "{err}");
        assert!(err.contains("swap mode changed"), "{err}");
        drop(ops);
        assert_eq!(fs::read(&f.binary).unwrap(), b"target binary");
        assert!(backup.exists());
        assert!(update.join("admission-barrier.json").exists());
        assert_eq!(serde_json::from_slice::<Value>(&fs::read(update.join("transaction.json")).unwrap()).unwrap()["phase"], "recovery_required");
        fs::set_permissions(&backup, fs::Permissions::from_mode(0o755)).unwrap();
        let out = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(out["phase"], "rolled_back");
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        assert!(!swap.exists() && !update.join("transaction.json").exists() && !update.join("admission-barrier.json").exists());
        assert_eq!(count.get(), 1);
        let requests = fake.borrow().requests;
        let again = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(again["redone"], false);
        assert_eq!(fake.borrow().requests, requests);
        assert_eq!(count.get(), 1);
    }
    #[test]
    fn interrupted_cleanup_after_commit_resumes_without_undoing_update() {
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let update = f.state.join("update"); let swap = f.binary.parent().unwrap().join(crate::releases::package_files::SWAP);
        fake.borrow_mut().fail_post_at = Some(4);
        let mut ops = open_ops(&f, fake.clone(), false).unwrap();
        let (inner, restarts) = (fake.clone(), Rc::new(Cell::new(0usize)));
        let r = restarts.clone();
        ops.manager = told(&f, Box::new(move |_| { r.set(r.get() + 1); inner.borrow_mut().rev = TARGET.into(); Ok(()) }));
        let err = crate::releases::coordinator::activate(&mut ops, &tx).unwrap_err();
        assert!(err.contains("durable as activated") && err.contains("retry recovery"), "{err}");
        drop(ops);
        assert_eq!(fs::read(&f.binary).unwrap(), b"target binary");
        assert!(swap.exists());
        assert!(update.join("transaction.json").exists() && !update.join("admission-barrier.json").exists());
        assert_eq!(restarts.get(), 1);
        let out = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(out["phase"], "activated");
        assert_eq!(fs::read(&f.binary).unwrap(), b"target binary");
        assert!(!swap.exists() && !update.join("transaction.json").exists() && !update.join("admission-barrier.json").exists());
        assert_eq!(restarts.get(), 1);
        let requests = fake.borrow().requests;
        let again = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(again["redone"], false);
        assert_eq!(fake.borrow().requests, requests);
        assert_eq!(restarts.get(), 1);
        assert_eq!(fs::read(&f.binary).unwrap(), b"target binary");
    }
    #[test]
    fn recovery_does_not_require_candidate_while_forward_activation_still_checks_it() {
        for mode in ["deleted", "corrupt"] {
            // Forward activation still requires a valid candidate package.
            let f = fixture(); let fake = new_fake();
            prep(&f, fake.clone()).unwrap();
            if mode == "deleted" { fs::remove_dir_all(&f.candidate).unwrap(); }
            else {
                write(&f.candidate.join("agent-relay"), b"tampered", 0o755);
                write(&f.candidate.join("SHA256SUMS"), &sum(b"tampered"), 0o644);
            }
            let err = open_ops(&f, fake.clone(), false).err().unwrap();
            assert!(err.contains("candidate") || err.contains("package") || err.contains("inaccessible") || err.contains("cannot inspect"), "{mode}: {err}");

            // Recovery restores the bound prior executable without the candidate.
            let f = fixture(); let fake = new_fake();
            let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
            let update = f.state.join("update");
            let swap = activate_target(&f);
            set_phase(&f, "transaction.json", "recovery_required");
            set_phase(&f, "admission-barrier.json", "recovery_required");
            if mode == "deleted" { fs::remove_dir_all(&f.candidate).unwrap(); }
            else {
                write(&f.candidate.join("agent-relay"), b"tampered", 0o755);
                write(&f.candidate.join("SHA256SUMS"), &sum(b"tampered"), 0o644);
            }
            let out = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
            assert_eq!(out["phase"], "rolled_back", "{mode}");
            assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary", "{mode}");
            assert!(!swap.exists(), "{mode}");
            assert!(!update.join("transaction.json").exists() && !update.join("admission-barrier.json").exists(), "{mode}");
            assert!(!fake.borrow().held, "{mode}");
            let requests = fake.borrow().requests;
            let again = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
            assert_eq!(again["redone"], false, "{mode}");
            assert_eq!(fake.borrow().requests, requests, "{mode}");
            assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary", "{mode}");
        }
    }

    #[test]
    fn modified_or_missing_backup_refuses_recovery_and_retains_state() {
        for mode in ["modified", "missing"] {
            let f = fixture(); let fake = new_fake();
            let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
            let update = f.state.join("update");
            let swap = activate_target(&f);
            set_phase(&f, "transaction.json", "recovery_required");
            set_phase(&f, "admission-barrier.json", "recovery_required");
            let backup = swap.join("old");
            if mode == "modified" { write(&backup, b"tampered backup", 0o755); }
            else { fs::remove_file(&backup).unwrap(); }
            let posts = fake.borrow().posts;
            let err = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap_err();
            assert!(err.contains("backup") && err.contains("retry recovery"), "{mode}: {err}");
            assert_eq!(fs::read(&f.binary).unwrap(), b"target binary", "{mode}");
            assert!(update.join("transaction.json").exists() && update.join("admission-barrier.json").exists(), "{mode}");
            assert_eq!(serde_json::from_slice::<Value>(&fs::read(update.join("transaction.json")).unwrap()).unwrap()["phase"], "recovery_required", "{mode}");
            assert!(fake.borrow().held, "{mode}");
            assert_eq!(fake.borrow().posts, posts, "{mode}");
            if mode == "modified" {
                assert!(backup.exists());
                assert_eq!(fs::read(&backup).unwrap(), b"tampered backup");
            }
        }
    }

    #[test]
    fn recovery_after_old_daemon_exit_restores_prior_verifies_and_repeats_without_work() {
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let update = f.state.join("update");
        let swap = recovery_required_with_target(&f, fake.clone());
        assert_eq!(fs::read(&f.binary).unwrap(), b"target binary");
        let phases = Rc::new(RefCell::new(Vec::<String>::new()));
        let seen = phases.clone();
        let journal = update.join("transaction.json");
        fake.borrow_mut().on_post = Some(Box::new(move |_| {
            let phase = fs::read(&journal).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .and_then(|v| v["phase"].as_str().map(str::to_owned)).unwrap_or_else(|| "missing".into());
            seen.borrow_mut().push(phase);
        }));
        let restarts = Rc::new(Cell::new(0usize)); let r = restarts.clone();
        let inner = fake.clone();
        let mut c = ctx(&f, fake.clone());
        c.manager = told(&f, Box::new(move |_| { r.set(r.get() + 1); let mut s = inner.borrow_mut(); s.down = false; s.rev = PRIOR.into(); Ok(()) }));
        let out = recover_with(c, &f.binding, &tx).unwrap();
        assert_eq!(out["phase"], "rolled_back");
        assert_eq!(restarts.get(), 1);
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        assert!(!swap.exists() && !update.join("transaction.json").exists() && !update.join("admission-barrier.json").exists());
        assert!(!fake.borrow().down && !fake.borrow().held);
        // Admission refresh only happens after the terminal rolled_back journal is durable.
        assert_eq!(phases.borrow().as_slice(), ["rolled_back"]);
        assert_eq!(fake.borrow().posts, 2);
        let requests = fake.borrow().requests;
        let deletes = fake.borrow().deletes;
        let again = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(again["redone"], false);
        assert_eq!(fake.borrow().requests, requests);
        assert_eq!(fake.borrow().deletes, deletes);
        assert_eq!(restarts.get(), 1);
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
    }

    #[test]
    fn uncertain_ownership_retains_barrier_journal_backup_and_reports_retry() {
        for mode in ["reachable-no-hold", "foreign-hold", "modified-backup", "changed-service", "locked"] {
            let f = fixture(); let fake = new_fake();
            let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
            let update = f.state.join("update");
            let swap = activate_target(&f);
            set_phase(&f, "transaction.json", "recovery_required");
            set_phase(&f, "admission-barrier.json", "recovery_required");
            let backup = swap.join("old");
            let _held_lock;
            match mode {
                "reachable-no-hold" => { let mut s = fake.borrow_mut(); s.held = false; s.down = false; s.rev = TARGET.into(); }
                "foreign-hold" => { let mut s = fake.borrow_mut(); s.held = true; s.tx = Some("foreign-tx".into()); s.drain_rev = PRIOR.into(); s.request_id = Some("foreign-req".into()); s.capability = "b".repeat(64); s.rev = TARGET.into(); }
                "modified-backup" => { fake.borrow_mut().rev = TARGET.into(); write(&backup, b"tampered backup", 0o755); }
                "changed-service" => {
                    let def = f.home.join(if cfg!(target_os = "linux") { ".config/systemd/user/agent-relay-native.service" } else { "Library/LaunchAgents/com.agent-relay.native.plist" });
                    let mut bytes = fs::read(&def).unwrap(); bytes.push(b'\n'); fs::write(&def, bytes).unwrap();
                }
                "locked" => {
                    let lock = OpenOptions::new().read(true).write(true).create(true).open(update.join("transaction.lock")).unwrap();
                    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
                    _held_lock = lock;
                }
                _ => unreachable!(),
            }
            let posts = fake.borrow().posts;
            let err = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap_err();
            assert!(err.contains("retry recovery"), "{mode}: {err}");
            if mode == "modified-backup" { assert!(err.contains("backup"), "{mode}: {err}"); }
            if mode == "locked" { assert!(err.contains("lock"), "{mode}: {err}"); }
            // Uncertain ownership never restores the target or reopens admission.
            assert_eq!(fs::read(&f.binary).unwrap(), b"target binary", "{mode}");
            assert_eq!(serde_json::from_slice::<Value>(&fs::read(update.join("transaction.json")).unwrap()).unwrap()["phase"], "recovery_required", "{mode}");
            assert!(update.join("admission-barrier.json").exists(), "{mode}");
            assert!(backup.exists(), "{mode}");
            assert_eq!(fake.borrow().posts, posts, "{mode}");
            if mode == "foreign-hold" {
                let s = fake.borrow();
                assert!(s.held); assert_eq!(s.tx.as_deref(), Some("foreign-tx")); assert_eq!(s.capability, "b".repeat(64));
            }
        }
    }

    #[test]
    fn interrupted_journal_and_barrier_writes_repair_only_proven_same_identity() {
        let f = fixture(); let fake = new_fake(); prep(&f, fake.clone()).unwrap();
        let update = f.state.join("update");
        let journal = update.join("transaction.json");
        let barrier = update.join("admission-barrier.json");
        let record: Value = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
        let tx = record["transactionId"].as_str().unwrap().to_owned();
        for (jp, bp) in [("draining", "prepared"), ("quiescent", "draining"), ("activating", "quiescent"), ("restarted", "activating")] {
            set_phase(&f, "transaction.json", "prepared"); set_phase(&f, "admission-barrier.json", "prepared");
            set_phase(&f, "transaction.json", jp); set_phase(&f, "admission-barrier.json", bp);
            let requests = fake.borrow().requests; let posts = fake.borrow().posts;
            let ops = open_recovery_ops(&f, fake.clone()).unwrap();
            let out = ops.read_checked().unwrap().unwrap();
            assert_eq!(out["phase"], jp);
            let repaired: Value = serde_json::from_slice(&fs::read(&barrier).unwrap()).unwrap();
            assert_eq!(repaired["phase"], jp);
            assert_eq!(repaired["transactionId"], out["transactionId"]);
            assert_eq!(repaired["revision"], out["revision"]);
            assert_eq!(repaired["binding"], out["binding"]);
            assert_eq!(fake.borrow().requests, requests);
            assert_eq!(fake.borrow().posts, posts);
            drop(ops);
            let before = fs::read(&barrier).unwrap();
            let ops = open_recovery_ops(&f, fake.clone()).unwrap();
            assert_eq!(ops.read_checked().unwrap().unwrap()["phase"], jp);
            assert_eq!(fs::read(&barrier).unwrap(), before, "{jp}/{bp}");
        }
        // Crash after the live barrier is removed but before the journal advances.
        set_phase(&f, "admission-barrier.json", "activating");
        set_phase(&f, "transaction.json", "restarted");
        fs::remove_file(&barrier).unwrap();
        let requests = fake.borrow().requests;
        let ops = open_recovery_ops(&f, fake.clone()).unwrap();
        assert_eq!(ops.read_checked().unwrap().unwrap()["phase"], "restarted");
        let repaired: Value = serde_json::from_slice(&fs::read(&barrier).unwrap()).unwrap();
        assert_eq!(repaired["phase"], "restarted");
        assert_eq!(fake.borrow().requests, requests);
        drop(ops);
        // Crash after the recovery_required journal write but before its barrier write.
        set_phase(&f, "transaction.json", "recovery_required");
        set_phase(&f, "admission-barrier.json", "activating");
        let before_req = fake.borrow().requests;
        let ops = open_recovery_ops(&f, fake.clone()).unwrap();
        assert_eq!(ops.read_checked().unwrap().unwrap()["phase"], "recovery_required");
        let repaired: Value = serde_json::from_slice(&fs::read(&barrier).unwrap()).unwrap();
        assert_eq!(repaired["phase"], "recovery_required");
        assert_eq!(fake.borrow().requests, before_req);
        drop(ops);
        // Crash after the rolled_back journal write but before barrier removal.
        set_phase(&f, "transaction.json", "rolled_back");
        set_phase(&f, "admission-barrier.json", "recovery_required");
        let before_req = fake.borrow().requests;
        let ops = open_recovery_ops(&f, fake.clone()).unwrap();
        assert_eq!(ops.read_checked().unwrap().unwrap()["phase"], "rolled_back");
        assert!(!barrier.exists() && journal.exists());
        assert_eq!(fake.borrow().requests, before_req);
        drop(ops);
        // Non-proven gap and identity changes remain refused without rewriting anything.
        for mode in ["phase-gap", "revision", "device"] {
            set_phase(&f, "transaction.json", "restarted");
            let current: Value = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
            let mut changed = json!({"schema": BARRIER, "transactionId": current["transactionId"], "phase": "activating", "revision": current["revision"], "binding": current["binding"]});
            if mode == "revision" { changed["revision"] = json!("3".repeat(40)); }
            if mode == "device" { changed["binding"]["device"] = json!("b".repeat(32)); }
            if mode == "phase-gap" { changed["phase"] = json!("draining"); }
            write(&barrier, changed.to_string().as_bytes(), 0o700 & 0o600);
            let before = fs::read(&barrier).unwrap();
            let requests = fake.borrow().requests;
            let ops = open_recovery_ops(&f, fake.clone()).unwrap();
            let err = ops.read_checked().unwrap_err();
            assert!(err.contains("disagree") || err.contains("binding differs"), "{mode}: {err}");
            assert_eq!(fs::read(&barrier).unwrap(), before, "{mode}");
            assert_eq!(fake.borrow().requests, requests, "{mode}");
        }
        assert_eq!(tx, record["transactionId"]);
    }

    #[test]
    fn interrupted_terminal_cleanup_repeats_without_duplicate_activation_or_reopen() {
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let update = f.state.join("update");
        set_phase(&f, "transaction.json", "rolled_back");
        set_phase(&f, "admission-barrier.json", "recovery_required");
        let posts = fake.borrow().posts;
        let out = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(out["phase"], "rolled_back");
        assert!(!update.join("transaction.json").exists() && !update.join("admission-barrier.json").exists());
        assert_eq!(fake.borrow().posts, posts + 1);
        assert_eq!(fake.borrow().deletes, 1);
        let requests = fake.borrow().requests;
        let again = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(again["redone"], false);
        assert_eq!(fake.borrow().requests, requests);
        assert_eq!(fake.borrow().deletes, 1);
        assert_eq!(fake.borrow().posts, posts + 1);

        // Failure after durable rollout during refresh: retry finishes cleanup once.
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let update = f.state.join("update"); let swap = activate_target(&f);
        set_phase(&f, "transaction.json", "recovery_required");
        set_phase(&f, "admission-barrier.json", "recovery_required");
        fake.borrow_mut().down = true; fake.borrow_mut().held = false; fake.borrow_mut().rev = TARGET.into();
        let posts_before = fake.borrow().posts;
        fake.borrow_mut().fail_post_at = Some(posts_before + 1);
        let restarts = Rc::new(Cell::new(0usize)); let r = restarts.clone();
        let inner = fake.clone();
        let mut c = ctx(&f, fake.clone());
        c.manager = told(&f, Box::new(move |_| { r.set(r.get() + 1); let mut s = inner.borrow_mut(); s.down = false; s.rev = PRIOR.into(); Ok(()) }));
        let err = recover_with(c, &f.binding, &tx).unwrap_err();
        assert!(err.contains("refresh") || err.contains("admission") || err.contains("retry recovery"), "{err}");
        assert!(err.contains("retry recovery"), "{err}");
        assert_eq!(restarts.get(), 1);
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        assert!(!swap.exists());
        assert!(update.join("transaction.json").exists() && !update.join("admission-barrier.json").exists());
        assert_eq!(serde_json::from_slice::<Value>(&fs::read(update.join("transaction.json")).unwrap()).unwrap()["phase"], "rolled_back");
        fake.borrow_mut().fail_post_at = None;
        let out = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(out["phase"], "rolled_back");
        assert!(!update.join("transaction.json").exists() && !update.join("admission-barrier.json").exists());
        assert_eq!(restarts.get(), 1);
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        let requests = fake.borrow().requests;
        let again = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(again["redone"], false);
        assert_eq!(fake.borrow().requests, requests);
        assert_eq!(restarts.get(), 1);
    }

    #[test]
    fn injected_transition_failures_between_writes_and_removals_repair_without_reopen() {
        use crate::releases::coordinator::Operations;
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let update = f.state.join("update");
        let journal = update.join("transaction.json");
        let barrier = update.join("admission-barrier.json");
        let posts = fake.borrow().posts;
        let requests = fake.borrow().requests;
        // Failure after the live journal write and before the barrier write.
        for (from, to) in [("prepared", "draining"), ("draining", "quiescent"), ("quiescent", "activating"), ("activating", "restarted")] {
            set_phase(&f, "transaction.json", from); set_phase(&f, "admission-barrier.json", from);
            let mut ops = open_recovery_ops(&f, fake.clone()).unwrap();
            crate::releases::transition::inject_failure_at(1);
            let err = ops.transition(&tx, from, to, json!({})).unwrap_err();
            assert!(err.contains("injected failure"), "{from}->{to}: {err}");
            drop(ops);
            assert_eq!(serde_json::from_slice::<Value>(&fs::read(&journal).unwrap()).unwrap()["phase"], to);
            let stuck: Value = serde_json::from_slice(&fs::read(&barrier).unwrap()).unwrap();
            assert_eq!(stuck["phase"], from);
            let ops = open_recovery_ops(&f, fake.clone()).unwrap();
            assert_eq!(ops.read_checked().unwrap().unwrap()["phase"], to);
            let repaired: Value = serde_json::from_slice(&fs::read(&barrier).unwrap()).unwrap();
            assert_eq!(repaired["phase"], to);
        }
        // Failure after the live barrier removal and before the terminal journal write.
        set_phase(&f, "transaction.json", "restarted"); set_phase(&f, "admission-barrier.json", "restarted");
        let mut ops = open_recovery_ops(&f, fake.clone()).unwrap();
        crate::releases::transition::inject_failure_at(2);
        let err = ops.transition(&tx, "restarted", "activated", json!({})).unwrap_err();
        assert!(err.contains("injected failure"), "{err}");
        drop(ops);
        assert_eq!(serde_json::from_slice::<Value>(&fs::read(&journal).unwrap()).unwrap()["phase"], "restarted");
        assert!(!barrier.exists());
        let ops = open_recovery_ops(&f, fake.clone()).unwrap();
        assert_eq!(ops.read_checked().unwrap().unwrap()["phase"], "restarted");
        let repaired: Value = serde_json::from_slice(&fs::read(&barrier).unwrap()).unwrap();
        assert_eq!(repaired["phase"], "restarted");
        drop(ops);
        // Failure after the terminal journal write (barrier already removed) is durable.
        set_phase(&f, "transaction.json", "restarted"); set_phase(&f, "admission-barrier.json", "restarted");
        let mut ops = open_recovery_ops(&f, fake.clone()).unwrap();
        crate::releases::transition::inject_failure_at(1);
        let err = ops.transition(&tx, "restarted", "activated", json!({})).unwrap_err();
        assert!(err.contains("injected failure"), "{err}");
        drop(ops);
        assert_eq!(serde_json::from_slice::<Value>(&fs::read(&journal).unwrap()).unwrap()["phase"], "activated");
        assert!(!barrier.exists());
        let ops = open_recovery_ops(&f, fake.clone()).unwrap();
        assert_eq!(ops.read_checked().unwrap().unwrap()["phase"], "activated");
        drop(ops);
        // Failure after the recovery_required journal write and before its barrier write.
        set_phase(&f, "transaction.json", "restarted");
        let current: Value = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
        let restarted_barrier = json!({"schema": BARRIER, "transactionId": current["transactionId"], "phase": "restarted", "revision": current["revision"], "binding": current["binding"]});
        write(&barrier, restarted_barrier.to_string().as_bytes(), 0o600);
        let mut ops = open_recovery_ops(&f, fake.clone()).unwrap();
        crate::releases::transition::inject_failure_at(1);
        let err = ops.transition(&tx, "restarted", "recovery_required", json!({})).unwrap_err();
        assert!(err.contains("injected failure"), "{err}");
        drop(ops);
        assert_eq!(serde_json::from_slice::<Value>(&fs::read(&journal).unwrap()).unwrap()["phase"], "recovery_required");
        assert_eq!(serde_json::from_slice::<Value>(&fs::read(&barrier).unwrap()).unwrap()["phase"], "restarted");
        let ops = open_recovery_ops(&f, fake.clone()).unwrap();
        assert_eq!(ops.read_checked().unwrap().unwrap()["phase"], "recovery_required");
        let repaired: Value = serde_json::from_slice(&fs::read(&barrier).unwrap()).unwrap();
        assert_eq!(repaired["phase"], "recovery_required");
        drop(ops);
        // Failure after the rolled_back journal write and before barrier removal.
        set_phase(&f, "transaction.json", "recovery_required"); set_phase(&f, "admission-barrier.json", "recovery_required");
        let mut ops = open_recovery_ops(&f, fake.clone()).unwrap();
        crate::releases::transition::inject_failure_at(1);
        let err = ops.transition(&tx, "recovery_required", "rolled_back", json!({})).unwrap_err();
        assert!(err.contains("injected failure"), "{err}");
        drop(ops);
        assert_eq!(serde_json::from_slice::<Value>(&fs::read(&journal).unwrap()).unwrap()["phase"], "rolled_back");
        assert_eq!(serde_json::from_slice::<Value>(&fs::read(&barrier).unwrap()).unwrap()["phase"], "recovery_required");
        let ops = open_recovery_ops(&f, fake.clone()).unwrap();
        assert_eq!(ops.read_checked().unwrap().unwrap()["phase"], "rolled_back");
        assert!(!barrier.exists() && journal.exists());
        drop(ops);
        // None of these repairs refreshed admission before a terminal transition.
        assert_eq!(fake.borrow().posts, posts);
        assert_eq!(fake.borrow().requests, requests);
    }

    #[test]
    fn live_daemon_holding_execution_lock_refuses_recovery_without_side_effects() {
        let f = fixture(); let fake = new_fake();
        let tx = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let swap = activate_target(&f);
        set_phase(&f, "transaction.json", "recovery_required");
        set_phase(&f, "admission-barrier.json", "recovery_required");
        { let mut s = fake.borrow_mut(); s.down = true; s.held = false; s.rev = TARGET.into(); }
        let held = hold_daemon_lock(&f);
        let update = f.state.join("update");
        let files = [f.binary.clone(), swap.join("old"), update.join("transaction.json"), update.join("admission-barrier.json")];
        let before: Vec<Vec<u8>> = files.iter().map(|p| fs::read(p).unwrap()).collect();
        let (posts, deletes) = (fake.borrow().posts, fake.borrow().deletes);
        let mut refusing = ctx(&f, fake.clone());
        refusing.manager = told(&f, Box::new(|_| Err("unexpected restart".into())));
        let err = recover_with(refusing, &f.binding, &tx).unwrap_err();
        assert!(err.contains("execution lock") && err.contains("retry recovery"), "{err}");
        for (p, b) in files.iter().zip(before.iter()) { assert_eq!(&fs::read(p).unwrap(), b); }
        assert!(swap.join("old").exists());
        assert_eq!(fake.borrow().posts, posts);
        assert_eq!(fake.borrow().deletes, deletes);
        assert!(fake.borrow().down);
        assert!(try_daemon_lock(&daemon_lock_path(&f)).is_err(), "live daemon lock must remain held");
        drop(held);
        // The daemon genuinely exited: the lock is free, so recovery restores,
        // drops the lock before the service manager runs and verifies prior.
        let path = daemon_lock_path(&f);
        let inner = fake.clone();
        let mut c = ctx(&f, fake.clone());
        c.manager = told(&f, Box::new(move |_| {
            assert!(try_daemon_lock(&path).is_ok(), "execution lock must be released before restart");
            let mut s = inner.borrow_mut(); s.down = false; s.rev = PRIOR.into(); Ok(())
        }));
        let out = recover_with(c, &f.binding, &tx).unwrap();
        assert_eq!(out["phase"], "rolled_back");
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        assert!(!swap.exists() && !update.join("transaction.json").exists() && !update.join("admission-barrier.json").exists());
        assert!(try_daemon_lock(&daemon_lock_path(&f)).is_ok(), "exclusion lock must be free after recovery");
        let requests = fake.borrow().requests;
        let again = recover_with(ctx(&f, fake.clone()), &f.binding, &tx).unwrap();
        assert_eq!(again["redone"], false);
        assert_eq!(fake.borrow().requests, requests);
    }

    #[test]
    fn recovery_holds_exclusion_across_restore_and_releases_before_restart() {
        use crate::releases::coordinator::Operations;
        let f = fixture(); let fake = new_fake();
        prep(&f, fake.clone()).unwrap();
        activate_target(&f);
        set_phase(&f, "transaction.json", "recovery_required");
        set_phase(&f, "admission-barrier.json", "recovery_required");
        { let mut s = fake.borrow_mut(); s.down = true; s.held = false; s.rev = TARGET.into(); }
        let mut ops = open_recovery_ops(&f, fake.clone()).unwrap();
        let record = ops.read_checked().unwrap().unwrap();
        ops.prove_recovery_drain(&record).unwrap();
        let path = daemon_lock_path(&f);
        assert!(try_daemon_lock(&path).is_err(), "concurrent daemon startup must fail while recovery holds exclusion");
        assert_eq!(ops.restore_source(&record).unwrap(), true);
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        assert!(try_daemon_lock(&path).is_err(), "exclusion must be held across destructive restore");
        let inner = fake.clone(); let p = path.clone();
        ops.manager = told(&f, Box::new(move |_| {
            assert!(try_daemon_lock(&p).is_ok(), "exclusion must be dropped before service manager runs");
            let mut s = inner.borrow_mut(); s.down = false; s.rev = PRIOR.into(); Ok(())
        }));
        ops.restart(&json!({})).unwrap();
        drop(ops);
        assert!(try_daemon_lock(&path).is_ok(), "exclusion must be released after recovery");
    }

    #[test]
    fn intent_only_recovery_uses_persisted_binding_without_memory_and_is_idempotent() {
        let f = fixture(); let fake = new_fake();
        fake.borrow_mut().panic_after_accept = true;
        let path = intent_path(&f);
        let killed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| { let _ = prep(&f, fake.clone()); }));
        assert!(killed.is_err());
        let intent: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let tx = intent["transactionId"].as_str().unwrap().to_owned();
        assert!(fake.borrow().held);
        assert!(!f.state.join("update/transaction.json").exists());
        let out = recover_native_at(&f.state, &tx, ctx(&f, fake.clone())).unwrap();
        assert_eq!(out["phase"], "reconciled");
        assert_eq!(out["recovered"], true);
        assert!(!path.exists());
        assert!(!fake.borrow().held);
        assert_eq!(fake.borrow().deletes, 1);
        let requests = fake.borrow().requests;
        let again = recover_native_at(&f.state, &tx, ctx(&f, fake.clone())).unwrap();
        assert_eq!(again["phase"], "cleared");
        assert_eq!(again["redone"], false);
        assert_eq!(fake.borrow().requests, requests);
        assert_eq!(fake.borrow().deletes, 1);

        let f = fixture(); let fake = new_fake();
        seed_intent(&f, fake.clone(), "update-nohold", "req-nohold");
        let out = recover_native_at(&f.state, "update-nohold", ctx(&f, fake.clone())).unwrap();
        assert_eq!(out["phase"], "reconciled");
        assert!(!fake.borrow().held);
        assert_eq!(fake.borrow().deletes, 1);
        assert!(!intent_path(&f).exists());
    }

    #[test]
    fn intent_only_recovery_refuses_foreign_or_unowned_pause_untouched() {
        let f = fixture(); let fake = new_fake();
        seed_intent(&f, fake.clone(), "update-foreign", "req-foreign");
        { let mut s = fake.borrow_mut(); s.held = true; s.tx = Some("foreign-tx".into()); s.drain_rev = PRIOR.into(); s.request_id = Some("foreign-req".into()); s.capability = "b".repeat(64); }
        let err = recover_native_at(&f.state, "update-foreign", ctx(&f, fake.clone())).unwrap_err();
        assert!(err.contains("foreign drain") && err.contains("retry recovery"), "{err}");
        assert!(fake.borrow().held);
        assert_eq!(fake.borrow().tx.as_deref(), Some("foreign-tx"));
        assert_eq!(fake.borrow().capability, "b".repeat(64));
        assert_eq!(fake.borrow().deletes, 0);
        assert!(intent_path(&f).exists());

        let f = fixture(); let fake = new_fake();
        seed_intent(&f, fake.clone(), "update-mismatch", "req-ours");
        { let mut s = fake.borrow_mut(); s.held = true; s.tx = Some("update-mismatch".into()); s.drain_rev = PRIOR.into(); s.request_id = Some("req-other".into()); s.capability = "c".repeat(64); }
        let err = recover_native_at(&f.state, "update-mismatch", ctx(&f, fake.clone())).unwrap_err();
        assert!(err.contains("recorded request") && err.contains("retry recovery"), "{err}");
        assert!(fake.borrow().held);
        assert_eq!(fake.borrow().capability, "c".repeat(64));
        assert_eq!(fake.borrow().deletes, 0);
        assert!(intent_path(&f).exists());
    }

    #[test]
    fn intent_only_recovery_unreachable_daemon_uses_execution_lock_proof() {
        // Daemon exited: execution lock is free, so clear the intent and release the lock.
        let f = fixture(); let fake = new_fake();
        seed_intent(&f, fake.clone(), "update-down-free", "req-down-free");
        fake.borrow_mut().down = true;
        let out = recover_native_at(&f.state, "update-down-free", ctx(&f, fake.clone())).unwrap();
        assert_eq!(out["phase"], "reconciled");
        assert!(!intent_path(&f).exists());
        assert!(try_daemon_lock(&daemon_lock_path(&f)).is_ok(), "exclusion lock must be released after clearing intent");
        let requests = fake.borrow().requests;
        let again = recover_native_at(&f.state, "update-down-free", ctx(&f, fake.clone())).unwrap();
        assert_eq!(again["phase"], "cleared");
        assert_eq!(fake.borrow().requests, requests);

        // Live but unresponsive daemon holds the lock: refuse and keep the intent and lock.
        let f = fixture(); let fake = new_fake();
        seed_intent(&f, fake.clone(), "update-down-held", "req-down-held");
        let before = fs::read(intent_path(&f)).unwrap();
        fake.borrow_mut().down = true;
        let held = hold_daemon_lock(&f);
        let err = recover_native_at(&f.state, "update-down-held", ctx(&f, fake.clone())).unwrap_err();
        assert!(err.contains("execution lock") && err.contains("retry recovery"), "{err}");
        assert_eq!(fs::read(intent_path(&f)).unwrap(), before);
        assert_eq!(fake.borrow().deletes, 0);
        assert!(try_daemon_lock(&daemon_lock_path(&f)).is_err());
        drop(held);
        let out = recover_native_at(&f.state, "update-down-held", ctx(&f, fake.clone())).unwrap();
        assert_eq!(out["phase"], "reconciled");
        assert!(!intent_path(&f).exists());
        assert!(try_daemon_lock(&daemon_lock_path(&f)).is_ok());
    }

    #[test]
    fn invalid_intent_is_refused_without_side_effects() {
        let f = fixture(); let fake = new_fake();
        { let _ = open_ops(&f, fake.clone(), true).unwrap(); }
        let base = || json!({"schema": INTENT, "transactionId": "update-bad", "revision": PRIOR, "requestId": "req-bad",
            "binding": device_binding(&f.state, false).unwrap(), "bindingDigest": f.binding["bindingDigest"], "nativeBinding": f.binding});
        let update = f.state.join("update");
        let path = update.join(INTENT_FILE);
        let requests = fake.borrow().requests;
        let mut cases: Vec<(Vec<u8>, &str)> = vec![
            (b"{not json".to_vec(), "invalid acquisition intent JSON"),
            (b"[]".to_vec(), "invalid acquisition intent"),
        ];
        let mut missing = base(); missing.as_object_mut().unwrap().remove("nativeBinding");
        cases.push((missing.to_string().into_bytes(), "incomplete acquisition intent"));
        let mut shape = base(); shape["nativeBinding"] = json!({"schema": "bad"});
        cases.push((shape.to_string().into_bytes(), "incomplete acquisition intent"));
        let mut digest = base(); digest["bindingDigest"] = json!("0".repeat(64));
        cases.push((digest.to_string().into_bytes(), "inconsistent acquisition intent"));
        let mut revision = base(); revision["revision"] = json!(TARGET);
        cases.push((revision.to_string().into_bytes(), "inconsistent acquisition intent"));
        let mut device = base(); device["binding"]["device"] = json!("b".repeat(32));
        cases.push((device.to_string().into_bytes(), "acquisition intent differs from this installation"));
        for (bytes, expected) in cases {
            write(&path, &bytes, 0o600);
            let err = recover_native_at(&f.state, "update-bad", ctx(&f, fake.clone())).unwrap_err();
            assert!(err.contains(expected), "{expected}: {err}");
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert!(!update.join("transaction.json").exists() && !update.join("admission-barrier.json").exists());
            assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
            assert_eq!(fake.borrow().requests, requests);
            assert_eq!(fake.borrow().deletes, 0);
        }
    }

    #[test]
    fn intent_recovery_refuses_mismatched_ids_barriers_and_foreign_journals_untouched() {
        // Requested transaction ID differs from the persisted intent.
        let f = fixture(); let fake = new_fake();
        seed_intent(&f, fake.clone(), "update-target", "req-target");
        let intent_before = fs::read(intent_path(&f)).unwrap();
        let requests = fake.borrow().requests;
        let err = recover_native_at(&f.state, "update-other", ctx(&f, fake.clone())).unwrap_err();
        assert!(err.contains("transaction ID differs"), "{err}");
        assert_eq!(fs::read(intent_path(&f)).unwrap(), intent_before);
        assert_eq!(fake.borrow().requests, requests);
        assert_eq!(fake.borrow().deletes, 0);

        // Barrier without journal or intent.
        let f = fixture(); let fake = new_fake();
        { let _ = open_ops(&f, fake.clone(), true).unwrap(); }
        let update = f.state.join("update");
        let barrier_path = update.join("admission-barrier.json");
        let barrier = json!({"schema": BARRIER, "transactionId": "tx-barrier", "phase": "prepared", "revision": PRIOR, "binding": device_binding(&f.state, false).unwrap()});
        write(&barrier_path, barrier.to_string().as_bytes(), 0o600);
        let before = fs::read(&barrier_path).unwrap();
        let requests = fake.borrow().requests;
        for err in [
            recover_native_at(&f.state, "tx-barrier", ctx(&f, fake.clone())).unwrap_err(),
            recover_with(ctx(&f, fake.clone()), &f.binding, "tx-barrier").unwrap_err(),
        ] {
            assert!(err.contains("admission barrier without a transaction"), "{err}");
            assert_eq!(fs::read(&barrier_path).unwrap(), before);
            assert!(!update.join("transaction.json").exists());
            assert_eq!(fake.borrow().requests, requests);
            assert_eq!(fake.borrow().deletes, 0);
        }

        // Intent and barrier without journal.
        let f = fixture(); let fake = new_fake();
        seed_intent(&f, fake.clone(), "update-intent-barrier", "req-barrier");
        let barrier = json!({"schema": BARRIER, "transactionId": "update-intent-barrier", "phase": "prepared", "revision": PRIOR, "binding": device_binding(&f.state, false).unwrap()});
        let update = f.state.join("update");
        write(&update.join("admission-barrier.json"), barrier.to_string().as_bytes(), 0o600);
        let intent_before = fs::read(intent_path(&f)).unwrap();
        let barrier_before = fs::read(update.join("admission-barrier.json")).unwrap();
        let requests = fake.borrow().requests;
        let err = recover_native_at(&f.state, "update-intent-barrier", ctx(&f, fake.clone())).unwrap_err();
        assert!(err.contains("acquisition intent with barrier but no journal"), "{err}");
        assert_eq!(fs::read(intent_path(&f)).unwrap(), intent_before);
        assert_eq!(fs::read(update.join("admission-barrier.json")).unwrap(), barrier_before);
        assert!(!update.join("transaction.json").exists());
        assert_eq!(fake.borrow().requests, requests);
        assert_eq!(fake.borrow().deletes, 0);

        // Journal belongs to another transaction.
        let f = fixture(); let fake = new_fake();
        prep(&f, fake.clone()).unwrap();
        let update = f.state.join("update");
        let journal_before = fs::read(update.join("transaction.json")).unwrap();
        let barrier_before = fs::read(update.join("admission-barrier.json")).unwrap();
        let requests = fake.borrow().requests;
        let err = recover_native_at(&f.state, "update-other", ctx(&f, fake.clone())).unwrap_err();
        assert!(err.contains("transaction ID differs"), "{err}");
        assert_eq!(fs::read(update.join("transaction.json")).unwrap(), journal_before);
        assert_eq!(fs::read(update.join("admission-barrier.json")).unwrap(), barrier_before);
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        assert_eq!(fake.borrow().requests, requests);
        assert_eq!(fake.borrow().deletes, 0);
    }

    fn checkout_build(f: &mut F) -> crate::install::service_manager::Definition {
        checkout_build_with(f, crate::releases::schema::CURRENT_DATA_SCHEMA)
    }
    fn checkout_build_with(f: &mut F, data_schema: u32) -> crate::install::service_manager::Definition {
        let (receipt, prior) = inspect(&f.home, &f.binary, crate::install::service_definition::host_kind().unwrap()).unwrap();
        let next = NativeConfig::new(
            &f.home, &prior.kind, prior.port, prior.binary.clone(), prior.state.clone(), prior.xdg.clone(),
            prior.token_file.clone(), prior.agents.clone(), "/opt/tools",
        ).unwrap();
        let replacement = json!({"label": next.label, "path": next.path, "text": next.text, "priorText": prior.text});
        f.binding = binding::bind_local(&Target { source: binding::CHECKOUT, commit: TARGET, data_schema }, Some(replacement), &host().unwrap(), PRIOR, &f.binary, &f.candidate, &receipt).unwrap();
        next.definition()
    }
    fn typed_yes(f: &F, fake: Rc<RefCell<Fake>>, next: &crate::install::service_manager::Definition, mut start: impl FnMut(&mut Fake, bool) + 'static) -> Context {
        let (next, inner, mut loaded) = (next.clone(), fake.clone(), true);
        let manager: Manager = Box::new(move |args| {
            let call = args.join(" ");
            if call.contains("bootout") || call.contains(" stop ") {
                loaded = false;
                inner.borrow_mut().down = true;
            }
            if call.starts_with("bootstrap") || call.contains(" restart ") {
                loaded = true;
                let mut relay = inner.borrow_mut();
                let replaced = next.is_in_place();
                relay.held = false;
                relay.down = false;
                relay.rev = if replaced { TARGET } else { PRIOR }.into();
                start(&mut relay, replaced);
            }
            let path = next.job.path.display();
            let shown = format!("path = {path}\nLoadState=loaded\nFragmentPath={path}\n");
            Ok((loaded || !call.starts_with("print") || !call.ends_with(&next.job.label)).then_some(shown))
        });
        Context { approval: Approval::TypedYes, manager, ..ctx(f, fake) }
    }
    fn prepared(f: &F, context: Context) -> String {
        prepare_with(context, &f.binding).unwrap()["transactionId"].as_str().unwrap().into()
    }

    #[test]
    fn a_checkout_build_replaces_the_program_and_the_service_definition() {
        let mut f = fixture();
        let (next, fake) = (checkout_build(&mut f), new_fake());
        let id = prepared(&f, typed_yes(&f, fake.clone(), &next, |_, _| ()));
        let done = activate_with(typed_yes(&f, fake.clone(), &next, |_, _| ()), &id, &f.binding).unwrap();
        assert_eq!(done, Outcome::Activated);
        assert!(next.is_in_place());
        assert_eq!((fs::read(&f.binary).unwrap(), fake.borrow().rev.as_str()), (b"target binary".to_vec(), TARGET));
    }

    #[test]
    fn a_checkout_build_that_fails_gives_the_definition_back() {
        let wrong = |relay: &mut Fake, replaced: bool| if replaced { relay.rev = "3".repeat(40) };
        let silent = |relay: &mut Fake, replaced: bool| relay.down = replaced;
        for (start, seen) in [(wrong as fn(&mut Fake, bool), "its last answer came from commit 3333"), (silent, "it did not answer")] {
            let mut f = fixture();
            let (next, fake) = (checkout_build(&mut f), new_fake());
            let prior = fs::read(&next.job.path).unwrap();
            let id = prepared(&f, typed_yes(&f, fake.clone(), &next, |_, _| ()));
            let Outcome::RolledBack(reason) = activate_with(typed_yes(&f, fake.clone(), &next, start), &id, &f.binding).unwrap() else { panic!("{seen}") };
            assert!(reason.contains(seen), "{reason}");
            assert_eq!(fs::read(&next.job.path).unwrap(), prior);
            assert_eq!((fs::read(&f.binary).unwrap(), fake.borrow().rev.as_str()), (b"prior binary".to_vec(), PRIOR));
            assert!(!f.state.join("update/transaction.json").exists());
        }
    }

    #[test]
    fn data_of_another_shape_is_saved_once_the_relay_stopped_and_comes_back_when_the_new_one_fails() {
        let mut f = fixture();
        let (next, fake) = (checkout_build_with(&mut f, crate::releases::schema::CURRENT_DATA_SCHEMA + 1), new_fake());
        task_db(&f, "CREATE TABLE w(v TEXT);");
        let id = prepared(&f, typed_yes(&f, fake.clone(), &next, |_, _| ()));
        let tasks = data(&f).join("executions.sqlite3");
        let write = |tasks: &Path, v: &str| { rusqlite::Connection::open(tasks).unwrap().execute("INSERT INTO w VALUES (?1)", [v]).unwrap(); };
        let migrated = tasks.clone();
        let mut context = typed_yes(&f, fake.clone(), &next, move |_, replaced| if replaced { write(&migrated, "migrated") });
        let (mut orders, last, mut runs) = (context.manager, tasks.clone(), true);
        context.manager = Box::new(move |args| {
            if runs && fake.borrow().rev == PRIOR && args.iter().any(|arg| arg == "bootout" || arg == "stop") {
                write(&last, "written until the stop");
                runs = false;
            }
            orders(args)
        });
        let Outcome::RolledBack(reason) = activate_with(context, &id, &f.binding).unwrap() else { panic!("a relay of another shape was accepted") };
        assert!(reason.contains("data schema"), "{reason}");
        let kept: String = rusqlite::Connection::open(tasks).unwrap().query_row("SELECT group_concat(v) FROM w", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, "written until the stop");
        assert!(!f.state.join("update").join(&id).exists());
    }

    fn cut_off(f: &F, fake: &Rc<RefCell<Fake>>, next: &crate::install::service_manager::Definition, left: fn(&mut Fake)) -> String {
        let id = prepared(f, typed_yes(f, fake.clone(), next, |_, _| ()));
        let killed = typed_yes(f, fake.clone(), next, move |relay, _| { left(relay); panic!("killed") });
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| activate_with(killed, &id, &f.binding))).is_err());
        assert!(next.is_in_place() && is_interrupted(&f.home));
        id
    }

    #[test]
    fn a_replacement_that_was_cut_off_is_undone_by_recovery() {
        for left in [|relay: &mut Fake| relay.down = true, |relay: &mut Fake| relay.rev = "3".repeat(40)] {
            let mut f = fixture();
            let (next, fake) = (checkout_build(&mut f), new_fake());
            let prior = fs::read(&next.job.path).unwrap();
            let id = cut_off(&f, &fake, &next, left);
            let out = recover_native_at(&f.state, &id, typed_yes(&f, fake.clone(), &next, |_, _| ())).unwrap();
            assert_eq!(out["phase"], "rolled_back");
            assert_eq!(fs::read(&next.job.path).unwrap(), prior);
            assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
            assert!(!is_interrupted(&f.home));
        }
    }

    #[test]
    fn a_replacement_that_was_cut_off_after_the_new_relay_answered_is_finished() {
        let mut f = fixture();
        let (next, fake) = (checkout_build(&mut f), new_fake());
        let id = cut_off(&f, &fake, &next, |_| ());
        let untouched = typed_yes(&f, fake.clone(), &next, |_, _| panic!("the new relay was restarted"));
        assert_eq!(recover_native_at(&f.state, &id, untouched).unwrap()["phase"], "activated");
        assert!(next.is_in_place() && !is_interrupted(&f.home));
        assert_eq!(fs::read(&f.binary).unwrap(), b"target binary");
    }

    #[test]
    fn recovery_never_stops_a_relay_that_still_works() {
        let mut f = fixture();
        let (next, fake) = (checkout_build(&mut f), new_fake());
        let id = cut_off(&f, &fake, &next, |relay| { relay.rev = "3".repeat(40); relay.busy = true });
        let refused = recover_native_at(&f.state, &id, typed_yes(&f, fake.clone(), &next, |_, _| ())).unwrap_err();
        assert!(refused.contains("still runs work"), "{refused}");
        assert!(!fake.borrow().down && is_interrupted(&f.home));
    }

    #[test]
    fn a_checkout_build_needs_the_typed_yes() {
        let mut f = fixture();
        let (next, fake) = (checkout_build(&mut f), new_fake());
        assert!(prepare_with(ctx(&f, fake.clone()), &f.binding).unwrap_err().contains("not_approved"));
        let id = prepared(&f, typed_yes(&f, fake.clone(), &next, |_, _| ()));
        let error = activate_with(ctx(&f, fake.clone()), &id, &f.binding).unwrap_err();
        assert!(error.contains("not_approved"), "{error}");
        assert!(!next.is_in_place());
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
    }

    #[test]
    fn a_service_loaded_from_elsewhere_stops_an_update_before_it_starts() {
        let f = fixture();
        let fake = new_fake();
        let id = prep(&f, fake.clone()).unwrap()["transactionId"].as_str().unwrap().to_owned();
        let elsewhere: Manager = Box::new(|_| Ok(Some("path = /real/home/relay\nFragmentPath=/real/home/relay\n".into())));
        let error = activate_with(Context { manager: elsewhere, ..ctx(&f, fake) }, &id, &f.binding).unwrap_err();
        assert!(error.contains("/real/home/relay"), "{error}");
        assert_eq!(fs::read(&f.binary).unwrap(), b"prior binary");
        let journal: Value = serde_json::from_slice(&fs::read(f.state.join("update/transaction.json")).unwrap()).unwrap();
        assert_eq!(journal["phase"], "prepared");
    }
}
