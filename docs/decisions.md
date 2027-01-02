# Decisions

## Index

Stable IDs for agents. Status is `accepted` unless a later decision supersedes it.
Read the matching prose section below before changing the named paths.

| ID | Status | Decision | Paths |
|---|---|---|---|
| D001 | accepted | Owner history federates read views without replaying work | — |
| D002 | accepted | Automatic resume is opt-in and the state folder has one writer | — |
| D003 | accepted | A stopped team edit resumes from its branch tip on a new revision | — |
| D004 | accepted | Communication capability is declared, recorded, and refused rather than silently degraded | — |
| D005 | accepted | Ordered roles supersede the single-role worker contract | — |
| D006 | superseded | A worker's MCP channel is a per-task file, and a read-only team token reaches only the message surface | — |
| D007 | accepted | Team delivery is a watcher and a non-blocking read, not a resident adapter | — |
| D008 | accepted | Delegation preferences guide planning and leave approval with the owner | — |
| D009 | accepted | Named sessions persist grouping labels, not worker conversations (#468) | — |
| D010 | accepted | Feedback drafts have one length bound: the published field caps | — |
| D011 | accepted | `?tag=` is a repeatable all-match filter, and `model`/`tags` stay listing-only metadata | — |
| D012 | accepted | Worker launchability uses an unlocked admission check | — |
| D013 | superseded | The release-check timer can migrate independently of Relay services | — |
| D014 | accepted | A failed foreach step keeps its JSON array output | — |
| D015 | accepted | A resume continues the change feed instead of replaying it | — |
| D016 | superseded | prepare-activation proves the checkout against the stage receipt's source commit | — |
| D017 | accepted | Temperature configuration errors stay visible and tests isolate owner probes | — |
| D018 | accepted | The example network option declares only its enabling value | — |
| D019 | accepted | Quota labels require task-error diagnostics and contextual HTTP status codes | — |
| D020 | accepted | Workflow causes prioritize failed steps and diagnostic limit reports | — |
| D021 | accepted | Pressure admission aliases share validation and cause-neutral refusal advice | — |
| D022 | accepted | Release discovery is metadata-only | — |
| D023 | superseded | Scheduled checks only offer release metadata | — |
| D024 | superseded | The release notice cache serializes whole transactions behind a private sibling lock | — |
| D025 | superseded | Non-POSIX notice caches retain atomic writes without transaction serialization | — |
| D026 | accepted | Truncated release notes say so instead of ending mid-sentence | — |
| D027 | accepted | A foreach step matches fail patterns per item | — |
| D028 | superseded | Tests never read or consume the device notice cache | — |
| D029 | superseded | The release-check timer's units carry no relay environment | — |
| D030 | accepted | A state directory that cannot be made private refuses the update | — |
| D031 | accepted | Release identity is resolved from canonical tag refs and consent is a private device-local record | — |
| D032 | accepted | The update drain is a server-held shared lock with an opaque, transaction-bound capability | `rust/relay/src/releases/update_drain.rs` |
| D033 | accepted | The holder's acquire may be repeated, and only its creator releases the drain | `rust/relay/src/releases/update_drain.rs` |
| D034 | accepted | The activation transaction is a durable journal and a restart-surviving admission barrier | `rust/relay/src/releases/package_operations.rs` |
| D035 | accepted | Failed activation rolls back to the exact journaled revision, automatically, with the barrier until it is proven | `rust/relay/src/releases/package_operations.rs` |
| D036 | superseded | A worker carries a role, and the role carries its instructions | — |
| D037 | accepted | Terminal rollback recovery proves the live drain is gone | — |
| D038 | accepted | Workflow summary previews stay bounded and selectors are checked before waiting | — |
| D039 | superseded | Service inspection validates the executable the manager launches | — |
| D040 | accepted | No MCP call waits unless the caller asks for a wait | — |
| D041 | superseded | The update check runs when the session loads, and the last attempt is a record, not a log line | — |
| D042 | superseded | A running MCP server says when the install changed under it, and never restarts itself | — |
| D043 | superseded | Systemd environment inspection preserves logical directives | — |
| D044 | superseded | Fresh instructions keep their original bound and invalid commit metadata stays unknown | — |
| D045 | superseded | The local commit reader supports full SHA-256 IDs too | — |
| D046 | accepted | needsPolicy changes admission, not the run outcome | — |
| D047 | superseded | The installer writes one command into the per-user bin directory | — |
| D048 | accepted | The installed command reports the port it was installed with, and install never replaces a foreign file | — |
| D049 | accepted | Malformed task and workflow text is refused before a codec can turn it into a 500 | — |
| D050 | superseded | Every write to a live task dict holds LOCK | — |
| D051 | accepted | A resume takes the same stored-run slot as a submission | — |
| D052 | accepted | The trusted git allowlist names each platform's own installation | — |
| D053 | accepted | A timed-out task's error carries both captured streams | — |
| D054 | accepted | A timed-out wait is reported, never re-issued | — |
| D055 | superseded | An evicted workflow run keeps its requestId so a replay never repeats its work | — |
| D056 | accepted | The terminal journal write is ordered by what held admission closed | — |
| D057 | accepted | Team collaboration separates lead authority from peer discussion | — |
| D058 | accepted | Team coordination is durable; Git records selected project milestones | — |
| D059 | accepted | Session replacement is explicit and editing workers have separate worktrees | — |
| D060 | accepted | Addressed follow-ups use a durable sequence watermark and bounded defaults | — |
| D061 | accepted | A remote client presents a bearer key, and the relay stores only its hash | — |
| D062 | accepted | Continuity comes from resuming a harness session, not from a resident process | — |
| D063 | accepted | A key's grant bounds unattended work, and only a writable grant needs one human yes | — |
| D064 | accepted | A prefilled feedback link must fit the measured URL ceiling of the issue page | — |
| D065 | accepted | A Bearer value is refused by shape, not by length alone | — |
| D066 | accepted | The 2026-11-09 branch audit is resolved, with one branch retained | — |
| D067 | accepted | Skills over MCP starts as an opt-in local stdio pilot | — |
| D068 | accepted | A known doorway admission refusal is not an unknown dispatch | — |
| D069 | accepted | Exercise outbound doorway delivery before introducing a hosted boundary | — |
| D070 | accepted | Keep cloud job requests on a separate scoped MCP listener | — |
| D071 | superseded | Pin native workers for public requests | — |
| D072 | superseded | Run public ingress without the state owner's identity | — |
| D073 | superseded | Rotate connector identity and retain archived request IDs | — |
| D074 | superseded | Screen properties of open-ended tasks with TypeSafe Jev | — |
| D075 | superseded | Explicitly grant screened task text separately from fixed jobs | — |
| D076 | accepted | Give agents a short test loop before full verification | — |
| D077 | accepted | Local MCP clients can discover Relay skills by default | — |
| D078 | accepted | Bind ordinary worker MCP access to its live parent task | — |
| D079 | accepted | One status says what needs the owner, what is stuck, what runs, what is done and what was decided | `rust/relay/src/status.rs` |
| D080 | accepted | Rust native task wait limits | `rust/relay/` |
| D081 | accepted | Python workflow history in the native relay | `rust/relay/` |
| D082 | accepted | Native release discovery uses a fixed metadata endpoint | — |
| D083 | accepted | Resume interrupted native team edits at recorded checkpoints | `rust/relay/` |
| D084 | accepted | A team request resolves once through a validated reply link | — |
| D085 | accepted | Notify MCP clients through connection-local task resource subscriptions | — |
| D086 | accepted | Persist delegated task outcomes for the authenticated recipient | — |
| D087 | accepted | Outcome replay uses a recipient-bound cursor and per-event acknowledgement | — |
| D088 | accepted | A bound harness session is identified by a live probe, never by history alone | — |
| D089 | accepted | Let delegators filter task outcome alerts by notification mode | — |
| D090 | accepted | Cancel delegated branches through their lineage, without claiming remote stops | — |
| D091 | accepted | Batch routine alerts and deliver urgent alerts immediately | — |
| D092 | accepted | Outcome streaming replays the same pending rows over SSE, inclusively | — |
| D093 | accepted | Outcome delivery surfaces share notification filtering | — |
| D094 | accepted | A consented idle harness session resumes once per finished outcome, never by replay | — |
| D095 | accepted | Explicit opt-in steering applies one update to a busy session at most once | — |
| D096 | accepted | Session dispatch is delegator-bound, ledger-fail-closed and gated against races | — |
| D097 | accepted | Native manifest validation uses caller-supplied expectations | — |
| D098 | superseded | Native release staging consumes shared consent | — |
| D099 | superseded | Native drain rehearsal requires independent staged proof | — |
| D100 | superseded | Native source activation remains an internal primitive | — |
| D101 | accepted | Native service boundaries keep environment values private | — |
| D102 | accepted | Incompatible upgrades snapshot before activation and restore on rollback | — |
| D103 | accepted | Update seams join by manifest digest, unsigned offers store nothing | — |
| D104 | accepted | 2026-12-24 — Controlled release feed/clock are test-only (E2) | — |
| D105 | accepted | 2026-12-24 — Snapshot unless read and write schemas match; required snapshots and committed transfers fail closed | — |
| D106 | accepted | Session authority follows the whole delegation chain and reserves the session | — |
| D107 | accepted | One old release does not fail an update check, and a bad signature always does | — |
| D108 | accepted | Team messages and artifact reviews keep two stores behind one inbox | — |
| D109 | accepted | The Rust relay runs on macOS and Linux, and retiring Python ends native Windows support | — |
| D110 | accepted | An MCP session never mentions a release | `rust/relay/src/mcp/mod.rs` |
| D111 | accepted | Local event subscriptions reuse the journal and stay on one machine | — |
| D112 | accepted | Device trust uses owner-confirmed pairing and peer HMAC, not network location | — |
| D113 | accepted | Peer delivery stores outbound rows with local events and deduplicates before ack | — |
| D114 | accepted | The accepting Relay is the only writer of a remote task | — |
| D115 | accepted | Workspace reads stay on demand and fall back to the durable inbox | — |
| D116 | accepted | A native update always needs an approval of the exact release, and D144 adds the typed yes | `rust/relay/src/releases/activation.rs` |
| D117 | accepted | Continuation discovery offers fresh first and never exposes a harness reference | `rust/relay/src/sessions/continuation.rs` |
| D118 | accepted | Harness setup discovers locally and writes only on owner confirmation | `rust/relay/src/agents/harness_setup.rs` |
| D119 | accepted | One diagnostics view separates caller, daemon and worker with a stable recovery action | `rust/relay/src/diagnostics.rs` |
| D120 | accepted | Team task identity stays stable across attempts; only one generation may commit, and unknown outcomes stay uncertain | `docs/team-recovery.md` |
| D121 | accepted | ACP initialization uses a minimal stdio client over existing serde_json and trusts only advertised capabilities | `rust/relay/src/sessions/acp_client.rs`, `docs/acp/rust-sdk.md` |
| D135 | accepted | The time limit stops new work, never the owner's answer | `rust/relay/src/teams/wake.rs` |
| D138 | accepted | Rust updates only a native package | `rust/relay/src/releases/package_operations.rs` |
| D150 | accepted | Work joins its project by the folder it runs in, and the project grants nothing | `rust/relay/src/projects/folders.rs` |
| D148 | accepted | Relay has no public entrance | — |
| D154 | accepted | One function changes the state of a task | `rust/relay/src/tasks/engine/task_state.rs` |
| D144 | accepted | One command installs, updates and takes over the relay | `rust/relay/src/install/mod.rs`, `rust/relay/src/install/service_definition.rs` |
| D145 | accepted | Relay orders only a service that comes from the definition it read | `rust/relay/src/install/service_manager.rs` |
| D143 | accepted | A relay that is stopped ends the workers that it started | `rust/relay/src/tasks/engine.rs`, `rust/relay/src/service.rs` |
| D156 | accepted | One list holds every question to the owner, and the first answer counts | `rust/relay/src/decisions/mod.rs` |
| D158 | accepted | Relay is one program, written in Rust | `rust/`, `src/server.py`, `src/mcp_server.py` |
| D146 | accepted | Rollback swaps the running version with the one before | `rust/relay/src/install/mod.rs`, `rust/relay/src/releases/previous.rs` |
| D147 | accepted | One state folder, one list of stores and one relay | `rust/relay/src/stores.rs`, `rust/relay/src/autostart.rs` |
| D160 | accepted | A page session reads the status and the teams, answers questions, and does nothing else | `rust/relay/src/page.rs` |
## Team task identity is stable across attempts, and only the current generation commits

**Context:** Work order 02B (#855) needs recovery, checkpoints, snapshots and lead-replacement notices (#879–#882) built on one foundation. Before #878 the native relay had no durable way to say which attempt was authorized after a retry or handoff, outcome was conflated with lifecycle status, and a late result from an old attempt could overwrite a successor because commit paths were bare updates. A lost connection also looked indistinguishable from a confirmed failure.

**Decision:** The assignment id stays the task id across retry, handoff, resume and lead replacement; subscriptions, dependencies and lineage are never renamed or copied. Each attempt gets a distinct id, its worker, an `authorization_generation` (prior + 1 per successor), a `replaces_attempt_id` link protected by a unique partial index, and an `outcome` separate from `status`: `pending`, `succeeded`, `confirmed_failure` (explicit refusal or confirmed failure only), `uncertain` (`submission_unknown`, interrupted or timed out with no confirmed exit), and `cancelled`. Creating a successor (`team_recovery::create_successor`, and the resume path in `prepare_inner`) marks the prior attempt superseded in the same IMMEDIATE transaction, so exactly one attempt is authorized. Every commit of an attempt outcome goes through the atomic compare-and-set in `team_dispatch::persist_with_generation` (and the matching guard in `team_recovery::recover`), which rejects superseded or stale-generation attempts with zero rows changed and no event. Attempt history is never copied into new prompt/result records. Old rows migrate additively in `team_db::open_write`: worker from the assignment participant where possible, generation 1, outcome derived from status.

**Consequence:** Downstream 02B work supersedes uncertain attempts through `create_successor` instead of inventing new tasks or dispatching duplicates, and must route any new outcome commit through the same CAS. An uncertain outcome never proves a remote process stopped, and local authorization revocation is never reported as remote termination. The full state machine, schema and migration are in `docs/team-recovery.md`.

## A team request resolves once through a validated reply link

A thread alone cannot say which of several requests in it a reply answered, so native team messages gain two nullable event columns: `request_kind` (`question`, `blocker`, `review_request`, `request`, derived from `kind` when `requestKind` is omitted) and `reply_to`. A reply names the request event ID, must stay in that thread, must be addressed to the request author, and may come only from the addressed recipient or the lead; the first valid reply resolves that request and a second is refused with `409 request_resolved`, while cross-team targets, non-requests, mismatched threads/recipients, and unauthorized repliers are refused without inserting anything. `GET /v1/teams/{teamId}/requests` (and MCP `get_team_requests`, also available to read-only participants, whose scope this extends by that one read) returns only unresolved requests the caller may see, and automatic relay turns never carry a request kind. Consequence: the link is opt-in native behavior — opening an existing database on a native write backfills legacy participant `question`/`request` rows as requests, the Python server keeps no request state, so it refuses `requestKind`, `replyTo` and the requests endpoint with `400 native_relay_required` instead of dropping them, and a Python-opened request resolves only through a native `replyTo` reply.

## Owner history federates read views without replaying work

Owners need one read-only view across Relay executions and native team/artifact
conversation delivery. Expose paginated task and conversation history plus an
aggregated usage view through owner HTTP, MCP, and CLI interfaces. Task history
contains execution metadata only, without prompts, outputs, or errors;
conversation delivery reports the backing team's acknowledgement or artifact
claim/resolution state. These views never rerun tasks or mutate delivery.
Usage includes task counts, runtime, and input/output character totals; token
totals and missing-report counts depend on adapters reporting structured token
counts and therefore may be incomplete. Consequence: operators can inspect
retained work and delivery state in one place while the source services remain
authoritative and replay requires an explicit new action.

## Automatic resume is opt-in and the state folder has one writer

A run limit `auto_resume` (default false) lets the reconciler resume an interrupted editing attempt when its latest attempt is at the current revision and a checkpoint exists. A blocked resume is recorded once as `resume_blocked` with the code, so the loop does not retry every two seconds. The relay holds an exclusive `teams.lock` in its state folder and refuses a second relay with `state_dir_locked`; the OS releases the lock when the process exits. Consequence: automatic recovery is a visible run choice, a bad checkpoint leaves a visible reason instead of a retry loop, and two relays can no longer recover the same state.

## A stopped team edit resumes from its branch tip on a new revision

A team edit that stops is marked `interrupted`, but its branch tip is already durable. A new owner resume route reads that tip, refuses a tip equal to the recorded base, refuses a commit that changes a known secret path, and bumps the assignment revision. The new revision gets its own branch, worktree and provenance row, so an older worker never shares a tree with the new one and no process-liveness or locking check is needed. The prompt names the checkpoint and `STATE.md`, marks the note untrusted, and tells the worker to run the tests and not push the relay branch. Admission runs before the revision bump. A dispatch failure after it restores the old revision, removes the resumed event, and discards an attempt that never received a Relay task; an attempt with a task or an unknown submission outcome stays recorded for reconciliation. `git worktree prune --expire=now` runs only when the owned worktree is missing, so a deleted state folder cannot block recreation and a healthy checkout never deregisters an unrelated worktree. Consequence: a restart costs only the work since the last commit, the loss window is visible, and sibling sandbox isolation remains a follow-up rather than hidden behavior.

## Communication capability is declared, recorded, and refused rather than silently degraded

Each registry agent declares `communication` as `push`, `poll`, or `none`, defaulting to `poll` for spawned adapters and `none` for HTTP; `GET /v1/agents` and MCP `list_agents` report the effective value, and role instructions never appear in that listing. A `none` participant may not take `implementation` or `prototype` assignments: dispatch refuses with HTTP `409 communication_none` before an attempt or task exists. `research` and `review` may run on it only as a recorded downgrade, with the attempt carrying `communication: none` and `degraded: true`; an attempt whose registry role cannot be resolved carries `roleUnresolved: true`. The same effective values are persisted on attempts, and an idempotent replay of the same request ID returns the recorded attempt even if the agent's capability changed since the first dispatch. Consequence: the owner can see a mailbox participant before assigning it editing work, and an old attempt is never rewritten or replayed under a new capability. At launch, recheck that the queued attempt still has the same channel availability and reapply the owner-token guard to the current read-only configuration. Poll and push share the same runtime inbox, so changing between them keeps the admitted channel and recorded declaration; changing to or from none fails before a worker starts.

## Ordered roles supersede the single-role worker contract

This supersedes "A worker carries a role, and the role carries its instructions". An agent now declares `roles`, an ordered list of ids from the top-level registry map; the first is the default for a direct task, and the older `role` string remains a one-role alias (setting both is an error). `GET /v1/agents` reports the full `roles` list plus `role`/`roleDescription` for the first, never the instructions. A team participant's role resolves from the same map: an agent's declared list bounds the roles it may play, otherwise the registry role is the compatibility path, and a stored role the registry no longer defines resolves to no instructions with `roleUnresolved: true` on the attempt and roster. Consequence: the same harness can be registered once and routed across roles without a second instruction source, while an old team row still loads and reports the missing role instead of crashing.

## A worker's MCP channel is a per-task file, and a read-only team token reaches only the message surface

A worker harness should be able to use the relay's MCP tools with only the environment the relay injects. The relay therefore writes a private `0600` client config under its state directory for each spawned team task whose participant can communicate, keyed by task id, containing the participant token, relay URL, team id, and participant id, and injects its path as `AGENT_RELAY_MCP_CONFIG`. It never writes the owner token, never logs the file or its contents, removes it after the worker exits and on eviction, and writes neither a token nor a file for a `communication: none` participant. Claude Code loads the file with `--mcp-config`; Codex and pi expose no verified file flag, so their documented registration uses `codex mcp add` and `pi mcp add` with the same values.

A read-only team task must use that channel without weakening the file sandbox. The sandbox therefore keeps every file and git deny and the token-file read deny, and omits only the relay-port deny when the task carries a communicable participant token. If the relay's own environment still contains `AGENT_RELAY_TOKEN` or `A2A_RELAY_TOKEN`, the relay refuses that dispatch with `409 team_owner_token_exposed` instead of opening the port next to a readable owner credential; use the token file. The credential carries a read-only scope: it may reach `GET /v1/teams/{teamId}` (only the already-filtered participant view, which the dispatch prompt names when it clips recorded context), `POST /messages`, `GET /inbox`, and `POST /ack` only; assignments, phase, dispatch, close/reopen, questions, summary, artifacts, history, conclusions, and the legacy task and workflow APIs return `403`. A read-only participant could not otherwise recover the specification its own prompt told it to fetch. Consequence: a read-only review can ask and answer without gaining writable authority, a non-team read-only task still cannot reach the relay port, and a participant token remains narrower than the owner token.

## Team delivery is a watcher and a non-blocking read, not a resident adapter

A resident adapter — one process per participant that stays alive across tasks and holds a native harness session — would make real group chat possible, but task-as-process is load-bearing for cancellation, timeout, the pressure guard, and the concurrency cap. Removing it would make a stuck or oversized agent unkillable without a separate supervisor and would let an idle participant hold a slot that the concurrency bound says is free. The relay therefore keeps task-as-process and delivers team communication through a relay-side watcher plus a non-blocking inbox read; an idle wake starts a replacement with clipped history and unread items, and never claims native session resumption. No MCP tool blocks waiting for a message. Consequence: group chat that interrupts a running model, and a participant that stays resident without a task, are explicit non-goals; adding either requires a decision that replaces the task process model, not a hidden hook in delivery.

## Delegation preferences guide planning and leave approval with the owner

Multi-agent work needs a way to express an owner's desired delegation posture and resource
limits without turning every request into fan-out or giving workers policy authority. Store
preferences locally with global, workspace, session and task scopes, medium defaults, and
explicit conservative and aggressive profiles; expose reads and usage to MCP and HTTP callers.
Workers may submit proposals, but only the owner-facing interactive CLI can approve them.
Preferences have no billing data or dollar limits, and parent lineage remains cooperative, so
these settings are planning controls and resource caps rather than a security boundary.

## Named sessions persist grouping labels, not worker conversations (#468)

Callers need stable labels for work they group by `sessionId`, while relay workers still start as fresh invocations. Generate session IDs and persist their names in the relay's local state directory. Expose create/list/rename through the CLI, MCP and HTTP API, and annotate matching task records with their name. Activity times derive from create/rename timestamps and retained task records. Consequence: names survive a relay restart, but the label does not make in-memory task history durable or continue a native worker session. Callers must pass the generated session ID to each submission.

## Feedback drafts have one length bound: the published field caps

The draft carried two assembly bounds that contradicted each other: the prefilled-URL check fired
at about 1850 characters of body, so the advertised 1000-character narrative fields could not be
filled together, and the later 4096-character body check could never run. A fixed URL cap is
content-dependent, because percent-encoding expands each code point differently. Both assembly
bounds are gone and the field caps are the only limit: 1000 characters for the blocked action and
the workaround, 80 for the version. `urlencode` writes each UTF-8 byte as `%XX`, so one code point
costs at most 12 URL characters and the largest accepted draft encodes to under 26 kB, which
browsers and GitHub carry. The `feedback` module also loses its `main()`/argparse entry point:
README, DESIGN.md and the skill describe the MCP `prepare_feedback` tool as the interface, and
nothing else called the CLI. Consequence: no input that satisfies the published limits is refused
as too long, and a future field-limit change only moves the link within that derivation.

## `?tag=` is a repeatable all-match filter, and `model`/`tags` stay listing-only metadata

Callers need to pick a worker by data instead of matching `name` prose, so `GET /v1/agents`
reports `model` and `tags` when the registry declares them and keeps only the agents carrying
every `?tag=` the query names. All-match is the contract: with `tag=reviewer&tag=factory` an
agent tagged only `reviewer` is absent, while an unknown or blank tag is a tag no agent
carries, so the filter yields an empty list rather than a 400 — a stale label is a fact about
the registry, not a malformed request, and callers treat an empty list as "none available".
Neither field is read by any execution path; they are discovery metadata only, each validated
as a non-blank string and stored trimmed, so the listed value is the value that was validated.
Consequence: a change to any-match, to rejecting an unknown tag, or to letting an execution
path read `model` or `tags` contradicts a public contract and must supersede this decision
rather than edit it, and the trimming is pinned because a stored untrimmed value would list
something no validation accepted.

## Worker launchability uses an unlocked admission check

Discovery reports a live local check for the default invocation. A direct task
checks its effective cwd and command outside the shared lock and refuses a known
blocker before creation, after checking for a replay. Admission rechecks replay
and the registry identity under the lock; filesystem state can still change.
Dispatch repeats the check outside the lock before process startup. Internal
workflow attempts also reach dispatch so failed attempts retain configured retries.
HTTP and unsupported-platform workers remain unverified rather than probed.

## The release-check timer can migrate independently of Relay services

Owners must be able to replace a legacy automatic update job without rerunning
the full service installer or interrupting in-memory work. The explicit
`install-service.sh --update-timer-only` path validates the checker and timer
settings, touches only the existing update label or units, and reuses the
normal installer's metadata-only command and cadence. It never invokes the
updater or modifies the checkout, wrapper, or Relay and artifact service units.
Linux stops the legacy timer before checking whether its triggered service is
still active; an active service is not stopped and the timer stays paused until
the operator retries (or the user manager starts afresh). On macOS a visibly
active job is refused before detach; the two manager operations are not atomic.
A service-manager error after detachment does not report success and may leave
the timer inactive. Unit files are replaced atomically; Linux verifies canonical
fragments and no drop-ins before it stops or arms the timer. This extends,
rather than changes, the decision that the
checker does not manage the Relay service or apply an update.

## A failed foreach step keeps its JSON array output

`_reap` stored the first failing task's scalar output in a failed `foreach` step, while a successful one stored `json.dumps(outputs)`, so the documented array shape broke exactly on the run a caller was inspecting. A `foreach` step whose tasks ran now serializes every item's output in that attempt's order whatever the outcome — the failed item as its own output, empty when it produced none; a step that fails before its tasks run (unresolved template, rejected submission, evicted task) still has no output. Non-foreach steps keep their scalar output, and `taskIds` lists each attempt's tasks in foreach order, oldest first, so a position maps to an item only within one attempt. Consequence: the shape no longer depends on the outcome of the tasks that did run, and no field is added to the payload.

## A resume continues the change feed instead of replaying it

`_record_events` compares every step against the last status it published, defaulting to
`pending`, but `resume` rebuilt the run from the journal without that memory: each
journaled completion was published again as `pending → completed`, so a consumer following
`GET /v1/workflows/events` with a cursor reacted twice to the same step and the feed
claimed work that resume deliberately skipped. A resume now stamps a step restored from the
journal with its completion and leaves a step it will run at the `pending` baseline, so a
retried attempt always publishes its outcome — including failing before it ever reaches
`running`, when the registry no longer offers its agent. The run-level status is stamped
only when every step was restored, because then the resume has nothing to run and finishes
at the status its feed already reported; a run with work left must publish that work's
transitions. After a restart the feed is empty, so the journal's completion is the baseline.
Consequence: `after=<seq>` taken before a resume never replays a completion, and the seeding
covers only work the resume will not repeat, so it cannot suppress a real post-resume
transition. A terminal run evicted by the workflow store bound keeps its events but has no
run object to continue from, so its run-level restart publishes normally.

## prepare-activation proves the checkout against the stage receipt's source commit

`prepare-activation` compared the active checkout's HEAD with the approved
release's target commit and refused otherwise, so the real public flow could
never pass its own activation: `activate` requires the checkout at the
transaction's starting revision — the running relay's commit, which equals the
checkout the relay was started from — while the target commit exists only in
the private stage until the swap. The checkout proof now compares against the
stage receipt's bound `sourceCommit` (and its `sourceRoot`), which is exactly
what "changed since staging" means, while release drift stays covered by the
identity-digest comparison. Consequence: an update flows approve → stage →
prepare → activate with the checkout at the old revision throughout, and a
checkout mutated between staging and preparation is still refused before any
drain effect. The acquired drain's revision is then compared with that same
`sourceCommit`, so the claim above is enforced rather than assumed: when
`scripts/update.sh` has fast-forwarded the checkout while its restart is
deferred, the running relay is still at the old commit, and preparation now
refuses by name — releasing the hold it just acquired and journaling nothing —
instead of closing admission for a transaction `activate` can only refuse. The
integrated acceptance suite
(`test/test_safe_update_acceptance.py`) fails without this fix.

## Temperature configuration errors stay visible and tests isolate owner probes

A configured but unusable temperature reader reports a setting-specific temperatureReason;
it is never run via PATH or described as an absent sensor. The optional Celsius warning
threshold is validated as finite before the relay starts and by the shared snapshot reader,
so a typo cannot silently disable its warning. Installed services need these settings in
their own unit/plist environment. Test relay fixtures strip inherited reader/threshold
settings before applying explicit test overrides; pressure tests also isolate in-process
settings, so the suite cannot accidentally run an owner's real temperature probe.

## The example network option declares only its enabling value

The Codex example's default args keep its socket restriction; selecting `network: on` adds
the owner's explicit network grant. The example therefore declares only `on`: callers
omit the option for the default rather than selecting an unused empty-args `off` value.
The README and adapter recipe show that same declaration. This changes the example only;
owner registries may still declare other values, including values that map to no args.

## Quota labels require task-error diagnostics and contextual HTTP status codes

This supersedes the output-tail classification fallback in the workflow-cause decision below.
Failed tasks already carry a task error, including a relay-generated message when command
stderr is empty. Classification therefore uses that error only; stdout-only limit text
stays visible in the cause and output without setting the quota label. Numeric 429 reports
need HTTP, status, error or code context, so source line numbers cannot relabel failures.
The existing explicit limit phrases and failed-step ordering remain unchanged.

## Workflow causes prioritize failed steps and diagnostic limit reports

Forward dependencies can put a skipped dependent before the step that actually failed.
The run therefore names the first failed step in document order, falling back to a skipped
step only when no step failed. Quota classification uses explicit limit-report phrasing in
the task error before its displayed tail is shortened, so a traceback cannot hide the report.
Only an empty error permits classification from the output tail; ordinary quota prose does
not label an unrelated failure. Displayed causes remain bounded, and errorDetail retains
the full task error rather than promising stderr for every adapter and failure mode.

## Pressure admission aliases share validation and cause-neutral refusal advice

The admission threshold accepts the first nonempty `AGENT_RELAY_ADMIT_BELOW` or
`A2A_RELAY_ADMIT_BELOW`, matching adjacent pressure settings. Startup validates the selected
value and names that variable on error; each pressure snapshot still reads the setting.
A refusal with readings asks the owner to address those readings and retry, since swap and
temperature warnings are not necessarily fixed by freeing memory. A calm host refused by
an `ok` threshold instead names the setting. Verdict thresholds and active-run stops are
unchanged.

## Release discovery is metadata-only

The project has no published releases or tags yet, and its existing updater pulls and restarts source checkouts. Release discovery therefore uses the canonical GitHub HTTPS API with a bounded response and never installs or executes fetched content. Stable releases are the default, prereleases require an explicit option, and no release is a normal result. Later installation work must establish immutable content verification and a separate user consent step.

## Scheduled checks only offer release metadata

The timer may fetch bounded canonical release metadata, but it must not update installed code or restart the relay. It writes a private, validated offer without marking it offered; MCP initialization reads only that local cache and offers a version notice to the client once per version, while release notes remain available only from an explicit `check_updates` call. This records delivery to the client, not proof that a human read it. The updater script stays a separate manual source-checkout operation until an activation and consent design is ready. Owners must rerun the installer to replace timer definitions installed by an older version.

## The release notice cache serializes whole transactions behind a private sibling lock

The device-local notice cache has two writers — the scheduled timer's refresh and MCP initialization's `cached_notice` — and each one is a read/decision/write sequence: read the cache, decide whether this version was already delivered, write the outcome. Unserialized, two concurrent clients can both decide a version is undelivered and both deliver it, and a timer refresh replacing the file between a client's read and write can erase delivery history and redeliver the same version. The cache file itself cannot carry the lock, because every write atomically replaces it and a lock on the old inode would not follow the replacement. Every transaction therefore runs under an exclusive `flock` on a stable sibling file (`release-notices.lock`): a symlinked lock name is refused at `open` by `O_NOFOLLOW` before any descriptor exists, and the descriptor is then validated as a regular file owned by this user, with mode 0600 set by `fchmod` — the ownership and regular-file checks apply to the opened descriptor rather than its path, so a name swapped after `open` cannot slip an unvalidated file past them; nested entry — the write inside `cached_notice`'s own transaction — reuses the held lock instead of re-acquiring, so a transaction cannot deadlock itself. Lock acquisition is bounded by a timeout, and a failure raises an actionable error: a caller never claims a notice was delivered when the transaction could not run. `_write_cache` without an explicit `notified_version` preserves the previous `notifiedVersion`, and both `cached_notice` and `_notify_once` deduplicate on that one field, so a refresh updates the offer without redelivering a version already shown. A separate consequence of round-tripping offers through the cache: the read cap must cover the worst-case JSON escaping of a maximum-size offer (2000 astral characters serialize as up to 12 characters each, with version strings bounded to 256 characters in both discovery and cache validation), so the cap is 32 KiB rather than 16 KiB, still a bound. On non-POSIX platforms there is no `flock`: the policy is explicit — transactions are not cross-process serialized there, writes stay atomic-by-replacement, and the project's supported notice-cache platforms are POSIX.

## Non-POSIX notice caches retain atomic writes without transaction serialization

This supersedes the POSIX-only support claim in the sibling-lock decision above. The cache
continues to work on non-POSIX systems using user-cache defaults and atomic replacement,
but only POSIX transactions use the cross-process lock, so concurrent non-POSIX clients
can deliver duplicate notices. README and DESIGN describe that limitation rather than
promising cross-process deduplication everywhere. The 256-character version bound applies
to discovered tags, cached offers and the stable tags resolved by release_identity before
any HTTP request. For cached offers, the version bound together with bounded notes keeps
legitimate offers within the 32 KiB read cap.

## Truncated release notes say so instead of ending mid-sentence

A release body longer than the 2000-character notes bound is stored as an excerpt, but nothing distinguished that excerpt from a complete body: the CLI printed it as "Release notes" and `check_updates` returned it as `releaseNotes`. `discover()` now records `notesTruncated` in the offer (true when the cleaned body exceeded the bound), the private cache validates and keeps that flag (an absent flag reads as false, so offers written before it remain valid), the CLI prints the bound and the canonical release URL when it is set, and `check_updates` returns `releaseNotesTruncated` beside the notes. Consequence: every reader can tell an excerpt from the whole body and send the person to the release URL for the rest; the notes stay bounded untrusted data.

## A foreach step matches fail patterns per item

`failIfOutputMatches` used to be tested against the step's aggregated output, which for a `foreach` step is a JSON array of the item outputs. An anchored pattern then either could not see what an agent reported (`^BLOCKED` never matches a report quoted inside the array) or fired on the serialization itself (`^\[` failed every healthy fan-out). The pattern is now tested against each completed task's own raw output, before the step may complete: one matching item fails the whole step with `output_matched_fail_pattern` and its dependents are skipped, and the step still keeps the JSON array as its output for a caller to inspect. Consequence: matching is per item, so an aggregate-shaped pattern (`^\[`) no longer has a meaning on a `foreach` step, while the other terminal causes keep their precedence — a task that failed, timed out or was cancelled still decides the step before the pattern is read, and `retries`, `repeat` and journals written before the field existed behave exactly as before.

## Tests never read or consume the device notice cache

MCP initialization reads the device-local notice cache and marks a delivered version, so any test that starts an MCP server process — or calls an in-process initialize handler — against the real environment would consume and rewrite the developer's own notice state, and its assertions would depend on whatever cache and installed version the machine happens to have. Every test MCP process therefore gets a private `XDG_CACHE_HOME`: `McpClient` defaults to a temporary cache it removes in `close()` (a caller-supplied cache is honored and left to the caller), in-process initialize handlers run under a fixture that points `XDG_CACHE_HOME` at a temporary directory, and any other direct `mcp_server.py` spawn must do the same. Tests that seed a notice cache derive the offered version relative to the installed baseline, and scheduled-refresh coverage passes an explicit installed baseline to `cache_latest_offer`, so a version bump in `pyproject.toml` cannot silently invalidate them. Consequence: a new test that spawns the MCP server without a private cache is a regression, and release-offer fixtures must outrank the declared version rather than assume one.

## The release-check timer's units carry no relay environment

`A2A_RELAY_PORT` and `AGENT_RELAY_DIR` used to be set in the update timer's launchd and systemd units alongside the checker's own `ExecStart`. The check is metadata-only: `release_discovery.py --cache-offer` locates the checkout from itself, reads its state from the private device cache, and never talks to the relay, so those variables described a coupling that did not exist; a future reader could also mistake the timer for one that manages the service. The checker units now set only `PATH`, while the relay service's units keep the port and the working directory as before, and the installer's messages and README quickstart describe the timer as a release check. Consequence: the timer keeps its historical unit names (`agent-relay-update.*`, `com.agent-relay.update`) and flags, the relay's configuration is untouched, and tests parse the generated plist with `plistlib` and the systemd sections rather than matching strings, so the environment split is asserted structurally on both service managers.

## A state directory that cannot be made private refuses the update

`private_state_dir` created the directory with `mkdir(mode=0o700)`, but that mode does not tighten a directory that already exists: an `XDG_STATE_HOME` or state directory prepared 0755/0777 stayed shared, and the consent record, stage receipts and transaction journal would be written into it. On POSIX the directory is now `chmod 0700` and re-checked, and any group/other bit that remains refuses with a named error; a symlinked, non-directory, unowned or non-canonical directory is refused as before. Non-POSIX hosts cannot express these modes, so they skip the chmod and the group/other check; the canonical-path refusal still applies, and ownership is checked wherever the host exposes a POSIX owner id. Consequence: a shared state directory is either tightened or refused before any consent, stage, prepare or drain, and the relay's startup barrier turns the refusal into `503 update_barrier_active` for every new admission rather than serving next to a world-readable update state.

## Release identity is resolved from canonical tag refs and consent is a private device-local record

The stable-update work needs more than discovery's "a newer version exists": the exact release an operator considers installing must be bound to an immutable commit before any content is trusted. `release_identity.resolve_release` therefore ignores `target_commitish` — which moves and is never proof — and resolves the tag through the bounded canonical `git/ref/tags` API, peeling an annotated tag once through `git/tags`, to a 40-hex commit. Only `Ami-Khokhar/agent-relay` counts, only stable published releases, HTML URL must be canonical, and every strict-JSON parse rejects duplicate keys; absent assets or no release at all are clear refusals, and nothing is ever created on the operator's behalf. The release publishes an `agent-relay-manifest.json` asset (`agent-relay.update/v1`) whose exact fetched bytes are hashed into the identity and whose inventory of tracked path/mode/SHA256 entries is validated strictly; the hash authenticates content only because canonical GitHub maintainers publish it over HTTPS — it is not independent signing, and no signing scheme is claimed.

Approval is its own step and never degenerates into a yes flag or an environment variable: `approve` requires a real TTY and the operator typing the exact version and the full commit, then records under a cross-process lock a private 0600 consent bound to the canonical installation realpath, a locally generated device id, the full identity digest, a fresh nonce, and at most a 15-minute expiry. `consume_consent` re-checks everything — expired, future, replayed, mutated, wrong-device and changed-path consent are all refused — and burns the record atomically. Discovery, scheduled notices and `inspect` remain metadata-only, and the CLI runs no package install and no installer; `stage` and `drain` only read git (`inspect_checkout`, `verify_stage`), while `activate` and `recover` restart the positively validated per-user service definition through launchd or `systemctl --user` — and nothing else.

## The update drain is a server-held shared lock with an opaque, transaction-bound capability

Activating a staged release must not race new admissions: an updater that quiesces by reading `/healthz` can still restart in the same instant a task is accepted. The relay therefore holds the quiescence state itself. `POST /v1/admin/update/drain` acquires it once for one transaction, bound to the exact commit the relay reports (`healthz` `revision.commit`, refused when unknown), and returns an opaque 64-hex capability the relay minted; the refusals that close admission (`GET` status composes the verdict from the same counts) are the server's, never the client's. A held drain refuses every new external admission — tasks, workflow submissions and resumes — under the server lock, so a submission and an acquire are one atomic decision, and a replayed `requestId` keeps its prior answer instead of a refusal; already accepted workflows keep reaching their child tasks only through a module-level internal admission path bound to the engine at startup, never through a caller-set request field. Quiescence counts active adapter slots (including cancelled adapters still running), queued accepted tasks, and every nonterminal workflow once — a run in a step gap, a retry delay or awaiting fanout is still work that may create tasks. `GET` status answers only the holder's exact transaction, revision and capability (constant-time compared); malformed fields, wrong revisions, foreign capabilities and even a free drain are errors, never `idle`, and status never hands out a new token. There is no expiry during activation: admission reopens through the explicit `DELETE` release with the same capability (or the durable recovery path below). `safe_update.py drain` is the rehearsal consumer: it verifies the staged receipt and the consumed approval consent, holds the drain, waits a bounded time for the server's own quiescence acknowledgement, prints the result and releases; it calls no service control. A held drain lives only in server memory, so the durable stage pairs it with a persistent barrier (next decision) that survives restarts.

## The holder's acquire may be repeated, and only its creator releases the drain

A `POST /v1/admin/update/drain` whose response is lost must not leave admission closed until a restart. The relay therefore answers a request that names the transaction already holding the drain with `200` and the existing hold, marked `reacquired: true`; a request that creates the hold answers `false`. Each acquire call names itself once in `requestId` and repeats that name on every attempt, and the relay keeps the name with the hold: the reissue carries the opaque capability only when the request presents the name the hold was created with, adding `recovered: true` — the release stays the creating call's act, and a caller that only read the holder's name from the `409 drain_held` is shown the hold but never the capability. `acquire_drain` reduces both facts to `createdHere`, and every consumer releases only a hold whose acquire call is `createdHere`: the fresh hold it made, or the hold its own lost request created. The reissue has no time window: it answers for the whole lifetime of the hold, because a bounded one would recreate the unreleasable hold for a client whose retry is slower than the window. The capability is what keeps a second caller from reopening a live activation: a call that only ever saw another call's hold (`createdHere` false) is reported and left in place. `safe_update.py drain` does that instead of releasing it in its `finally`, `prepare-activation` refuses to adopt one into a new record, and the remaining refusals name the recovery that really ends the hold — `safe_update.py recover-abort <transaction>` for a prepared record, otherwise the process that holds it. The one case this leaves unreachable is an orphan hold whose owning process is gone and which has no prepared record: the applying client's own bounded retry (same `requestId`, within its 15 s wait) is what recovers it, and across processes such a hold ends only when the relay restarts, deliberately, because a hold no live process owns must not be releasable by anyone else.

## The activation transaction is a durable journal and a restart-surviving admission barrier

A mid-activation crash must never silently reopen admission or lose the transaction, so `update_transaction.py` keeps one activation transaction per install in a private, no-follow, atomic, fsynced journal (`<state dir>/update/transaction.json`) guarded by a cross-process `flock`, paired with an admission barrier file the relay reads once at startup, before serving work. `begin_transaction` records the exact old relay commit, the target release identity digest, the stage path with its receipt bound by hash, hashed references (with digests, never contents or secrets) to the external state the update relies on, and the drain ownership (the opaque capability, never the relay token). `transition` is the only phase change: a compare-and-swap that refuses a replay, a skipped phase and any phase without a consumer in the issue that introduces it. The relay's admission gate checks the live drain and this barrier together; a journal or barrier that is unreadable, torn, stale (outliving its record), bound to another device/install or mismatched with the running revision fails closed — admission stays refused, never reopened on a guess. `recover-abort` is the only reopen path: it proves byte-unchanged external state, still-running exact original revision, owned drain and quiescence before advancing to `rolled_back`, releasing with the stored capability and expunging the record; a relay restarted in the activation gap owes no hold, so its `drain_not_held` status answer is accepted after the same revision and unchanged-state proofs — that proves the hold is gone, not that it was quiescent — and no release is owed; every failed proof leaves admission closed for manual recovery. Consequence: phases without consumers (quiescent, activating, verifying, committed and so on) wait for the issues that activate the stage, and a failed or incomplete activation state needs the operator's manual recovery instead of automatic retry.

## Failed activation rolls back to the exact journaled revision, automatically, with the barrier until it is proven

The transaction decision above left recovery of a `recovery_required` activation to the operator: automatic rollback did not yet exist, and the barrier's reopen path proved only a never-moved checkout. A failed activation that *did* move the source must not strand admission closed behind operator guesswork, and it must never roll back to a wrong tree. `rollback_transaction` (src/safe_update.py) therefore works only from the journal's exact prior commit — never a branch, main or a release tag — re-proves the hashed external references and the owned drain at that revision, and restores the prior commit object into the checkout only while `inspect_checkout` still accepts the working tree, so an intervening user edit or unsafe path mutation is a refusal, never an overwrite. The inspected service boundary is restarted only when the running relay does not already report the restored revision through the authenticated endpoint, so repeated recovery never repeats a service action; the barrier holds admission closed until the endpoint reports the exact prior revision, and only then is the journal finalized atomically to `rolled_back` (which removes the barrier) and the drain released with its own capability. Every failed proof keeps `recovery_required`, its barrier and an actionable remedy — nothing declares the rollback complete or reopens admission on a guess. `activate` runs the rollback automatically after an activation failure that has not already been finalized durably to `activated` — a barrier-refresh failure after that finalize leaves the standing activation and its record for `recover` to finish, never a rollback — and `safe_update recover <transaction-id>` finishes a rollback or, on an already finalized record, retries its pending cleanup: a rolled-back record first releases and proves its recorded drain and both terminal phases refresh the barrier (see the terminal rollback recovery decision below); terminal records are durable, bounded and secret-free (hashes and digests, never payloads). Consequence: `recover-abort` stays the path for a prepared transaction whose source never moved, `recover` is the path for a failed activation whose source may have, and both refuse anything but the recorded transaction of this install.

## A worker carries a role, and the role carries its instructions

A registry entry was a harness plus launch flags, so a reviewer and an implementer on the same model were identical to the relay and every review rule had to be retyped in the caller's task text. Roles are therefore declared in the registry (`description`, and `prompt` or `promptFile`, an optional `inputHeader`, and `delivery`), each agent names one with `role`, and the instructions are read once per load into the entry's private `_role` field. Two consequences follow. First, a role is never a request field: the owner of the registry decides what a worker is for, so a caller cannot reshape another owner's worker, and `POST /v1/tasks` gains nothing (the task record carries `role` and `rolePromptSha256` from the entry that dispatches it, and never the prompt text). Second, delivery is per adapter because the adapters differ in room: `prepend` puts the instructions in front of the input — the last `command` argument, or `task.input` of a `relay.adapter/v1` request — and `adapter` sends them as their own optional `role` field, which a `command` agent cannot receive, so it is a registry error there. A `command` agent's instructions share `AGENT_RELAY_MAX_COMMAND_INPUT_BYTES` with the input: a submission that would not fit is refused with `413 role_input_too_large`, and a queued task whose instructions grew while it waited fails at dispatch with the same code. `AGENT_RELAY_MAX_ROLE_PROMPT_BYTES` (default 32 KiB) bounds the instructions alone, and a relative `promptFile` resolves against the registry file's own directory so a registry and its prompts move together. Later work that adds an adapter must read the optional `role` field or lose adapter-delivered instructions; a reload replaces the instructions of queued tasks as well as new ones, as it already does for `options`, and a queued task whose reloaded entry lost its role, or whose instructions no longer fit, fails at dispatch with `role_removed` or `role_input_too_large` instead of running with other instructions or none.

## Terminal rollback recovery proves the live drain is gone

A rollback can finalize its durable record before releasing the live drain. Retrying only the disk-barrier refresh could then delete the sole recorded capability while admission stayed closed. Terminal rolled-back recovery now releases with the recorded revision and capability, tolerates an already absent hold, and requires status to report `drain_not_held` before refreshing the barrier and expunging the record. Every other status or transport result retains the record for an explicit retry; no service action is repeated.

## Workflow summary previews stay bounded and selectors are checked before waiting

A single-line output could fill a summary with the entire transcript, and an absent step selector could wait for the whole run before returning its existing error. Summary `firstLine` is now bounded to 200 characters including a trailing ellipsis on truncation, while `outputChars` retains the full size and the detail view retains the full text. A valid-shaped but absent step is rejected before a long poll. When both selectors are present, the step selector chooses the step and the summary selector chooses its shape; clamped MCP retries preserve both selectors.

## Service inspection validates the executable the manager launches

Finding the relay script anywhere in an argument list did not prove the service ran it: a wrapper could precede Python, and launchd could override the executable with `Program`. Inspection now accepts the script only at position zero or immediately after the validated Python interpreter. When launchd supplies `Program`, it must be absolute and exactly match the first program argument; conflicting definitions are refused rather than rewritten. Systemd inspection checks an absolute `XDG_CONFIG_HOME` and the installer's `~/.config` location, ignores relative XDG values, deduplicates candidates by their resolved location while preserving receipt paths, and refuses distinct definitions as ambiguous. This preserves existing installer output while accepting a configured unit location. Repeated systemd `Environment` directives are retained in order (an empty directive resets them), matching installer output, while other duplicate directives remain refused. Quoted assignments are parsed before checking for configuration inside the checkout. Existing direct service definitions and their bytes remain unchanged.

## No MCP call waits unless the caller asks for a wait

Collecting a result used to mean a blocking call: `wait_task` defaulted to a 60000 ms long-poll and `wait_workflow_events` to the same, and the initialize instructions presented `wait_task` as the step after every `delegate`. An orchestrator fanning out to several agents therefore parked its turn once per task even when it was not ready to read the result, and a call could sit long enough for a harness to move it to the background. MCP cannot push a result — one `tools/call` produces one response, and `serve` drops a message with no `id` — so a result must still be read back by a later call; what changed is that the read never waits unless it is asked to. `wait_task` and `wait_workflow_events` now return the current state at once when `maxWaitMs` is omitted, `delegate`, `run_workflow` and `resume_workflow` already waited only when given `waitMs`, and the instructions and tool descriptions describe submit, then read on your own schedule, with a wait named only as an explicit opt-in. The relay's HTTP `?waitMs=` long-poll is unchanged, and a supplied `maxWaitMs` keeps the existing clamping and `waitExpired` / `waitFailed` / `waitClamped` markers. Consequence: an orchestrator pays a round trip per read instead of one parked call, so a caller that wants the result now must pass a wait to get it.

## The update check runs when the session loads, and the last attempt is a record, not a log line

Claude Code checks for updates on startup and periodically while running, keeps the result of the last attempt somewhere `claude doctor` can report it, and applies an update without disturbing running work. agent-relay had only part of that pattern: a timer firing every six hours into an append-only log. A device that stayed up between firings never checked when its session loaded, and a deferred restart or a failed pull was visible only by reading the log file. The launchd unit now sets `RunAtLoad` true (the systemd timer already had `OnBootSec`), so a check runs when the session loads as well as on the interval, and `scripts/update.sh` records every attempt — outcome, the commits it moved between, and whether a restart is still pending — in `.git/agent-relay-update-status.json`, beside the pending-restart marker the script already kept there and renamed into place so a reader never sees a half-written record. `GET /healthz` reads it on each request and reports it as `update`, `null` when the script has never run for that install; only the known keys pass through, and an unreadable, oversized or symlinked file reports as no attempt rather than failing a health check. Consequence: an owner who installed before this change must rerun `scripts/install-service.sh` to regenerate the update timer, because a check cannot reach a unit already on disk; and the timer stays metadata-only — it runs the release checker and never pulls source or restarts the relay, so installing source automatically remains the separate work of the activation design.

## A running MCP server says when the install changed under it, and never restarts itself

The relay updates on a timer and restarts its own service, but the MCP server belongs to the client that spawned it: Claude Code and Codex hold it for the life of a session and nothing in the update path touches it. An update could therefore leave a client serving tool definitions and instructions from an older commit with no signal at all — which is how a session can keep the behaviour of a commit that merged hours earlier. At import the process records the modification times of the source files it actually imported from its own directory, plus the checkout's short HEAD read from `.git` itself (never by running git: an MCP process must not trust a git found on PATH, the same refusal the relay makes for itself, and a linked worktree's `gitdir:` and `commondir` indirections are followed, since HEAD lives in the worktree's own directory and the ref it names in the common one). At `initialize` it re-stats those files, and when any differs the `instructions` gain one sentence naming the checkout's current commit and the one this server loaded, asking the client to restart the MCP server — a new session or an MCP reconnect. Only imported files are watched: `server.py` changing cannot make the MCP server stale, so it must not nag. Consequence: the notice is text in `instructions`, never a tool result and never a claim that anything was restarted, because the server cannot restart itself and does not try — the client owns that process and the relay takes its own code on its next restart; the comparison is a stat of a handful of files rather than a content read on every `initialize`, so a false positive costs one needless restart instead of a per-call scan, and the fresh-start instruction-length bound stays at 1024 while only the test that produces a stale notice asserts 1536, because the notice is conditional and bounded.

## Systemd environment inspection preserves logical directives

The repeated-Environment scan previously discarded values accepted by configparser through DEFAULT inheritance or a colon delimiter, and treated continued directives as unrelated physical lines. Inspection now refuses those unsupported environment forms explicitly and folds backslash continuations (skipping comment lines) before classification. Canonical `[Service]` `Environment=` assignments retain order, reset behavior and the internal-checkout check; service definition bytes are never rewritten. An unfinished continuation or an empty physical line while a continuation is pending refuses with a diagnostic naming the cause, so text cannot be folded across an empty physical line. Comment-only lines instead remain ignored within a pending continuation: following text, even one starting with `ExecStartPre=`, belongs to the same environment value rather than a separate service directive. Forbidden directives outside a continuation are still refused.

## Fresh instructions keep their original bound and invalid commit metadata stays unknown

This supersedes the instruction-bound, commit-validity and sentence-count portions of "A running MCP server says when the install changed under it, and never restarts itself". Fresh initialization keeps the original 1024-character test bound; only a stale notice uses the separate 1536-character bound. A commit read from detached HEAD, a loose ref or packed refs must contain 7–40 lowercase hexadecimal characters before its first seven characters can appear in the notice; empty, short or malformed metadata reports unknown. Consequence: local metadata remains the only source, git is never executed by the MCP server, and an invalid identifier cannot masquerade as a checkout commit in a restart notice. The notice is short bounded text, not a fixed sentence count.

## The local commit reader supports full SHA-256 IDs too

This supersedes the 40-character ceiling in "Fresh instructions keep their original bound and invalid commit metadata stays unknown". The reader accepts the existing 7–40 lowercase-hex form or a full 64-character lowercase-hex SHA-256 ID, displaying the first seven characters in either case. Lengths 41–63 remain refused deliberately: they are neither the existing short/SHA-1 form nor a full SHA-256 ID. Consequence: real SHA-256 loose, packed and detached checkouts retain their notices without widening acceptance to malformed intermediate-length metadata; git is still never executed by the MCP reader.

## needsPolicy changes admission, not the run outcome

A fan-in may tolerate a failed branch without making the run successful. `any` requires a nonempty `needs` list, waits for all needs to become terminal and at least one to complete, and renders status/error markers for non-completed terminal ancestors. Unfinished ancestors remain empty; `all` keeps non-completed terminal ancestors empty too. Failed or skipped branches still fail the run, while cancellation still cancels it. Step views retain the submitted policy (`null` when omitted), and journals predating `needsPolicy` resume with `all` behavior. Consequence: clients must distinguish the fan-in step's success from the whole run's outcome and must not infer live scheduler state from an unfinished ancestor's template output.

## The installer writes one command into the per-user bin directory

Every doc command was written as an absolute path into the checkout because the install left no command on `PATH`. The installer writes one wrapper into the per-user bin directory that execs the checkout's `src/cli.py` with the validated interpreter, so `agent-relay` follows the checkout that runs the service rather than a second installed copy of the code. The CLI keeps only person-facing answers (`info`: relay URL, artifact release page, token path, checkout) and imports `server` for the token path, host and port. Because `~/.local/bin` is not on the default macOS login PATH, the installer prints the line to add instead of claiming the command is already resolvable, and `AGENT_RELAY_URL`/`A2A_RELAY_URL` remain the explicit override. Consequence: docs can name `agent-relay` for install and status once that directory is on PATH, and any new person-facing fact belongs in `info`, not in a new wrapper.

## The installed command reports the port it was installed with, and install never replaces a foreign file

This supersedes the port-drift and install-time ownership claims of the decision above. The installer bakes the port it installed with into the wrapper (`AGENT_RELAY_PORT`), so `info` reports the port the service listens on rather than the invoking shell's default. The wrapper carries a marker, and `--uninstall` removes only that wrapper, leaving a foreign file at the same path. Install applies the same ownership rule in the other direction: a symlink or a file it did not write is refused before any write, rather than truncated and reported as installed. Consequence: the installed command names the service's real port without a second copy of the code, and neither install nor uninstall destroys something the installer did not create.

## Malformed task and workflow text is refused before a codec can turn it into a 500

`POST /v1/tasks` measured `input` in bytes and resolved `cwd` with `os.path.realpath`; `POST /v1/workflows` measures each step input and resolves its `cwd` the same way. Both encode the caller's string. A JSON escape such as `"\ud800"` decodes to a lone surrogate, and a NUL in `cwd` makes `realpath` raise, so either reached the handler's blanket `except Exception` and answered `500 request_failed`. Task `input` now refuses text that is not UTF-8 as `400 invalid_input`, and both cwd resolvers refuse a NUL or a path that cannot be expressed as filesystem bytes as `400 invalid_cwd` before `realpath` sees it. Workflow validation also rejects a `foreach` item that is not UTF-8, because each item becomes a task input verbatim. Consequence: the documented 400 contract holds for malformed task input, step input, foreach items and cwd, and no task or run is created for it.

## Every write to a live task dict holds LOCK

A task's dict is read for every listing, single-task read, long poll, replay, submission answer and cancellation (`visible()`), and it is written from the worker side as the task starts and finishes: `_drain` stamps `_extra_args`, `_sandbox`, `_adapter`, `startedAt` and the deadline, `_spawn` records `_proc`, and `_finish`/`_release`/`cancel_task` add or remove the terminal fields. Rendering outside the lock meant a poll that overlapped a start or a finish raised `RuntimeError: dictionary changed size during iteration` and answered `500 request_failed` (#334), and the same class of bug came back when the worker thread stamped `_deadline` after `_drain` had already published the running task. The relay therefore holds one rule: a write to a task dict that `TASKS` holds is performed while `LOCK` is held — the dispatch fields are stamped before the worker thread exists, and `visible()` builds its whole snapshot inside the lock (`LOCK` is reentrant, so a caller that already holds it stays correct). Consequence: a new task field must be written under `LOCK`, or set before the task is published to `TASKS`, and no reader may render a task dict outside it; a worker-side insert outside the lock is a bug even when the window looks too small to hit.

## A resume takes the same stored-run slot as a submission

`A2A_RELAY_MAX_WORKFLOWS` bounded the store only for submissions: `resume` inserted a run into `self._workflows` and started its executor unconditionally, so any journaled id could add a run and a thread without limit. Because evicting a run leaves its journal behind, every evicted id stayed resumable, and resuming many distinct ids bypassed the documented bound. A resume now asks `_make_room` under the same lock that guards admission, and only when the id is not already stored: a run still stored and finished is resumed in place over its own entry, so asking for room there would evict an unrelated finished run and release its `requestId` for nothing — the at-least-once bug #327 records. A journal-only id takes a slot by the submission rule and is refused with `503 workflow_capacity_reached` when the store is at the bound and holds no finished run; the refusal creates no run, no journal record and no executor. Consequence: operators sizing `A2A_RELAY_MAX_WORKFLOWS` must account for resumes as stored runs, and a client resuming a journal-only id while the store is full of unfinished runs must retry after one finishes.

## The trusted git allowlist names each platform's own installation

The allowlist was `/usr/bin/git` and `/bin/git` on every host, so on Windows the relay found no git and reported `revision` as `unknown` even inside a real checkout — while still refusing to search `PATH`, which is the protection the allowlist exists for. The list is now chosen by platform: the POSIX system paths, or the machine-wide Git for Windows `cmd` executable under an absolute `ProgramFiles` on Windows. A per-user install under `LOCALAPPDATA` is deliberately not a candidate: it sits in the relay user's own profile, which a task can write, so a planted git there would run unsandboxed at the next relay start — exactly what the allowlist prevents. An unset or relative `ProgramFiles` leaves no Windows candidate, because a relative candidate would resolve against a working directory a task may be able to write. The safe updater keeps its own POSIX-only roster (`/usr/bin/git`, `/bin/git`, or `AGENT_RELAY_GIT`) because its install and service boundaries are launchd and systemd; it is a separate list, not a copy of the relay's. Consequence: a standard machine-wide Git for Windows install is the one Windows candidate, and it is run in the relay's minimal git environment — so a launcher that needs other Windows variables reports `revision` as `unknown` rather than running another git. A per-user or otherwise non-standard install still needs `AGENT_RELAY_GIT`, and no path is ever looked up in `PATH`.

## A timed-out task's error carries both captured streams

This supersedes the "Quota labels require task-error diagnostics and contextual HTTP status
codes" decision above, for timed-out tasks only. A timeout reports `Agent exceeded <n> ms`
followed by the bounded tail of what the agent last printed on stdout and stderr, and the
step cause is classified on that merged error. The cause itself shows only the time limit,
and `errorDetail` keeps the last words. Limit text printed only on stdout therefore
does set `agent_quota: ` on a timed-out step, while a task that exits non-zero keeps the
earlier rule and reports the label only from its own stderr.

## A timed-out wait is reported, never re-issued

`_http_request` reported a read timeout and a refused connection as the same `RelayError` with no status, so `_relay_request` could not tell an absent relay from one that had simply not finished a long poll: it probed `/healthz`, saw the live relay, and sent the identical wait again with a fresh full timeout. One `wait_task {maxWaitMs: 600000}` could block for twice the wait plus the transport grace of each attempt, plus `/healthz` probing behind the lock that serialises autostarts, which contradicted `maxWaitMs` and the ~110000 guidance that keeps a call under client background thresholds. A refused connection now raises `relay_unreachable` and is the only retryable cause: no byte was sent, so the re-issued request — POST included — is the same request, and the autostart keeps working for a genuinely absent relay. A read timeout raises `relay_timeout` and is returned at once, so the caller learns its own read ran out of time, not that the relay was down, and one wait call is bounded by `maxWaitMs` plus a few seconds of transport grace. A reset and every other transport failure keep `relay_request_failed` and are not retried either, because the request may already have been delivered and a submission is not idempotent from the client's view.

## An evicted workflow run keeps its requestId so a replay never repeats its work

Eviction used to drop a finished run and release its `requestId`, so a replay after eviction created a second run, launched its steps' agent tasks again and answered `202` — at-most-once work became at-least-twice without the caller being told. The store now remembers an evicted terminal run's `requestId` with a digest of its submitted document and its final projection, and a replay returns `200` with that run; a different document is still `409 request_id_conflict`. Because only terminal runs are evicted the remembered projection is final and immutable, so no journal read is needed to answer. Memory stays bounded like the run store itself: the map holds at most `A2A_RELAY_MAX_WORKFLOWS` ids and forgets the oldest first, and only then can a replay of that id start new work. Resume reconciles with that memory: resuming an evicted run recovers its `requestId` from the remembered entry, drops the entry and registers the live run, so a replay resolves to the resumed run instead of answering the old terminal view, and the journaled spec is the normalized document, so the digest stays comparable if the resumed run is evicted again. This supersedes the 'evict an unrelated finished run and release its `requestId` for nothing' clause of "A resume takes the same stored-run slot as a submission": an eviction now remembers that id within the bound instead of releasing it. Task eviction is unchanged: removing a task still releases its `requestId`, so a retried task after expiry or eviction starts new work, as the retention docs say.

## The terminal journal write is ordered by what held admission closed

#324 showed the terminal order was the wrong way round: `_write_journal` persisted `phase: rolled_back|activated` and then unlinked the barrier, so a crash in between left a finished record next to a barrier that refused every admission with `503 update_barrier_active`, and no shipped command cleared it (`recover` only re-read the same stale file and `recover-abort` refuses a terminal phase). `clear_transaction` made it worse by unlinking only the journal, so expunging the record left the barrier behind. A first correction inverted the order for every barrier-free end; review then showed that the correct order depends on what holds admission closed for the phase being left, so `_write_journal` now asks one named predicate (`_admission_held_by_journal`) and its callers pass the predecessor phase. A barrier-free end out of a live phase (`prepared` … `restarted`) unlinks the barrier and fsyncs the directory before the terminal record is replaced: the live record alone refuses admission, so a crash between the two leaves a live record with no barrier, which `recover` repairs by rebuilding the barrier from the record and rolling the interrupted activation back. A barrier-free end out of `recovery_required` — a terminal phase held closed only by its barrier — persists the terminal record first and unlinks the barrier after: a crash between the two leaves the finished record beside its barrier, which `recover` removes before expunging. The inverse for that end would open admission while the failed activation was never expunged or its drain released. `clear_transaction` removes a barrier-free record's own barrier before the journal, so no crash can strand a barrier with no record left to name it.

Repair paths: `restore_barrier` rebuilds live and `recovery_required` records' barrier from the record and refuses to overwrite a barrier naming another transaction; `recover` rebuilds a missing barrier, advances an interrupted activation to `recovery_required` and rolls it back, and removes a finished record's own leftover barrier after a failed refresh; `recover-abort` rebuilds the same missing barrier before a prepared abort. `clear_transaction` and `clear_barrier` never remove another transaction's barrier, while the finishing terminal write itself discards whatever barrier is present, because this install records one transaction at a time and the record that barrier belonged to is the one ending. Consequence: a crash at any point in either direction is repaired by a shipped command, and hand-deleting `transaction.json` or `admission-barrier.json` is never the remedy.

## Team collaboration separates lead authority from peer discussion

The team-board specification expands task delegation into ongoing collaboration.
The user's existing harness remains the lead conversation. Workers can propose,
question, challenge, and conclude within addressed discussions, but only the lead
changes assignments and scope. Participant capabilities are bound to a stored run
and identity; a client-provided actor or role cannot grant authority, and minting
again for a participant replaces the earlier capability, so rotation revokes a
leaked token. Only the lead reopens a closed run, and reopening names the working
phase rather than restoring an implied one. The board's worker conversation panel
is read-only, and questions for the user pass through the lead. Consequence: peer
disagreement is useful evidence rather than a second chain of command, and a
worker credential cannot use legacy owner APIs.

## Team coordination is durable; Git records selected project milestones

Ordinary delegated tasks remain in memory for compatibility. Team runs use local
SQLite transactions for assignments, discussions, and execution records. A durable
dispatch intent precedes process submission; an interrupted intent is reconciled
without blindly repeating effects. Git export writes selected specifications,
decisions, recorded artifacts, and milestones into a dedicated private local
repository. It does not push or commit a raw conversation for every message.
Consequence: live coordination can recover independently of Git export, while
accepted project records remain retrievable at explicit commit revisions.

## Session replacement is explicit and editing workers have separate worktrees

The existing adapter protocol does not establish native harness session continuity.
A subsequent execution receives relevant recorded context and is represented as a
replacement, never as proof of native memory. Editing workers use verified linked
Git worktrees derived from an allowed source repository and explicit base commit;
the branch, worktree path, source repository, and base revision are recorded with
the dispatch, while resulting commits and review evidence stay lead-authored
artifacts. The lead coordinates integration. Existing worktrees are verified and
preserved, not reset. Consequence: harness differences remain visible and
concurrent edits stay attributable without moving the user's source checkout.

## Addressed follow-ups use a durable sequence watermark and bounded defaults

A worker can finish before a later peer question arrives. Relay records the
assignment's verified dispatch provenance and the event sequence observed before
initial submission. Later addressed discussion events can start one replacement
per event using a stable request ID. The watermark precedes submission so a
message arriving during submission is not lost; acknowledgments never start work.
Preparation serializes active attempts for an assignment across revisions because
those revisions reuse the same worker worktree. Default limits are 100 discussion
messages, four active attempts, and 3600 elapsed seconds, with positive explicit
overrides; migration fills missing defaults in old runs. Consequence: autonomous
peer exchanges are bounded even when a caller supplies no limits, and restart or
concurrent delivery cannot silently start duplicate editors. Conclusions marked
as needing the lead enter the lead inbox without autonomously waking its harness.

## A remote client presents a bearer key, and the relay stores only its hash

A cloud agent reaches the relay over Streamable HTTP at `/mcp`, and it authenticates with a
bearer key in a header. Anthropic's connector article offers OAuth with client ID metadata
documents, OAuth with dynamic registration, an API key, and no sign-in; Codex documents bearer
tokens for Streamable HTTP servers. Both vendors therefore accept one header, so v1 implements
no authorization server. The relay keeps the owner token for itself and adds a principals file
at `~/.config/agent-relay/principals.json`, mode 0600, holding a SHA-256 of each key and never
the key, following `TEAM_CREDENTIALS`. Consequence: OAuth can arrive later as another way to
create a principal rather than as a change to the request path, and a key that leaks is
bounded by its own allowlists and cannot reach the owner's token or another principal's tasks.

## Continuity comes from resuming a harness session, not from a resident process

A cloud agent gets no memory for free, because every submission starts a process and that
process exits. The relay already injects `A2A_SESSION_ID` into each task, and both Codex and
Claude resume a session by id, so the registry gains an optional `resume` field whose args
carry `{sessionId}` and the follow-up runs `codex exec resume <id>` or its equivalent. A
`replyTo` submission inherits the parent's `sessionId` and `agentId` and continues the same
harness session. This supersedes the native-continuity clause of "Session replacement is
explicit and editing workers have separate worktrees" for agents that declare `resume`. #446
records a resident adapter as a non-goal because task-as-process is
load-bearing for cancellation, timeout, the pressure guard and the concurrency cap; resume
keeps all four. Consequence: continuity is the harness's, not the relay's, so an agent with no
`resume` behaves exactly as it does today and a session the harness cannot resume is lost
rather than reconstructed.

## A key's grant bounds unattended work, and only a writable grant needs one human yes

An approval gate on every submission would make a cloud agent useless, since dots and
scheduled runs work while nobody is looking. Instead the grant on the key decides: a principal
whose agent list holds only agents that declare `readOnly` runs unattended, and a principal
holding a writable agent needs one approval on the first run under that grant, after which it
stands until it is withdrawn. The grant check is what enforces this: because the relay applies
a read-only profile only when the caller asks for it, every submission under a read-only grant
is submitted with `readOnly: true`, and an agent with no usable `readOnly` profile is refused
when the grant is created. The sandbox is a second layer, not the rule: a profile that sets
`sandbox: true` runs under `sandbox-exec` on macOS only, and an args-only profile is weaker.
A key cannot judge what a call contains, and a cloud agent's context can be poisoned by
anything it read, so every submission is written to a log
that records principal, agent, prompt, decision and task id. Consequence: the reviewer the gate
would have provided becomes a record read afterwards, revoking a key takes effect on its next
request, and widening a grant is the only action that needs a person.

## A prefilled feedback link must fit the measured URL ceiling of the issue page

The first entry here derived the field caps' consequence from the encoder alone ("under 26 kB, which browsers and GitHub carry") without checking GitHub. Opening this repository's prefilled `issues/new` link answered `200` at a total URL length of 6838 characters and `500` from 6900 — the boundary moves with the content between about 6828 and 6900, and the independent 8191-passes/8192-fails measurement of a different prefilled form (and the `414` seen above that) does not protect this route — while the previous maximum encoded to 24,427 characters, so the largest accepted draft produced a link that could not open and the tool gave no warning. The ceiling is now a fixed `MAX_FORM_URL = 6500` and the narrative field cap is 250 (the version stays 80): the largest accepted draft encodes to 6427 characters, so the field caps remain the only length bound, every accepted draft opens, and `LIMIT`/`VERSION_LIMIT` cannot grow without the guard test failing. This supersedes the "under 26 kB, which browsers and GitHub carry" clause of "Feedback drafts have one length bound: the published field caps".

## A Bearer value is refused by shape, not by length alone

Narrowing the Bearer pattern to 16+ token characters stopped a prose mention ("Bearer auth") being refused, but it also let short or punctuation-bearing credentials ("Authorization: Bearer abc123", a 12-character custom token) through into a public issue draft. A Bearer value is now refused when it is at least 16 token characters or when its token-shaped run contains a digit or symbol; a short all-letter value cannot be told apart from the surrounding sentence and is not caught. The relay's own `token_urlsafe(32)` is caught by both rules. Consequence: the DESIGN.md promise is narrower than "any credential-shaped prose is rejected", and a documented limitation accompanies the threshold rather than a general promise.

## The 2026-11-09 branch audit is resolved, with one branch retained

The eight branches named in #277 have a recorded disposition. Six landed another way: `claude/agent-options` in #61, `feat/role-based-workers` in #174, `claude/deployed-version` in #57, `claude/wait-signals` in #58, `claude/no-input-echo` in #55, and `add-agent-relay-skill` in the shipped skill. `chore/local-docs-and-skills` is dead: its factory and gatekeeper material is deliberately local-only under the documentation policy from #140, not a shipped path. `feat/named-sessions` remains wanted and is tracked in #468; the branch stays until that issue lands. The six landed branches and the dead one were deleted. Consequence: a local branch either maps to a merged commit, a live issue, or a recorded local-only decision.

## Skills over MCP starts as an opt-in local stdio pilot

#483 serves the existing bundled Relay playbook rather than keeping another
skill copy. The opt-in stdio process snapshots an explicit Markdown allowlist
and emits the manifest and bytes from the same snapshot. No installer,
executables, arbitrary file mapping, or extra tool authority are published.
Legacy MCP clients still get the existing tools and can use
`--install-skill`; compatible modern clients can discover the extension and
apply their own approvals. Hosted transport remains out of scope: exposing a
local workflow to vendor clients does not establish an authorized public
boundary or prove that their workspaces can activate the skill.

## A known doorway admission refusal is not an unknown dispatch

A Relay owner API response is evidence of non-dispatch only when it is a
complete bounded JSON document matching an explicit pre-enqueue status/error
pair. Those claims finish as `refused`; only the operator gets the diagnostic
code. Transport failures, redirects, 5xx, and other responses remain ambiguous,
preserve their single-use claim and require local reconciliation. Neither
outcome retries a prior request automatically.

## Exercise outbound doorway delivery before introducing a hosted boundary

Use two private loopback state directories to test the role split: the
inbox only knows scoped profile aliases and opaque jobs, while an outbound
runner imports pending work. Only the local operator's exact approval can
dispatch Relay. Delivery and status retries do not retry dispatch. The
simulated inbox accepts only fixed status codes, not local task data.
This pilot deliberately omits public transport and vendor integration;
hosted identity, pairing, revocation reconciliation and isolation remain
separate release requirements.

## Validate the Tailscale Funnel route without publishing Relay

The cloud client's ability to call a private machine cannot be inferred from a
loopback integration test, and production job execution and connector
compatibility have different acceptance checks. Test Funnel with a standalone,
constant-only MCP endpoint and a disposable credential before making a scoped
Relay endpoint reachable. Consequence: probe success confirms connector
reachability and authentication only; it grants no local job, filesystem, or
owner API access and does not authorize deployment.

## Keep cloud job requests on a separate scoped MCP listener

The doorway needs to accept requests without extending the local owner
API to the cloud. Use a separate connector key store and fixed-profile tools
(`list_profiles`, `submit_job`, `job_status`). Record a single-use local claim
before Relay dispatch; never replay an ambiguous send. Consequence: the
connector can see approved aliases and its own job ID/status, but never the
Relay task ID, prompt, paths, output, or any owner endpoint.

## Pin native workers for public requests

A queued worker can change after approval. Bind a locally generated worker pin
to the request and verify it again at dispatch. Use native read-only profiles
and keep unpinned toy jobs local. This supersedes the proposed Docker backend.

## Run public ingress without the state owner's identity

The loopback toy server needs local state. Public HTTP parsing now runs under
a separate account with only a protected Unix socket to a scoped broker.
A bearer credential is rechecked at the broker for each exchange. Bounded
concurrency limits resource use and permits independent ingress shutdown.

## Rotate connector identity and retain archived request IDs

Rotation invalidates pending approvals by assigning a fresh principal. Archive
completed and expired requests in place so their request IDs cannot create
a second job. Bound the retained history separately from active capacity.

## Screen properties of open-ended tasks with TypeSafe Jev

One request asks six independent Noul questions about consequences and
uncertainty. Local code applies thresholds and holds unavailable assessments.
The integration sends task text and the public policy rubric to TypeSafe.
No model answer grants new permissions.

## Explicitly grant screened task text separately from fixed jobs

Open-ended text changes both authority and data disclosure. Bind the connector
to a specific local profile at key issuance, screen outside the public listener,
and recheck the grant and request after the provider returns. The owner router
may consume one automatic claim only for an allow verdict and explicit auto
mode. Other outcomes stop locally. The connector receives status only.

## Give agents a short test loop before full verification

A filename search missed related doorway tests and dotted imports could
resolve an installed package. Keep the existing full verifier and add a
standard-library selector with explicit subsystem groups. Empty and all-skipped
runs fail. Read-only PR checks cover minimum Python, targeted lint and the
relevant native and Rust tests without invoking any model. Runtime dependencies,
public protocols and Gatekeeper's merge policy stay unchanged.

## Local MCP clients can discover Relay skills by default

**Context:** The opt-in pilot established a safe local stdio implementation,
but left compatible clients unable to discover the bundled playbook unless
each registration explicitly enabled it. The default local MCP feature is
changing without changing the legacy initialize wire shape or tool catalog.

**Decision:** Enable the bundled skill methods by default on the local stdio
server. An unset `AGENT_RELAY_MCP_SKILLS` or value `1` enables them, and value
`0` disables them. Preserve the existing bounded Markdown allowlist and
startup snapshot. `serverInfo.version` follows the installed release. Do not
change remote services or transports.

**Consequence:** Compatible local clients can discover and approve the skill
without additional configuration. Older clients retain the established MCP
tools, and users can continue using `--install-skill`.

## Bind ordinary worker MCP access to its live parent task

Ordinary local command and stdio workers need to delegate and inspect their own child work without receiving the owner's all-access bearer token. Inject a separate opaque worker bearer and the local Relay URL into each running worker. Bind that credential to the worker's task, require that parent to remain live, derive the parent for submissions, and revoke the credential when the task finishes or is cancelled. The worker API permits agent discovery, delegation, direct-child task reads and cancellation, and policy and usage reads for the current task scope. It denies unrelated owner APIs and never falls back to the owner credential or autostarts the service when worker authorization is absent. Existing delegate allowlists, cycle checks, depth, concurrency, and descendant-task budgets remain in force.

This protects Relay routes from calls made with the worker credential, but it is not OS isolation. Local workers share the relay owner's OS user and may read the owner token file and other files available to that identity. HTTP adapters receive no local worker credential because the configured endpoint is outside the local process boundary. Consequence: workers must remain trusted or run under separate OS identities or a container when local file access must be isolated.

## One status says what needs the owner, what is stuck, what runs, what is done and what was decided

The owner must be able to close everything, come back and know the state of all work in one look. `GET /v1/status`, the command `agent-relay status` and the owner MCP tool `get_relay_status` give one answer, computed in the service: five groups with a complete count and the ten newest items, each under its project. Needs you has the ten that wait longest instead, so that a question cannot stay hidden behind newer ones. The groups come only from what Relay recorded, so the answer survives a restart, needs no model and judges no quality. Text that a worker printed, such as the error of a failed step, stays out. A thing appears once: a workflow stands for its steps, and a failed team task that waits for a decision needs the owner and is not also stuck. Done, stuck and decided cover 72 hours unless the caller says otherwise. A store that cannot be read is named in the answer instead of shown as empty. Releases stay out (D110), and worker and participant credentials stay refused. MCP `initialize` tells a new session in three short sentences what Relay is for, where to look first and how to hand over work, with other sentences for a worker and for a team participant, because every chat pays for them.

## Rust native task wait limits

The opt-in Rust native client does not probe `/healthz`. It returns errors for waits above the relay limit and never retries a task submission. Callers can retry with a shorter wait or consult `/healthz` `limits.maxWaitMs` where available. The Python MCP continues to clamp waits until the port reaches parity.

## Python workflow history in the native relay

Python workflow journals preserve completed steps but omit request IDs and some execution state. The native relay exposes them as read-only history, without rewriting the source or starting work. Incomplete runs are marked failed and native resume is refused; resuming remains the Python relay’s responsibility. This avoids guessing whether previously submitted work ran.

## Native release discovery uses a fixed metadata endpoint

The native CLI previously selected releases only from metadata provided on standard input. `release check` now fetches the same canonical GitHub release list over TLS without credentials, refuses redirects, and bounds time and response size before passing it to the existing selection logic. Other relay transports remain available; the check does not install releases or replace the scheduled Python checker.

## Resume interrupted native team edits at recorded checkpoints

The native relay resumes an interrupted edit only after checking its recorded branch and
rechecking the prior attempt during admission. It records the revision bump, provenance,
and preparing attempt in one SQLite transaction. An explicit task admission refusal can
undo that preparation only while it remains taskless and unchanged; an uncertain or accepted
submission stays durable for recovery. A leftover worktree is reusable only if it is clean and
still at the checkpoint. This prevents a retry from silently replaying work or reusing edits
whose origin is unknown.

## Notify MCP clients through connection-local task resource subscriptions

Leads need to learn when delegated work ends without calling `wait_task` repeatedly. The stdio MCP server exposes the templated resource `relay://tasks/{taskId}`, adds a resource link to successful delegation results, and lets clients subscribe and unsubscribe on their connection. A completed, failed, cancelled or timed-out task sends one URI-only update; results stay behind the existing authorized task read path. Empty legacy `resources/list`, skill resources in modern discovery, and all existing tool behavior remain compatible.

Watches are scoped to one stdio connection and bridge to the existing authenticated `GET /v1/tasks/{id}?waitMs=` long wait in chunks on background threads, bounded per connection, with authorization checked again before delivery. This avoids a server-wide event bus, a thread per unbounded subscription and tight polling. Notification state is in memory only: disconnected clients get no replay and can read the task again or resubscribe while it remains available. Durable inbox replay, preferences, questions and HTTP streaming stay separate follow-up work.

## Persist delegated task outcomes for the authenticated recipient

A lead that disconnects before delegated work finishes needs the outcome to survive a Relay restart, without replaying work or exposing results to unrelated recipients. The native journal now stores one `task_outcomes` row in `executions.sqlite3` for every terminal task transition: stable event ID `task-outcome:<taskId>`, the authenticated delegator (`owner` for owner requests or the worker's parent task ID), terminal status and `finishedAt`. Payloads contain only references and state, never prompt, output, error or credentials. Writes are idempotent by event ID and task ID, the task row also records the delegator so startup can emit one `interrupted` outcome for interrupted tasks, and rows created by older installations without an authenticated delegator are not guessed or emitted. `GET /v1/outcomes` returns only the caller's own rows to owner or live worker credentials; unrelated recipients see none, revoked worker credentials get `401`, and unknown parameters or methods are rejected. Consequence: outcome persistence is native-only and pull-only in this slice — replay cursors, acknowledgement and retry, preferences, and push delivery remain separate follow-ups, and clients using the Python relay keep existing task-read and wait fallbacks.

## Outcome replay uses a recipient-bound cursor and per-event acknowledgement

This extends the outcome decision above: `GET /v1/outcomes` keeps its #626 shape (all of the caller's rows, no query) for existing callers, while delivery adds `GET /v1/outcomes/pending?limit=N&cursor=C` and `POST /v1/outcomes/ack` with `{"eventId":...}` on the native daemon only. Pending reads return only unacknowledged rows oldest-first, bounded to 1–100 per page (default 50); polling without a cursor restarts the scan, which is the reconnect retry — a row read but not acknowledged is delivered again with its original `task-outcome:<taskId>` ID. The cursor is an HMAC-signed, recipient-bound position after the last returned row: another recipient, a tampered or malformed cursor, an expired cursor (cursors expire 7 days after issue; restarting the poll without one recovers every still-unacknowledged row), or a cursor presented after access is revoked gets no data (`400 invalid_cursor` or `401`), and the signing secret is generated once per state directory and stored with the outcomes so cursors survive a restart while access holds. Acknowledgement is per-event, durable (`acknowledgedAt` on the outcome row, set once), and idempotent — repeating it returns the same success — while an unknown or other recipient's event returns a uniform `404`. Access is rechecked against the authenticated delegator on every read and acknowledgement, so a finished or revoked worker token loses both. Consequence: at-least-once replay lives entirely in the pending poll (no streaming, push, or in-memory subscription state to lose), acknowledged rows stay visible in the legacy `GET /v1/outcomes` history read, and Python-relay clients keep the `get_task`/`wait_task` and subscription fallbacks.

## A bound harness session is identified by a live probe, never by history alone

A named relay session is only a grouping label, and a Git checkpoint or worktree provenance record proves only that edits landed on a branch; neither says a harness session still exists, is idle, or belongs to the caller. The native relay therefore binds a harness session explicitly: an owner-only `harness_sessions.json` file in the state directory keyed by relay session and agent, with one active harness reference, a canonical workspace, the auth-derived owner, a revision, and a revocable tombstone. Binding requires a registry opt-in (`sessionResume.enabled`, `stdio`/`http` only; `command` agents have no non-turn probe and stay unsupported) and fails closed on ambiguity — a pair bound to a different reference or workspace, or an active reference reused elsewhere, is a conflict until revoked. Identification sends a distinct `probeSession` operation that can never start a turn, validates the bounded reply strictly, and trusts an `idle` verdict only when the reference and workspace match the binding exactly; busy, expired, unknown, mismatched, garbled, timed-out, and error replies are all `unknown`, and a queued or running relay task vetoes as `busy` before any probe runs. There is no cached verdict or TTL: every capability read probes live, so a binding that survives a restart still fails closed when the harness moved on. `canSteer` is the conjunction of the registry and probe flags and remains reporting only; no resume or steer route exists yet. Consequence: checkpoints and task history alone read `unbound` and always fall back to a fresh task, only the owner ever sees a harness reference, and a later resume or steer step must re-probe and recheck the binding rather than inherit this verdict.

## Let delegators filter task outcome alerts by notification mode

A delegator that wants only failures, or no alerts at all, should not have to poll or discard routine completions. The native relay accepts an optional per-delegation `notify` mode (`automatic`, `silent`, `completion`, `failure`, `attention`, `all`) on task submission and MCP `delegate`, and an owner `notificationMode` preference at the usual scopes. The effective mode stored on the task and its outcome row is the intersection of the requested mode and the owner policy, so owner policy only narrows agent preference and disjoint choices become `silent`. With neither choice present, `automatic` resolves to `all`, the pre-existing alert behavior, and rows recorded before modes existed also alert as `all`. `GET /v1/outcomes` returns only outcomes the effective mode selects, and MCP task subscription updates apply the same filter; every outcome row is still persisted and suppressed tasks remain readable through task reads and history. Invalid modes are rejected before a task is created, and an invalid stored owner policy rejects submissions. Consequence: outcome alerts are native-only and pull-based as before (batching, replay and push stay follow-ups under #627, #630 and #631), the Python relay rejects `notify` as an unknown field and clients there omit it, and no notification starts or steers a model turn.

## Cancel delegated branches through their lineage, without claiming remote stops

**Context:** Cancelling one native task left its delegated descendants running with live worker credentials. Their late results could complete outcomes for a branch the caller had already cancelled, while an HTTP adapter gave no way to tell whether remote work had stopped.

**Decision:** Native cancellation walks the in-memory `parentTaskId` subtree under the engine lock. Non-terminal descendants are cancelled, dequeued, and stripped of their worker/team credential; a queued descendant blocked by a cancelled ancestor is cancelled instead of started; a child that an update holds in the stored queue is cancelled with the task that submitted it; worker and team credential checks also reject a task with a cancelled ancestor. Already-terminal non-cancelled descendants keep their audit status and gain `stale`/`supersededBy` on the task and `stale: true` on their preserved outcome row. Newly cancelled tasks carry `cancelledBy`, `cancellation` (`process_signal` or `request_only`), and `cancellationConfirmed`: true for never-started tasks and, for local adapters, once the adapter thread exits; false in the cancel response for running work, and permanently false for HTTP tasks because the `relay.adapter/v1` protocol has no remote cancellation request to confirm. Late results never overwrite a cancelled task or its outcome, stale tasks send no MCP subscription notification, and repeated cancellation changes no `finishedAt` and adds no outcome row. Siblings outside the subtree are untouched.

**Consequence:** Callers can act on the distinction between "relay-local state is cancelled" and "remote work confirmed stopped", and stale results are visible as stale instead of actionable. The cascade is native-only, covers in-memory lineage and the stored children of those tasks (evicted tasks keep their journal history without a stale mark), and excludes OS process isolation beyond the adapter process group the native adapter already signals. The Python relay keeps its existing single-task cancellation and workflow cancellation behaviour.

## Batch routine alerts and deliver urgent alerts immediately

Ten routine completions should cost a delegator one summary, not ten interruptions, while a delegator-marked urgent outcome should not wait out the batch. The native relay therefore accepts `urgency` (`routine` default, `urgent`) on task submission and MCP `delegate`, stores it on the task and its outcome row, and batches at read time in the journal: `GET /v1/alerts` groups one recipient's alerting routine outcomes into 60-second windows anchored at the earliest pending outcome's `finishedAt` (everything finished by the deadline joins that summary; later outcomes start the next window) and returns urgent outcomes immediately, outside every batch. Urgency never widens the effective `notify` mode above — it only skips the wait for outcomes that mode already selects, so silent and owner-policy-narrowed alerts stay suppressed and retrievable. Recipient access is resolved from the authenticated credential on every read, so revoked worker credentials lose pending batches and urgent alerts, and recipients are never mixed. Consequence: `/v1/outcomes`, MCP per-task subscriptions, task reads and team inbox delivery keep their immediate behavior as the fallback for clients that never poll `/v1/alerts`; alerts remain hints that start and steer no turn, and steering and wake calls are excluded from batching. The Python relay rejects `urgency` as an unknown field and has no alerts route, so clients there omit it.

## Outcome streaming replays the same pending rows over SSE, inclusively

This extends the replay decision above with a native-only `GET /v1/outcomes/stream` that sends the same unacknowledged rows oldest-first as Server-Sent Events, one minimal outcome object per frame. Each frame's `id:` is the row's ordinary recipient-bound #627 cursor and `data:` carries only `eventId`/`taskId`/`delegator`/`status`/`finishedAt`; heartbeat comments carry no `id:` and never move the resume position. Resume is inclusive by design: `Last-Event-ID` names the last row the client saw, so that row is replayed before later rows unless it has since been acknowledged — at-least-once delivery whose duplicates collapse on the stable `eventId`, and no row is skipped merely because the connection dropped after it was sent. A pending `nextCursor` therefore also works as a `Last-Event-ID`. Streaming never acknowledges; `POST /v1/outcomes/ack` remains the only acknowledgement, and the pending poll is unchanged. Recipient access is rechecked before every frame, so revoking a worker token ends its stream cleanly with no later frame, and a reconnect then returns `401`; invalid, tampered, expired or cross-recipient resume values return `400 invalid_cursor` before streaming. Streams run on detached threads with global (16) and per-recipient (4) caps answered `429 stream_limit` before streaming, a 5-second heartbeat, a 100 ms poll, a 5-minute maximum age ending in a clean EOF, and an 8 KiB frame bound; no journal lock is held while sleeping or writing, so a slow reader holds only its own slot. Consequence: SSE is a convenience view over the durable pending store, not a second delivery state — disconnect, restart and max-age all recover through the same cursor and ack rules, and Python-relay clients keep the pending-poll shape unavailable there and fall back to `get_task`/`wait_task`.

## Outcome delivery surfaces share notification filtering

Pending replay (#627), batch alerts (#630) and HTTP outcome streaming (#631) were built on outcome rows at different times. In the combined relay every delivery surface — `GET /v1/outcomes`, `GET /v1/outcomes/pending`, `GET /v1/outcomes/stream` and `GET /v1/alerts` — returns only rows the task's effective `notify` mode selects for its terminal status, so a `silent` or owner-policy-narrowed task never alerts on any surface while its outcome row remains persisted and the task stays readable. Stale rows remain visible with `stale: true` on the pull surfaces that carry the flag; MCP subscription updates still suppress stale tasks. Urgency only affects batching on `/v1/alerts` and never widens the notify filter.

## A consented idle harness session resumes once per finished outcome, never by replay

**Context:** Session capability (#632) could prove a bound harness session was idle, and outcome replay (#627), notification modes (#629) and cancellation (#633) could say which finished work was visible and still actionable; none of them could start the one continuation turn that makes a finished delegation useful to a waiting owner session.

**Decision:** Resume is a separate owner opt-in on top of a binding, stored in `session_resume.json` as a consent snapshot (binding revision, harness reference and workspace) plus one ledger row per stable trigger `task-outcome:<taskId>`. The live engine attempts it once when it records a terminal outcome for a task in a consented session, and the owner may also call `POST /v1/sessions/{id}/resume-once` explicitly (which is the only retry path for restart-interrupted outcomes); there is no watcher. Only `stdio` adapters support the bounded `resumeSession` operation, and only an `accepted` reply matching the bound reference and workspace counts; `http` and `command` agents keep the pending-outcome fallback. Before claiming, and again after a live idle probe and before dispatch, the relay rechecks the binding and consent snapshot, the journal's cancelled/stale flags and cancelled lineage, the effective `notify` mode, relay tasks on the session, and probe identity, so busy, revoked, stale, cancelled and filtered outcomes never dispatch. Claiming persists `claimed`, then `dispatching` before the operation is sent, under a durable per-session-and-agent lease (with the trigger row as its dedup key), so racing deliveries collapse onto one row and at most one turn starts; a restart rewrites in-flight rows to `unknown`, and unknown submission status is never blindly replayed. Pre-dispatch refusals stay retryable `pending`, cancelled/stale/notify-filtered triggers stay `suppressed`, and the outcome is acknowledged only on an accepted continuation — every other state leaves it in the pending inbox for a manual ack or a fresh task. This supersedes the "no resume route exists yet" consequence in the harness-binding decision above; `canSteer` remains reporting only and active steering stays excluded.

**Consequence:** A consented session continues exactly once per finished task through the same outcome the delegator can already poll, acknowledge or stream, while a hint or notification alone still grants no execution and a Git checkpoint or task history alone still qualifies nothing. The Python relay has no resume surface and keeps the fresh-task fallback.

## Explicit opt-in steering applies one update to a busy session at most once

**Context:** Session capability (#632) reports `canSteer` only on an idle probe, and resume (#634) deliberately excluded active steering; an urgent question arriving during active work therefore queued in the inbox by default, which is safe but slow when the owner wants that one update delivered into the running turn.

**Decision:** Steering is a separate explicit owner opt-in on top of the same binding, never automatic. It requires every layer at once: the registry owner policy (`sessionResume.enabled` plus `canSteer` on a `stdio` agent), a steering consent snapshot (binding revision, harness reference and workspace) stored in the same `session_resume.json` under its own key, and a live busy probe reporting `canSteer` for the exact bound reference and workspace; `http` and `command` agents, an idle or unknown probe, and a missing layer never reach the adapter. The owner sends one bounded `steerSession` operation per stable `eventId`, rechecking binding, consent, policy and any associated `task-outcome:` cancelled/stale state before claiming and again after the probe. Attempts share the resume ledger and per-session-and-agent lease (key `steer:<eventId>`), persist `dispatching` before sending, and a restart rewrites in-flight rows to `unknown`, so steer and resume cannot race and unknown submissions are never blindly replayed. Only an `accepted` reply echoing the bound reference, workspace and `eventId` counts; an explicit `refused` and an `unknown` submission are terminal for that event id, cancelled/stale outcomes are `suppressed`, and pre-dispatch refusals stay retryable `pending`. Every non-accepted state returns `fallback: "inbox"` without consuming or acknowledging anything, the message is never stored or echoed, urgency is metadata only, and a duplicate delivery returns the stored row with `duplicate: true`. This supersedes the "`canSteer` remains reporting only" consequence in the resume decision above. The capability read is unchanged: it still reports `canSteer` for an idle capable session, so a busy steerable session reads `canSteer: false` there while the steer route's own busy probe succeeds.

**Consequence:** An urgent question during active work still queues by default, and the owner can permit exactly one supported steering action for it when all layers pass, with duplicate delivery, revocation, cancellation or staleness unable to cause another. The Python relay has no steering surface and keeps the inbox and fresh-task fallbacks.

## Session dispatch is delegator-bound, ledger-fail-closed and gated against races

**Context:** Integrated resume (#634), steering (#635), replay (#627/#631) and cancellation (#633) each checked ownership, consent, staleness and capacity at a different layer, leaving gaps a review of the combined stack found: a worker-supplied child session ID could select an unrelated consented session, a revocation or cancellation landing between the last check and launch could still start a turn, a malformed resume ledger could be silently treated as empty and overwritten, stale outcomes looked actionable on reconnect, capability `canSteer` disagreed with the busy-probe steering action, eight blocking MCP watches could starve ordinary HTTP requests, and a non-reading SSE client could hold a stream permit past expiry.

**Decision:** Resume now validates outcome trust before any adapter call: an owner-delegated outcome is trusted, and a worker-delegated child requires its parent task to be the delegator and the parent task's session to be the target session, otherwise automatic resume does nothing (no probe, no acknowledgement) and manual `resume-once` returns `403 untrusted_session`. Final binding, consent, outcome and relay-busy rechecks and the adapter launch run under one dispatch gate shared with consent and steering-opt-in changes, binding bind/revoke and task cancellation, so a change completing after the probe but before launch prevents the launch and leaves the attempt retryable `pending` (or `suppressed` for cancelled/stale outcomes) with no acknowledgement. The session ledger is strict: only a missing `session_resume.json` loads empty, while a malformed or unreadable ledger fails consent, opt-in, resume and steer calls with `500 session_ledger_unavailable`, leaves the prior bytes untouched, makes no dispatch, and refuses startup; restoring the valid ledger returns the stored row for accepted or unknown triggers, which are never launched again. Stale outcome rows are omitted from pending and SSE replay (whose payloads keep the same five fields) while remaining in legacy `GET /v1/outcomes` with `stale: true`, superseding the shared-filtering decision above for those two surfaces. Capability `canSteer` is true only for an active, non-revoked bound `stdio` agent with registry `sessionResume.enabled` and `canSteer` whose matching live probe is `busy` and reports `canSteer` (idle, unsupported, `http`/`command`, mismatched and unknown probes are false; a relay-busy session still computes it from the live probe), superseding the steering decision's idle-read consequence, and the separate steering opt-in is still required to act. For availability the HTTP pool reserves 8 ordinary workers plus 16 watch workers so blocking task watches cannot starve ordinary requests, and SSE writes are bounded by stream max age and a 2-second per-write deadline (capped by remaining max age) with the stream permit released at the deadline even if the detached writer is blocked on an unread socket.

**Consequence:** At most one authorized continuation or steering update still starts per trigger, but only for the delegator who owned the outcome, only while consent and binding still stand at launch, and never from a corrupted ledger, a stale replay row, or a capacity-starved or write-blocked client; every refused path keeps the existing pending-outcome and inbox fallbacks, and the Python relay is unchanged.

## Native manifest validation uses caller-supplied expectations

The native CLI checks a bounded manifest against the caller’s tag and commit, rejects duplicate JSON keys and duplicate or aliased paths, and hashes the exact input bytes. These expectations and the digest do not authenticate the manifest or its origin; later updater stages must independently establish release identity.

## Native release staging consumes shared consent

The owner-only native staging command consumes the Python-compatible consent under the same lock, then creates and verifies a private detached clone and receipt. Consent remains spent after a failure, so a retry requires a new interactive approval. Staging never activates the release or restarts a service.

## Native drain rehearsal requires independent staged proof

The native owner CLI can rehearse against a Python relay without installing an
update. It requires an independently supplied identity, a verified stage under
local state, consumed consent and the same source checkout and running revision.
This keeps admission changes bound to the release the owner staged and limits
release to a hold acquired or recovered by that invocation.

## Native source activation remains an internal primitive

Native source activation and rollback operate only on an exact journaled commit
in a clean canonical checkout, using an isolated local Git fetch from the
verified stage. The caller must hold the transaction lock and verify the stage
receipt, manifest and inventory before the source swap; the primitives do not
advance the journal or restart a service. The revision and owned admission
barrier must be proven after a restart before activation can be finalized. No
native activation command is exposed until that orchestration is implemented.

## Native service boundaries keep environment values private

The package updater inspects one supported per-user systemd unit or launchd
job and returns only its kind, label, path, port and definition digest.
The restart boundary rechecks that digest, refuses root, and runs only the
fixed per-user manager commands; callers must first establish quiescence. Unit
and property-list environment values are validated but never added to the
receipt or transaction journal. Unsupported definitions fail closed.

## Incompatible upgrades snapshot before activation and restore on rollback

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

## Update seams join by manifest digest, unsigned offers store nothing

Context: lanes A/B/C/D landed in parallel with three different identity
namespaces (Lane A signed-payload digest, Lane B notice/approval keyed by
that digest, Lane C native binding `identityDigest` from the legacy #697
release identity). Decision (integration E): the signed-metadata check
(CLI and console share `run_signed_check`) downloads only the
`agent-relay-release-metadata.json` asset, verifies it with Lane A, and
stores host-platform candidates; unsigned listings store nothing. Lane C
authorizes activation by joining its binding to the Lane B store on
manifest digest + target commit and requiring
`approval_for_activation`; the binding's legacy digest is never the
approval key, and approved `dataSchema`/`readsDataSchemas` come from the
joined signed candidate. With no notice store present the legacy #697
consent path stays authoritative; once a store exists, approval is
required and fails closed by named error. Consequence: one approval
record governs notice, staging, and activation, and the temporary
unsigned-offer and read-only adapter seams are removed.

## 2026-12-24 — Controlled release feed/clock are test-only (E2)

The controlled feed (`AGENT_RELAY_RELEASE_FEED_DIR`), clock
(`AGENT_RELAY_RELEASE_NOW`) and delay hooks exist so real CLI/console
processes can be acceptance-tested. They are honored only with an
explicit fixture trust file and no worker/team/task environment;
otherwise the feed refuses and production defaults (GitHub HTTPS,
compiled trust, system clock) apply. Consequence: acceptance gains
real-process evidence without weakening production verification, and a
misconfigured environment fails closed instead of silently fetching.

## 2026-12-24 — Snapshot unless read and write schemas match; required snapshots and committed transfers fail closed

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

## Session authority follows the whole delegation chain and reserves the session

**Context:** A review of "Session dispatch is delegator-bound, ledger-fail-closed and gated against races" (#655) found that checking only the parent's session let a worker plant a child in another session and have that child delegate a trusted grandchild there; that task admission and queue drain do not take the dispatch gate, so a task could start between the idle check and the resume; and that an unreadable `harness_sessions.json` loaded as empty, restarting revisions and dropping other bindings on the next save.

**Decision:** A worker-delegated outcome is trusted only when every ancestor up to the root, read from the journal, is in the target session; this supersedes the parent-only rule above. The final idle check reserves the session in engine state until the adapter answers: tasks are still admitted, but that session's stay `queued`. A global lock was rejected because it would stall all admissions behind one adapter call. The binding store follows the ledger's rule: only a missing file is empty, anything else returns `500` and is left untouched.

**Consequence:** A missing or cross-session ancestor keeps the outcome in the inbox. A same-session task can wait up to the adapter timeout. A damaged binding store needs manual repair or removal before any binding call works again.

## One old release does not fail an update check, and a bad signature always does

**Context:** The checker verified every signed release in the feed and stopped at the first rejection. A feed keeps its old releases, so one expired or already installed release hid a newer one, and an up-to-date install reported a failed check.

**Decision:** Rejections made after the signature check that only mean "no longer on offer" skip that release and report the reason. A signed, unexpired release that is not newer means the install is up to date. A bad signature, an unknown key, malformed metadata or a reused sequence still fails the whole check, and so does a feed with nothing but skipped releases.

**Consequence:** Tampering and a frozen feed stay visible. A retired signing key must stay trusted until its releases leave the feed.

## Team messages and artifact reviews keep two stores behind one inbox

**Context:** #531 proposed moving artifact comments into the relay's message table and turning the artifact page into a proxy. The parts readers needed have landed since: `/v1/inbox/*` and the `get_inbox`, `claim_inbox`, `ack_delivery` and `release_delivery` tools return deliveries from both surfaces, each naming its surface and source, and a reply in an artifact thread reaches the addressed agent once.

**Decision:** Keep the team database and the artifact files as separate stores, and merge them only in the inbox. The proxy, the dual write and the store cut-over are dropped.

**Consequence:** An artifact can be reviewed while the relay is down, and the artifact page never needs relay access. The Python and Rust artifact stores both stay, so a change to delivery rules must be made in both and in the team store.

## The Rust relay runs on macOS and Linux, and retiring Python ends native Windows support

**Context:** #471 asked whether the Rust rewrite should be Unix-only and how many programs it should ship. The packager and the native service installer accept only macOS and Linux, the Rust artifact service does not compile elsewhere, and file ownership checks, service control and the update path all rely on Unix facilities. The Python relay still has Windows branches for finding git.

**Decision:** The Rust relay supports macOS and Linux only. It stays two programs: `rust/relay` for the relay, CLI and MCP server, and `rust` for the artifact service. The Windows branches stay in the Python relay until it is retired, and are not ported.

**Consequence:** Windows users need WSL once Python is retired, and the release notes for that version must say so. #698 tracks the remaining cut-over in place of #471.

## An MCP session never mentions a release

**Context:** "Scheduled checks only offer release metadata" (D023) let MCP initialization tell a client once about a new version. #721 asks for the opposite: an update notice must never reach a coding agent, because an agent that learns of a release may act on it or spend a turn on it.

**Decision:** MCP initialization reads no release cache and says nothing about releases, in Python and in Rust. The owner learns of a release from a terminal, the owner console or an explicit `check_updates` call. This supersedes that part of D023; the scheduled check still only stores metadata and never installs. It also supersedes D028, because starting an MCP server no longer reads the notice cache.

**Consequence:** The offer that `--cache-offer` stores has no reader. The option stays while installed timers call it, and goes with the timer (#698).

## Local event subscriptions reuse the journal and stay on one machine

Delegators already receive durable task outcomes, but observers had no scoped way to watch a task, workflow, team or project without polling. Native Relay now records runtime `task.*` events from journal transitions, auto-subscribes the submitting conversation for the task lifetime through final delivery, and accepts explicit owner subscriptions with session leases or opt-in persistence. Callers may publish only bounded `custom.*` events; payloads are stored as data and never executed, and no model is called. Runtime event IDs stay reserved, a reused custom event ID stays with its publisher, a worker can publish only into its own task scope, and a restart emits `task.interrupted` for tasks the journal recovers. Project subscriptions match events that carry `projectId`; task events carry the project of their task (D150). Consequence: a single machine needs no extra setup, existing outcome reads stay unchanged, and federation can later forward these same authorized event records.

## Device trust uses owner-confirmed pairing and peer HMAC, not network location

Two Relays that the owner controls need to recognize each other without treating reachability as identity. Each daemon keeps its existing stable `device-id`, offers a short-lived single-use nonce, and stores a shared secret derived from that nonce. A confirmed device ID cannot be overwritten by a later pair. Each owner confirm marks only the local side; `remote_confirmed` is set only when the other device presents a valid peer MAC to `/v1/peer/confirm`. Later peer calls authenticate with `Authorization: Peer device:unixTime:hmac` over method, path, body and a timestamp within 60 seconds. Permissions and project scopes are stored per peer, and revocation fails closed. Pairing accepts loopback and private addresses, including Tailscale CGNAT, and refuses public hosts. Consequence: a single machine still needs no setup, this path has no public entrance, a reachable stranger cannot speak as a paired device, and pairing still assumes the private path does not expose the nonce.

## Peer delivery stores outbound rows with local events and deduplicates before ack

A paired peer can disappear after accepting a record, so each origin keeps an outbound row with a stable origin and event ID, a per-stream sequence, and bounded backoff up to 30 seconds. The receiver stores the event first, then inserts a receipt and acknowledges; a failed store returns an error so the sender retries, and a replay is a duplicate only after that receipt exists. The event `origin` must equal the authenticated peer, and the stored row keeps that origin. Permissions are rechecked before send and receive, a hop list stops forwarding loops, acked outbound rows expire after 7 days, handled receipts after 30 days, and a full outbound queue returns `storage_full` rather than dropping silently. Direct peers must overlap online; there is no third-device forwarder in this milestone.

## The accepting Relay is the only writer of a remote task

A delegating peer stores a submission ID and a read-only projection. The Relay that accepts execution owns status, records that submission when the task is accepted, and is the only cancel target. Stored submissions are keyed by submitting peer and request ID, and the engine receives a peer-scoped request ID. Cancel requires `tasks.cancel` and is accepted only from the peer that submitted the task. Retrying a pending request ID resends to that owner; retrying an accepted ID returns the existing submission. A timeout leaves the projection pending or stale and never starts a second execution or transfers ownership. A received task event updates the projection only when its origin is the owning peer. An accepted completion stays completed if a cancel arrives later. There is no automatic failover.

## Workspace reads stay on demand and fall back to the durable inbox

A returning owner needs connected devices, pending counts, and stale remote work without a background model turn. `GET /v1/workspace` reports those counts on demand. Missed updates are grouped by task or stream, each item keeps its event ID, and notification preferences can hide a group without deleting the record. If the harness has no push support, the durable inbox is the delivery path and the harness decides resumption.

## A native update always needs an approval of the exact release

**Context:** "Update seams join by manifest digest, unsigned offers store nothing" kept a fallback: without a notice store, `prepare-native` and `apply-native` went ahead. Nothing on that path asked the owner anything, so a package could be installed with no consent at all. #721 requires that with no approval nothing is downloaded, paused, installed or restarted, and #722 that only direct local owner approval authorizes download and staging.

**Decision:** `prepare-native` and `apply-native` refuse with `not_approved` unless the notice store holds an approval of this exact release for this installation. This supersedes the sentence "With no notice store present the legacy #697 consent path stays authoritative". No option skips the approval. `status-native` and `recover-native` need none, so a transaction prepared by an older version can be cancelled but not activated, and an interrupted update can always be finished.

**Consequence:** A native update needs signed release metadata, a hand-installed package included. While the compiled trust store has no key, no release can be approved and so none can be installed with these commands.

## One Rust effective view describes an agent

**Context:** Agent identity and adapter facts were assembled where each reader needed them, so later connectivity work risked drifting from the listing semantics clients already see.

**Decision:** `agent_view::effective` in the native relay is the single effective view of an agent: declared `harness`/`provider`/`model` identity (never inferred from command, args or env), adapter, cancellation, limits, policy, sessions, roles and launchability. The legacy `GET /v1/agents` listing is unchanged for legacy agents and adds `harness`/`provider` only when declared. Capabilities describe what an adapter can do and never grant permission.

**Consequence:** Later work consumes this view and the owner-only `GET /v1/agents/{id}` detail route instead of re-deriving identity or limits, and a semantics change lands in one place.

## Harness setup discovers locally and writes only on owner confirmation

**Context:** Provider-backed Pi and OpenCode profiles declare `harness`/`provider`/`model` identity (see "One Rust effective view describes an agent"), but creating them by hand invites invented providers, stored credentials and accidental edits to an existing registry.

**Decision:** `agent-relay setup --configure` in the native relay finds only regular executable `pi` and `opencode` files on `PATH` by metadata, shows agents already declaring a harness first, and runs nothing during discovery. A harness catalog runs only after the owner agrees to configure that harness, uses only its documented list command with a bounded timeout and output cap, never sends a prompt or reads credential files, and falls back to manual provider/model/command entry on failure or absence. Declining any harness, declining or reaching EOF at `Save these profiles? [y/N]`, or re-selecting an already-declared harness/provider/model/workspace writes nothing. A yes writes atomically at mode `0600`, preserving existing JSON keys, registrations and roles and never modifying an existing agent; generated profiles carry no roles. It resolves the same registry as `serve` (named, existing user, existing checkout, else new user), so saving never creates a higher-priority user file that hides checkout-registered agents, and catalog timeout bounds both the child and draining its stdout, killing the harness process group when a descendant keeps the pipe open.

**Consequence:** Onboarding can discover what is installed without trusting PATH beyond the two named executables at the moment of the catalog call, and a mistaken or aborted run leaves the registry byte-for-byte alone.

## Readiness is recent evidence, never a background probe

**Context:** Connectivity work needs to say whether an agent can be used, but a listing that probes executables, networks or providers on every read would be slow, inventing confidence for HTTP agents, and could run model turns or refresh credentials nobody asked for.

**Decision:** The native relay reports readiness only from evidence it already has: a local launchability check, the last finished execution under the same launch-config fingerprint, live engine/HTTP capacity, or the explicit owner `POST /v1/agents/{id}/check`. For Pi that check is the documented `auth check --json --no-refresh` only. Evidence expires after `AGENT_RELAY_READINESS_TTL_MS` and a registry reload discards it.

**Consequence:** `unknown` is a normal answer for HTTP agents and for authentication, an executable alone never claims sign-in, and no readiness read can spend a model turn, refresh a credential, or grant permission. Later connectivity work consumes this evidence instead of probing.

## Cancellation and communication limits are stated, not implied

**Context:** Cancellation already differed by adapter (process signal for local workers, request-only for HTTP) and team dispatch already degraded for `communication: none`, but neither limit was visible before dispatch, and a cancelled HTTP task gave no sign that the remote request could still be running.

**Decision:** The effective view carries explicit `cancellation` notes and a `communication` object (`mode`, `teamMessaging`, `livePush: "unknown"`, `credentials` as a kind only, never a value). Local cancellation is confirmed only after the process group is reaped; HTTP cancellation is `request_only`, unconfirmed, and marked `remoteRequestMayStillRun` on the task. Cancelling an HTTP caller frees the caller at once, but the adapter holds its capacity slot until the request thread finishes and drops the late reply. HTTP adapters receive no worker or owner credential; local workers get a scoped task credential. Team views surface `communicationCapabilities`, `communicationDegraded`, and warnings before dispatch. There is no remote kill endpoint and `livePush` is never claimed from configuration.

**Consequence:** A reader can tell before dispatch whether editing work will be refused or run degraded, and after a cancel whether termination was actually confirmed. The legacy `/v1/agents` listing is unchanged.

## Continuation discovery offers fresh first and never exposes a harness reference

**Context:** D088 identifies a bound harness session by a live probe, D094 resumes a consented idle session once per finished outcome, and D095 steers a busy session only by explicit opt-in. A caller choosing between a fresh task and a resume had no workspace-scoped way to discover which relay sessions could resume, and any listing that echoed the stored harness reference would hand callers an identifier they must never hold.

**Decision:** Owner-only `GET /v1/sessions/continuations` lists, for one agent and one canonical workspace, the fresh choice first and as the default, then relay sessions with an owner binding for that agent and workspace computed through the existing supported, ambiguous, relay-busy, consent and probe checks. `POST /v1/sessions/{id}/continuations/resolve` accepts only `new` or the opaque `resume:<sessionId>:<agentId>:<bindingRevision>` target for the current binding and reports the same state as a failure reason. Neither route returns a harness reference, starts a turn, creates a task or mutates state, and neither resumes or steers: acting stays with the existing `resume-once` and `steer` routes. `canSteer` is reported separately from `canResume`.

**Consequence:** Callers distinguish starting fresh from resuming by an explicit target tied to a binding revision, bindings outside the requested agent or workspace are invisible rather than merely marked unavailable, and the existing capability, binding, consent and steering contracts keep their meanings.

## Diagnostics separate caller, daemon and worker, and never act

**Context:** A failed delegate can mean the caller never reached the relay, the daemon is unhealthy, the MCP server is stale, or the worker cannot run — and each needs a different fix by a different party. Client helpers that autostart a relay on a missing token also blur "cannot connect" with "will not connect".

**Decision:** One report, shared by `agent-relay diagnose` and MCP `get_relay_status` with diagnostic arguments (no new tool; `{}` keeps the plain status), layers caller connectivity (authenticated `/v1/agents`, which waits for no store), daemon health (unauthenticated `/healthz`, plus the #852 version evidence), one worker's readiness, effective capabilities and identity, and the installed service with its state folder, log and the version that a rollback brings back. The diagnosis carries a stable `reason`, a safe `nextAction`, `ownerInputRequired` and `retrySafe`, with worker problems overriding `mcp_stale`. Probes are direct bounded loopback requests: diagnostics never starts or restarts a relay, creates a task, retries a submission, stores credentials, or echoes a token, command, args, env or URL. An unreachable caller claims no daemon health; `--check` is the existing explicit non-inference Pi auth check.

**Consequence:** A calling agent can name the failing layer and the safe next step, ask the owner only for owner-owned fixes (token, executable, cwd, sign-in in the harness), and reconnect a stale MCP itself instead of restarting anything.

## Protected release preparation requires independent trust and package inventory

The standalone signing tool can self-check using the public key it just derived,
which does not establish approval, and a signed archive digest alone does not
prove the native files match the manifest consumed by activation. The protected
manual entrypoint therefore requires an independently approved trust input and
checks the staged archive's complete native inventory and checksums against the
manifest before signing. It returns the verified staged bytes locally and does
not publish. Runner protection, release approval and first trust provisioning
remain maintainer responsibilities.

## ACP initialization uses a minimal stdio client over existing serde_json and trusts only advertised capabilities

**Context:** The native relay needs a proven ACP client boundary before any slice launches a real agent, and the protocol's optional capabilities are easy to over-claim from absent fields. Evaluating the official `agent-client-protocol` `5.10.0` showed its unconditional `serde_json/preserve_order` feature changes canonical JSON key ordering across this crate and breaks checked digest contracts.

**Decision:** Do not add `agent-client-protocol` to `rust/relay/Cargo.toml` while it enables `serde_json/preserve_order` for the package. Prove ACP v1 `initialize` over local stdio with a minimal hand-written client in `rust/relay/src/sessions/acp_client.rs` using the existing `serde_json`. It sends protocol version `1`, rejects any other negotiated version, maps every optional agent capability to `Unknown` unless the reply advertises it (`true` for flags, an object for session/options/auth capabilities), and leaves missing, `null` and explicit `false` values `Unknown`.

**Consequence:** Later ACP slices can build on this framing and capability contract without a new dependency. Adopting the official SDK requires isolating it or making its `serde_json` features optional so the relay's canonical JSON ordering stays unchanged. Session setup, prompts, real agent launch, unstable features, draft protocol v2 and UI remain out of scope until their own slices.

## Projects are owner-scoped identities in the existing workspace store with an optional parent link

**Context:** #1005 needed nested projects without adding a second workspace database, role presets or implicit sharing. Existing team data lives in `teams.sqlite3`, and projects must outlive restarts while keeping older flat rows readable.

**Decision:** Projects are rows in `teams.sqlite3` keyed by a stable ID (caller-supplied or generated), scoped to the local `owner`, with `name`, optional `parent_id`, and timestamps. Owner-only routes create, list, read, rename and move them. Reads compute a display path from the parent chain and return the IDs along it. Moves reject self-parenting, descendant cycles and parents owned by another scope. Flat `projectId` values already present in `events.sqlite3` or `peers.sqlite3` stay readable as legacy root projects and usable as parents without rewriting those stores. Nesting is a display placement and grants no permission.

**Consequence:** Later project participants, decisions and composer views reuse these stable IDs and parent paths. A project cannot grant a participant access to a parent or sibling, and no new agent tools are introduced by placement.

## Project participants are explicit memberships with project-scoped credentials and references

**Context:** #1009 needed projects to move between empty, solo, peer and team use without a lead or team role, and without rewriting history or inheriting team access. Removing a member has to stop later reads and deliveries.

**Decision:** Membership lives in `project_participants`; adding a member mints a hashed project-scoped credential in `project_credentials`, and removing deletes both rows without touching decisions, threads, authors, links or deliveries. A credential reaches only its own project's read and inbox routes. The owner sends explicit project deliveries to one or all current participants. Team runs and sessions are attached as `project_links` references only: linking validates the referenced ID, grants no access to it, and does not alter team execution, dispatch, messages or permissions.

**Consequence:** Membership changes preserve existing record IDs and wording. A removed member's old credential is refused on project and inbox reads, broadcast deliveries exclude removed members, and separately authorized team access still works when project membership is removed. No sibling, parent or linked resource becomes implicitly visible.

## The time limit stops new work, never the owner's answer

**Context:** A team run has one hour by default. The owner closes everything and answers the next day (#1060). Relay refused that answer, and an answer within the hour was stored without telling anybody.

**Decision:** After the limit, only the owner's answer to an open question passes. That is an answer to a recorded user question, or a reply with the owner credential to an open request. The owner and the lead share that credential, so Relay cannot tell them apart. An answer to a user question goes in its exact words to the lead's inbox, because only the lead can ask one, and it starts nobody. A reply goes to the worker that asked. It would change nothing if it started nobody, so a reply given after the limit may start that worker when it is idle. The request ID of that start is derived from the reply, so one reply starts at most one run, also after a restart. New assignments, dispatches, questions and other messages stay refused, also when they are attached to a reply. A closed run takes the answer too (D156).

**Consequence:** A reply acknowledges the request for the participant it was addressed to, also when the lead answers in its place, and `agent-relay team ack` does so without a reply. So a handled message starts no further run. A reply given before the limit to a worker that runs past it waits in the inbox and starts nobody after the limit, so an upgrade does not start old teams again. The run that a late reply starts can read, acknowledge and return its result, but it cannot send messages after the limit. The message limit still applies to replies.

## Rust updates only a native package

**Context:** Rust had two updaters. One could only update a Python checkout: it looked for `src/server.py`, the Python updater and the Python service in the target. The other updates the native package. Every change to releases had to hold for both (#1061).

**Decision:** Only the package updater stays. The 17 `agent-relay release` commands that inspect, approve, stage, drain, activate or recover a checkout are gone. This supersedes "Native release staging consumes shared consent", "Native drain rehearsal requires independent staged proof" and "Native source activation remains an internal primitive". The Python service keeps its own updater until that service is removed.

**Consequence:** Rust cannot update a checkout. The Rust server still stays closed while a transaction of the Python updater is open. `recover-native` refuses such a transaction, changes nothing and, like `status-native`, names the Python command that finishes it.

## Work joins its project by the folder it runs in, and the project grants nothing

**Context:** #1064 needed work to belong to a project without anyone linking it. Relay knows the folder of each task before it starts.

**Decision:** A child task that names no folder takes the project of its parent, and a team task takes that of its run. Otherwise the longest known project folder that covers the task's folder wins, then the main repository of the folder, which becomes a new project when it has none. A known folder that is a repository covers only that repository, so a repository, worktree or submodule inside it has the same project whichever ran first. Any other known folder covers everything in it. A folder outside git has no project. `project_folders` maps folders to projects and `run_projects` maps runs to projects, both in `teams.sqlite3`. A run has its own table because an older Relay inserts into `runs` by position. History stores the project ID and never the folder (D001). The lookup runs before the engine lock with a limit of one second. A refused submission creates no project: Relay creates one only after every check has passed, outside the lock, and then checks again. A team dispatch is authorized before its lookup. When the lookup fails, the task starts without a project and the log names the task and the reason, without the folder. The owner can name a project for a task and can move a folder. Work that already joined keeps its project.

**Consequence:** A project sorts work and changes no permission, limit or policy. A paired device gets the same task events as before, and an event names its project only to a device that lists it.

## Relay has no public entrance

**Context:** The Funnel doorway was the public entrance for cloud clients. It never worked with the client it was meant for, because ChatGPT accepts only OAuth or no sign-in and the doorway needs a fixed key (#548). Its filter sent the text of a task to an outside model with an API key, and [STANDARD.md](../STANDARD.md) says that Relay needs no model key and no model calls.

**Decision:** The Funnel doorway is gone, with its probe, its filter, `POST /v1/doorway-tasks`, `agent-relay doorway-pin` and `AGENT_RELAY_DOORWAY_STATE` (#1067). This supersedes "Validate the Tailscale Funnel route without publishing Relay", "Pin native workers for public requests", "Run public ingress without the state owner's identity", "Rotate connector identity and retain archived request IDs", "Screen properties of open-ended tasks with TypeSafe Jev" and "Explicitly grant screened task text separately from fixed jobs". The doorway lab on loopback and the owner console stay. The code is in the history at `3947264c`.

**Consequence:** No cloud client can reach Relay. #544 keeps the goal. An entrance comes back when a named client can sign in to it in a real test, no task text goes to a model for a check, and a remote job cannot read or change more than the owner approved. A task that the doorway had queued during an update ends as `failed` with `doorway_removed`, because a normal run would have neither its pin nor its extra read limits. Relay does not read or delete the files in `~/.agent-relay/funnel-doorway`. They can hold task text, so the owner can delete them.

## One function changes the state of a task

**Context:** When a task changes its state, five things follow: the history, the team, the stored queue, the access to results and everybody who waits. `tasks/engine.rs` did this by hand in seven places, and one of them forgot three (#1074). Cancelling a task also forgot the children that an update held in the stored queue.

**Decision:** `Engine::admit` takes a task in and `Engine::change_state` is the only way to change its state. It knows which states can follow each other, writes the state and does all that follows. A task that ended cannot change again. `TaskData` can be read everywhere, but only `task_state.rs` can write it, so a second place does not compile.

**Consequence:** Whatever must follow a change of state belongs in `change_state`. Only an end wakes the callers that wait, because they wait for the end. This also holds for a task that an update holds back: `wait_for_end` treats it as open until it is cancelled, refused or ended (#1076). Relay makes room by dropping the results that ended first, so a reader still finds a long task that has just ended. An entry in the stored queue is not a task yet: it keeps its own states in `tasks/intake_queue.rs`, and `Engine::cancel_stored` cancels it. Nothing waits across a restart, so `Journal::open` still records unfinished work as `interrupted` by itself.

## One command installs, updates and takes over the relay

**Context:** Three shell scripts installed the relay, each with its own service text. None of them could replace a running relay, and a relay that was switched from Python had no way forward at all (#1066).

**Decision:** `agent-relay install` decides from what it finds: nothing, an installed Rust relay, a switched one or a Python one. `scripts/install-service.sh` only builds the checkout and calls it. A replacement runs through the transaction of the package updater, which also journals a changed service definition, so a failure restores the program and the definition together. After a crash the next `install` or `uninstall` finishes the update when the new relay already answers, and undoes it otherwise. An update lets no task start, so to undo it the installer stops the service itself. It leaves a relay alone that reports running work. A definition is on disk at every step, and `uninstall` removes it last, so a command that was cut off can run again. A typed `yes` of the owner in a terminal approves a build of the owner's own checkout. This extends "A native update always needs an approval of the exact release": a signed release still needs its own approval, and `apply-native` cannot apply a checkout build. The service text has one writer, for launchd and systemd, for the relay and the artifact service, and the same code recognises what earlier installers wrote. This supersedes "The release-check timer can migrate independently of Relay services" and "The installer writes one command into the per-user bin directory".

**Consequence:** A new Python service cannot be installed any more. After the takeover of a switched relay, `switch-back` is not possible, and the old service files are in a backup folder in the state folder. A build with uncommitted changes names no commit, so it cannot be installed.

## Relay orders only a service that comes from the definition it read

**Context:** launchd labels and systemd units belong to the user account, not to `HOME`. A program or a test with another `HOME` could stop the owner's real relay by its label (#1066).

**Decision:** One function gives orders to launchd and systemd. Before it stops, starts or restarts a loaded service, it asks the service manager which file that service comes from. When that is not the file Relay read, it refuses and changes nothing. A debug build reaches no real service manager.

**Consequence:** No caller can forget the proof. A service that was loaded from another path has to be removed by hand.

## A relay that is stopped ends the workers that it started

**Context:** On macOS a stopped relay left its workers running. They kept editing files and spending tokens, and the next relay showed their tasks as interrupted.

**Decision:** On `SIGTERM` and `SIGINT` the relay starts no more work, sends `SIGKILL` to the process group of each worker that it started, and exits by the same signal. It waits at most one second for a worker that is just starting. It records nothing: the next start marks those tasks `interrupted`, as after a crash.

**Consequence:** The relay stops only process groups that it started itself and still tracks. After a `SIGKILL` or a crash of the relay, a worker can still run on.

## One list holds every question to the owner, and the first answer counts

**Context:** Only the lead of a team could ask the owner. A worker without a team had nobody to ask, an answer could not be found later, and the owner needed an agent to give it (#1071).

**Decision:** `user_questions` and its events in `teams.sqlite3` stay the one store, also for a question without a team, whose event has an empty run ID. `decisions/mod.rs` is its only writer, and the status, the console and the list read through it. The added columns can be empty, so an older Relay keeps working on the same file and its questions are in the list again after an update. A worker asks and reads only in the project of its task, and has at most five open questions. In a team only the lead asks (D057). Only the owner's credential records an answer, in its exact words, which need not be one of the choices. The first answer counts, and a second one is refused and shows the first. The command marks an answer as the owner's own only when it runs in a terminal, and the page always does (D160). Over MCP, `request_decision` asks and reads one question, and `settle_decision` records what the owner said in a chat. A worker has only the first. It needs it because the sandbox of some harnesses keeps a shell from reaching Relay. Relay believes the `by` of a caller with the owner's credential, so both tools send the name of the MCP client, never `owner`, and take no argument for it. Every answer that is not marked as the owner's is shown as reported, and none approves something protected (D116). Relay starts nobody because of an answer (D001).

What happens around an open question:

- Closing a team keeps it open, and the answer still goes to the lead's inbox.
- The end or the cancellation of a task keeps it open in the project of the task.
- Moving a folder keeps it in the project in which it was asked, like other work (D150).
- A restart keeps it, and a wait of the owner goes on, while the credential of a worker ends with its task.

**Consequence:** Agents run as the owner's user, so one that reads the owner's token or opens a terminal of its own can still pass for the owner. So does a worker in Codex without the `env_vars` line of the printed registration, because Codex then hides from Relay that it is one. An update does not add that line to `~/.codex/config.toml`. A wrong answer is corrected with a new question. The same words from the same task are a repeat, also after the answer, so a worker that was cut off gets the answer and the owner is asked once. From anybody else, and from a later task, they are a new question, because an old answer never counts for a new question.

## Relay is one program, written in Rust

**Context:** Relay was written twice, in Python and in Rust. Every change had to be made, tested and explained twice, and an agent had to find out which program a file belongs to (#1067).

**Decision:** The Python service is gone, with its updater, its timer, its page for artifacts, the switch and its tests. Relay is the program in `rust/relay` and the artifact service in `rust`. The version is in `rust/relay/Cargo.toml`. What Python wrote still opens: tasks, teams, settings, artifacts and the history of workflows. A relay that was switched from Python is still taken over by `agent-relay install`. Until 1 March 2027 `src/server.py` and `src/mcp_server.py` stay as messages for people whose service or client still starts them. Someone who still runs Python switches once from commit `3947264c`, which still has the service and its switch. One command, `python3 scripts/verify.py`, runs every check, and CI runs the same one.

This supersedes "A worker's MCP channel is a per-task file, and a read-only team token reaches only the message surface", "prepare-activation proves the checkout against the stage receipt's source commit", "The release notice cache serializes whole transactions behind a private sibling lock", "Non-POSIX notice caches retain atomic writes without transaction serialization", "The release-check timer's units carry no relay environment", "Service inspection validates the executable the manager launches", "The update check runs when the session loads, and the last attempt is a record, not a log line", "A running MCP server says when the install changed under it, and never restarts itself", "Systemd environment inspection preserves logical directives", "Fresh instructions keep their original bound and invalid commit metadata stays unknown", "The local commit reader supports full SHA-256 IDs too", "Every write to a live task dict holds LOCK" and "An evicted workflow run keeps its requestId so a replay never repeats its work". A worker gets its team credential in its environment and uses `agent-relay team` or `agent-relay mcp`. What a read-only team task may reach stays as it was: its own team view, messages, inbox and acknowledgements. The relay still refuses it with `team_owner_token_exposed` when the relay's own environment holds the owner token. `executions.lock` does what `teams.lock` did.

**Consequence:** There is no way back to Python after the update from main. Native Windows, HTTP adapters on another computer or behind `https`, a period after which finished tasks are deleted, and the settings for the number of steps, items, stored runs and bytes of output are gone.

## Rollback swaps the running version with the one before

**Context:** An update deleted the old program when the new one answered. A fault that showed up an hour later had no way back (#1066).

**Decision:** Relay keeps exactly one other version: the programs that the last install, update or rollback replaced. `agent-relay rollback` installs it through the same transaction and health proof as an update, and the version that ran becomes the kept one. So two rollbacks in a row end where they began. Data is copied and restored only when the two versions store it in different shapes. Then each side keeps its own data, and the command says before the typed `yes` what is lost and how old the copy is. The copy that a rollback sets aside is the only one of the work in it. `install` names that work before the `yes`, an update that asks nothing refuses, and `uninstall` keeps it. That copy comes back also when both versions have the same shape. A program is known by its digest, so the kept version has the right name when another build ran on the data last. The number of the shape rises only when the last release cannot work with the new tables: a column that an older version ignores keeps the number, because a rollback would otherwise lose work for nothing. A rollback may start without release approval, as the owner already ran that version.

**Consequence:** A second program stays on the disk, and after a change of the data shape a copy of the data too. 0.4.0 has no `rollback` command, so the command prints the full path of the program that can undo it.

## One state folder, one list of stores and one relay

**Context:** A relay started by hand, an installed one and a switched one each had their own state folder, and `agent-relay mcp` started a relay of its own when the installed one did not answer. Work could end up in two histories. The snapshot of an update held two of the databases (#1066).

**Decision:** The default state folder is `~/.local/state/agent-relay` for every relay. An installed service keeps the folder in its definition. Without a service, the folder of an earlier default that was started last is used when it exists, and `serve` names its folder when it starts. While a relay service is defined, `agent-relay mcp` waits for it and starts nothing. `stores.rs` names every file and folder that Relay writes its work to. Tests fail for a name that is used elsewhere, for a table that is missing from the recorded shape and for a changed table without a new number.

**Consequence:** When the installed relay is broken, agents get an error that names `agent-relay diagnose` instead of an empty relay. Two folders with history are not merged: the one that was used last wins.

## A page session reads the status and the teams, answers questions, and does nothing else

**Context:** A person who works alone with agents saw nothing in a browser. The team board asked for the owner token, which then lived in the browser, and an answer needed a copied ID in a terminal (#1086).

**Decision:** The running Relay serves one page at `/`, and the team board opens from it. `agent-relay open` asks for a code with the owner token and opens the page with the code after the `#`, which a browser sends to no server. The code works once, for one minute. The page removes it from the address and trades it for a session that lives in the memory of Relay and in the storage of that tab, for twelve hours or until Relay restarts. Relay treats the session as the owner on the routes that `session_may` in `page.rs` lists, and answers `403` on every other one. The session travels as a bearer token, so there is no cookie and another site has nothing to send along. A request may name Relay's own address as its origin, because only these built-in pages run there. Every other origin still needs `AGENT_RELAY_ALLOWED_ORIGINS`. The page shows what `GET /v1/status` says and computes nothing of its own.

**Consequence:** A new view for the page means one more entry in that list. No entry may start work, change agents, approve an update or make keys. While the browser starts, the code is in the arguments of that program, so another program on the computer could read it and be first. Then the page says that the code was used.
