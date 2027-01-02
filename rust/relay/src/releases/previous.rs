use crate::{
    releases::consent::{atomic_write, prepare_state},
    releases::binding::PACKAGE_FILES,
    releases::package_files::{self as files, ARTIFACTD},
    releases::snapshot::{self as snapshot, Data},
    releases::status as release_status,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

const UPDATES: &str = "update";
const PREVIOUS: &str = "previous";
const RECORD: &str = "version.json";
const PROGRAMS: &str = "programs.json";
const PROGRAMS_TO_KNOW: usize = 8;
const RECORD_LIMIT: u64 = 16 * 1024;

pub(crate) struct Version {
    pub revision: Value,
    pub data_schema: u32,
    pub replaced_at: i64,
    pub own_work_since: Option<i64>,
}

impl Version {
    pub(crate) fn can_come_back(&self) -> bool {
        self.revision["commit"].is_string()
    }
}

fn programs(shared: &Path) -> Vec<Value> {
    let bytes = release_status::read(&shared.join(UPDATES).join(PROGRAMS), RECORD_LIMIT).ok().flatten();
    bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

fn digest(program: &Path) -> Result<String, String> {
    let program = fs::canonicalize(program).map_err(|e| format!("cannot find {}: {e}", program.display()))?;
    files::hash(&mut files::open_file(&program, true)?)
}

pub(crate) fn remember_program(shared: &Path, program: &Path, revision: &Value) -> Result<(), String> {
    let digest = digest(program)?;
    let mut known = programs(shared);
    known.retain(|one| one["sha256"] != digest);
    known.push(json!({"sha256": digest, "revision": revision}));
    known.drain(..known.len().saturating_sub(PROGRAMS_TO_KNOW));
    for folder in [shared, &shared.join(UPDATES)] {
        prepare_state(folder)?;
    }
    atomic_write(&shared.join(UPDATES).join(PROGRAMS), json!(known).to_string().as_bytes())
}

pub(crate) fn known_program(shared: &Path, program: &Path) -> Option<Value> {
    let digest = digest(program).ok()?;
    programs(shared).into_iter().find(|one| one["sha256"] == digest).map(|mut one| one["revision"].take())
}

pub(crate) fn forget_programs(shared: &Path) {
    let _ = fs::remove_file(shared.join(UPDATES).join(PROGRAMS));
}

pub(crate) struct KeptVersion {
    shared: PathBuf,
    folder: PathBuf,
}

impl KeptVersion {
    pub(crate) fn of(shared: &Path, update: &str) -> Self {
        Self { shared: shared.into(), folder: shared.join(UPDATES).join(update) }
    }
    pub(crate) fn previous(shared: &Path) -> Self {
        Self::of(shared, PREVIOUS)
    }
    pub(crate) fn package(&self) -> PathBuf {
        self.folder.join("package")
    }
    pub(crate) fn folder(&self) -> &Path {
        &self.folder
    }
    pub(crate) fn data(&self) -> PathBuf {
        self.folder.join("snapshot")
    }
    pub(crate) fn exists(&self) -> bool {
        self.folder.exists()
    }
    pub(crate) fn version(&self) -> Result<Option<Version>, String> {
        let path = self.folder.join(RECORD);
        let Some(bytes) = release_status::read(&path, RECORD_LIMIT)? else { return Ok(None) };
        let record: Value = serde_json::from_slice(&bytes).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let number = |key: &str| record[key].as_i64().ok_or_else(|| format!("{} has no {key}", path.display()));
        Ok(Some(Version {
            revision: record["revision"].clone(),
            data_schema: u32::try_from(number("dataSchema")?).map_err(|_| format!("{} names no data schema", path.display()))?,
            replaced_at: number("replacedAt")?,
            own_work_since: record["ownWorkSince"].as_i64().filter(|_| self.has_data()),
        }))
    }
    pub(crate) fn own_work(&self) -> Result<Option<Version>, String> {
        Ok(self.version()?.filter(|version| version.own_work_since.is_some()))
    }
    pub(crate) fn save_program(&self, installed: &Path, revision: &Value, data_schema: u32, by_rollback: bool) -> Result<(), String> {
        let own_work_since = if by_rollback { Self::previous(&self.shared).version()?.map(|version| version.replaced_at) } else { None };
        self.remove()?;
        for folder in [&self.shared, &self.shared.join(UPDATES), &self.folder] {
            prepare_state(folder)?;
        }
        if PACKAGE_FILES.iter().any(|(name, _)| *name != ARTIFACTD && !installed.join(name).is_file()) {
            return Ok(());
        }
        files::copy_package(installed, &self.package())?;
        let record = json!({"revision": revision, "dataSchema": data_schema, "replacedAt": chrono::Utc::now().timestamp(), "ownWorkSince": own_work_since});
        atomic_write(&self.folder.join(RECORD), record.to_string().as_bytes())
    }
    pub(crate) fn save_data(&self, data: &Data) -> Result<(), String> {
        snapshot::create(&self.data(), data)
    }
    pub(crate) fn has_data(&self) -> bool {
        snapshot::is_complete(&self.data())
    }
    pub(crate) fn restore_data(&self, data: &Data) -> Result<(), String> {
        snapshot::restore(&self.data(), data)
    }
    pub(crate) fn become_previous(self) -> Result<(), String> {
        if !self.exists() {
            return Ok(());
        }
        if !self.version()?.is_some_and(|version| version.can_come_back() || version.own_work_since.is_some()) {
            return self.remove();
        }
        let previous = Self::previous(&self.shared);
        previous.remove()?;
        fs::rename(&self.folder, &previous.folder).map_err(|e| format!("cannot keep the version before in {}: {e}", previous.folder.display()))?;
        files::sync_dir(&self.shared.join(UPDATES))
    }
    pub(crate) fn remove(&self) -> Result<(), String> {
        match fs::remove_dir_all(&self.folder) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("cannot remove {}: {e}", self.folder.display())),
            _ => Ok(()),
        }
    }
}
