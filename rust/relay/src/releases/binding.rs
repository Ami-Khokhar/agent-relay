//! Bind one native package candidate to the validated published release.
//! Trusted target metadata comes from the release manifest asset resolved by
//! `release_identity` under `native/<platform>-<arch>/`; checksum files beside
//! or inside an archive are cross-checked, never trusted on their own.
use crate::releases::package_files::{digest_ok, hash, open_file, ARTIFACTD, BIN};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};

pub(crate) const SCHEMA: &str = "agent-relay.native-binding/v1";
// Every entry is required except `ARTIFACTD`: an older release stays a valid
// target, but a release that lists it must ship it, and the reverse.
pub(crate) const PACKAGE_FILES: [(&str, &str); 5] = [
    ("agent-relay", "100755"), (ARTIFACTD, "100755"), ("LICENSE", "100644"), ("README.txt", "100644"),
    ("SHA256SUMS", "100644"),
];
pub(crate) const CHECKOUT: &str = "checkout";
pub(crate) const PREVIOUS: &str = "previous";

pub(crate) struct Target<'a> {
    pub source: &'static str,
    pub commit: &'a str,
    pub data_schema: u32,
}
const KEYS: [&str; 12] = [
    "schema", "platform", "architecture", "priorCommit", "targetCommit",
    "priorExecutableSha256", "targetExecutableSha256", "packagePath", "service",
    "identity", "identityDigest", "bindingDigest",
];

