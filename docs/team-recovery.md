# Team attempt identity, supersession and recovery contract (#878, E5)

Foundation for work order 02B (#879–#882). This documents the durable
attempt-identity contract in the native relay (`rust/relay/`). It does not
implement the owner recovery policy (#879/E8), periodic checkpoints
(#880/E6), worktree snapshots (#881/E7) or lead-disappearance notices
(#882/E9); those build on the contract below.

## Task identity is stable, attempt identity is not

The assignment id is the task id. Supersession, retry, handoff, resume and
lead replacement never create a new assignment, and never rename or copy
assignments, dependencies, lineage (`dispatch_provenance`) or deliveries
(task subscriptions). A successor attempt is a new row in `attempts` with
the same `run_id`, `assignment_id` and `assignment_revision` (resume flow
excepted: it already bumps the assignment revision before dispatch, as
before this change).

Every attempt row carries:

| Column | Meaning |
|---|---|
| `id` | Distinct attempt id (uuid). |
| `worker` | Participant id that owned the attempt at creation. Backfilled for old rows from `assignments.participant_id`; otherwise `NULL`. |
| `authorization_generation` | Starts at 1. Each successor is prior generation + 1. A plain new attempt after a terminal one takes max generation for the assignment + 1. |
| `outcome` | What is known about execution, separate from lifecycle `status` (below). |
| `replaces_attempt_id` | The prior attempt this attempt supersedes, or `NULL`. A unique partial index (`attempts_one_successor`) allows at most one successor per prior attempt. |
| `superseded_at` | Set when a successor is created. A non-`NULL` value means this attempt can no longer commit. |

Attempt history is preserved by keeping every attempt row. No history table
copies prompts or results: the existing `attempts.prompt` / `attempts.result`
columns stay the only copies, and `attempt` events carry ids, status and
generation only.

## Outcome is separate from status

`status` is the lifecycle state (`preparing`, `queued`, `running`,
`submission_unknown`, `completed`, `failed`, `cancelled`, `interrupted`,
`timed_out`). `outcome` is what the relay can actually claim:

| `outcome` | Derived from status | Meaning |
|---|---|---|
| `pending` | `preparing`, `queued`, `running` | No confirmed exit yet. |
| `succeeded` | `completed` | Confirmed success. |
| `confirmed_failure` | `failed` | Explicit adapter refusal or confirmed non-zero failure. |
| `uncertain` | `submission_unknown`, `interrupted`, `timed_out` | A lost connection, interruption or timeout with no confirmed exit. This is **not** a failure, and it does not prove execution stopped. |
| `cancelled` | `cancelled` | Cancellation recorded (confirmation strength depends on the adapter; see the cancellation decision in `docs/decisions.md`). |

Superseding a still-`pending` attempt moves its outcome to `uncertain`:
we stopped authorizing it without learning how it ended. Local revocation
of authorization never claims the remote process stopped.

## Only the current attempt can commit

`team_dispatch::persist_with_generation` is the atomic compare-and-set
commit path (used by `persist_with_timeout` with no generation, and by the
engine's team writer). Its single `UPDATE` in an `IMMEDIATE` transaction
lands only when all of these hold:

- `superseded_at IS NULL` and no successor row names this attempt in
  `replaces_attempt_id`,
- when a generation is supplied, `authorization_generation` equals it,
- the current `status` is a non-terminal team status (existing guard).

A late result from a superseded or stale-generation attempt changes zero
rows, emits no `attempt` event, and returns `Ok` so engine writer queues
drop it instead of retrying forever. `team_recovery::recover` applies the
same guard and outcome mapping when it settles orphaned attempts at
startup. Any future commit path for team attempt outcomes must go through
the same CAS (or replicate its guards in the same transaction); a bare
`UPDATE attempts SET status=...` is a contract violation.

## Creating a successor

`team_attempt::supersede(state, run, assignment, prior_attempt, request_id, registry)`
creates the single authorized successor for a prior attempt:

- Runs in one `IMMEDIATE` transaction, so racing recovery requests
  serialize. The second caller sees the existing successor and returns it
  (`is_new = false`) instead of creating a duplicate; the unique partial
  index is the backstop.
- Refuses a prior attempt that already succeeded
  (`attempt_already_succeeded`) and a closed run (`run_closed`).
- Marks the prior attempt `superseded_at = now` (outcome `pending` →
  `uncertain`) and inserts the successor with generation + 1,
  `replaces_attempt_id = prior`, status `preparing`, outcome `pending`,
  and a freshly built prompt for the assignment's current participant.
- Does not dispatch work, touch the worktree, or change assignment,
  dependencies, provenance or deliveries. Registering the successor in
  `native_attempt_owners` makes it eligible for the same startup recovery
  as any native attempt.

The resume path (`prepare_inner` with a `Resume`) links
`replaces_attempt_id` and generation the same way, and retrying a resume
whose successor exists returns that successor unchanged. Existing
idempotency is preserved: replaying a `request_id` for the same
assignment/revision returns the same attempt, and a different
assignment/revision still yields `request_id_conflict`.

## Restart and recovery behaviour

- `recover()` still only settles native-owned attempts in
  `preparing`/`queued`/`running`/`submission_unknown`, and skips
  superseded ones. Because settled attempts leave the active set, repeated
  calls emit no duplicate events. Settled outcomes follow the table above:
  a task the ledger reports `timed_out`, or one with no ledger row, becomes
  `uncertain`, never `confirmed_failure`.
- `auto_resume` still only resumes `interrupted` latest attempts, so an
  ambiguous `submission_unknown`/`uncertain` attempt is never dispatched
  again automatically. Downstream recovery policy (#879) decides, with
  owner authority, when an uncertain attempt may be superseded; call
  `supersede` to do it.
- Restart between supersession and dispatch: the successor row is durable
  before dispatch, so after reopen the successor remains the single
  authorized attempt, a delivered old result is rejected by the CAS, and
  history and subscriptions are intact. This is covered by
  `restart_after_supersede_still_rejects_old_result`.

## Migration

`team_db::open_write` runs an additive, idempotent migration
(`ensure_attempt_columns`): missing columns are added, `worker` is
backfilled from the assignment participant where possible,
`authorization_generation` defaults to 1, `outcome` is derived from
`status` per the table above, and the unique partial index is created.
Prompt, result and status of old rows are untouched. Fresh databases get
the same columns from `team_schema.sql`. Running the migration twice is a
no-op (covered by `write_open_migrates_legacy_attempts_idempotently`).

## Fixtures for downstream PRs

Tests set up disposable state the same way existing team tests do:
`team_schema.sql` into a temp `teams.sqlite3`, insert run/participant/
assignment/attempt rows, then drive module APIs (`team_attempt::prepare`,
`team_attempt::supersede`, `team_dispatch::persist`,
`team_dispatch::persist_with_generation`, `team_recovery::recover`).
See `supersede_state()` in `team_attempt.rs` tests for a ready-made
fixture (running prior attempt, one assignment, one delivery/subscription
row). No paid calls, network or live workers are needed.

Note on this Mac: run tests with `TMPDIR=/private/tmp`. `TMPDIR=/tmp`
fails on the base branch too, because `/tmp` is a symlink and the native
relay refuses symlinked database paths.

## Owner-controlled recovery (#879, E8)

`team_recovery` adds a lazy ledger table `team_recovery_offers` (created
idempotently by the recovery module, not in `team_schema.sql`) keyed by the
prior attempt id. Each row records `state`
(`needs_owner`, `successor_created`, `cancelled`, `declined`, `exhausted`,
`reconciled_completed`), `stop_status` (`unknown`, `confirmed_stopped`,
`isolated`), `side_effect_status` (`none`, `ambiguous`,
`reconciled_not_performed`, `reconciled_completed`) plus kind,
`retries_used`, the successor id, chosen participant/agent/provider/model,
session id and authorization generation. `recover()` records offers for
settled native attempts without dispatching; `submission_unknown` attempts
start `ambiguous`. A cancelled attempt's offer stays `cancelled` across
restarts.

Owner policy is the native-only `recovery` preference
(see `docs/delegation-preferences.md`): default `ask`. `auto_resume` under
`ask` records the offer and never dispatches. Under `same_agent_retry` it
may still resume only when the safety gates pass; `fallback` never resumes
the same participant automatically.

Owner-only endpoints: `GET /v1/teams/{run}/recovery` lists offers and the
effective policy; `POST /v1/teams/{run}/recovery` takes
`{assignmentId, attemptId?, action, ...}` with actions `retry_same`,
`fallback`, `handoff`, `confirm_stop`, `isolate`, `record_side_effect`,
`reconcile`, `cancel`, `decline`. A successor request may carry
`stopStatus` (`confirmed_stopped`/`isolated`) and `stopEvidence`.
`fallback` uses the next entry of the ordered `fallbackAgents` policy at
index `retriesUsed`; if that candidate is no longer an authorized
participant/agent the request fails `fallback_not_authorized` and nothing
is dispatched. `handoff` requires an explicit `participantId` or `agentId`
and works even when automatic fallback is disabled; optional `provider` /
`model` must match the target's declared identity. Optional `sessionId`
continuation is checked against session existence and binding/consent
(`session_unavailable` otherwise).

Safety gates before any writable successor: owner cancellation wins;
`ambiguous` side effects require `reconcile` with `sideEffectOutcome`
`completed` (no successor ever, so a possibly published action is never
duplicated) or `not_performed`; `retriesUsed >= maxRetries` exhausts;
stop must be `confirmed_stopped`/`isolated` unless the prior outcome is
`confirmed_failure`. A successor keeps the same assignment id and revision
(checkpoint/provenance untouched), generation + 1, `replaces_attempt_id`
set, and is a single row even under concurrent decisions (unique index +
IMMEDIATE transaction); late writes from the prior attempt are rejected by
the E5 commit CAS. Target revalidation covers participant/registry
presence, role support, editing communication, owner-token exposure,
workspace `allowedRoots`/`cwd`, and read-only profiles where applicable.

The legacy `POST /v1/teams/{run}/resume` route keeps its behavior when no
recovery offer exists, and is gated by `team_recovery::resume_gate` when
one does. Helpers for downstream work (#882): `eligibility`,
`resume_gate`, `record_offer`, `mark_side_effect`, `apply_stop_status`,
`decide_with_policy`, and the `recovery` preference accessors
`recovery_policy` / `default_recovery` / `recovery_loosens`.
