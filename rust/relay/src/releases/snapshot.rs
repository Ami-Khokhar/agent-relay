use crate::{
    releases::consent::prepare_state,
    releases::package_files::{hand_to_disk, sync_dir},
    releases::status as release_status, stores,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Component, Path, PathBuf},
};

const SCHEMA: &str = "agent-relay.release-snapshot/v2";
const MANIFEST: &str = "manifest.json";
const MANIFEST_LIMIT: u64 = 64 * 1024 * 1024;
const AGENTS: &str = "agents.json";
const ARTIFACTS: &str = "artifacts";
const SPACE_TO_SPARE: u64 = 16 * 1024 * 1024;
const SIDE_FILES: [&str; 4] = ["", "-journal", "-wal", "-shm"];

pub(crate) struct Data<'a> {
    pub state: &'a Path,
    pub shared: &'a Path,
    pub agents: &'a Path,
}

struct Saved {
    name: String,
    path: PathBuf,
    size: u64,
}

fn failed<'a>(verb: &'a str, path: &'a Path) -> impl FnOnce(io::Error) -> String + 'a {
    move |e| format!("cannot {verb} {}: {e}", path.display())
}

fn collect(path: &Path, name: &str, found: &mut Vec<Saved>) -> Result<(), String> {
    let meta = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        meta => meta.map_err(failed("inspect", path))?,
    };
    if meta.is_dir() {
        for entry in fs::read_dir(path).map_err(failed("read", path))? {
            let entry = entry.map_err(failed("read", path))?;
            let child = entry.file_name().into_string().map_err(|_| format!("{} holds a name that is not UTF-8", path.display()))?;
            if !child.starts_with('.') && !child.ends_with(".lock") {
                collect(&entry.path(), &format!("{name}/{child}"), found)?;
            }
        }
    } else if meta.is_file() {
        found.push(Saved { name: name.into(), path: path.into(), size: meta.len() });
    } else {
        return Err(format!("{} is neither a file nor a folder, so it cannot be copied", path.display()));
    }
    Ok(())
}

fn size(files: &[Saved]) -> u64 {
    files.iter().map(|saved| saved.size).sum()
}

impl Data<'_> {
    fn stored(&self) -> Result<Vec<Saved>, String> {
        let mut found = Vec::new();
        for store in stores::ALL {
            for side in SIDE_FILES {
                let name = format!("{store}{side}");
                collect(&self.state.join(&name), &name, &mut found)?;
            }
        }
        Ok(found)
    }
    fn files(&self) -> Result<Vec<Saved>, String> {
        let mut found = self.stored()?;
        if !found.iter().any(|saved| saved.name == stores::TASKS) {
            return Err(format!("{} not found in {}", stores::TASKS, self.state.display()));
        }
        collect(&self.shared.join(ARTIFACTS), ARTIFACTS, &mut found)?;
        collect(self.agents, AGENTS, &mut found)?;
        Ok(found)
    }
    fn place(&self, name: &str) -> PathBuf {
        match name.split('/').next() {
            Some(AGENTS) => self.agents.into(),
            Some(ARTIFACTS) => self.shared.join(name),
            _ => self.state.join(name),
        }
    }
}

pub(crate) fn free_space(path: &Path) -> Result<u64, String> {
    let cpath = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| "state path contains a NUL byte".to_string())?;
    let mut stat = unsafe { std::mem::zeroed::<libc::statvfs>() };
    if unsafe { libc::statvfs(cpath.as_ptr(), &mut stat) } != 0 {
        return Err(format!("cannot determine the free disk space of {}", path.display()));
    }
    Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

fn check_space(files: u64, free: u64) -> Result<(), String> {
    let needed = files.saturating_add(files / 10).saturating_add(SPACE_TO_SPARE);
    if free < needed {
        return Err(format!("insufficient_space_for_snapshot: need {needed} free bytes, have {free}"));
    }
    Ok(())
}

pub(crate) fn check_room(data: &Data, also: &[&Path]) -> Result<(), String> {
    let mut copies = data.files()?;
    for path in also.iter().copied().chain([data.shared.join(ARTIFACTS).as_path()]) {
        collect(path, "", &mut copies)?;
    }
    check_space(size(&copies), free_space(data.state)?)
}

fn digest(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(failed("read", path))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        match file.read(&mut buffer).map_err(failed("read", path))? {
            0 => return Ok(format!("{:x}", hasher.finalize())),
            n => hasher.update(&buffer[..n]),
        }
    }
}

fn private_folder(path: &Path) -> Result<(), String> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(path).map_err(failed("create", path))
}

fn copy(from: &Path, to: &Path) -> Result<(), String> {
    private_folder(to.parent().ok_or("a copy needs a folder")?)?;
    let partial = to.with_extension("restore-tmp");
    let _ = fs::remove_file(&partial);
    fs::copy(from, &partial).map_err(failed("copy", from))?;
    hand_to_disk(&partial).map_err(failed("write", &partial))?;
    fs::rename(&partial, to).map_err(failed("write", to))
}

