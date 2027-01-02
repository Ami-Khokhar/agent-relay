# Durable intake queue

Status: D1–D4 on the `feat/721-intake-*` stack (queue, fingerprint,
uniqueness, drain).

## What it is

When an update drain/barrier holds admission closed (`update_gate`), a direct
`POST /v1/tasks` is no longer refused outright. After the usual
validation/policy checks, the listening service process atomically commits
one queue entry plus one dedupe row to a separate private SQLite database
and only then returns `202` with `"durableQueued": true`.

- File: `$STATE/intake-queue.sqlite3` (service state dir,
  `AGENT_RELAY_STATE_DIR` or `~/.local/state/agent-relay`), file
  `0600`, auxiliary lock `intake-queue.lock`, WAL, `synchronous=FULL`,
  `busy_timeout=5000`, `BEGIN IMMEDIATE` per enqueue.
- Schema: `agent-relay.intake-queue/v1` (`meta`, `entries`, `dedupe`,
  `transfers` tables; created by `rust/relay/src/tasks/intake_queue.rs`).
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
    not in the engine. With `waitMs` it waits for the end of the task like
    for any other: the entry is cancelled, refused by the drain, or it
    becomes a task that ends. An `ambiguous` entry ends only when somebody
    cancels it, so its `failure` is worth reading before another wait;
  - `GET /v1/tasks?status=queued` includes durable queued entries;
  - `DELETE /v1/tasks/:id` on a durable queued entry marks it `cancelled`
    durably (entry + dedupe) and returns the cancelled shape. A cancelled
    entry is never dispatched by the drain (D4). The same applies to an
    `ambiguous` entry and to a transfer the engine has not adopted yet.
    Cancelling the task that submitted an entry cancels the entry with it.
- A foreign/invalid update state (barrier without a transaction id) still
  fails closed with the previous refusal instead of queueing.

## Fingerprint (`agent-relay.task-fingerprint/v1`)

`fingerprint()` in `tasks/intake_queue.rs` hashes the SHA-256 of canonical compact
JSON (object keys recursively sorted, array order preserved, UTF-8) over
exactly these meaningful fields when present: `agentId`, `input`,
`sessionId`, `timeoutMs`, `notify`, `urgency`, `readOnly`, `parentTaskId`,
`rootTaskId`, `teamId`, `participantId`, `assignmentId`, `attemptId`,
`workflowId`, `stepId`, `cwd`, `workspace`, `depth`, `options`, `projectId`.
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
At startup every key a stopped relay left open takes its task's journal
status, so a retry of work that was cut short returns `interrupted`; use a
new `requestId` to run it again. A key whose task never reached the journal
did not start and is released, so its retry starts the work.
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
(`AGENT_RELAY_INTAKE_RETAIN_SECS` overrides for tests). Pruning a terminal
key also deletes its entry and transfer rows.

## Prompts on disk

A queued entry must survive a restart, so `entries.request_json` holds the
prompt while the entry can still be launched. It is replaced by its length
(`inputChars`) once the entry is dispatched, failed or cancelled. An
`ambiguous` entry keeps it until the owner cancels it. `dedupe` and
`transfers` rows, and ordinary submissions with a `requestId`, never store
it. The database uses `secure_delete`.

## Limits

- Default capacity 1000 queued entries (`AGENT_RELAY_MAX_INTAKE_QUEUE`).
- Request body limit is the existing service limit
  (`AGENT_RELAY_MAX_BODY_BYTES`, default 1 MiB).
- One queue per service state dir/installation.

## Drain / transfer (D4)

`Engine::drain_intake` runs only when the update gate is free. Triggers:
service startup (after the gate refresh + team recovery), `POST
/v1/admin/update/state` when the refreshed barrier is gone, and drain
`DELETE` clearing the hold. Each trigger spawns the drain in a thread and
rechecks the live gate; a process-wide drain lock makes concurrent
triggers harmless (at most one pass runs).

For each queued entry, in receipt order:

1. Rechecks: entry still `queued` (cancelled entries are never launched),
   authorization (owner installation match; worker parent still running
   and delegating to the target agent), compatibility (agent exists,
   input/timeout valid, read-only supported for the agent type, policy
   resolves). Failures mark the entry `failed` durably with a reason,
   surfaced via `GET /v1/tasks/:id` (`status`/`failure`); nothing is
   silently dropped.
2. Transfer commit: one SQLite transaction flips entry+dedupe to
   `transferred` and inserts the `transfers` row (`state='committed'`).
   It is refused if the entry was cancelled since the pass began. Only
   after that commit does the engine adopt the preassigned task id. Under
   the engine state lock, which cancellation also holds, it rechecks that
   the entry was not cancelled, records the task in the journal, inserts it
   in memory and dispatches it normally. If the journal write fails, nothing
   starts and the transfer stays `committed` for the next pass. A successful
   hand-off marks the transfer `dispatched`. A task that the removed doorway
   accepted then fails with `doorway_removed` instead of starting (D148).
3. Crash recovery (next drain pass): a `committed` transfer whose task
   already exists in the engine or journal is reconciled to `dispatched`
   without launching again; a committed transfer with no task record first
   repeats the queued-entry rechecks above (cancellation, submitter/worker/
   team authorization, compatibility). A rejected committed transfer is
   marked `failed` with its exact reason and retired from `committed` so it
   cannot be adopted later; a valid one is re-adopted at most once from the
   stored submission; one with no usable stored submission marks
   entry+transfer `ambiguous` (counted as `intakeAmbiguous` in `/v1/status`)
   for reconciliation and is never silently relaunched. Duplicate drain/replay
   therefore never spawns a second adapter for one logical task.

The queue DB is never written by two application versions at once: the
barrier keeps admission closed during an update, and the drain runs only
after the final version is serving. Entries are stored as
`{"data": <enriched task>, "request": <original submission>}` so adoption
restores both the visible shape and the exact dedupe-comparable request.
Exactly-once external side effects are not promised: they depend on the
agent adapter, as with normal tasks.

## Storage-full fault injection (test only)

`AGENT_RELAY_INTAKE_FAULT=storage_full` makes enqueue/reserve fail
inside the transaction with `SQLITE_FULL` after the inserts, so the
transaction rolls back: the caller gets 507 `intake_storage_full`, no
acknowledgement, and no partial entry/dedupe row. Clearing the fault
lets the same submission succeed under the normal retry contract.
Coverage: intake unit tests (no partial row), engine drain tests
(revoked worker parent, team submitter, unknown agent rejected at
drain; committed-but-unadoptable transfer marked ambiguous), and the
HTTP 507 test in `rust/relay/tests/service.py`.
