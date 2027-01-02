# Incompatible upgrades snapshot before activation and restore on rollback

- Status: accepted
- Number until January 2027: D102

Context: a candidate build that cannot read the current data schema can
destroy application data while migrating, and the prior executable alone
cannot undo that. Decision: when `readsDataSchemas` lacks
`CURRENT_DATA_SCHEMA`, the updater copies every store in `stores.rs`, the
agent registry and the artifacts under the transaction directory with a digest
manifest, once the relay has stopped. It refuses first on insufficient disk
space. Rollback verifies that manifest and restores only that transaction's
copy alongside the prior executable. Consequence: updater-owned state (intake
queue, notices, consent, device, locks) is excluded so queued durable work
survives rollback, and only the owner's `agent-relay rollback` goes back after
a durable `activated`.
