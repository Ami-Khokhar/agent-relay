//! Combined 02A + 02B seam tests for the integration proof PR.
//! They exercise the real SQLite/git modules together with disposable state.

use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    process::Command,
};

fn temp_state(label: &str) -> std::path::PathBuf {
    let dir = crate::testing::temp_dir().join(format!("relay-{label}-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn registry() -> Vec<Value> {
    vec![json!({"id":"worker","type":"command","command":"/bin/true","communication":"poll"})]
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("/usr/bin/git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{} {:?}",
        String::from_utf8_lossy(&out.stderr),
        args
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[test]
fn output_reference_is_recorded_in_structured_checkpoint_without_raw_content() {
    let state = temp_state("seam-checkpoint");
    let registry = registry();
    let (status, created) = crate::teams::create::create(
        &json!({"objective":"combined","participants":[{"id":"worker","agentId":"worker"}]}),
        &registry,
        &state,
    );
    assert_eq!(status, 201, "{created}");
    let run = created["team"]["id"].as_str().unwrap().to_owned();

    // The 02A immutable output object becomes a 02B checkpoint resource reference.
    let store = crate::tasks::output_store::OutputStore::open_with(
        &state,
        crate::tasks::output_store::Mode::Persistent,
        1 << 20,
    )
    .unwrap();
    let meta = store
        .publish(
            "task-1",
            "attempt-1",
            "owner",
            b"private combined report body",
            false,
        )
        .unwrap();
    let reference = store
        .create_reference(&meta.object_id, "owner", "owner", "owner")
        .unwrap();

    let checkpoints = crate::teams::checkpoint::capture_event(
        &state,
        &run,
        "assignment-1",
        Some("attempt-1"),
        "completed",
        1_700_000_000.0,
        &json!({"outputObjectId": meta.object_id, "resourceRefs": [reference.ref_id]}),
    )
    .unwrap();
    assert_eq!(checkpoints["replaySafe"], false);
    let refs = checkpoints["evidence"]["resourceRefs"].as_array().unwrap();
    assert!(refs.iter().any(|value| value == &json!(meta.object_id)), "{refs:?}");
    assert!(!checkpoints.to_string().contains("private combined report body"));

    let db = rusqlite::Connection::open(state.join("teams.sqlite3")).unwrap();
    let stored: String = db
        .query_row(
            "SELECT evidence FROM structured_checkpoints WHERE run_id=? AND assignment_id='assignment-1'",
            [&run],
            |row| row.get(0),
        )
        .unwrap();
    assert!(stored.contains(&meta.object_id));
    assert!(!stored.contains("private combined report body"));
    drop(db);

    // The referenced bytes remain readable only through the scoped reference.
    let page = store
        .read_page(&reference.ref_id, &crate::tasks::output_store::Principal::owner(), 0, 1024)
        .unwrap();
    assert_eq!(page.bytes, b"private combined report body");
    fs::remove_dir_all(state).unwrap();
}

#[test]
fn worktree_snapshot_expiry_drives_one_deduped_lead_loss_reminder() {
    let root = temp_state("seam-snapshot-e9");
    let state = root.join("state");
    let source = root.join("source");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&source).unwrap();
    git(&source, &["init", "-q"]);
    git(&source, &["config", "user.email", "t@example.invalid"]);
    git(&source, &["config", "user.name", "T"]);
    fs::write(source.join("work.txt"), "base").unwrap();
    git(&source, &["add", "."]);
    git(&source, &["commit", "-qm", "base"]);
    let base = git(&source, &["rev-parse", "HEAD"]);

    let registry = registry();
    let (status, created) = crate::teams::create::create(
        &json!({"objective":"recoverable","participants":[{"id":"worker","agentId":"worker"}]}),
        &registry,
        &state,
    );
    assert_eq!(status, 201, "{created}");
    let run = created["team"]["id"].as_str().unwrap().to_owned();
    let agent = json!({"cwd": source.to_string_lossy()});
    let (worktree, branch) = crate::teams::worktree::provision(
        &state,
        &run,
        "worker",
        &agent,
        source.to_str().unwrap(),
        &base,
        1,
        false,
    )
    .unwrap();
    fs::write(worktree.join("work.txt"), "edited").unwrap();
    let db = rusqlite::Connection::open(state.join("teams.sqlite3")).unwrap();
    db.execute("INSERT INTO attempts(id,run_id,assignment_id,assignment_revision,request_id,prompt,purpose,status,created,updated,outcome) VALUES('attempt-1',?1,'assignment-1',1,'req','p','implementation','failed',0,0,'failed')", [&run]).unwrap();
    db.execute("INSERT INTO dispatch_provenance(run_id,assignment_id,assignment_revision,source_repo,branch,worktree,created) VALUES(?1,'assignment-1',1,?2,?3,?4,0)", rusqlite::params![run, source.to_string_lossy(), branch, worktree.to_string_lossy()]).unwrap();
    drop(db);

    let snapshot = crate::teams::snapshot::capture_for_event(
        &state,
        &run,
        Some(&worktree),
        Some("assignment-1"),
        Some("attempt-1"),
        "final",
        Some("abandoned"),
        1000.0,
        true,
    )
    .unwrap()
    .unwrap();
    let snapshot_id = snapshot["id"].as_str().unwrap().to_owned();
    let expires = 1000.0 + 7.0 * 86_400.0;
    assert_eq!(snapshot["expiresAt"].as_f64(), Some(expires), "{snapshot}");

    let now = expires - 86_400.0 + 1.0;
    let (status, body) = crate::teams::lead_loss::transition_at(
        &state,
        &run,
        "disconnect",
        &json!({}),
        "lead",
        true,
        now,
    );
    assert_eq!(status, 200, "{body}");
    crate::teams::lead_loss::reconcile_at(&state, now).unwrap();
    crate::teams::lead_loss::reconcile_at(&state, now + 1.0).unwrap();

    let db = rusqlite::Connection::open(state.join("teams.sqlite3")).unwrap();
    let notices: i64 = db
        .query_row(
            "SELECT count(*) FROM e9_owner_notices WHERE run_id=? AND kind='expiry_reminder'",
            [&run],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(notices, 1, "the 24h reminder is persisted once across restarts");
    let body: String = db
        .query_row(
            "SELECT body FROM e9_owner_notices WHERE run_id=? AND kind='expiry_reminder'",
            [&run],
            |row| row.get(0),
        )
        .unwrap();
    assert!(body.contains("expiresAt"), "{body}");
    let still_valid: String = db
        .query_row(
            "SELECT status FROM worktree_snapshots WHERE id=?",
            [&snapshot_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(still_valid, "valid");
    drop(db);
    fs::remove_dir_all(root).unwrap();
}
