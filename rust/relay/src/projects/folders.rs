use crate::{projects, agents::sandbox};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime},
};

const TIME_LIMIT: Duration = Duration::from_secs(1);
const RETRY_AFTER: Duration = Duration::from_secs(3);
const STORE_UNAVAILABLE: &str = "the project store is busy or unreadable";

pub(crate) type Joined = Result<Option<String>, &'static str>;

pub(crate) enum Place {
    Project(Option<String>),
    NewRepository(PathBuf, Instant),
}

pub(crate) struct ProjectFolders {
    state: PathBuf,
    db: Mutex<Option<Connection>>,
    creating: Mutex<()>,
    repositories: Mutex<HashMap<PathBuf, Repository>>,
}

struct Repository {
    folder: Result<PathBuf, &'static str>,
    entry_modified: Option<SystemTime>,
    looked_up: Instant,
}

impl ProjectFolders {
    pub(crate) fn new(state: &Path) -> Self {
        Self {
            state: state.to_owned(),
            db: Mutex::new(None),
            creating: Mutex::new(()),
            repositories: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn place(&self, folder: &Path) -> Result<Place, &'static str> {
        let deadline = Instant::now() + TIME_LIMIT;
        let folder = folder.canonicalize().map_err(|_| "its folder cannot be opened")?;
        if let Some(project) = self.known(&folder)? {
            return Ok(Place::Project(Some(project)));
        }
        let Some(repository) = self.main_repository(&folder, deadline)? else {
            return Ok(Place::Project(None));
        };
        Ok(match self.known(&repository)? {
            Some(project) => Place::Project(Some(project)),
            None => Place::NewRepository(repository, deadline),
        })
    }

    pub(crate) fn of_folder(&self, folder: &Path) -> Joined {
        match self.place(folder)? {
            Place::Project(project) => Ok(project),
            Place::NewRepository(repository, deadline) => self.create(&repository, deadline),
        }
    }

    pub(crate) fn of_run(&self, run: &str, source_repo: Option<&Path>, cwd: Option<&Path>) -> Joined {
        let recorded = self.read(|db| run_project(db, run))?;
        if let Some((project, settled)) = &recorded {
            if *settled || source_repo.is_none() {
                return Ok(Some(project.clone()));
            }
        }
        let Some(folder) = source_repo.or(cwd) else {
            return Ok(None);
        };
        let Some(project) = self.of_folder(folder)? else {
            return Ok(recorded.map(|(project, _)| project));
        };
        let db = projects::open_for_write(&self.state, TIME_LIMIT).map_err(|_| STORE_UNAVAILABLE)?;
        db.execute(
            "INSERT INTO run_projects(run_id,project_id,from_source) VALUES(?1,?2,?3)
             ON CONFLICT(run_id) DO UPDATE SET project_id=excluded.project_id, from_source=excluded.from_source
             WHERE excluded.from_source>from_source",
            params![run, project, source_repo.is_some()],
        )
        .and_then(|_| run_project(&db, run))
        .map(|stored| stored.map(|(project, _)| project))
        .map_err(|_| STORE_UNAVAILABLE)
    }

    fn read<T: Default>(&self, query: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, &'static str> {
        let mut db = held(&self.db);
        if db.is_none() {
            let path = self.state.join(crate::stores::TEAMS);
            if !path.exists() {
                return Ok(T::default());
            }
            let opened = crate::teams::db::open_read(path).map_err(|_| STORE_UNAVAILABLE)?;
            opened.busy_timeout(TIME_LIMIT).map_err(|_| STORE_UNAVAILABLE)?;
            *db = Some(opened);
        }
        db.as_ref().map_or_else(|| Ok(T::default()), |db| query(db).map_err(|_| STORE_UNAVAILABLE))
    }

    fn known(&self, folder: &Path) -> Joined {
        self.read(|db| containing(db, folder))
    }

    fn main_repository(&self, folder: &Path, deadline: Instant) -> Result<Option<PathBuf>, &'static str> {
        let Some(entry) = sandbox::git_entry(folder) else {
            return Ok(None);
        };
        let entry_modified = entry.symlink_metadata().and_then(|entry| entry.modified()).ok();
        if let Some(seen) = held(&self.repositories)
            .get(&entry)
            .filter(|seen| seen.entry_modified == entry_modified)
            .filter(|seen| seen.folder.is_ok() || seen.looked_up.elapsed() < RETRY_AFTER)
        {
            return seen.folder.clone().map(Some);
        }
        let found = sandbox::git_path(folder, "--git-common-dir", deadline)
            .ok()
            .and_then(|git| git.canonicalize().ok())
            .map(|git| repository_folder(&git))
            .ok_or_else(|| if Instant::now() < deadline { "git failed" } else { "git took too long" });
        let seen = Repository { folder: found.clone(), entry_modified, looked_up: Instant::now() };
        held(&self.repositories).insert(entry, seen);
        found.map(Some)
    }

