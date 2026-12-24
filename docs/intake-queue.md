# Durable intake queue

Status: D1 on `feat/721-intake-queue`. D2–D4 (fingerprint refinement,
normal-path dedupe, drain/transfer) build on this store.

## What it is

When an update drain/barrier holds admission closed (`update_gate`), a direct
`POST /v1/tasks` is no longer refused outright. After the usual
validation/policy checks, the listening service process atomically commits
one queue entry plus one dedupe row to a separate private SQLite database
and only then returns `202` with `"durableQueued": true`.

- File: `$STATE/intake-queue.sqlite3` (service state dir,
  `AGENT_RELAY_STATE_DIR` or `~/.local/state/agent-relay-native`), file
  `0600`, auxiliary lock `intake-queue.lock`, WAL, `synchronous=FULL`,
  `busy_timeout=5000`, `BEGIN IMMEDIATE` per enqueue.
- Schema: `agent-relay.intake-queue/v1` (`meta`, `entries`, `dedupe`,
  `transfers` tables; created by `rust/relay/src/intake_queue.rs`).
- The queue DB is outside restored application data: a rollback snapshot
  never restores it (lane C excludes `intake-queue.sqlite3*`), so queued
  work survives rollback.
- Only the listening service process accepts queued work. CLI and console
  never inject tasks into the queue. While the service is restarting and
  nothing is listening, callers retry the same `requestId` key; the first
  successful submission commits the durable record.

## Behaviour during a barrier

- `POST /v1/tasks` (direct submissions only; workflows/teams keep their
  existing `503` refusal):
  - validation/policy/capacity run first; a rejected request leaves no
    durable row;
  - barrier submissions commit `entries(status='queued')` +
    `dedupe(status='queued')` in one transaction, then return `202` with
    the visible task shape, `status="queued"`, `createdAt` = durable
    receipt time, and `"durableQueued": true`;
  - scoped replay (same submitter/workspace/`requestId`, same fingerprint)
    returns the existing record and creates no new work; a different
    fingerprint returns `409 {"error":"request_id_conflict"}`;
  - queue full (default 1000, `AGENT_RELAY_MAX_INTAKE_QUEUE`):
    `429 {"error":"intake_queue_full"}`;
  - storage failure (`SQLITE_FULL`/disk errors): never acknowledged, no
    partial row, `507 {"error":"intake_storage_full"}`.
- Reporting queued separately from running:
  - `GET /v1/status` adds `"durableQueued": N`;
  - durable task visible shape carries `"durableQueued": true` until
    transferred;
  - `GET /v1/tasks/:id` falls back to the intake entry when the task is
    not in the engine;
  - `GET /v1/tasks?status=queued` includes durable queued entries;
  - `DELETE /v1/tasks/:id` on a durable queued entry marks it `cancelled`
    durably (entry + dedupe) and returns the cancelled shape. A cancelled
    entry is never dispatched by the drain (D4).
- A foreign/invalid update state (barrier without a transaction id) still
  fails closed with the previous refusal instead of queueing.

## Fingerprint (`agent-relay.task-fingerprint/v1`)

`fingerprint()` in `intake_queue.rs` hashes the SHA-256 of canonical compact
JSON (object keys recursively sorted, array order preserved, UTF-8) over
exactly these meaningful fields when present: `agentId`, `input`,
`sessionId`, `timeoutMs`, `notify`, `urgency`, `readOnly`, `parentTaskId`,
`rootTaskId`, `teamId`, `participantId`, `assignmentId`, `attemptId`,
`workflowId`, `stepId`, `cwd`, `workspace`, `depth`, `options`.
`cwd`/`workspace` are normalized (canonical path when it exists, trailing
slashes stripped otherwise). Excluded by omission: `waitMs`, `requestId`,
submission timestamps, retry counters and headers. No semantic similarity:
any included-field change, including array reordering inside `options`,
changes the fingerprint and therefore conflicts under the same scoped key.
The scope key is `(submitter_id, workspace_id, client_task_id)`; different
submitters or workspaces may reuse the same local `requestId` independently.

## Normal-path dedupe (D3)

Every direct `POST /v1/tasks` with a `requestId` (owner and worker
submitters, plus team-dispatch submissions) reserves a durable dedupe row
in the same store before the journal write, in one `BEGIN IMMEDIATE`
transaction. Validation/policy run before reservation, so a rejected
request leaves no row. Same scoped key + fingerprint after a restart, or
crossing normal<->barrier modes, returns the existing task (200) without
re-executing; a different fingerprint returns `409 request_id_conflict`.
If the journal write then fails, the reservation is rolled back. Engine
completion/cancellation updates the dedupe status; terminal rows past
`retain_until` are pruned opportunistically on later reservations, while
`queued`/`transferred`/`ambiguous` rows are never pruned. Workflow-internal
step submissions keep their existing in-memory dedupe (they are not direct
intake and are refused during a barrier by the existing gate).

## Retry contract

Retries use the stable client task id (`requestId`). The first durable
commit stores the original receipt time once; retries never overwrite it.
Dedupe rows carry `retain_until = receipt_at + 7 days`
(`AGENT_RELAY_INTAKE_RETAIN_SECS` overrides for tests). Pruning of terminal
rows past `retain_until` arrives with D3/D4.

## Limits

- Default capacity 1000 queued entries (`AGENT_RELAY_MAX_INTAKE_QUEUE`).
- Request body limit is the existing service limit
  (`AGENT_RELAY_MAX_BODY_BYTES`, default 1 MiB).
- One queue per service state dir/installation.

## Not yet in this step

- D4: `drain_after_healthy` transfer into the engine after the barrier
  clears, with cancel/authorization/compatibility rechecks.
