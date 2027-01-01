use crate::{projects, sandbox};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime},
};

const TIME_LIMIT: Duration = Duration::from_secs(1);
const RETRY_AFTER: Duration = Duration::from_secs(60);

pub(crate) struct ProjectFolders {
    state: PathBuf,
    db: Mutex<Option<Connection>>,
    repositories: Mutex<HashMap<PathBuf, Repository>>,
}

struct Repository {
    folder: Option<PathBuf>,
    entry_modified: Option<SystemTime>,
    looked_up: Instant,
}

impl ProjectFolders {
    pub(crate) fn new(state: &Path) -> Self {
        Self {
            state: state.to_owned(),
            db: Mutex::new(None),
            repositories: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn of_folder(&self, folder: &Path) -> Option<String> {
        logged(folder, self.find(folder))
    }

    pub(crate) fn of_run(&self, run: &str, source_repo: Option<&Path>, cwd: Option<&Path>) -> Option<String> {
        let folder = source_repo.or(cwd)?;
        logged(folder, self.find_for_run(run, folder, source_repo.is_some()))
    }

    fn find(&self, folder: &Path) -> Result<Option<String>, String> {
        let deadline = Instant::now() + TIME_LIMIT;
        let folder = folder.canonicalize().map_err(|e| e.to_string())?;
        if let Some(project) = self.known(&folder)? {
            return Ok(Some(project));
        }
        let Some(repository) = self.main_repository(&folder, deadline)? else {
            return Ok(None);
        };
        if let Some(project) = self.known(&repository)? {
            return Ok(Some(project));
        }
        self.create(&repository, deadline).map(Some)
    }

    fn find_for_run(&self, run: &str, folder: &Path, from_source: bool) -> Result<Option<String>, String> {
        let recorded = self.read(|db| run_project(db, run))?;
        if let Some((project, settled)) = &recorded {
            if *settled || !from_source {
                return Ok(Some(project.clone()));
            }
        }
        let Some(project) = self.find(folder)? else {
            return Ok(recorded.map(|(project, _)| project));
        };
        let db = projects::open_for_write(&self.state, TIME_LIMIT).map_err(reason)?;
        db.execute(
            "INSERT INTO run_projects(run_id,project_id,from_source) VALUES(?1,?2,?3)
             ON CONFLICT(run_id) DO UPDATE SET project_id=excluded.project_id, from_source=excluded.from_source
             WHERE excluded.from_source>from_source",
            params![run, project, from_source],
        )
        .and_then(|_| run_project(&db, run))
        .map(|stored| stored.map(|(project, _)| project))
        .map_err(|e| e.to_string())
    }

    fn read<T: Default>(&self, query: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, String> {
        let mut db = held(&self.db);
        if db.is_none() {
            let path = self.state.join("teams.sqlite3");
            if !path.exists() {
                return Ok(T::default());
            }
            let opened = crate::team_db::open_read(path).map_err(|e| e.to_string())?;
            opened.busy_timeout(TIME_LIMIT).map_err(|e| e.to_string())?;
            *db = Some(opened);
        }
        db.as_ref().map_or_else(|| Ok(T::default()), |db| query(db).map_err(|e| e.to_string()))
    }

    fn known(&self, folder: &Path) -> Result<Option<String>, String> {
        self.read(|db| containing(db, folder))
    }

    fn main_repository(&self, folder: &Path, deadline: Instant) -> Result<Option<PathBuf>, String> {
        let Some(entry) = sandbox::git_entry(folder) else {
            return Ok(None);
        };
        let entry_modified = entry.symlink_metadata().and_then(|entry| entry.modified()).ok();
        if let Some(seen) = held(&self.repositories)
            .get(&entry)
            .filter(|seen| seen.entry_modified == entry_modified)
            .filter(|seen| seen.folder.is_some() || seen.looked_up.elapsed() < RETRY_AFTER)
        {
            return Ok(seen.folder.clone());
        }
        let found = sandbox::git_path(folder, "--git-common-dir", deadline)
            .and_then(|git| git.canonicalize().map_err(|e| e.to_string()))
            .map(|git| repository_folder(&git));
        let seen = Repository { folder: found.as_ref().ok().cloned(), entry_modified, looked_up: Instant::now() };
        held(&self.repositories).insert(entry, seen);
        found.map(Some)
    }

    fn create(&self, repository: &Path, deadline: Instant) -> Result<String, String> {
        let name = repository
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| projects::valid_name(name.strip_suffix(".git").unwrap_or(name)))
            .ok_or("the folder of the repository has no name that a project can take")?;
        let left = deadline.saturating_duration_since(Instant::now());
        let mut db = projects::open_for_write(&self.state, left).map_err(reason)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
        if let Some(project) = containing(&tx, repository).map_err(|e| e.to_string())? {
            return Ok(project);
        }
        let project = projects::new_id();
        projects::insert(&tx, &project, &name, None).map_err(reason)?;
        assign(&tx, repository, &project).map_err(reason)?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(project)
    }
}

pub(crate) fn assign(db: &Connection, folder: &Path, project: &str) -> Result<(), (u16, Value)> {
    let path = folder.to_str().ok_or((400, json!({"error":"invalid_folder"})))?;
    db.execute(
        "INSERT INTO project_folders(path,project_id,created) VALUES(?1,?2,?3)
         ON CONFLICT(path) DO UPDATE SET project_id=excluded.project_id",
        params![path, project, projects::now()?],
    )
    .map_err(|_| (500, json!({"error":"project_store_unavailable"})))?;
    Ok(())
}

pub(crate) fn run_projects(db: &Connection) -> rusqlite::Result<HashMap<String, String>> {
    if !projects::table_exists(db, "run_projects") {
        return Ok(HashMap::new());
    }
    let mut stmt = db.prepare("SELECT run_id,project_id FROM run_projects")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.collect()
}

pub(crate) fn run_project(db: &Connection, run: &str) -> rusqlite::Result<Option<(String, bool)>> {
    if !projects::table_exists(db, "run_projects") {
        return Ok(None);
    }
    db.query_row("SELECT project_id,from_source FROM run_projects WHERE run_id=?1", [run], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
}

fn containing(db: &Connection, folder: &Path) -> rusqlite::Result<Option<String>> {
    let paths = json!(folder.ancestors().filter_map(Path::to_str).collect::<Vec<_>>()).to_string();
    let found = db
        .prepare_cached("SELECT project_id FROM project_folders WHERE path IN (SELECT value FROM json_each(?1)) ORDER BY length(path) DESC LIMIT 1")
        .and_then(|mut stmt| stmt.query_row([paths], |r| r.get(0)).optional());
    match found {
        Err(_) if !projects::table_exists(db, "project_folders") => Ok(None),
        found => found,
    }
}

fn repository_folder(git: &Path) -> PathBuf {
    match (git.file_name().and_then(|name| name.to_str()), git.parent()) {
        (Some(".git" | ".bare"), Some(folder)) => folder.to_owned(),
        _ => git.to_owned(),
    }
}

fn logged(folder: &Path, found: Result<Option<String>, String>) -> Option<String> {
    found.unwrap_or_else(|reason| {
        eprintln!("relay: work in {} starts without a project: {reason}", folder.display());
        None
    })
}

fn reason((_, refusal): (u16, Value)) -> String {
    refusal["error"].as_str().unwrap_or("project_store_unavailable").to_owned()
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::process::Command;

    pub(crate) fn scratch(commands: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("relay-folders-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let root = std::fs::canonicalize(root).unwrap();
        let identity = [("GIT_AUTHOR_NAME", "t"), ("GIT_AUTHOR_EMAIL", "t@t"), ("GIT_COMMITTER_NAME", "t"), ("GIT_COMMITTER_EMAIL", "t@t")];
        let made = Command::new("/bin/sh")
            .args(["-ec", commands])
            .current_dir(&root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &root)
            .envs(identity)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        root
    }

    fn recorded(state: &Path) -> Vec<(String, String)> {
        let db = crate::team_db::open_read(state.join("teams.sqlite3")).unwrap();
        let mut stmt = db
            .prepare("SELECT p.name,f.path FROM projects p JOIN project_folders f ON f.project_id=p.id ORDER BY f.path")
            .unwrap();
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.collect::<Result<_, _>>().unwrap()
    }

    #[test]
    fn every_kind_of_repository_is_one_project_with_all_its_worktrees() {
        let root = scratch(
            "git init -q shop && git -C shop commit -qm c --allow-empty && mkdir shop/deep
             git -C shop worktree add -q ../shop-tree
             git clone -q --bare shop mirror.git && git -C mirror.git worktree add -q ../mirror-tree
             mkdir hidden && git clone -q --bare shop hidden/.bare && echo 'gitdir: ./.bare' > hidden/.git
             git -C hidden worktree add -q ../hidden-tree
             git init -q --separate-git-dir apart.git apart-tree
             ln -s shop-tree alias",
        );
        let folders = ProjectFolders::new(&root.join("state"));
        for (trees, name, folder) in [
            (["shop-tree", "shop/deep", "alias"], "shop", "shop"),
            (["mirror-tree", "mirror.git", "mirror.git/refs"], "mirror", "mirror.git"),
            (["hidden-tree", "hidden", "hidden/.bare"], "hidden", "hidden"),
            (["apart-tree", "apart.git", "apart-tree"], "apart", "apart.git"),
        ] {
            let project = folders.of_folder(&root.join(trees[0]));
            assert!(project.is_some(), "{name}");
            for tree in trees {
                assert_eq!(folders.of_folder(&root.join(tree)), project, "{tree}");
            }
            let path = root.join(folder).to_str().unwrap().to_owned();
            assert!(recorded(&root.join("state")).contains(&(name.to_owned(), path)), "{name}");
        }
        assert_eq!(recorded(&root.join("state")).len(), 4);
        assert_eq!(folders.of_folder(&root), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_worktree_path_that_another_repository_takes_over_changes_its_project() {
        let root = scratch(
            "for name in shop blog; do git init -q $name && git -C $name commit -qm c --allow-empty; done
             git -C shop worktree add -q ../tree",
        );
        let folders = ProjectFolders::new(&root.join("state"));
        let (shop, blog) = (folders.of_folder(&root.join("shop")), folders.of_folder(&root.join("blog")));
        assert_eq!(folders.of_folder(&root.join("tree")), shop);
        for args in [["-C", "shop", "worktree", "remove", "../tree"], ["-C", "blog", "worktree", "add", "../tree"]] {
            assert!(Command::new("/usr/bin/git").current_dir(&root).args(args).output().unwrap().status.success());
        }
        assert_eq!(folders.of_folder(&root.join("tree")), blog);
        assert_ne!(shop, blog);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn opening_the_store_keeps_the_lock_that_a_dispatch_holds_on_it() {
        let state = scratch("true");
        let dispatch = projects::open_for_write(&state, TIME_LIMIT).unwrap();
        dispatch.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert!(projects::open_for_write(&state, Duration::ZERO).is_err());
        let other_process = Command::new("python3")
            .args(["-c", "import sqlite3,sys; sqlite3.connect(sys.argv[1],timeout=0,isolation_level=None).execute('BEGIN IMMEDIATE')"])
            .arg(state.join("teams.sqlite3"))
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&other_process.stderr).contains("database is locked"), "{other_process:?}");
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn first_tasks_at_the_same_moment_make_one_project() {
        let root = scratch(
            "git init -q shop && git -C shop commit -qm c --allow-empty
             for n in 0 1 2 3 4 5 6 7; do git -C shop worktree add -q --detach ../tree$n; done",
        );
        let folders = ProjectFolders::new(&root.join("state"));
        let start = std::sync::Barrier::new(8);
        let mut found: Vec<Option<String>> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|n| {
                    let (folders, start, tree) = (&folders, &start, root.join(format!("tree{n}")));
                    scope.spawn(move || {
                        start.wait();
                        folders.of_folder(&tree)
                    })
                })
                .collect();
            threads.into_iter().map(|thread| thread.join().unwrap()).collect()
        });
        found.dedup();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].is_some());
        assert_eq!(recorded(&root.join("state")).len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }
}