#[derive(Clone, Copy)]
pub(crate) struct Host { pub platform: &'static str, pub architecture: &'static str }
fn valid_host(h: &Host) -> Result<(), String> {
    if !matches!(h.platform, "linux" | "macos") { return Err("unsupported host platform".into()); }
    if !matches!(h.architecture, "x86_64" | "arm64") { return Err("unsupported host architecture".into()); }
    Ok(())
}
pub(crate) fn host() -> Result<Host, String> {
    let platform = if cfg!(target_os = "linux") { "linux" } else if cfg!(target_os = "macos") { "macos" }
        else { return Err("unsupported host platform".into()); };
    let architecture = match std::env::consts::ARCH {
        "x86_64" => "x86_64", "aarch64" => "arm64", _ => return Err("unsupported host architecture".into()),
    };
    Ok(Host { platform, architecture })
}
fn hex(v: &str, n: usize) -> bool {
    v.len() == n && v.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn package_dir(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute()
        || path.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    { return Err("package path must be absolute and canonical".into()); }
    let root = crate::releases::status::private_dir(path)?;
    if root != path { return Err("package path must be canonical".into()); }
    let m = fs::symlink_metadata(&root).map_err(|e| format!("cannot inspect package: {e}"))?;
    if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
        return Err("package directory must be private and user-owned".into());
    }
    if root == Path::new("/")
        || ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc", "/opt", "/boot", "/System"]
            .iter().any(|p| root.starts_with(p))
    { return Err("unsafe package path".into()); }
    Ok(root)
}
pub(crate) fn package_hashes(package: &Path) -> Result<BTreeMap<String, String>, String> {
    let root = package_dir(package)?;
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(&root).map_err(|e| format!("cannot read package: {e}"))? {
        let entry = entry.map_err(|e| format!("cannot read package entry: {e}"))?;
        names.insert(entry.file_name().into_string().map_err(|_| "package entry name is not UTF-8")?);
    }
    let files: Vec<(&str, &str)> = PACKAGE_FILES.into_iter()
        .filter(|(n, _)| *n != ARTIFACTD || names.contains(*n)).collect();
    let expected: BTreeSet<String> = files.iter().map(|(n, _)| (*n).to_owned()).collect();
    if names != expected { return Err("package contains unexpected or missing files".into()); }
    let mut hashes = BTreeMap::new();
    for &(name, mode) in &files {
        let path = root.join(name);
        let before = fs::symlink_metadata(&path).map_err(|_| "cannot inspect package file")?;
        if !before.is_file() || before.file_type().is_symlink()
            || before.uid() != unsafe { libc::geteuid() } || before.nlink() != 1
            || before.mode() & 0o7022 != 0
        { return Err(format!("unsafe package file {name}")); }
        let mut file = open_file(&path, mode == "100755")?;
        let opened = file.metadata().map_err(|_| "cannot inspect package file")?;
        if opened.dev() != before.dev() || opened.ino() != before.ino()
            || opened.mode() != before.mode()
        { return Err(format!("package file {name} changed during verification")); }
        let actual = if opened.mode() & 0o111 != 0 { "100755" } else { "100644" };
        if actual != mode { return Err(format!("package file {name} mode does not match trusted metadata")); }
        let d = hash(&mut file)?;
        if !digest_ok(&d) { return Err("invalid package file digest".into()); }
        hashes.insert(name.to_owned(), d);
    }
    let raw = fs::read(root.join("SHA256SUMS")).map_err(|_| "cannot read SHA256SUMS")?;
    let text = std::str::from_utf8(&raw).map_err(|_| "invalid SHA256SUMS encoding")?;
    let mut sums = BTreeMap::new();
    for line in text.lines() {
        let (d, n) = line.split_once("  ").ok_or("invalid SHA256SUMS line")?;
        if !digest_ok(d) || n.is_empty() || n.contains(['/', '\\', '\0'])
            || sums.insert(n.to_owned(), d.to_owned()).is_some()
        { return Err("invalid or duplicate SHA256SUMS entry".into()); }
    }
    for &(name, _) in &files {
        if name != "SHA256SUMS" && sums.get(name) != Some(&hashes[name]) {
            return Err(format!("SHA256SUMS does not match packaged {name}"));
        }
    }
    if sums.len() != files.len() - 1 { return Err("SHA256SUMS lists unexpected files".into()); }
    Ok(hashes)
}
fn verify_package(manifest: &Value, host: &Host, package: &Path) -> Result<BTreeMap<String, String>, String> {
    let prefix = format!("native/{}-{}/", host.platform, host.architecture);
    let mut expected = BTreeMap::new();
    for entry in manifest["files"].as_array().ok_or("invalid manifest inventory")? {
        let path = entry["path"].as_str().ok_or("invalid manifest path")?;
        if let Some(name) = path.strip_prefix(&prefix) {
            if !PACKAGE_FILES.iter().any(|(k, _)| *k == name) {
                return Err("trusted release declares an unknown native package file".into());
            }
            expected.insert(name.to_owned(), (entry["mode"].as_str().unwrap().to_owned(), entry["sha256"].as_str().unwrap().to_owned()));
        }
    }
    let hashes = package_hashes(package)?;
    for (name, mode) in PACKAGE_FILES {
        if name == ARTIFACTD && !hashes.contains_key(name) && !expected.contains_key(name) { continue; }
        let (m, d) = expected.get(name).ok_or_else(|| format!(
            "trusted release metadata has no native package entry for {name} on {}-{}", host.platform, host.architecture
        ))?;
        if m != mode { return Err(format!("trusted native package mode mismatch for {name}")); }
        if hashes.get(name) != Some(d) { return Err(format!("package {name} content does not match trusted release")); }
    }
    if expected.len() != hashes.len() { return Err("trusted native package inventory is incomplete".into()); }
    Ok(hashes)
}
fn validate_identity(v: &Value) -> Result<(), String> {
    let obj = v.as_object().ok_or("identity must be an object")?;
    let keys = [
        "repository",
        "releaseId",
        "tag",
        "commit",
        "assetId",
        "manifestDigest",
        "publishedAt",
        "assetUpdatedAt",
    ];
    if obj.len() != keys.len()
        || keys.iter().any(|k| !obj.contains_key(*k))
        || v["repository"] != "Ami-Khokhar/agent-relay"
        || !v["releaseId"].as_u64().is_some_and(|n| n > 0)
        || !v["assetId"].as_u64().is_some_and(|n| n > 0)
        || !v["commit"].as_str().is_some_and(|s| hex(s, 40))
        || !v["manifestDigest"].as_str().is_some_and(digest_ok)
        || ["publishedAt", "assetUpdatedAt"]
            .iter()
            .any(|k| !v[*k].as_str().is_some_and(|s| !s.is_empty()))
    {
        return Err("invalid release identity shape".into());
    }
    crate::releases::discovery::validate_stable(v["tag"].as_str().ok_or("invalid identity tag")?)
}
pub(crate) fn validate_service(s: &Value) -> Result<(), String> {
    let o = s.as_object().ok_or("invalid native service receipt")?;
    let keys = ["kind", "label", "path", "digest", "port"];
    if o.len() != keys.len() || keys.iter().any(|k| !o.contains_key(*k)) {
        return Err("invalid native service receipt".into());
    }
    if !matches!((s["kind"].as_str(), s["label"].as_str()),
        (Some("systemd"), Some("agent-relay-native.service" | "agent-relay-native-switched.service")) | (Some("launchd"), Some("com.agent-relay.native" | "com.agent-relay.native.switched")))
    { return Err("invalid native service receipt".into()); }
    if !s["path"].as_str().is_some_and(|p| p.starts_with('/') && !p.contains(['\0', '\n', '\r'])) {
        return Err("invalid native service path".into());
    }
    if !s["digest"].as_str().is_some_and(digest_ok) { return Err("invalid native service digest".into()); }
    if !s["port"].as_u64().is_some_and(|p| (1..=65535).contains(&p)) {
        return Err("invalid native service port".into());
    }
    Ok(())
}
pub(crate) fn is_local(b: &Value) -> bool {
    b["identity"]["source"] == CHECKOUT || brings_data_back(b)
}
pub(crate) fn brings_data_back(b: &Value) -> bool {
    b["identity"]["source"] == PREVIOUS
}
fn validate_replacement(r: &Value, service: &Value) -> Result<(), String> {
    let o = r.as_object().ok_or("invalid service replacement")?;
    let keys = ["label", "path", "text", "priorText"];
    if o.len() != keys.len()
        || keys.iter().any(|k| !r[*k].is_string())
        || service["digest"] != format!("{:x}", Sha256::digest(r["priorText"].as_str().unwrap_or("").as_bytes()))
    {
        return Err("invalid service replacement".into());
    }
    Ok(())
}
fn check_scheme(b: &Value, host: &Host) -> Result<(), String> {
    valid_host(host)?;
    let o = b.as_object().ok_or("binding must be an object")?;
    let optional = ["targetArtifactdSha256", "replacement", "dataSchema"].iter().filter(|k| o.contains_key(**k)).count();
    if o.len() != KEYS.len() + optional || KEYS.iter().any(|k| !o.contains_key(*k)) {
        return Err("invalid native binding shape".into());
    }
    if b["schema"] != SCHEMA { return Err("invalid native binding schema".into()); }
    if b["platform"] != host.platform || b["architecture"] != host.architecture {
        return Err("binding platform or architecture does not match this host".into());
    }
    for k in ["priorCommit", "targetCommit"] {
        if !b[k].as_str().is_some_and(|v| hex(v, 40)) { return Err(format!("invalid {k}")); }
    }
    for k in ["priorExecutableSha256", "targetExecutableSha256"] {
        if !b[k].as_str().is_some_and(digest_ok) { return Err(format!("invalid {k}")); }
    }
    if let Some(v) = o.get("targetArtifactdSha256") {
        if !v.as_str().is_some_and(digest_ok) { return Err("invalid targetArtifactdSha256".into()); }
    }
    let package = b["packagePath"].as_str()
        .filter(|p| Path::new(p).is_absolute() && !p.contains(['\0', '\n', '\r']))
        .ok_or("invalid package path")?;
    if Path::new(package).components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return Err("invalid package path".into());
    }
    validate_service(&b["service"])?;
    if (host.platform == "linux") != (b["service"]["kind"] == "systemd") {
        return Err("native service kind does not match host platform".into());
    }
    if !is_local(b) {
        validate_identity(&b["identity"])?;
        if o.contains_key("replacement") { return Err("a release never replaces a service definition".into()); }
        if o.contains_key("dataSchema") { return Err("a release names its data schema in its signed metadata".into()); }
    } else if b["identity"] != json!({"source": b["identity"]["source"], "commit": b["targetCommit"]}) || b["dataSchema"].as_u64().is_none_or(|n| n == 0) {
        return Err("invalid identity of a local build".into());
    }
    if let Some(r) = o.get("replacement") { validate_replacement(r, &b["service"])?; }
    if b["identity"]["commit"] != b["targetCommit"] {
        return Err("release identity commit does not match target commit".into());
    }
    if b["identityDigest"] != crate::releases::consent::digest(&b["identity"]) {
        return Err("release identity digest mismatch".into());
    }
    let mut unsigned = b.clone();
    let claimed = unsigned.as_object_mut().unwrap().remove("bindingDigest")
        .and_then(|v| v.as_str().map(str::to_owned));
    if claimed.as_deref() != Some(crate::releases::consent::digest(&unsigned).as_str()) {
        return Err("binding digest mismatch".into());
    }
    Ok(())
}
pub(crate) fn parse(raw: &[u8]) -> Result<Value, String> {
    let crate::releases::manifest::Strict(v) =
        serde_json::from_slice(raw).map_err(|e| format!("invalid binding JSON: {e}"))?;
    Ok(v)
}
pub(crate) fn verify(b: &Value, host: &Host) -> Result<(), String> { check_scheme(b, host) }
pub(crate) fn verify_installed(b: &Value, host: &Host, installed: &Path, revision: Option<&str>) -> Result<(), String> {
    check_scheme(b, host)?;
    let mut f = open_file(installed, true)?;
    if hash(&mut f)? != b["priorExecutableSha256"].as_str().unwrap() {
        return Err("stale install: installed executable does not match prior digest".into());
    }
    match revision.filter(|s| hex(s, 40)) {
        Some(v) if v == b["priorCommit"].as_str().unwrap() => Ok(()),
        Some(_) => Err("stale install: running revision does not match bound prior commit".into()),
        None => Err("stale install: installed revision is unavailable or unverified".into()),
    }
}
pub(crate) fn verify_candidate(b: &Value, package: &Path) -> Result<(), String> {
    let expected = b["targetExecutableSha256"].as_str().filter(|s| digest_ok(s))
        .ok_or("invalid target executable digest")?;
    let root = package_dir(package)?;
    if b["packagePath"].as_str() != root.to_str() {
        return Err("package path differs from bound package path".into());
    }
    let hashes = package_hashes(&root)?;
    if hashes[BIN] != expected {
        return Err("candidate executable digest does not match binding".into());
    }
    if let Some(expected) = b.get("targetArtifactdSha256") {
        if hashes.get(ARTIFACTD).map(String::as_str) != expected.as_str() {
            return Err("candidate artifactd digest does not match binding".into());
        }
    }
    Ok(())
}
fn finish_binding(
    tag: &str, identity: &Value, manifest_raw: &[u8], host: &Host, revision: Option<&str>,
    prior_executable: &Path, prior_sha256: &str, package: &Path, service: &Value,
) -> Result<Value, String> {
    valid_host(host)?;
    let commit = identity["commit"].as_str().filter(|v| hex(v, 40)).ok_or("invalid release identity commit")?;
    if format!("{:x}", Sha256::digest(manifest_raw)) != identity["manifestDigest"] {
        return Err("release manifest does not match release identity".into());
    }
    let (manifest, _) = crate::releases::manifest::parse(manifest_raw, tag, commit)?;
    let hashes = verify_package(&manifest, host, package)?;
    assemble(identity, hashes, &[], host, revision, prior_executable, prior_sha256, package, service)
}
fn assemble(
    identity: &Value, hashes: BTreeMap<String, String>, more: &[(&str, Value)], host: &Host,
    revision: Option<&str>, prior_executable: &Path, prior_sha256: &str, package: &Path, service: &Value,
) -> Result<Value, String> {
    let prior_commit = revision.filter(|s| hex(s, 40)).ok_or("prior build revision is unavailable or unverified")?;
    if !digest_ok(prior_sha256) { return Err("invalid prior executable digest".into()); }
    let mut prior = open_file(prior_executable, true)?;
    if hash(&mut prior)? != prior_sha256 {
        return Err("stale install: installed executable does not match prior digest".into());
    }
    validate_service(service)?;
    if (host.platform == "linux") != (service["kind"] == "systemd") {
        return Err("native service kind does not match host platform".into());
    }
    let package_path = package_dir(package)?.to_str().ok_or("package path is not UTF-8")?.to_owned();
    let identity_digest = crate::releases::consent::digest(identity);
    let mut binding = json!({
        "schema": SCHEMA, "platform": host.platform, "architecture": host.architecture,
        "priorCommit": prior_commit, "targetCommit": identity["commit"],
        "priorExecutableSha256": prior_sha256, "targetExecutableSha256": hashes[BIN],
        "packagePath": package_path, "service": service, "identity": identity,
        "identityDigest": identity_digest,
    });
    if let Some(digest) = hashes.get(ARTIFACTD) { binding["targetArtifactdSha256"] = json!(digest); }
    for (key, value) in more { binding[*key] = value.clone(); }
    let digest = crate::releases::consent::digest(&binding);
    binding["bindingDigest"] = json!(digest);
    check_scheme(&binding, host)?;
    Ok(binding)
}
pub(crate) fn bind_local(
    target: &Target, replacement: Option<Value>, host: &Host, revision: &str, prior_executable: &Path,
    package: &Path, service: &Value,
) -> Result<Value, String> {
    let prior_sha256 = hash(&mut open_file(prior_executable, true)?)?;
    let identity = json!({"source": target.source, "commit": target.commit});
    let mut more = vec![("dataSchema", json!(target.data_schema))];
    more.extend(replacement.map(|replacement| ("replacement", replacement)));
    assemble(&identity, package_hashes(package)?, &more, host, Some(revision), prior_executable, &prior_sha256, package, service)
}
pub(crate) fn bind_with<F: FnMut(&str, bool) -> Result<Vec<u8>, String>>(
    tag: &str, get: F, host: &Host, revision: Option<&str>, prior_executable: &Path,
    prior_sha256: &str, package: &Path, service: &Value,
) -> Result<Value, String> {
    valid_host(host)?;
    let (identity, manifest_raw) = crate::releases::identity::resolve(tag, get)?;
    validate_identity(&identity)?;
    finish_binding(tag, &identity, &manifest_raw, host, revision, prior_executable, prior_sha256, package, service)
}
pub(crate) fn bind_validated(
    tag: &str, identity: &Value, manifest_raw: &[u8], host: &Host, revision: Option<&str>,
    prior_executable: &Path, prior_sha256: &str, package: &Path, service: &Value,
) -> Result<Value, String> {
    crate::releases::discovery::validate_stable(tag)?;
    validate_identity(identity)?;
    if identity["tag"] != tag { return Err("release identity tag differs from requested tag".into()); }
    finish_binding(tag, identity, manifest_raw, host, revision, prior_executable, prior_sha256, package, service)
}
pub(crate) fn bind(tag: &str, host: &Host, revision: Option<&str>, prior_executable: &Path,
    prior_sha256: &str, package: &Path, service: &Value) -> Result<Value, String> {
    bind_with(tag, crate::releases::identity::lookup, host, revision, prior_executable, prior_sha256, package, service)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::releases::package_swap::Swap;
    use std::os::unix::fs::{symlink, PermissionsExt};
    const TAG: &str = "1.2.3";
    const PRIOR: &str = "1111111111111111111111111111111111111111";
    const TARGET: &str = "2222222222222222222222222222222222222222";
    struct Fixture { base: PathBuf, prior: PathBuf, package: PathBuf, manifest: Value, service: Value }
    fn write(p: &Path, b: &[u8], mode: u32) {
        fs::write(p, b).unwrap();
        fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
    }
    fn sums(entries: &[(&str, &[u8])]) -> Vec<u8> {
        entries.iter().map(|(n, b)| format!("{:x}  {n}\n", Sha256::digest(b))).collect::<String>().into_bytes()
    }
    fn new_package(root: &Path, binary: &[u8], artifactd: bool) {
        fs::create_dir(root).unwrap();
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
        write(&root.join("agent-relay"), binary, 0o755);
        write(&root.join("LICENSE"), b"license\n", 0o644);
        write(&root.join("README.txt"), b"readme\n", 0o644);
        let mut entries: Vec<(&str, &[u8])> = vec![("agent-relay", binary), ("LICENSE", b"license\n"),
            ("README.txt", b"readme\n")];
        if artifactd {
            write(&root.join("artifactd"), b"artifact service", 0o755);
            entries.push(("artifactd", b"artifact service"));
        }
        write(&root.join("SHA256SUMS"), &sums(&entries), 0o644);
    }
    fn fetcher(manifest: String) -> impl FnMut(&str, bool) -> Result<Vec<u8>, String> {
        move |path, _| {
            let v = if path.contains("/releases/tags/") {
                json!({"tag_name":TAG,"draft":false,"prerelease":false,
                    "html_url":format!("https://github.com/Ami-Khokhar/agent-relay/releases/tag/{TAG}"),
                    "id":1,"published_at":"now",
                    "assets":[{"name":"agent-relay-manifest.json","id":2,"updated_at":"now"}]})
            } else if path.contains("/git/ref/") {
                json!({"object":{"type":"commit","sha":TARGET}})
            } else { return Ok(manifest.as_bytes().to_vec()) };
            Ok(v.to_string().into_bytes())
        }
    }
    fn new_fixture() -> Fixture { fixture_with(true) }
    fn fixture_with(artifactd: bool) -> Fixture {
        let base = crate::testing::temp_dir().canonicalize().unwrap()
            .join(format!("native-binding-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&base).unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
        let prior = base.join("prior");
        fs::create_dir(&prior).unwrap();
        write(&prior.join("agent-relay"), b"prior binary", 0o755);
        let package = base.join("candidate");
        new_package(&package, b"target binary", artifactd);
        let h = host().unwrap();
        let files: Vec<Value> = PACKAGE_FILES.iter().filter(|(n, _)| artifactd || *n != ARTIFACTD).map(|(name, mode)| {
            let b = fs::read(package.join(name)).unwrap();
            json!({"path":format!("native/{}-{}/{}", h.platform, h.architecture, name),
                "mode":mode,"sha256":format!("{:x}", Sha256::digest(&b))})
        }).collect();
        let manifest = json!({"schema":"agent-relay.update/v1","repository":"Ami-Khokhar/agent-relay",
            "version":TAG,"tag":TAG,"commit":TARGET,"files":files});
        let (kind, label) = if h.platform == "linux" { ("systemd", "agent-relay-native.service") }
            else { ("launchd", "com.agent-relay.native") };
        let service = json!({"kind":kind,"label":label,"path":prior.join("service").to_str().unwrap(),
            "digest":"a".repeat(64),"port":43125});
        Fixture { base, prior: prior.join("agent-relay"), package, manifest, service }
    }
    impl Drop for Fixture {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.base); }
    }
    impl Fixture {
        fn bind(&self, tag: &str, revision: Option<&str>, prior_sha: &str) -> Result<Value, String> {
            bind_with(tag, fetcher(self.manifest.to_string()), &host().unwrap(), revision,
                &self.prior, prior_sha, &self.package, &self.service)
        }
        fn prior_sha(&self) -> String { format!("{:x}", Sha256::digest(fs::read(&self.prior).unwrap())) }
        fn ok(&self) -> Value { self.bind(TAG, Some(PRIOR), &self.prior_sha()).unwrap() }
    }
    #[test]
    fn binds_validated_release_and_rejects_checksum_only_claim() {
        let f = new_fixture();
        let h = host().unwrap();
        let b = f.ok();
        assert_eq!(b["targetCommit"], TARGET);
        assert_eq!(b["identity"]["commit"], TARGET);
        verify(&b, &h).unwrap();
        verify_installed(&b, &h, &f.prior, Some(PRIOR)).unwrap();
        verify_candidate(&b, &f.package).unwrap();
        let parsed = parse(b.to_string().as_bytes()).unwrap();
        verify(&parsed, &h).unwrap();
        assert!(parse(br#"{"a":1,"a":2}"#).is_err());
        fs::write(f.package.join("agent-relay"), b"tampered binary").unwrap();
        let tampered = fs::read(f.package.join("agent-relay")).unwrap();
        fs::write(f.package.join("SHA256SUMS"), sums(&[("agent-relay", &tampered),
            ("LICENSE", b"license\n"), ("README.txt", b"readme\n")])).unwrap();
        assert!(f.bind(TAG, Some(PRIOR), &f.prior_sha()).is_err());
        let g = new_fixture();
        for e in g.manifest["files"].as_array().unwrap() { assert_eq!(e["path"].as_str().unwrap().starts_with("native/"), true); }
        let mut manifest = g.manifest.clone();
        for e in manifest["files"].as_array_mut().unwrap() { e["path"] = json!("other/file"); }
        assert!(bind_with(TAG, fetcher(manifest.to_string()), &host().unwrap(), Some(PRIOR),
            &g.prior, &g.prior_sha(), &g.package, &g.service).is_err());
    }
    #[test]
    fn artifact_digest_is_bound_and_old_bindings_remain_readable() {
        let f = new_fixture();
        let b = f.ok();
        assert_eq!(b["targetArtifactdSha256"], format!("{:x}", Sha256::digest(b"artifact service")));
        let mut changed = b.clone();
        changed["targetArtifactdSha256"] = json!("1".repeat(64));
        assert!(verify(&changed, &host().unwrap()).is_err());
        let mut old = b.clone();
        old.as_object_mut().unwrap().remove("targetArtifactdSha256");
        old.as_object_mut().unwrap().remove("bindingDigest");
        old["bindingDigest"] = json!(crate::releases::consent::digest(&old));
        verify(&old, &host().unwrap()).unwrap();
        let f = fixture_with(false);
        assert!(f.ok().get("targetArtifactdSha256").is_none());
    }
    #[test]
    fn a_checkout_binding_names_its_source_and_only_it_may_replace_a_definition() {
        let f = new_fixture();
        let mut service = f.ok()["service"].clone();
        service["digest"] = json!(format!("{:x}", Sha256::digest(b"old text")));
        let bind = |replacement: Value| bind_local(&Target { source: CHECKOUT, commit: TARGET, data_schema: 1 }, Some(replacement), &host().unwrap(), PRIOR, &f.prior, &f.package, &service);
        let replacement = json!({"label": "l", "path": "/p", "text": "new text", "priorText": "old text"});
        let binding = bind(replacement.clone()).unwrap();
        assert!(is_local(&binding) && !is_local(&f.ok()));
        let mut other = replacement.clone();
        other["priorText"] = json!("another text");
        assert!(bind(other).is_err());
        let signed = |mut b: Value| {
            b.as_object_mut().unwrap().remove("bindingDigest");
            b["identityDigest"] = json!(crate::releases::consent::digest(&b["identity"]));
            b["bindingDigest"] = json!(crate::releases::consent::digest(&b));
            verify(&b, &host().unwrap())
        };
        signed(binding.clone()).unwrap();
        let mut elsewhere = binding;
        elsewhere["identity"]["repository"] = json!("another");
        assert!(signed(elsewhere).is_err());
        let mut release = f.ok();
        release["service"] = service.clone();
        signed(release.clone()).unwrap();
        release["replacement"] = replacement;
        assert!(signed(release).unwrap_err().contains("never replaces"));
    }
    #[test]
    fn accepts_both_layouts_and_never_a_partial_one() {
        for artifactd in [true, false] {
            let f = fixture_with(artifactd);
            let b = f.ok();
            verify_candidate(&b, &f.package).unwrap();
        }
        // Shipped but not listed by the trusted release.
        let mut f = fixture_with(true);
        f.manifest = fixture_with(false).manifest.clone();
        let err = f.bind(TAG, Some(PRIOR), &f.prior_sha()).unwrap_err();
        assert!(err.contains("no native package entry for artifactd"), "{err}");
        // Listed by the trusted release but not shipped.
        let mut f = fixture_with(false);
        f.manifest = fixture_with(true).manifest.clone();
        let err = f.bind(TAG, Some(PRIOR), &f.prior_sha()).unwrap_err();
        assert!(err.contains("artifactd content does not match"), "{err}");
    }
    #[test]
    fn refuses_wrong_platform_architecture_and_binding_mismatch() {
        let f = new_fixture();
        let h = host().unwrap();
        let other = if h.platform == "linux" { Host { platform: "macos", architecture: "arm64" } }
            else { Host { platform: "linux", architecture: "x86_64" } };
        let raw = f.manifest.to_string();
        let err = bind_with(TAG, fetcher(raw), &other, Some(PRIOR), &f.prior, &f.prior_sha(),
            &f.package, &f.service).unwrap_err();
        assert!(err.contains("no native package entry"), "{err}");
        assert!(bind_with(TAG, fetcher(f.manifest.to_string()),
            &Host { platform: "windows", architecture: "x86_64" }, Some(PRIOR), &f.prior,
            &f.prior_sha(), &f.package, &f.service).is_err());
        let b = f.ok();
        assert!(verify(&b, &other).is_err());
        assert!(f.package.exists());
    }
    #[test]
    fn refuses_modified_content_links_and_unsafe_package_paths() {
        let f = new_fixture();
        assert!(f.ok()["targetCommit"].is_string());
        fs::write(f.package.join("LICENSE"), b"changed\n").unwrap();
        assert!(f.bind(TAG, Some(PRIOR), &f.prior_sha()).is_err());
        fs::write(f.package.join("LICENSE"), b"license\n").unwrap();
        let outside = f.base.join("outside");
        write(&outside, b"license\n", 0o644);
        fs::remove_file(f.package.join("LICENSE")).unwrap();
        fs::hard_link(&outside, f.package.join("LICENSE")).unwrap();
        assert!(f.bind(TAG, Some(PRIOR), &f.prior_sha()).is_err());
        fs::remove_file(f.package.join("LICENSE")).unwrap();
        symlink(&outside, f.package.join("LICENSE")).unwrap();
        assert!(f.bind(TAG, Some(PRIOR), &f.prior_sha()).is_err());
        fs::remove_file(f.package.join("LICENSE")).unwrap();
        write(&f.package.join("LICENSE"), b"license\n", 0o644);
        write(&f.package.join("extra"), b"x", 0o644);
        assert!(f.bind(TAG, Some(PRIOR), &f.prior_sha()).is_err());
        fs::remove_file(f.package.join("extra")).unwrap();
        assert!(f.ok()["targetCommit"].is_string());
        fs::set_permissions(&f.package, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(f.bind(TAG, Some(PRIOR), &f.prior_sha()).is_err());
        fs::set_permissions(&f.package, fs::Permissions::from_mode(0o700)).unwrap();
        let linked = f.base.join("linked");
        symlink(&f.package, &linked).unwrap();
        assert!(bind_with(TAG, fetcher(f.manifest.to_string()), &host().unwrap(), Some(PRIOR),
            &f.prior, &f.prior_sha(), &linked, &f.service).is_err());
        let relative = Path::new("relative");
        assert!(package_dir(relative).is_err());
    }
    #[test]
    fn refuses_stale_installs_and_tampered_bindings() {
        let f = new_fixture();
        let h = host().unwrap();
        assert!(f.bind(TAG, Some(PRIOR), &"f".repeat(64)).is_err());
        assert!(f.bind(TAG, None, &f.prior_sha()).is_err());
        let b = f.ok();
        assert!(verify_installed(&b, &h, &f.prior, Some(TARGET)).is_err());
        assert!(verify_installed(&b, &h, &f.prior, None).is_err());
        fs::write(&f.prior, b"changed installed binary").unwrap();
        assert!(verify_installed(&b, &h, &f.prior, Some(PRIOR)).is_err());
        write(&f.prior, b"prior binary", 0o755);
        for (key, value) in [("targetCommit", json!("3".repeat(40))), ("platform", json!("windows")),
            ("extra", json!(true))] {
            let mut bad = b.clone();
            bad[key] = value;
            assert!(verify(&bad, &h).is_err(), "{key}");
        }
        let mut bad = b.clone();
        bad["service"]["port"] = json!(43126);
        assert!(verify(&bad, &h).is_err());
    }
    #[test]
    fn checksums_stay_accurate_after_success_and_rollback() {
        let base = crate::testing::temp_dir().canonicalize().unwrap()
            .join(format!("native-binding-sums-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&base).unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
        let (old, new) = (&b"original executable"[..], &b"replacement executable"[..]);
        let old_sha = format!("{:x}", Sha256::digest(old));
        let new_sha = format!("{:x}", Sha256::digest(new));
        let candidate = base.join("candidate");
        write(&candidate, new, 0o755);
        let make_dir = |name: &str| {
            let dir = base.join(name);
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
            write(&dir.join(BIN), old, 0o755);
            write(&dir.join("SHA256SUMS"), &sums(&[(BIN, old), ("LICENSE", b"license\n"),
                ("README.txt", b"readme\n")]), 0o644);
            dir
        };
        let check = |dir: &Path, expected: &str, bytes: &[u8]| {
            assert_eq!(fs::read(dir.join(BIN)).unwrap(), bytes);
            let text = fs::read_to_string(dir.join("SHA256SUMS")).unwrap();
            assert_eq!(text.lines().find(|l| l.ends_with("  agent-relay")).unwrap(),
                format!("{expected}  agent-relay"));
            assert!(text.contains("LICENSE\n") && text.contains("README.txt\n"));
        };
        for success in [true, false] {
            let dir = make_dir(if success { "success" } else { "rollback" });
            let swap = Swap::open(&dir, &old_sha, &new_sha).unwrap();
            swap.prepare(&candidate).unwrap();
            swap.activate().unwrap();
            check(&dir, &new_sha, new);
            if success {
                swap.commit().unwrap();
                check(&dir, &new_sha, new);
            } else {
                swap.rollback().unwrap();
                check(&dir, &old_sha, old);
            }
        }
        fs::remove_dir_all(base).unwrap();
    }
}
