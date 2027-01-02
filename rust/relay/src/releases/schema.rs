//! Application data schema of this build, reported on `/healthz`.
//!
//! `DATA_SCHEMA` is the number to raise. Two-build tests override it with
//! `AGENT_RELAY_DATA_SCHEMA` at compile time, for example
//! `AGENT_RELAY_DATA_SCHEMA=2 cargo build ...`. An invalid override falls
//! back to it rather than producing an unbuildable or zero schema.

use crate::stores;
use serde_json::{json, Value};
use std::{fs, path::Path};

pub(crate) const DATA_SCHEMA: u32 = 1;
pub(crate) const CURRENT_DATA_SCHEMA: u32 = parse_schema(option_env!("AGENT_RELAY_DATA_SCHEMA"));

const fn parse_schema(value: Option<&str>) -> u32 {
    let Some(value) = value else { return DATA_SCHEMA };
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return DATA_SCHEMA;
    }
    let mut out: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b < b'0' || b > b'9' {
            return DATA_SCHEMA;
        }
        out = out * 10 + (b - b'0') as u32;
        if out == 0 {
            return DATA_SCHEMA;
        }
        i += 1;
    }
    if out == 0 {
        DATA_SCHEMA
    } else {
        out
    }
}

pub(crate) struct LastStart {
    pub data_schema: u32,
    pub revision: Value,
}

pub(crate) fn check_reads(state: &Path, known: u32) -> Result<(), String> {
    let stored = last_start(state)?.data_schema;
    if stored > known {
        return Err(format!(
            "a newer version wrote the data in {}: it has shape {stored}, and this build reads shape {known}. Install the newer version again. If an earlier version is kept, `agent-relay rollback` goes back to it, with the data from before",
            state.display()
        ));
    }
    Ok(())
}

pub(crate) fn check_may_change(state: &Path) -> Result<(), String> {
    if last_start(state)?.data_schema >= CURRENT_DATA_SCHEMA {
        return Ok(());
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).ok_or("HOME is required")?;
    let Ok(Some(installed)) = crate::install::service_definition::installed_relay(&home, crate::install::service_definition::host_kind()?) else { return Ok(()) };
    let is_same = |one: &Path, other: &Path| fs::canonicalize(one).is_ok_and(|one| fs::canonicalize(other).is_ok_and(|other| one == other));
    let program = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
    if is_same(&installed.state, state) && !is_same(&installed.binary, &program) {
        return Err(format!(
            "the installed relay keeps its data in {}, and this newer build would change the shape of that data. `agent-relay install` saves a copy first. To try this build beside the installed one, name another folder with AGENT_RELAY_STATE_DIR",
            state.display()
        ));
    }
    Ok(())
}

pub(crate) fn record_start(state: &Path) -> Result<(), String> {
    let path = state.join(stores::DATA_SCHEMA);
    let partial = path.with_extension("partial");
    let record = json!({"schema": CURRENT_DATA_SCHEMA, "revision": crate::revision::report()});
    fs::write(&partial, format!("{record}\n"))
        .and_then(|()| fs::rename(&partial, &path))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

pub(crate) fn last_start(state: &Path) -> Result<LastStart, String> {
    let path = state.join(stores::DATA_SCHEMA);
    let record: Value = match fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({"schema": 1}),
        text => text
            .map_err(|e| e.to_string())
            .and_then(|text| serde_json::from_slice(&text).map_err(|e| e.to_string()))
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?,
    };
    let data_schema = record["schema"].as_u64().and_then(|n| u32::try_from(n).ok());
    Ok(LastStart {
        data_schema: data_schema.ok_or_else(|| format!("{} names no data schema", path.display()))?,
        revision: record["revision"].clone(),
    })
}

/// True when a candidate whose signed metadata declares `reads_data_schemas`
/// can read data written under `current`. An empty list never reads anything.
pub(crate) fn reads_schema(reads_data_schemas: &[u32], current: u32) -> bool {
    current >= 1 && reads_data_schemas.contains(&current)
}

/// A snapshot is required unless the candidate both reads and writes the
/// current data schema. Reading the old schema is not enough: a release that
/// migrates to a newer write schema leaves data the prior release cannot read,
/// so a rollback still needs the backup. Writing the same schema in place is
/// the only case that needs no snapshot.
pub(crate) fn requires_snapshot(
    candidate_data_schema: u32,
    reads_data_schemas: &[u32],
    current: u32,
) -> bool {
    !(candidate_data_schema == current && reads_schema(reads_data_schemas, current))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_schema_is_at_least_one() {
        assert!(CURRENT_DATA_SCHEMA >= 1);
        assert_eq!(parse_schema(None), DATA_SCHEMA);
        assert_eq!(parse_schema(Some("2")), 2);
        assert_eq!(parse_schema(Some("12")), 12);
    }

    #[test]
    fn invalid_overrides_fall_back_to_the_number_of_this_source() {
        for invalid in ["", "0", "x", "2x", "-1"] {
            assert_eq!(parse_schema(Some(invalid)), DATA_SCHEMA);
        }
    }

    #[test]
    fn same_schema_candidate_needs_no_snapshot() {
        assert!(reads_schema(&[1], 1));
        assert!(!requires_snapshot(1, &[1], 1));
        assert!(reads_schema(&[2], 2));
        assert!(!requires_snapshot(2, &[2], 2));
    }

    #[test]
    fn incompatible_candidate_requires_snapshot() {
        assert!(!reads_schema(&[2], 1));
        assert!(requires_snapshot(2, &[2], 1));
        assert!(requires_snapshot(2, &[], 1));
        assert!(!reads_schema(&[1], 0));
    }

    #[test]
    fn new_write_schema_requires_snapshot_even_when_candidate_reads_current() {
        // The candidate can read schema 1 but writes schema 2, which the
        // prior release cannot read after a failed activation.
        assert!(reads_schema(&[1, 2], 1));
        assert!(requires_snapshot(2, &[1, 2], 1));
        assert!(requires_snapshot(2, &[1, 2, 3], 1));
        assert!(requires_snapshot(1, &[2], 1));
    }
}
