//! Application data schema of this build, reported on `/healthz`.
//!
//! `CURRENT_DATA_SCHEMA` is a compile-time constant. Two-build tests override
//! it with `AGENT_RELAY_DATA_SCHEMA` at compile time, for example
//! `AGENT_RELAY_DATA_SCHEMA=2 cargo build ...`. An invalid override falls
//! back to 1 rather than producing an unbuildable or zero schema.

pub(crate) const CURRENT_DATA_SCHEMA: u32 = parse_schema(option_env!("AGENT_RELAY_DATA_SCHEMA"));

const fn parse_schema(value: Option<&str>) -> u32 {
    let Some(value) = value else { return 1 };
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return 1;
    }
    let mut out: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b < b'0' || b > b'9' {
            return 1;
        }
        out = out * 10 + (b - b'0') as u32;
        if out == 0 {
            return 1;
        }
        i += 1;
    }
    if out == 0 {
        1
    } else {
        out
    }
}

/// True when a candidate whose signed metadata declares `reads_data_schemas`
/// can read data written under `current` without a snapshot restore. An
/// empty list never reads anything.
pub(crate) fn reads_schema(reads_data_schemas: &[u32], current: u32) -> bool {
    current >= 1 && reads_data_schemas.contains(&current)
}

/// A snapshot is required exactly when the candidate cannot read the current
/// schema. Backward-compatible candidates (current schema in the read list)
/// preserve data in place and need no snapshot.
pub(crate) fn requires_snapshot(reads_data_schemas: &[u32], current: u32) -> bool {
    !reads_schema(reads_data_schemas, current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_schema_is_at_least_one() {
        assert!(CURRENT_DATA_SCHEMA >= 1);
        assert_eq!(parse_schema(None), 1);
        assert_eq!(parse_schema(Some("2")), 2);
        assert_eq!(parse_schema(Some("12")), 12);
    }

    #[test]
    fn invalid_overrides_fall_back_to_one() {
        assert_eq!(parse_schema(Some("")), 1);
        assert_eq!(parse_schema(Some("0")), 1);
        assert_eq!(parse_schema(Some("x")), 1);
        assert_eq!(parse_schema(Some("2x")), 1);
        assert_eq!(parse_schema(Some("-1")), 1);
    }

    #[test]
    fn compatible_candidate_needs_no_snapshot() {
        assert!(reads_schema(&[1, 2], 1));
        assert!(!requires_snapshot(&[1, 2], 1));
        assert!(reads_schema(&[2], 2));
    }

    #[test]
    fn incompatible_candidate_requires_snapshot() {
        assert!(!reads_schema(&[2], 1));
        assert!(requires_snapshot(&[2], 1));
        assert!(requires_snapshot(&[], 1));
        assert!(!reads_schema(&[1], 0));
    }
}