    pub(crate) fn create(&self, repository: &Path, deadline: Instant) -> Joined {
        let _turn = held(&self.creating);
        if let Some(project) = self.known(repository)? {
            return Ok(Some(project));
        }
        let name = repository
            .to_str()
            .and_then(|path| path.rsplit('/').next())
            .and_then(|name| projects::valid_name(name.strip_suffix(".git").unwrap_or(name)))
            .ok_or("its repository has no name that a project can take")?;
        let left = deadline.saturating_duration_since(Instant::now());
        let mut db = projects::open_for_write(&self.state, left).map_err(|_| STORE_UNAVAILABLE)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| STORE_UNAVAILABLE)?;
        if let Some(project) = containing(&tx, repository).map_err(|_| STORE_UNAVAILABLE)? {
            return Ok(Some(project));
        }
        let project = projects::new_id();
        projects::insert(&tx, &project, &name, None).map_err(|_| STORE_UNAVAILABLE)?;
        assign(&tx, repository, &project).map_err(|_| STORE_UNAVAILABLE)?;
        tx.commit().map_err(|_| STORE_UNAVAILABLE)?;
        Ok(Some(project))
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
        .prepare_cached("SELECT path,project_id FROM project_folders WHERE path IN (SELECT value FROM json_each(?1)) ORDER BY length(path) DESC")
        .and_then(|mut stmt| {
            let rows = stmt.query_map([paths], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))?;
            rows.collect::<Result<Vec<_>, _>>()
        });
    match found {
        Err(_) if !projects::table_exists(db, "project_folders") => Ok(None),
        found => Ok(found?.into_iter().find(|(known, _)| covers(Path::new(known), folder)).map(|(_, project)| project)),
    }
}

fn covers(known: &Path, folder: &Path) -> bool {
    match sandbox::git_entry(known) {
        Some(own) if own.starts_with(known) => sandbox::git_entry(folder) == Some(own),
        _ => true,
    }
}

fn repository_folder(git: &Path) -> PathBuf {
    match (git.file_name().and_then(|name| name.to_str()), git.parent()) {
        (Some(".git" | ".bare"), Some(folder)) => folder.to_owned(),
        _ => git.to_owned(),
    }
}

pub(crate) fn log_failure(task: &str, joined: &Joined) {
    if let Err(reason) = joined {
        log!("task {task} starts without a project: {reason}");
    }
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::process::Command;

    pub(crate) fn scratch(commands: &str) -> PathBuf {
        let root = crate::testing::temp_dir().join(format!("relay-folders-{}", uuid::Uuid::new_v4()));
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
        let db = crate::teams::db::open_read(state.join("teams.sqlite3")).unwrap();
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
            assert!(matches!(project, Ok(Some(_))), "{name}");
            for tree in trees {
                assert_eq!(folders.of_folder(&root.join(tree)), project, "{tree}");
            }
            let path = root.join(folder).to_str().unwrap().to_owned();
            assert!(recorded(&root.join("state")).contains(&(name.to_owned(), path)), "{name}");
        }
        assert_eq!(recorded(&root.join("state")).len(), 4);
        assert_eq!(folders.of_folder(&root), Ok(None));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_repository_inside_another_one_is_the_same_project_whichever_ran_first() {
        let root = scratch(
            "git init -q part && git -C part commit -qm c --allow-empty
             git init -q home && git -C home -c protocol.file.allow=always submodule add -q \"$PWD/part\" vendored
             git init -q home/shop && git -C home/shop commit -qm c --allow-empty && mkdir home/docs
             git -C home/shop worktree add -q ../shop-inside && git -C home/shop worktree add -q ../../shop-outside",
        );
        let mut trees = [
            ("home", "home"),
            ("shop", "home/shop"),
            ("shop", "home/shop-inside"),
            ("vendored", "home/vendored"),
            ("home", "home/docs"),
            ("shop", "shop-outside"),
        ];
        for state in ["outer-first", "inner-first"] {
            let folders = ProjectFolders::new(&root.join(state));
            let mut projects = HashMap::new();
            for (name, tree) in trees {
                let found = folders.of_folder(&root.join(tree)).unwrap().unwrap();
                assert_eq!(projects.entry(name).or_insert_with(|| found.clone()), &found, "{state}: {tree}");
            }
            let names: Vec<String> = recorded(&root.join(state)).into_iter().map(|(name, _)| name).collect();
            assert_eq!(names, ["home", "vendored", "shop"], "{state}");
            trees.reverse();
        }

        let folders = ProjectFolders::new(&root.join("by-hand"));
        assign(&projects::open_for_write(&root.join("by-hand"), TIME_LIMIT).unwrap(), &root, "launch").unwrap();
        for (_, tree) in trees {
            assert_eq!(folders.of_folder(&root.join(tree)), Ok(Some("launch".to_owned())), "{tree}");
        }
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
    fn a_late_first_task_takes_the_project_that_was_made_meanwhile_from_a_busy_store() {
        let root = scratch("git init -q shop");
        let (folders, shop) = (ProjectFolders::new(&root.join("state")), root.join("shop"));
        let made = folders.create(&shop, Instant::now() + TIME_LIMIT);
        assert!(matches!(made, Ok(Some(_))));
        let busy = projects::open_for_write(&root.join("state"), TIME_LIMIT).unwrap();
        busy.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert_eq!(folders.create(&shop, Instant::now()), made);
        drop(busy);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_team_task_without_a_folder_stays_in_the_project_of_its_team() {
        let root = scratch("git init -q shop");
        let folders = ProjectFolders::new(&root.join("state"));
        assert_eq!(folders.of_run("run", None, None), Ok(None));
        let made = folders.of_run("run", Some(&root.join("shop")), None);
        assert!(matches!(made, Ok(Some(_))));
        assert_eq!(folders.of_run("run", None, None), made);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn first_tasks_at_the_same_moment_make_one_project() {
        let root = scratch(
            "git init -q shop && git -C shop commit -qm c --allow-empty
             for n in 0 1 2 3 4 5 6 7; do git -C shop worktree add -q --detach ../tree$n; done",
        );
        let folders = ProjectFolders::new(&root.join("state"));
        let start = std::sync::Barrier::new(8);
        let mut found: Vec<Joined> = std::thread::scope(|scope| {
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
        assert!(matches!(found[0], Ok(Some(_))));
        assert_eq!(recorded(&root.join("state")).len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }
}
