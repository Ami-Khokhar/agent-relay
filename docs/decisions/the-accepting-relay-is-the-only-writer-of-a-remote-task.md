# The accepting Relay is the only writer of a remote task

- Status: accepted
- Number until January 2027: D114

A delegating peer stores a submission ID and a read-only projection. The Relay that accepts execution owns status, records that submission when the task is accepted, and is the only cancel target. Stored submissions are keyed by submitting peer and request ID, and the engine receives a peer-scoped request ID. Cancel requires `tasks.cancel` and is accepted only from the peer that submitted the task. Retrying a pending request ID resends to that owner; retrying an accepted ID returns the existing submission. A timeout leaves the projection pending or stale and never starts a second execution or transfers ownership. A received task event updates the projection only when its origin is the owning peer. An accepted completion stays completed if a cancel arrives later. There is no automatic failover.
