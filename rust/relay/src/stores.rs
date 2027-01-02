use std::path::PathBuf;

macro_rules! stores {
    ($($name:ident = $file:literal;)+) => {
        $(pub(crate) const $name: &str = $file;)+
        pub(crate) const ALL: &[&str] = &[$($name),+];
    };
}

stores! {
    TASKS = "executions.sqlite3";
    TEAMS = "teams.sqlite3";
    EVENTS = "events.sqlite3";
    OUTPUTS = "outputs";
    PEERS = "peers.sqlite3";
    PEER_DELIVERY = "peer-delivery.sqlite3";
    REMOTE_TASKS = "remote-tasks.sqlite3";
    NAMED_SESSIONS = "named-sessions.json";
    HARNESS_SESSIONS = "harness_sessions.json";
    RESUMED_SESSIONS = "session_resume.json";
    WORKFLOWS = "workflows-native";
    WORKTREE_SNAPSHOTS = "snapshots";
    DATA_SCHEMA = "app-schema.json";
}

pub(crate) const INTAKE_QUEUE: &str = "intake-queue.sqlite3";

pub(crate) fn folder() -> Result<PathBuf, String> {
    if let Some(named) = crate::client::env_first(&["AGENT_RELAY_STATE_DIR", "A2A_RELAY_STATE_DIR"]) {
        return Ok(named.into());
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).ok_or("HOME is required")?;
    if let Ok(kind) = crate::install::service_definition::host_kind() {
        if let Some(installed) = crate::install::service_definition::installed_relay(&home, kind)? {
            return Ok(installed.state);
        }
    }
    Ok(crate::install::service_definition::folders_in_use(&home).0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::releases::schema::DATA_SCHEMA as NUMBER;
    use rusqlite::Connection;
    use std::{
        collections::BTreeSet,
        fs,
        path::Path,
    };

    const RECORDED: &str = "tests/fixtures/data_shape.txt";
    const STAYS: [&str; 9] = [INTAKE_QUEUE, "artifacts.log", "device-id", "downloads", "release-notices.sqlite3", "snapshot-tmp", "team-history", "update", "worktrees"];

    fn here(path: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(path)
    }

    pub(crate) fn production_source() -> Vec<(String, String)> {
        let end_of_code = regex::Regex::new(r"#\[cfg\(test\)\]\s*(#\[[^\]]*\]\s*)*(pub(\(crate\))?\s+)?mod ").unwrap();
        let (mut folders, mut files) = (vec![here("src")], Vec::new());
        while let Some(folder) = folders.pop() {
            let (inside, found) = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path()).partition::<Vec<_>, _>(|path| path.is_dir());
            folders.extend(inside);
            files.extend(found.into_iter().filter(|path| path.extension().is_some_and(|kind| kind == "rs")));
        }
        files
            .into_iter()
            .map(|path| (path.strip_prefix(here("src")).unwrap().display().to_string(), fs::read_to_string(&path).unwrap()))
            .filter(|(name, _)| name != "stores.rs" && !name.ends_with("_tests.rs"))
            .map(|(name, text)| {
                let code = end_of_code.find(&text).map_or(text.len(), |tests| tests.start());
                (name, text[..code].to_owned())
            })
            .collect()
    }

    fn every_table() -> Vec<String> {
        let state = crate::testing::temp_dir().join(format!("relay-shape-{}", uuid::Uuid::new_v4().simple()));
        drop(crate::tasks::journal::Journal::open(&state).unwrap());
        drop(crate::messages::events::Store::open(&state).unwrap());
        drop(crate::devices::peers::Store::open(&state).unwrap());
        drop(crate::devices::delivery::Store::open(&state).unwrap());
        drop(crate::devices::remote_tasks::Store::open(&state).unwrap());
        drop(crate::tasks::output_store::OutputStore::open_with(&state, crate::tasks::output_store::Mode::Persistent, 1).unwrap());
        drop(crate::tasks::intake_queue::IntakeQueue::open(&state).unwrap());
        let teams = crate::projects::participants::open_write(&state).unwrap();
        for ddl in [crate::devices::shared_requests::DDL, crate::teams::attempt::NATIVE_OWNERS] {
            teams.execute_batch(ddl).unwrap();
        }
        crate::teams::recovery::ensure_schema_tx(&teams).unwrap();
        crate::teams::execution::ensure_schema(&teams).unwrap();
        crate::teams::checkpoint::ensure_table(&teams).unwrap();
        crate::teams::lead_loss::ensure(&teams).unwrap();
        crate::teams::snapshot::ensure_schema(&teams).unwrap();
        drop(teams);

        let mut tables = Vec::new();
        for store in ALL.iter().chain([&INTAKE_QUEUE]).map(|store| if *store == OUTPUTS { "outputs/outputs.sqlite3" } else { store }) {
            let Ok(db) = Connection::open_with_flags(state.join(store), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { continue };
            if !store.ends_with(".sqlite3") {
                continue;
            }
            let mut columns = db
                .prepare(
                    "SELECT t.name || ': ' || group_concat(c.name || ' ' || c.type || CASE WHEN c.pk THEN ' key' WHEN c.[notnull] AND c.dflt_value IS NULL THEN ' required' ELSE '' END, ', ')
                     FROM sqlite_master t, pragma_table_info(t.name) c WHERE t.type='table' AND t.name NOT LIKE 'sqlite_%' GROUP BY t.name ORDER BY t.name",
                )
                .unwrap();
            let rows = columns.query_map([], |row| row.get::<_, String>(0)).unwrap();
            tables.extend(rows.map(|row| format!("{store} {}", row.unwrap())));
        }
        fs::remove_dir_all(state).unwrap();
        tables
    }

    #[test]
    fn a_change_of_the_stored_tables_raises_the_data_schema_number() {
        let shape = format!("data schema {NUMBER}\n{}\n", every_table().join("\n"));
        let recorded = fs::read_to_string(here(RECORDED)).unwrap_or_default();
        if shape == recorded {
            return;
        }
        let lines = |text: &str| text.lines().map(str::to_owned).collect::<BTreeSet<_>>();
        let (new, old) = (lines(&shape), lines(&recorded));
        let changed: Vec<_> = old.difference(&new).map(|line| format!("- {line}")).chain(new.difference(&old).map(|line| format!("+ {line}"))).collect();
        let written = here("target/data_shape.txt");
        fs::create_dir_all(here("target")).unwrap();
        fs::write(&written, shape).unwrap();
        panic!(
            "the stored tables changed:\n{}\nA rollback puts an older version beside them. Raise DATA_SCHEMA in releases/schema.rs from {NUMBER} to {}, so that an update saves the data first. Keep the number only when the last release still works on the new tables, and say in the commit how you checked that. {INTAKE_QUEUE} stays in place at a rollback, so an older version must always be able to use it. Then run this again and copy {} to {RECORDED}.",
            changed.join("\n"), NUMBER + 1, written.display()
        );
    }

    #[test]
    fn every_table_that_the_source_creates_is_in_the_recorded_shape() {
        let recorded = fs::read_to_string(here(RECORDED)).unwrap();
        let created = regex::Regex::new(r"CREATE TABLE(?: IF NOT EXISTS)? (\w+)").unwrap();
        for (file, code) in production_source() {
            if file.starts_with("doorway") || file.ends_with("notices.rs") {
                continue;
            }
            for table in created.captures_iter(&code).filter(|table| !code.contains(&format!("ALTER TABLE {} RENAME", &table[1]))) {
                assert!(recorded.contains(&format!(" {}: ", &table[1])), "{file} creates {}: add what creates it to every_table in stores.rs", &table[1]);
            }
        }
    }

    #[test]
    fn a_file_in_the_state_folder_is_a_store_or_stays_at_a_rollback() {
        let named = regex::Regex::new(r#"\bstate(?:_c|_dir)?(?:\(\))?\s*\.join\("([^"]+)"\)|"([^"/{]+\.sqlite3)"#).unwrap();
        let elsewhere = ["lab.sqlite3", "doorway.sqlite3", "outputs.sqlite3"];
        for (file, code) in production_source() {
            for found in named.captures_iter(&code) {
                let name = found.get(1).or(found.get(2)).unwrap().as_str().split('/').next().unwrap();
                let temporary = name.starts_with('.') || name.ends_with(".lock");
                assert!(
                    temporary || STAYS.contains(&name) || elsewhere.contains(&name),
                    "{file} names {name} itself: list it in stores.rs, so that a snapshot holds it, or in STAYS when a rollback must leave it alone"
                );
            }
        }
    }
}