fn copy_all(copies: &[(PathBuf, PathBuf)], root: &Path) -> Result<(), String> {
    let mut folders = BTreeSet::from([root]);
    for (from, to) in copies {
        copy(from, to)?;
        folders.extend(to.parent());
        folders.extend(to.ancestors().skip(1).take_while(|folder| folder.starts_with(root)));
    }
    for folder in folders {
        hand_to_disk(folder).map_err(failed("write", folder))?;
    }
    sync_dir(root)
}

fn remove(path: &Path) -> Result<(), String> {
    let removed = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) => Err(e),
    };
    match removed {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(failed("remove", path)(e)),
        _ => Ok(()),
    }
}

pub(crate) fn is_complete(folder: &Path) -> bool {
    folder.join(MANIFEST).exists()
}

pub(crate) fn create(folder: &Path, data: &Data) -> Result<(), String> {
    remove(folder)?;
    let files = data.files()?;
    prepare_state(folder)?;
    let copies: Vec<_> = files.iter().map(|saved| (saved.path.clone(), folder.join(&saved.name))).collect();
    copy_all(&copies, folder)?;
    let mut entries = Vec::new();
    for saved in &files {
        entries.push(json!({"path": saved.name, "sha256": digest(&folder.join(&saved.name))?}));
    }
    let manifest = json!({"schema": SCHEMA, "entries": entries});
    crate::releases::consent::atomic_write(&folder.join(MANIFEST), manifest.to_string().as_bytes())
}

fn verify(folder: &Path) -> Result<Vec<String>, String> {
    let path = folder.join(MANIFEST);
    let bytes = release_status::read(&path, MANIFEST_LIMIT)?.ok_or_else(|| format!("{} is missing", path.display()))?;
    let manifest: Value = serde_json::from_slice(&bytes).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let entries = manifest["entries"].as_array().filter(|_| manifest["schema"] == SCHEMA).ok_or_else(|| format!("{} is not a snapshot", path.display()))?;
    let mut names = Vec::new();
    for entry in entries {
        let name = entry["path"].as_str().unwrap_or_default();
        if name.is_empty() || !Path::new(name).components().all(|part| matches!(part, Component::Normal(_))) {
            return Err(format!("{} names an unsafe path", path.display()));
        }
        if entry["sha256"] != digest(&folder.join(name))? {
            return Err(format!("{} changed since it was saved", folder.join(name).display()));
        }
        names.push(name.to_owned());
    }
    Ok(names)
}

pub(crate) fn restore(folder: &Path, data: &Data) -> Result<(), String> {
    restore_within(free_space(data.state)?, folder, data)
}

