# Worktree snapshots (#881, E7)

Opt-in, non-destructive preservation of dedicated Relay worktrees in the
native relay (`rust/relay/src/team_snapshot.rs`). Builds on the attempt
identity contract in `docs/team-recovery.md` (#878). Owner recovery policy
(#879) and periodic checkpoints (#880) hook in through `capture_for_event`;
this module does not decide when recovery happens.

## Opt-in

Snapshots are **off by default**. Capture requires either the owner
preference `worktreeSnapshots: true` (native-only preference key, default
`false`, persisted like `notificationMode` in the sibling native file so
the shared Python prefs file stays valid) or an explicit `optIn` flag from
the owning run/checkpoint code. `capture_for_event` returns `Ok(None)`
when not opted in, so checkpoint/handoff hooks can call it unconditionally.

## Dedicated-worktree guard

Capture refuses anything that is not an explicitly provisioned Relay
worktree: absolute non-symlink path under
`<state>/worktrees/<runDigest>/<participantDigest>[-rN]`, git top-level
exactly that path, linked worktree (`.git` file), branch
`relay/team/...`. Shared, user-owned and source checkouts are refused
with `snapshot_not_dedicated_worktree` (403).

## Capture

- The real index is never written: the index is copied to a temporary
  `GIT_INDEX_FILE` under `<state>/snapshot-tmp/<id>/`. Tests hash the real
  index before/after and require byte-for-byte equality.
- The staged tree (`index_tree`) is recorded from the copied index before
  worktree edits are folded in (`git add -u` on the temp index), so
  recovery can reconstruct both the worktree tree and the staged index.
- Exclusions: secret paths (`.env*` except examples, `*.pem/*.key/*.p12/*.pfx`,
  `secrets/`, `.ssh/`, credentials files — same guard family as
  `team_checkpoint`), generated dirs (`target`, `node_modules`, `dist`,
  `build`, `.venv`, `__pycache__`, `.next`, `.turbo`, `vendor`), and all
  untracked files (tracked-only capture). Excluded tracked paths are reset
  to their HEAD version in the temp index only; if a path has no HEAD
  version its staged entry is dropped. Exclusion counts are recorded in
  snapshot metadata; file contents of excluded paths never enter a snapshot.
- Publication is atomic: a `pending` row plus temp index/metadata are
  staged, the metadata file is fsynced and renamed into
  `<state>/snapshots/<id>.json`, ref `refs/relay-snapshots/<id>` is set,
  and only then one SQLite transaction flips the row to `valid`. A crash
  (injected in tests via `failBeforePublish`) leaves no valid snapshot;
  pending rows and temp dirs are cleaned on next open/prune.

## Retention (`prune(state, now)`, explicit clock, no sleeps)

- Periodic/checkpoint: latest **5** valid snapshots per
  (run, assignment, attempt); older unprotected ones prune.
- Final: kept 24h after completion/cancellation, 72h after failure, 7 days
  after confirmed abandonment (`terminal_kind`/`terminal_at` → `expires_at`).
- Handoff snapshots are protected until a valid successor exists (an
  attempt row with `replaces_attempt_id` = this attempt, per #878, or the
  recorded `successor_attempt_id`).
- Pins (`pinned` column / `pin` protection) are never pruned while set.
- Unknown execution is never expired: attempts in
  preparing/queued/running/submission_unknown/interrupted/timed_out, or
  outcome `pending`/`uncertain`, block pruning until reconciled terminal.
- Protections overlap: a snapshot stays until every protection releases.
  Pruning flips status to `pruned` and deletes only the
  `refs/relay-snapshots/<id>` ref; the metadata row (history) survives and
  no user worktree is touched. No raw prompt/output is stored in snapshot
  metadata.

## Restore

`restore_into_isolated` only ever creates a new branch
(`relay/team/<runDigest>/restore-<short>`) and a new worktree under
`<state>/worktrees/<runDigest>/snapshot-<short>` at the snapshot commit,
then replays `index_tree` into that new worktree's own index. It never
resets, checks out over, or otherwise modifies the source worktree and
cannot affect subsequent edits there. There is no automatic restore.

## Schema and API

Lazy table `worktree_snapshots` (created idempotently by this module;
`team_schema.sql`/`team_db.rs` untouched): id, run/assignment/attempt/
successor ids, kind (`periodic|checkpoint|final|handoff`), status
(`pending|valid|pruned`), branch, head/snapshot commits, index tree,
worktree path, source repo, pinned, protections (JSON), terminal
kind/at, expires_at, exclusions (JSON), created/updated.

Owner-only routes (gated by `is_owner` in `service.rs` before
`teams::owner_route`):

- `GET /v1/teams/{id}/snapshots` — list valid snapshots for the run.
- `POST /v1/teams/{id}/snapshots` — capture (`worktree` optional if
  provenance records one for `assignmentId`; `kind`, `optIn`, `attemptId`,
  `successorAttemptId`, `terminalKind`, `terminalAt`, `pinned`,
  `protections`, `now`).
- `POST /v1/teams/{id}/snapshots/prune` — prune at `now` (all runs in state).
- `POST /v1/teams/{id}/snapshots/{snap}/pin|unpin`
- `POST /v1/teams/{id}/snapshots/{snap}/restore` — isolated restore only.

Reusable hook: `team_snapshot::capture_for_event(state, run_id, worktree,
assignment_id, attempt_id, kind, terminal_kind, now, explicit_opt_in)`.

## Limitations

Snapshot commits live in the source repo object store under
`refs/relay-snapshots/<id>`; pruning deletes the ref (objects become
garbage-collectable, not immediately erased). Exclusion is path-based
(same family as checkpoint inspection), not a content scan.
