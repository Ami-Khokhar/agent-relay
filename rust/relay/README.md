# Native Rust relay client

Opt-in Rust CLI for the local Agent Relay service (issue [#564](https://github.com/Ami-Khokhar/agent-relay/issues/564)). It complements the existing Python client; it does not replace or install it. The executable is named `agent-relay`. Supported platforms are Unix systems; token file ownership checks use Unix facilities.

## Build and check

From this directory:

```sh
cargo build --locked
cargo test --locked
python3 tests/parity.py
```

The parity test expects the relay test helpers in the repository (`test/relay_helpers.py`), Python, and a working Cargo build at `target/debug/agent-relay`. It exercises selected live API calls, offline inspection, worker-context refusal, MCP tool listing, task delegation, and bound-worker MCP.

## Configuration

Set `AGENT_RELAY_URL` to an HTTP origin using a numeric loopback IP address (`127.0.0.1` or an address in `127.0.0.0/8`, or `::1`) and provide `AGENT_RELAY_TOKEN`, or configure `AGENT_RELAY_TOKEN_FILE`. The default URL is `http://127.0.0.1:43124`. The token file defaults to `~/.config/agent-relay/token`; it must be a regular file owned by the current user with no group or world permissions. The legacy `A2A_RELAY_*` names are also accepted. The client rejects hostnames such as `localhost` and non-loopback URLs, and does not follow redirects.

Owner API commands are unavailable when `AGENT_RELAY_WORKER_TOKEN`, `AGENT_RELAY_TEAM_TOKEN`, or `AGENT_RELAY_PARENT_TASK_ID` is set.

## Run the native daemon

The Rust daemon is a separate, opt-in service. Build it, then launch `serve` with its own registry and state directory. This example creates a private temporary directory, generates a token, and uses `/bin/echo` as a local command agent. Keep the shell open while the daemon runs; the exported variables let a second shell configure clients for this daemon:

```sh
cargo build --locked
RELAY_DIR=$(mktemp -d)
chmod 700 "$RELAY_DIR"
RELAY_TOKEN=$(openssl rand -hex 32)
printf '%s\n' '{"agents":[{"id":"echo","command":"/bin/echo"}]}' > "$RELAY_DIR/agents.json"
export AGENT_RELAY_HOST=127.0.0.1
export AGENT_RELAY_PORT=43125
export AGENT_RELAY_TOKEN="$RELAY_TOKEN"
export AGENT_RELAY_AGENTS_FILE="$RELAY_DIR/agents.json"
export AGENT_RELAY_STATE_DIR="$RELAY_DIR/state"
target/debug/agent-relay serve
```

In a second shell, set `AGENT_RELAY_URL=http://127.0.0.1:43125` and `AGENT_RELAY_TOKEN` to the generated token to use this daemon.

The daemon also accepts `AGENT_RELAY_MAX_BODY_BYTES` (default 1048576). `A2A_RELAY_*` aliases are supported for server settings. `GET /healthz` is unauthenticated; `/v1/` endpoints require the configured token. Keep tasks and lifecycle state separate from the Python relay; inbox stores are shared when the daemon points at the Python relay's state directory: they do not coordinate tasks or share lifecycle. It has no autostart or cutover mechanism.

The Rust service implements a limited registry schema (`agents` with command/stdio/http targets and the supported fields in its validator). Unknown registry or agent fields are rejected. Delegation preferences are loaded and enforced by the daemon. Set `AGENT_RELAY_PREFERENCES_FILE` to select the preferences file; it defaults to `~/.config/agent-relay/delegation.json`. The native daemon supports team management, participant messaging, and assignment dispatch; cloud integrations are unsupported by the native daemon. The Python relay remains the full implementation; this daemon is not a drop-in replacement.

## Examples

```sh
cargo run --locked -- status
cargo run --locked -- history tasks --json
cargo run --locked -- usage --json
cargo run --locked -- sessions list
cargo run --locked -- inbox peek --as my-agent --json
cargo run --locked -- inspect tasks --limit 50 --json
cargo run --locked -- inspect usage --json
cargo run --locked -- preferences show
cargo run --locked -- preferences history
cargo run --locked -- release check --installed 1.0.0
cargo run --locked -- mcp
```

`preferences` supports `show`, `set`, `reset`, `history`, `proposals`, `approve`, `dismiss`, and interactive `configure` or `wizard` commands. Policy proposals require owner review; approval and dismissal are available through the owner CLI.

`inspect tasks` and `inspect usage` query the local execution ledger without contacting the relay. The ledger defaults to `~/.local/state/agent-relay/executions.sqlite3`; set `AGENT_RELAY_STATE_DIR` (or `A2A_RELAY_STATE_DIR`) to select its directory. These queries open SQLite read-only and reject symlinks in the path.

`mcp` runs a line-oriented JSON-RPC stdio server. It exposes 44 tools to the owner: eight relay status/history/inbox tools, two policy proposal/history tools, eight task tools, five workflow tools, and 21 team tools. In worker context, only the eight task tools are exposed; calls use the worker's bound credentials and are scoped by the relay. Workflow tools are owner-only. A nonempty `AGENT_RELAY_TEAM_TOKEN` selects participant context, exposing only `get_team`, `get_team_inbox`, `post_team_message`, and `ack_team_delivery`; requests use that token and are restricted to those team routes. An empty team token fails closed. Owners can dispatch assignments through `POST /v1/teams/{id}/dispatch` or the corresponding MCP tool. A participant without an explicit `agentId` uses its participant ID as the registry agent ID. Dispatch enforces the team phase and approval gates and records attempts and results. Reuse a request ID to replay an attempt without submitting it again. Editing assignments run in an isolated worktree, while workspace delegation preferences are resolved against the canonical source repository.

The Rust relay also serves `POST /v1/inbox/peek`, `/claim`, `/ack`, and `/release` for owner credentials. Peek combines addressed team messages from `teams.sqlite3` and artifact comments/replies; claim adds a time-limited receipt, and ack/release require that receipt. Leases default to 30 seconds (2–300 allowed); list limits default to 50 (1–1000). `GET /v1/history/conversations` returns paginated conversation messages across those same team and artifact sources. Both routes use the Python relay's state files when `AGENT_RELAY_STATE_DIR` points at the shared state directory; delivery columns are added to the team database as needed. Artifacts are read from the shared artifact store. These routes do not synchronize separate state directories.

MCP skill discovery is enabled by default and can be disabled with `AGENT_RELAY_MCP_SKILLS=0`. Modern discovery advertises the `agent-relay` skill and serves its embedded `SKILL.md` and three reference files through skill/resource methods. The embedded copies are compiled into the binary, so rebuild after changing the source skill files. The implementation supports protocol version `2026-07-28` only, has no pagination beyond its single resource catalog, and does not offer skill resources to legacy requests.

Task MCP tools include `list_agents`, `delegate`, `get_task`, `list_tasks`, `wait_task`, `cancel_task`, `get_usage`, and `get_delegation_policy`. For example, call `delegate` with `agentId` and `input` (optionally `waitMs`) to submit work, then call `wait_task` with the returned `taskId` and optional `maxWaitMs` to check for completion. Wait requests above the daemon's supported limit are rejected; the Rust client does not automatically clamp or retry them. A timeout or failed wait does not retry task submission, so use `get_task` or `wait_task` to check an already-created task.

The native daemon records a durable outcome row for every terminal task transition in `executions.sqlite3` (`task_outcomes`), keyed by the stable event ID `task-outcome:<taskId>`. The delegator is the authenticated principal that submitted the task: `owner` for owner requests, or the parent task ID for a worker token. Completed, failed, timed-out, cancelled and interrupted outcomes are stored once with references and state only (`eventId`, `taskId`, `delegator`, `status`, `finishedAt`); prompts, output, errors and credentials are excluded, repeated writes are ignored, and rows without a recorded delegator from older/Python-created journals are not emitted. `GET /v1/outcomes` returns the caller's own rows in insertion order, scoped to that authenticated delegator; a worker token reads only outcomes for child tasks it delegated, and an owner reads only `owner` outcomes. It takes no query parameters, and acknowledged rows remain in this legacy read. After a daemon restart, persisted outcomes remain readable with their original IDs; interrupted tasks produce an `interrupted` outcome once.

Delivery replay is native-only and pull-only (no streaming or push). `GET /v1/outcomes/pending?limit=N&cursor=C` returns only the caller's unacknowledged rows, oldest first, with the same fields as above. `limit` is optional, defaults to 50, and must be 1–100; unknown parameters are rejected with `400`. The response is `{"outcomes":[...],"nextCursor":<string|null>}`. `nextCursor` is an opaque signed cursor bound to the authenticated recipient and to the position after the last returned row; it stays valid across a daemon restart while that recipient's access holds and expires 7 days after it is issued (poll without a cursor to restart the scan and replay anything still unacknowledged). Polling without a cursor restarts the scan, so a client that disconnects after reading a row but before acknowledging it receives the same row again, with its original `eventId`, on reconnect. A malformed, tampered, or other recipient's cursor returns `400 {"error":"invalid_cursor"}` and no outcomes. `POST /v1/outcomes/ack` with body `{"eventId":"task-outcome:<taskId>"}` (exactly that one field) acknowledges one of the caller's outcomes and returns `200 {"ok":true,"eventId":...,"acknowledged":true}`; acknowledging the same event again returns the same `200`, an unknown or other recipient's event returns `404 {"error":"not_found"}`, and a malformed body returns `400`. Recipient access is rechecked on every pending read and every acknowledgement: only the owner token or a still-running worker token for the delegating task is accepted, and a revoked, finished, team, or unknown token gets `401`. Acknowledged rows leave the pending read durably, including across restarts, and unacknowledged rows remain available there. The Python relay has no equivalent routes, so clients on the Python relay keep reading tasks directly and fall back to `get_task`/`wait_task` or MCP resource subscriptions.

A delegator can choose when a submission alerts by passing `notify` to `POST /v1/tasks` or the MCP `delegate` tool: `automatic`, `silent`, `completion`, `failure`, `attention`, or `all`. The owner can cap every delegation with the `notificationMode` delegation preference (the same values; set it with `agent-relay preferences set notificationMode failure`). The effective mode stored on the task as `notify` is the intersection of the requested mode and the owner's resolved policy, so a wider agent choice never widens the owner's setting:

| Mode | Completed | Failed, timed out or interrupted | Cancelled |
| --- | --- | --- | --- |
| `automatic` | alert unless policy says otherwise | alert unless policy says otherwise | alert unless policy says otherwise |
| `silent` | — | — | — |
| `completion` | alert | — | — |
| `failure` | — | alert | — |
| `attention` | — | alert | alert |
| `all` | alert | alert | alert |

With no requested mode and no owner policy, `automatic` resolves to `all`, the alert behavior `GET /v1/outcomes` and task subscriptions had before modes existed. An invalid `notify` value returns `400 invalid_notify` and creates no task; an invalid stored `notificationMode` rejects submissions with `400 invalid_policy`. `GET /v1/outcomes` returns only alerts for the effective mode, and each returned row carries its stored `notify` value; every outcome row is still persisted, and suppressed tasks stay readable through `get_task`, `list_tasks` and task history. Rows and tasks recorded before modes existed have no stored mode and alert as `all`. The Python relay accepts no `notify` field and has no `/v1/outcomes` route: omit `notify` there and keep using `get_task`/`wait_task`. A notification is only a hint to read the task; it never starts or steers a model turn.

A delegator can also mark a submission `urgency` as `"urgent"` (the default is `"routine"`) on `POST /v1/tasks` or the MCP `delegate` tool. Urgency changes only when an alert is ready, never whether it alerts: an urgent outcome appears in `GET /v1/alerts` at once only when the effective `notify` mode selects its terminal status, so a `silent` effective mode (including a silent or disjoint owner policy) still suppresses it and a `failure`-mode completion still does not alert. An invalid value returns `400 invalid_urgency` and creates no task. `GET /v1/alerts` is the batched alert surface for the authenticated delegator (`owner` or a live worker token, like `/v1/outcomes`; other methods return `405`, query parameters `400`, and missing or revoked credentials `401`): it returns `urgent` outcomes to deliver now, `batches` of ready routine summaries, `pendingRoutine` (routine alerts still inside their window), and `windowSeconds` (60). Routine outcomes for one recipient are grouped greedily: a batch window starts at the earliest pending routine outcome's `finishedAt`, collects every routine outcome that finished by `windowStartedAt + 60s`, and becomes ready at that deadline as one `{"kind":"summary","count":N,"windowStartedAt":...,"readyAt":...,"items":[...]}` object; later outcomes start the next batch. Urgent outcomes are never inside a batch, recipients are never mixed, and access is rechecked on every read, so a revoked worker credential loses its batches and urgent alerts at once. Each item is the same reference-only row as `/v1/outcomes` with its stored `notify` and `urgency`; reading alerts consumes nothing and changes no task, outcome or inbox state. It is a hint only: it never starts or steers a model turn, and steering and wake calls are not batched. `GET /v1/outcomes` and MCP task subscriptions keep their immediate per-task rows and updates for clients that do not poll `/v1/alerts`. The Python relay accepts no `urgency` field and has no `/v1/alerts` route: omit `urgency` there.

Cancelling a task (`DELETE /v1/tasks/{id}`, `POST /v1/tasks/{id}/cancel`, or MCP `cancel_task`) cancels the target and every in-memory descendant found through `parentTaskId` lineage, revokes each newly cancelled task's worker/team credential, and removes queued descendants without starting them. The target response and later reads carry `cancelledBy` (the cancelled target's id), `cancellationConfirmed`, and, for a task that was running, `cancellation`: `process_signal` for command/stdio adapters or `request_only` for HTTP adapters, mirroring the Python relay's field names. A queued task reports `cancellationConfirmed: true` because it never started. A local running task reports `false` in the cancel response and `true` once its adapter thread has reaped the process group. An HTTP task reports `request_only` and `cancellationConfirmed: false` permanently: this protocol has no remote cancellation endpoint, the in-flight request is not aborted, and the relay does not claim the remote work stopped. Late adapter results for an already-cancelled task are discarded (`lateResultSuppressed: true` when a differing result arrives locally), the task stays `cancelled`, and no `completed` outcome replaces the cancelled one. Already-terminal non-cancelled descendants keep their status, output and `finishedAt` for audit, but gain `stale: true` and `supersededBy: <cancelled target id>`; their durable outcome rows keep the original status and gain `stale: true` in `GET /v1/outcomes`. Newly cancelled descendants' outcomes are `cancelled` with `stale: false`. Repeated cancellation is idempotent: it returns the same task with the same `finishedAt` and does not duplicate outcome rows. Siblings and ancestors outside the cancelled subtree are untouched, and a descendant whose ancestor is cancelled is rejected (`401`) even if a credential is presented again. MCP task subscriptions do not notify for tasks marked `stale`. This cascade is native-only and covers tasks still in memory; audit rows in the execution journal and team attempt records are preserved, not deleted or rewritten.

The same stdio connection exposes task resources and subscriptions. `initialize` advertises `resources.subscribe`, `resources/templates/list` returns the `relay://tasks/{taskId}` template, and a successful `delegate` result adds a `resource_link` content item with that URI beside the existing text and `structuredContent`. `resources/read` returns the same task JSON as `get_task` (input omitted by default), with one uniform error for missing and unauthorized tasks; `resources/list` is empty for legacy clients and returns the bundled skill resources in modern discovery mode. `resources/subscribe` adds a connection-local watch; when the task reaches `completed`, `failed`, `cancelled` or `timed_out`, the server sends one `notifications/resources/updated` carrying only the URI. A subscription to an already-terminal task sends one update after its acknowledgment, repeated subscriptions are deduplicated, and `resources/unsubscribe` stops the watch. Authorization is checked when subscribing and again before delivery, so revoked or out-of-scope access stops without an update. Watches use the `GET /v1/tasks/{id}?waitMs=` long wait in bounded chunks on background threads, at most 16 active per connection, so the MCP input loop keeps answering requests; closing stdin disconnects and stops them. The task's effective `notify` mode filters these updates the same way it filters outcome alerts, so a `silent` task sends none and a `failure` task sends one only on failure; subscribing and reading still work for every mode. Tasks marked `stale` send no subscription update. Notifications are not replayed after disconnect; clients without subscriptions keep using `get_task` and `wait_task`, and clients that miss an update can read the task again or resubscribe while it remains available.

Workflow MCP tools are `run_workflow`, `get_workflow`, `list_workflows`, `cancel_workflow`, and `resume_workflow`. A workflow spec contains a list of steps with `id`, `agentId`, and `input`, with optional dependencies (`needs`), fan-out (`foreach`), retries, repeat rules, and output matching. Inputs can reference outputs of ancestor steps with `{{stepId}}` or `{{stepId.output}}`; foreach steps also accept `{{item}}` and `{{index}}`. For example, submit a two-step pipeline where the second step consumes the first step's output:

```json
{"spec":{"name":"review","steps":[{"id":"draft","agentId":"writer","input":"Draft a short note about workflow automation."},{"id":"review","agentId":"reviewer","needs":["draft"],"input":"Review this draft: {{draft.output}}"}]},"waitMs":1000}
```

Workflow placeholders resolve only to ancestor step output or foreach values. A workflow run persists native JSON snapshots under `$AGENT_RELAY_STATE_DIR/workflows-native` (or `$A2A_RELAY_STATE_DIR/workflows-native`). Without either setting, the state directory defaults to `~/.local/state/agent-relay-native`, so workflow snapshots are stored in `~/.local/state/agent-relay-native/workflows-native`. Snapshots contain the spec and evolving run/step outputs. The native relay also reads Python JSONL journals from the same state directory’s `workflows` folder as read-only history. It leaves those journals untouched and never starts work during import. A native snapshot with the same ID takes precedence. Imported runs cannot be resumed or cancelled by the native relay; use the Python relay to resume them. A missing or truncated completion is reported as failed (`python_journal_incomplete`); malformed journals return an import error. Python journals do not contain request IDs or all failed-step details, so these cannot be recovered or used to deduplicate new submissions. Stop the Python relay before reading its journals to avoid an incomplete concurrent write; the native service caches imported views until restart or eviction. Journals larger than 16 MiB and non-regular files are rejected. `resume_workflow` resumes a stored run; completed steps are retained and unfinished steps are reset for execution. Per-step `retries` can retry failed tasks. If the relay restarts while a run is queued or running, loading its snapshot marks it failed with `relay_restarted`; resume it to continue unfinished steps. A `run_workflow` wait timeout returns the workflow ID so it can be checked or resumed later.

Workflow specs are limited to 64 steps and foreach lists to 32 items; retries are capped at five and repeat iterations at ten. Step `cwd`, `options`, and `readOnly` are rejected. Workflow execution is local to the Rust relay.

Prototype and implementation dispatch requires `sourceRepo` and a full `baseCommit`, unless provenance is already recorded for that assignment revision. The source must be a repository root within the agent’s `allowedRoots` or its configured `cwd`; the native relay creates a worktree at that commit and runs the worker there. HTTP agents cannot use this local worktree for editing dispatch. With the run limit `auto_resume: true`, the native relay attempts to resume interrupted native-owned edits once at startup; permanent refusals receive one `resume_blocked` event, while transient failures can be retried on a later restart. Native team dispatch does not automatically wake work. Attempts are stored in SQLite. On restart, the native relay reconciles its own in-flight attempts without replaying tasks; it marks an attempt interrupted if its result cannot be confirmed. Existing Python-owned attempts are untouched. Automatic recovery never resumes Python-owned attempts.

## Scope and limitations

This is an opt-in CLI with a subset of relay operations, not a drop-in replacement for every Python client feature. Live requests require the relay to be running and credentials to be configured. Task resource subscriptions are connection-local and in-memory: there is no durable notification replay, ask for the task again after reconnecting. Local inspection depends on the compatible local SQLite execution ledger and its schema. Offline inspection currently supports tasks and usage; it does not provide a local snapshot of inbox, sessions, or conversation history. The parity script covers selected behavior rather than exhaustive API equivalence.

## Release discovery

`agent-relay release discover --installed VERSION [--include-prereleases]` reads a JSON array of release metadata from standard input and prints the newest eligible offer as JSON, or `null` if none is newer. For example:

```sh
cargo run --locked -- release discover --installed 1.0.0 < releases.json
```

`agent-relay release check --installed VERSION [--include-prereleases]` fetches metadata from the fixed GitHub API endpoint over TLS without credentials. It refuses redirects, limits requests to five seconds and responses to 512 KiB, and prints a JSON offer or `null`. It does not install updates or touch the notice cache. The offline discover command does not fetch releases, install updates, or change the release cache. It observes the same worker-context restrictions as other owner commands.