fn restore_within(free: u64, folder: &Path, data: &Data) -> Result<(), String> {
    let names = verify(folder)?;
    let copies: Vec<_> = names.iter().map(|name| (folder.join(name), data.place(name))).collect();
    let needed: u64 = copies.iter().filter_map(|(saved, _)| fs::metadata(saved).ok()).map(|meta| meta.size()).sum();
    let room = free.saturating_add(size(&data.stored().unwrap_or_default()));
    if room < needed {
        return Err(format!("insufficient_space_for_restore: need {needed} bytes, have {room}"));
    }
    for store in stores::ALL {
        for side in SIDE_FILES {
            remove(&data.state.join(format!("{store}{side}")))?;
        }
    }
    copy_all(&copies, data.state)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let root = crate::testing::temp_dir().join(format!("relay-snapshot-{}", uuid::Uuid::new_v4().simple()));
            private_folder(&root.join("shared/artifacts/plan")).unwrap();
            private_folder(&root.join("state")).unwrap();
            let fixture = Self(root);
            fixture.write_all("before");
            fixture
        }
        fn state(&self) -> PathBuf {
            self.0.join("state")
        }
        fn saved(&self) -> PathBuf {
            self.0.join("shared/update/one/snapshot")
        }
        fn with<T>(&self, work: impl FnOnce(&Path, &Data) -> T) -> T {
            work(&self.saved(), &Data { state: &self.state(), shared: &self.0.join("shared"), agents: &self.0.join("agents.json") })
        }
        fn places(&self) -> Vec<PathBuf> {
            let inside = |store: &&str| if store.contains('.') { self.state().join(store) } else { self.state().join(store).join("one/entry") };
            let others = ["agents.json", "shared/artifacts/plan/artifact.json"].map(|name| self.0.join(name));
            stores::ALL.iter().map(inside).chain(others).collect()
        }
        fn write_all(&self, text: &str) {
            for place in self.places() {
                private_folder(place.parent().unwrap()).unwrap();
                fs::write(&place, format!("{text} {}", place.display())).unwrap();
            }
        }
        fn read_all(&self) -> Vec<String> {
            self.places().iter().map(|place| fs::read_to_string(place).unwrap()).collect()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn every_store_comes_back_and_what_was_made_since_then_goes() {
        let f = Fixture::new();
        let before = f.read_all();
        let stays = [stores::INTAKE_QUEUE, "device-id", "worktrees"].map(|name| f.state().join(name));
        f.with(create).unwrap();
        f.write_all("after");
        let since = ["teams.sqlite3-wal", "teams.sqlite3-journal", "outputs/one/newer"].map(|name| f.state().join(name));
        for place in since.iter().chain(&stays) {
            fs::write(place, "after").unwrap();
        }
        f.with(restore).unwrap();
        assert_eq!(f.read_all(), before);
        assert_eq!(since.map(|place| place.exists()), [false; 3]);
        assert_eq!(stays.map(|place| fs::read_to_string(place).unwrap()), ["after"; 3]);
    }

    #[test]
    fn a_restore_that_was_cut_off_can_be_repeated() {
        let f = Fixture::new();
        let before = f.read_all();
        f.with(create).unwrap();
        fs::remove_file(f.state().join(stores::TEAMS)).unwrap();
        fs::remove_dir_all(f.state().join(stores::OUTPUTS)).unwrap();
        fs::write(f.0.join("agents.restore-tmp"), "half").unwrap();
        fs::set_permissions(f.0.join("agents.restore-tmp"), std::os::unix::fs::PermissionsExt::from_mode(0o400)).unwrap();
        f.with(restore).unwrap();
        assert_eq!(f.read_all(), before);
    }

    #[test]
    fn a_copy_that_changed_since_it_was_saved_is_refused_before_anything_is_replaced() {
        let f = Fixture::new();
        f.with(create).unwrap();
        f.write_all("after");
        let after = f.read_all();
        fs::write(f.saved().join(stores::TEAMS), "other").unwrap();
        let refused = f.with(restore).unwrap_err();
        assert!(refused.contains("teams.sqlite3 changed since it was saved"), "{refused}");
        assert_eq!(f.read_all(), after);
    }

    #[test]
    fn nothing_is_saved_without_the_task_database_or_through_a_link() {
        let f = Fixture::new();
        let link = f.state().join(stores::WORKFLOWS).join("link");
        std::os::unix::fs::symlink("/etc/hosts", &link).unwrap();
        assert!(f.with(create).unwrap_err().contains("neither a file nor a folder"));
        fs::remove_file(link).unwrap();
        fs::remove_file(f.state().join(stores::TASKS)).unwrap();
        assert!(f.with(|_, data| check_room(data, &[])).unwrap_err().contains("executions.sqlite3 not found"));
        assert!(!f.saved().exists());
    }

    #[test]
    fn a_restore_needs_no_room_for_the_stores_that_it_replaces() {
        let f = Fixture::new();
        let before = f.read_all();
        f.with(create).unwrap();
        let others: u64 = ["agents.json", "shared/artifacts/plan/artifact.json"].iter().map(|name| fs::metadata(f.0.join(name)).unwrap().len()).sum();
        let stored = f.with(|_, data| size(&data.stored().unwrap()));
        fs::write(f.state().join(stores::TEAMS), "").unwrap();
        let lost = stored - f.with(|_, data| size(&data.stored().unwrap()));
        assert!(f.with(|folder, data| restore_within(others + lost - 1, folder, data)).unwrap_err().contains("insufficient_space_for_restore"));
        f.with(|folder, data| restore_within(others + lost, folder, data)).unwrap();
        assert_eq!(f.read_all(), before);
    }

    #[test]
    fn a_disk_that_cannot_hold_the_copy_is_refused() {
        assert!(check_space(1_000_000_000, 1_100_000_000).unwrap_err().contains("insufficient_space_for_snapshot"));
        check_space(1_000_000_000, 1_200_000_000).unwrap();
    }

    #[test]
    fn a_database_that_a_killed_relay_left_open_is_saved_with_its_log() {
        for (log, script) in [
            ("-journal", "CREATE TABLE big(v); INSERT INTO big SELECT zeroblob(2000) FROM (WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<200) SELECT i FROM n); CREATE TABLE t(v); INSERT INTO t VALUES ('committed'); PRAGMA cache_size=1; BEGIN; UPDATE t SET v='unfinished'; UPDATE big SET v=randomblob(2000);"),
            ("-wal", "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE t(v); INSERT INTO t VALUES ('committed');"),
        ] {
            let f = Fixture::new();
            let tasks = f.state().join(stores::TASKS);
            fs::remove_file(&tasks).unwrap();
            let db = rusqlite::Connection::open(&tasks).unwrap();
            db.execute_batch(script).unwrap();
            assert!(f.state().join(format!("{}{log}", stores::TASKS)).exists());
            f.with(create).unwrap();
            drop(db);
            f.write_all("after");
            f.with(restore).unwrap();
            let value: String = rusqlite::Connection::open(&tasks).unwrap().query_row("SELECT v FROM t", [], |row| row.get(0)).unwrap();
            assert_eq!(value, "committed", "{log}");
        }
    }
}
