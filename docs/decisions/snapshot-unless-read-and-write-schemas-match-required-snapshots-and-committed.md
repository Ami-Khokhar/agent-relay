# Snapshot unless read and write schemas match; required snapshots and committed transfers fail closed

- Status: accepted
- Number until January 2027: D105

This supersedes the compatibility rule in "Incompatible upgrades snapshot
before activation and restore on rollback". A snapshot is skipped only when
the candidate's declared `dataSchema` equals the running build's
`CURRENT_DATA_SCHEMA` and its `readsDataSchemas` contains that schema; a
candidate that can read the old schema while writing a new one still needs
the backup because the prior release cannot read the migrated format.
Preflight records `snapshotRequired` in the transaction journal before
creating the snapshot and may not later downgrade it; rollback verifies the
manifest exists (refusing before executable or data changes when required
and missing) and verifies it before the swap. Committed durable transfers
recovered after a restart repeat the same cancellation, submitter/worker/team
authorization and compatibility checks as queued entries; rejected committed
transfers are recorded `failed` with their reason and retired from recovery
instead of being adopted. Consequence: a failed migration or restart cannot
silently skip a required backup or bypass revocation checks.
