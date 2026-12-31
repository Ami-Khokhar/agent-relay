# Native Rust relay client

The Rust runtime is the default for new service installs on Linux and macOS. Run `bash scripts/install-service.sh` from the checkout root. Existing Python installations keep their runtime until explicitly switched.

## Build and check

From this directory:

```sh
cargo build --locked
cargo test --locked
python3 tests/parity.py
```

The parity test expects the relay test helpers in the repository (`test/relay_helpers.py`), Python, and a working Cargo build at `target/debug/agent-relay`. It exercises selected live API calls, offline inspection, worker-context refusal, MCP tool listing, task delegation, and bound-worker MCP.

## Set up from the native package

Run `./agent-relay setup` from the directory where the package will stay. It:

- creates `~/.config/agent-relay/agents.json` (owner-only) from the example registry built into the binary, when there is no registry; an existing one is never touched;
- links `~/.local/bin/agent-relay` to this binary, so an update that replaces the binary in place is picked up, and warns when that folder is not on `PATH`. An existing file or link there, the Python relay's command included, is left alone: remove it and run `setup` again to switch;
- prints the MCP registration for Claude Code, Codex, OpenCode, Pi and omp, with this binary's absolute path and `mcp`.

`setup --install-skill` also copies the built-in agent-relay skill into `~/.claude/skills`, `~/.codex/skills` and `~/.agents/skills`, leaving any file that differs. `setup` asks nothing, starts nothing, contacts nothing and prints no token; a second run says `nothing changed`. Like other owner commands it is refused in worker and team contexts.

`setup --configure` is the interactive alternative to hand-editing provider-backed profiles. It resolves the registry with the same precedence as `serve`: `AGENT_RELAY_AGENTS_FILE`, else `A2A_AGENTS_FILE`, else an existing `~/.config/agent-relay/agents.json`, else an existing `config/agents.json` in the binary's checkout, else a new `~/.config/agent-relay/agents.json`. This prevents onboarding from creating a higher-priority user file that would hide previously registered checkout agents. It shows agents already declaring a `harness`, then finds regular executable `pi`/`opencode` files on `PATH` by metadata only — discovery executes nothing. Only after the owner agrees to configure a found harness does it query that harness's documented catalog (`pi --list-models` or `opencode models`, bounded by a timeout and output cap, including output drain if a descendant keeps stdout open; a timed-out catalog kills the harness process group); no test prompt, inference call, login or credential file is involved, and no API key or environment secret is stored. Empty, nonzero, timed-out or unparseable catalogs print the reason and offer manual entry of provider, model and command; manual entry is also offered when a harness is not found. An invalid model selection reprompts, and skipping a harness saves nothing for it. Each selected provider/model/workspace (the current directory by default) becomes one profile with no roles: `harness`/`provider`/`model`, the absolute command, `communication: "poll"`, and args that bind the invocation (`--print --provider <provider> --model <model>` for Pi, `run --model <provider>/<model>` for OpenCode; the relay appends the prompt last). Nothing is written — not even parent directories — unless the final `Save these profiles? [y/N]` is answered yes; EOF declines. Saving is atomic, mode `0600`, preserves existing JSON keys, registrations and roles, and never modifies an existing agent. A provider/model/workspace already declared is treated as an existing default, so repeating the same answers adds nothing and says `nothing changed`.

## Portable native archive

From the repository root, run `scripts/package-native.sh --output-dir DIR` to
build a host release with the locked Cargo dependencies and write a tarball plus
its SHA-256 checksum. The archive contains the `agent-relay` and `artifactd`
(crate in `rust/`) binaries, the service installer, license, usage notes, and
checksums for its contents. Use `--debug` for a development build.
The binaries do not require Python at runtime; they require a compatible host OS,
architecture, and system libraries. Building does not install or start a service.

The archive records its top directory as owner-only (mode 0700). The internal
executable swap primitive requires that private mode. For older archives or
extractors that change permissions, inspect the extracted directory and use
`chmod 700` on it before any future swap. The relay swap updates the
`agent-relay` line in `SHA256SUMS`; `release apply-native` and `release install`
use it and restart the relay service.

A release check accepts a candidate with or without `artifactd`, so an older
release stays a valid target; the trusted manifest and the package must agree.
A relay built before `artifactd` was added refuses a package that has it.

After extracting the archive, a non-root owner can opt in to a separate user
service with `./install-native-service.sh install --token-file /absolute/token
--agents-file /absolute/agents.json`. Provide an owner-only token file and a
native agent registry before running it. The package must remain at the same
path. The service has a separate service identity. See
[Compare launch paths](../../README.md#compare-launch-paths) for its port and
state directory, and how they differ from the default installer and manual
`serve`. The installer needs `curl`, refuses a port that already answers, and then
waits about ten seconds for `GET /healthz`. If a service stays silent it says
so and exits 3, leaving it installed; check its user service status. An answer
does not prove that the daemon authenticates requests. Run `./install-native-service.sh uninstall` to remove
the service definition while retaining credentials and state.

Add `--artifacts` to the install command to also run `artifactd serve` as its
own user service (`com.agent-relay.native.artifacts` or
`agent-relay-native-artifacts.service`), on loopback ports 43126 and 43127. It
uses artifactd's default state folder and lock, which are the Python artifact
service's, so published artifacts are there without a migration. The installer
refuses while either port is in use: stop the Python artifact service first
(`launchctl bootout gui/$(id -u)/com.agent-relay.artifacts`, or `systemctl
--user disable --now agent-relay-artifacts.service`; on macOS it returns at the
next login until its plist is removed). `artifactd` does not yet check the
`Host` header (#776), which the Python server does. The native relay service
keeps its own `XDG_STATE_HOME`, so it does not read this store. To add the
service to an existing install, run `uninstall` and install again. `uninstall`
removes both services.

`./install-native-service.sh switch` moves the `scripts/install-service.sh`
service to this binary and `switch-back` restores it; after an interrupted run,
use `switch-back`. Section 2 of `docs/cutover-inventory.md` has the details.

For a manual switch, retain the old extracted package, token file, registry,
port, and native state; back up the state before changing binaries. Stop and
uninstall the native service with the old package's installer, then run the new
package's installer with the same token, registry, and port. Check the user
service status and authenticate before relying on it. If the new install fails,
remove its service definition with its installer if it remains, then reinstall
from the old package and verify the service and retained history. A rollback
of the executable does not reverse any state changes or guarantee compatibility
between versions; restore a suitable backup if needed. The included lifecycle
test defaults to the same binary at both paths. To exercise two specific builds,
run `RELAY_PREVIOUS_NATIVE_BINARY=/absolute/old/agent-relay
RELAY_NATIVE_BINARY=/absolute/new/agent-relay python3
rust/relay/tests/service_switch.py`; the previous binary must be distinct.
This disposable test checks history across that particular switch and rollback;
it does not establish general cross-version compatibility.

`agent-relay release inspect-native-service` inspects the current user's native
package installer service definition against the running CLI executable. It
accepts only the installer's supported per-user template and validates file
ownership and permissions without invoking a service manager or revealing token
or registry paths. It does not restart or update the service.

`agent-relay release check-running` compares this binary's verified build commit
with the native service's loopback `/healthz` revision. It sends no credential,
does not follow redirects, and fails if either revision is unavailable or they
differ. This is an unauthenticated readiness signal: another local process can
imitate the endpoint, so a match does not prove service identity, owner access,
or upgrade success. It does not install, activate, or restart anything.

## Configuration

Set `AGENT_RELAY_URL` to an HTTP origin using a numeric loopback IP address (`127.0.0.1` or an address in `127.0.0.0/8`, or `::1`) and provide `AGENT_RELAY_TOKEN`, or configure `AGENT_RELAY_TOKEN_FILE`. The default URL is `http://127.0.0.1:43124`. The token file defaults to `~/.config/agent-relay/token`; it must be a regular file owned by the current user with no group or world permissions. The legacy `A2A_RELAY_*` names are also accepted. The client accepts `localhost` and connects to 127.0.0.1 for it without resolving the name, rejects every other hostname and non-loopback URL, ignores proxy settings and does not follow redirects. A daemon started with `AGENT_RELAY_HOST=localhost` listens on 127.0.0.1.

Owner API commands are unavailable when `AGENT_RELAY_WORKER_TOKEN`, `AGENT_RELAY_TEAM_TOKEN`, or `AGENT_RELAY_PARENT_TASK_ID` is set.

## Run the native daemon

To run the Rust daemon by hand, build it, then launch `serve` with its own registry and state directory. See [Compare launch paths](../../README.md#compare-launch-paths) for default ports and state directories. This example creates a private temporary directory, generates a token, and uses `/bin/echo` as a local command agent. Keep the shell open while the daemon runs; the exported variables let a second shell configure clients for this daemon:

```sh
cargo build --locked
RELAY_DIR=$(mktemp -d)
chmod 700 "$RELAY_DIR"
RELAY_TOKEN=$(openssl rand -hex 32)
printf '%s\n' '{"agents":[{"id":"echo","command":"/bin/echo"}]}' > "$RELAY_DIR/agents.json"
export AGENT_RELAY_HOST=127.0.0.1
export AGENT_RELAY_PORT=43199
export AGENT_RELAY_TOKEN="$RELAY_TOKEN"
export AGENT_RELAY_AGENTS_FILE="$RELAY_DIR/agents.json"
export AGENT_RELAY_STATE_DIR="$RELAY_DIR/state"
target/debug/agent-relay serve
```

In a second shell, set `AGENT_RELAY_URL=http://127.0.0.1:43199` and `AGENT_RELAY_TOKEN` to the generated token to use this daemon.

The daemon also accepts `AGENT_RELAY_MAX_BODY_BYTES` (default 1048576). `A2A_RELAY_*` aliases are supported for server settings. `GET /healthz` is unauthenticated and reports the `limits` in force, under the names src/server.py uses. See [Identify the responding runtime](../../README.md#identify-the-responding-runtime) to read the runtime and revision. The team board page under `/board/` is unauthenticated too: it is built into the binary and asks for the token itself. `AGENT_RELAY_MAX_WAIT_MS` (default 600000) bounds one wait; the daemon refuses to start unless it is a positive integer. Some limits are fixed here and differ from the Python defaults (`maxOutputBytes` 1048576, `maxWorkflows` 100 unfinished runs, `maxSteps` 64, `maxForEach` 32, `taskRetentionMs` null). `/v1/` endpoints require the configured token. Keep tasks and lifecycle state separate from the Python relay; inbox stores are shared when the daemon points at the Python relay's state directory: they do not coordinate tasks or share lifecycle. It has no autostart or cutover mechanism.

The Rust service implements a limited registry schema (`agents` with command/stdio/http targets and the supported fields in its validator). Unknown registry or agent fields are rejected. Delegation preferences are loaded and enforced by the daemon. Set `AGENT_RELAY_PREFERENCES_FILE` to select the preferences file; it defaults to `~/.config/agent-relay/delegation.json`. The native daemon supports team management, participant messaging, assignment dispatch, and team wake. Registry agents accept `communication` of `push`, `poll`, or `none`; HTTP agents default to `none`. A posted team message wakes the recipient when a prior dispatch recorded `after_seq`, and a reconcile loop repeats that wake. `communication: none` records one `wake_blocked` event and does not dispatch. Team views (the create response and `GET /v1/teams/{id}`) surface each participant's `communicationCapabilities` and `communicationDegraded` from the shared effective view, plus a team `warnings` entry for degraded participants, before any dispatch; `livePush` there is `unknown`, never claimed from configuration. Cloud integrations are unsupported by the native daemon. `GET /v1/pressure` reports the host reading, `POST /v1/workflows` refuses a new run at or above `AGENT_RELAY_ADMIT_BELOW`, and `POST /v1/pressure/kill` cancels active native workflows. When the pressure guard is enabled, the daemon stops active workflows after critical pressure holds for `AGENT_RELAY_PRESSURE_HOLD_MS`. The Python relay remains the full implementation; this daemon is not a drop-in replacement.

On first start `serve` creates the token file (`~/.config/agent-relay/token`, or `AGENT_RELAY_TOKEN_FILE`) as `src/server.py` does, unless `AGENT_RELAY_TOKEN` is set; it never rewrites an existing file and refuses an unsafe one. The registry is `AGENT_RELAY_AGENTS_FILE`, else `~/.config/agent-relay/agents.json`, else `config/agents.json` of the checkout the binary is still inside. An installed binary has no checkout, so it needs one of the first two.

Registry agents may also declare optional `harness`, `provider` and `model` identity metadata. Each must be a non-blank string and is stored trimmed; the relay never infers harness or provider from the command, arguments or environment. Legacy entries without them stay valid. `GET /v1/agents` exposes `harness`/`provider` only when declared, beside the existing `model`. Owner-only `GET /v1/agents/{id}` returns the same public listing fields plus `identity` (`harness`/`provider`/`model`, null when undeclared) and `effective`, the single Rust view of adapter, cancellation, limits, policy, sessions, roles and launchability. Capabilities in that view describe what an adapter can do and never grant permission. `effective.communication` is `{mode, teamMessaging, livePush: "unknown", credentials}`: `teamMessaging` holds only when the mode is not `none` (HTTP is always `none`), `livePush` is never claimed live from configuration alone, and `credentials` is `scoped_task` for local command/stdio workers or `none` for HTTP, naming the kind only and never a token value. `effective.cancellation` notes that local cancellation is confirmed only after the process group is reaped and that an HTTP request may still run. Neither route returns `command`, `args`, `env` or `url`. An unknown id returns `404 unknown_agent`, a deeper path `404 not_found`, and a non-GET method on the detail route `405 method_not_allowed`. Shared registry and expected-facts fixtures for later connectivity work live in `tests/fixtures/agent_connectivity.json` and `tests/fixtures/agent_connectivity_expected.json`. The detail entry also carries top-level `readiness`: recent evidence only, never a background probe, and `GET /v1/agents` is unchanged. Its fields are `status` (`ready`/`busy`/`unavailable`/`unknown`), a stable snake `reason`, `source` (`local_check`/`execution`/`engine`/`auth_check`/`configuration`), RFC3339-ms `observedAt`/`expiresAt` (both null when nothing was observed) and `authentication` (`unknown`/`ready`/`sign_in_required`). Local evidence comes from launchability, so an executable never claims authentication; execution evidence comes from the last finished task under the same launch config; capacity evidence is live from the engine. Evidence expires after `AGENT_RELAY_READINESS_TTL_MS` (default 30000, clamped to 300000) and a registry reload discards it; an HTTP agent with no execution evidence reports `unknown`. `POST /v1/agents/{id}/check` with body `{}` is the only route that runs a check (other methods `405`): for a `pi` harness with provider and model it runs the documented `auth check --provider … --model … --json --no-refresh` under a 2s bound, never `--credentials` or any inference, and for every other agent it executes nothing and returns `"check":{"supported":false,"reason":"auth_check_unsupported"}`. Readiness never contains command, args, env, url or credentials and never grants permission.

Owner-only continuation discovery helps a caller choose between starting fresh and resuming a bound harness session, without ever launching work. `GET /v1/sessions/continuations?agentId=<id>&workspace=<absolute dir>` (exactly those two parameters; an unknown agent is `404 unknown_agent`, a non-directory, relative or disallowed workspace is `400 invalid_workspace`, any other shape is `400 invalid_request`) always returns the fresh choice first and as the default: `{"agentId":…,"workspace":<canonical>,"default":"new","choices":[{"kind":"new","default":true,"available":true,"reason":"new_session_default"}, …]}`. Resume choices follow, one per relay session that has an owner binding for that exact agent and canonical workspace and a named relay session; bindings for other agents, workspaces or owners are omitted entirely, so their ids never appear. Each resume choice carries only relay data — `sessionId`, the relay session `name`, `state`, `reason`, `canResume`, `canSteer`, `bindingRevision` and an opaque `target` of the form `resume:<sessionId>:<agentId>:<bindingRevision>` — never the stored `harnessRef`. States are `idle` (consented, probe idle, `canResume:true`), `needs_consent` (`no_consent` or `consent_stale`), `busy` (`relay_busy` for an active relay task in the session, or `probe_busy`), `unknown` (`probe_unknown`/`probe_mismatch`), `unsupported` (the agent is not a stdio agent with `sessionResume` enabled, so HTTP bindings never resume), `ambiguous` (`ambiguous_binding`, when more than one active binding shares one harness reference) and `revoked`. Revoked, unsupported and ambiguous choices have `target:null`. `canSteer` is reported separately from `canResume` and is true only for a busy session the existing steering policy, steering consent and probe all mark steerable. Listing may call `probeSession` when a candidate reaches that stage, but it never calls a run, resume or steer operation, creates no task and writes no state.

`POST /v1/sessions/{sessionId}/continuations/resolve` with a body of exactly `{"agentId","workspace","target"}` resolves one explicit choice and launches nothing (`launches:false` on success). `target:"new"` returns the fresh choice. Any other target must equal `resume:<sessionId>:<agentId>:<current bindingRevision>` for a binding in the requested workspace, or the reply is `409 continuation_not_allowed` with reason `target_mismatch` and reveals nothing about other sessions. An idle, consented match returns `200` with `choice:"resume"`, the relay `sessionId`, canonical `workspace`, `bindingRevision`, the echoed `target`, `canResume:true` and the separate `canSteer`. Failures map to `409 continuation_revoked`/`revoked`, `continuation_unsupported`/`unsupported`, `continuation_ambiguous`/`ambiguous_binding`, `continuation_active`/`relay_busy`, `continuation_not_consented`/`no_consent`|`consent_stale`, and `continuation_unknown`/`probe_unknown`|`probe_mismatch`|`probe_busy`. Resolve recomputes the same evaluation as listing (including a live probe when needed) and never calls `resumeSession`, `steerSession` or any fresh task, so a caller must still use the existing consented `resume-once` or `steer` routes to act. The existing `capability`, binding, consent and steering routes are unchanged.

The daemon reads the same registry as `src/server.py`, with these limits. It refuses to start on a field it cannot honor, naming it: `allowInsecureHttp: true` and any field it does not know. A `readOnly` profile with `"sandbox": true` runs under `/usr/bin/sandbox-exec` with the profile Python builds, so it blocks what [What the sandbox blocks](../../README.md#what-the-sandbox-blocks-and-what-it-does-not) lists, `doorwayAuto` and team research and review included; on a host without `sandbox-exec` such an agent refuses read-only tasks (`read_only_unsupported`). The git lookup uses `AGENT_RELAY_GIT`, else `/usr/bin/git` or `/bin/git`; an unusable `AGENT_RELAY_GIT` does not stop the daemon, but fails each read-only task in a repository (`read_only_git_unknown`).

## Examples

```sh
cargo run --locked -- status
cargo run --locked -- diagnose --json
cargo run --locked -- diagnose --agent pi-coder --require resume --check --json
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

`diagnose` prints the same report as MCP `get_relay_status` with `agentId`/`require`/`check`: caller connectivity, daemon health (with the #852 version fields), and one worker's readiness, capabilities and identity, ending in a stable `diagnosis` (`reason`, `nextAction`, `ownerInputRequired`, `retrySafe`). It probes loopback directly with short timeouts and never starts a relay, creates a task, retries a submission, or prints a token or registry secret; `--check` runs only the documented non-inference Pi auth check through the daemon. With no diagnostic arguments, `get_relay_status` keeps returning the plain `/v1/status` overview unchanged.

`preferences` supports `show`, `set`, `reset`, `history`, `proposals`, `approve`, `dismiss`, and interactive `configure` or `wizard` commands. Policy proposals require owner review; approval and dismissal are available through the owner CLI.

`inspect tasks` and `inspect usage` query the local execution ledger without contacting the relay. The ledger defaults to `~/.local/state/agent-relay/executions.sqlite3`; set `AGENT_RELAY_STATE_DIR` (or `A2A_RELAY_STATE_DIR`) to select its directory. These queries open SQLite read-only and reject symlinks in the path.

When a relay request is refused because nothing listens at the loopback relay URL, `mcp` starts `agent-relay serve` detached from its own executable path, waits up to 8 seconds for `/healthz` and sends the request again. The daemon listens at that URL's address whatever `AGENT_RELAY_HOST` says, and if it does not answer the error names its log. It logs to `~/.local/state/agent-relay-native/relay.log`, and `AGENT_RELAY_AUTOSTART=0` (or `A2A_RELAY_AUTOSTART`) turns it off. It never starts a relay from a worker context, and no other command starts one. On a first run that relay also creates the token. Without a registry nothing starts, and the call says which file to create.

`mcp` answers tool calls in parallel, at most 32 at a time; further calls wait their turn. Every other request is answered before the next line is read. `notifications/cancelled` stops the reply to a modern (`2026-07-28`) call, as in Python: the relay request itself is not stopped, and a call still waiting its turn is not run. A cancelled legacy call is still answered. When stdin ends, `mcp` gives the calls still running or queued 10 seconds to answer and then exits (Python waits for all of them). A line over 1 MiB gets an error reply and the session goes on (Python has no limit).

`mcp` runs a line-oriented JSON-RPC stdio server. It exposes 58 tools to the owner: eight relay status/history/inbox tools, two policy proposal/history tools, eight task tools, six workflow tools, three session tools, `get_pressure`, `check_updates`, `prepare_feedback`, six artifact tools, and 22 team tools. In worker context, only the eight task tools are exposed; calls use the worker's bound credentials and are scoped by the relay. Workflow tools are owner-only. A nonempty `AGENT_RELAY_TEAM_TOKEN` selects participant context, exposing only `get_team`, `get_team_inbox`, `post_team_message`, and `ack_team_delivery`; requests use that token and are restricted to those team routes. An empty team token fails closed. Owners can dispatch assignments through `POST /v1/teams/{id}/dispatch` or the corresponding MCP tool. A participant without an explicit `agentId` uses its participant ID as the registry agent ID. Dispatch enforces the team phase and approval gates and records attempts and results. Reuse a request ID to replay an attempt without submitting it again. Editing assignments run in an isolated worktree, while workspace delegation preferences are resolved against the canonical source repository.

The artifact tools (`publish_artifact`, `list_artifacts`, `get_artifact`, `artifact_inbox`, `reply_to_comment`, `resolve_comment`) are owner-only and answer as Python's do. They call the artifact service at `AGENT_ARTIFACTS_URL` (default `http://127.0.0.1:43126`), which must already be running, and send it no relay token. `publish_artifact` takes inline `html` or a `file` of at most 8 MiB; `~` and `~/` are expanded, `~user` is refused, and an MCP request line is limited to 1 MiB, so publish large pages by `file`. Unlike Python, these calls use a fixed 10-second timeout (90 seconds to publish, longer for an inbox wait), and ignore proxy variables.

The Rust relay also serves `POST /v1/inbox/peek`, `/claim`, `/ack`, and `/release` for owner credentials. Peek combines addressed team messages from `teams.sqlite3` and artifact comments/replies; claim adds a time-limited receipt, and ack/release require that receipt. Leases default to 30 seconds (2–300 allowed); list limits default to 50 (1–1000). `GET /v1/history/conversations` returns paginated conversation messages across those same team and artifact sources. Both routes use the Python relay's state files when `AGENT_RELAY_STATE_DIR` points at the shared state directory; delivery columns are added to the team database as needed. Artifacts are read from the shared artifact store. These routes do not synchronize separate state directories.

MCP skill discovery is enabled by default and can be disabled with `AGENT_RELAY_MCP_SKILLS=0`. Modern discovery advertises the `agent-relay` skill and serves its embedded `SKILL.md` and three reference files through skill/resource methods. The embedded copies are compiled into the binary, so rebuild after changing the source skill files. The implementation supports protocol version `2026-07-28` only, has no pagination beyond its single resource catalog, and does not offer skill resources to legacy requests.

`POST /v1/admin/reload` (owner only) re-reads the registry file. An invalid file answers `400 configuration_error` and the registry in use keeps serving. Running tasks are unaffected. A queued task runs as the new entry says. It fails with the reason if its agent or role is gone, or if its options, folder, input or read-only request no longer fit. A queued team task keeps the role it was admitted with, and fails with `team_communication_changed` if its agent's team channel was turned on or off. `SIGHUP` reloads the same way and logs the outcome to stderr.

Task MCP tools include `list_agents`, `delegate`, `get_task`, `list_tasks`, `wait_task`, `cancel_task`, `get_usage`, and `get_delegation_policy`. For example, call `delegate` with `agentId` and `input` (optionally `waitMs`) to submit work, then call `wait_task` with the returned `taskId` and optional `maxWaitMs` to check for completion. When the relay refuses a `waitMs` or `maxWaitMs` as above its limit, the MCP tools send it again at `limits.maxWaitMs` from `/healthz` and answer with `waitMs` and `waitClamped: true`; the refused submission created no task. A timeout or failed wait does not retry task submission, so use `get_task` or `wait_task` to check an already-created task.

`GET /v1/workspace` reports connected devices, pending outbound counts, and stale remote projections. `GET /v1/events/inbox?subscriptionId=` groups missed updates by task or stream while keeping each `eventId` addressable. `notify=silent` hides grouped alerts. Clients without push read the durable inbox; the harness decides whether to resume.

Owner-only project routes live in the same `teams.sqlite3` store. `POST /v1/projects` accepts `name`, an optional `id` and an optional `parentId`; `GET /v1/projects` lists the owner's projects and `GET /v1/projects/{id}` looks one up. `PATCH /v1/projects/{id}` can rename or move a project with `name` and/or `parentId` (`null` moves it to the root). Each project keeps a stable ID even when two siblings share a name, and reports `parentId`, a display `path` (for example `Parent / Child`), `pathIds` from root to itself and `legacy`. Flat `projectId` values already present in `events.sqlite3` or peer allowlists stay readable as `legacy` root projects and can be parents without rewriting those stores. Cycles and unauthorized parent links return `409 project_cycle` and `403 forbidden_parent`. A project is an owner-scoped label: nesting grants no access or permission to another project, and no agent or team tool is added.

Project decisions live in the same store. The owner adds an explicit project participant with `POST /v1/projects/{projectId}/participants` (`{"participantId": "..."}`), receiving a one-time project token; `GET` on that route lists participants without tokens. `POST /v1/projects/{projectId}/decisions` accepts only `requestId`, `question`, optional string `options` and optional string `contextRefs`; author and kind come from the authenticated caller. Exact question, options, references and author are retained. A repeated request ID with the same payload returns the existing pending decision, while a different payload or author returns `409 request_id_conflict`. Equal questions under different request IDs remain separate. `GET /v1/projects/{projectId}/decisions` and `GET .../decisions/{requestId}` let the owner or any participant of that project read pending decisions. A member of another project, an unknown token or a forged body author is refused.

The owner or any participant of that project may settle a pending decision with `POST /v1/projects/{projectId}/decisions/{requestId}/resolve`, supplying exact `answer`, the current `revision`, and optional `sourceRef` and `interpretation`. The first valid settlement stores the exact wording, authenticated recorder, kind, consent basis and revision; the response separates `direct_human` resolutions from `agent_reported` consent and never claims an agent transcription is authenticated human input or grants protected-operation approval. Replaying the same payload and recorder is idempotent; stale revisions return `409 stale_revision`, another answer or recorder returns `409 already_resolved`, and concurrent submissions keep only the first valid resolution. Interpretation is stored separately from the answer, source references are preserved without existence checks, and `GET .../decisions` accepts `status=pending` (default), `resolved` or `all`.

`POST /v1/remote/tasks` delegates to a paired peer with a stable `requestId`. The accepting Relay owns execution status and records the submission when it accepts the task. Submissions are keyed by the submitting peer and `requestId`, and the engine receives a peer-scoped request ID so two peers can reuse the same caller ID. Cancel is a request to that owner: the caller needs `tasks.cancel`, and only the peer that submitted the task may cancel it. Retrying a still-pending `requestId` resends to the owner; retrying an accepted id does not start a second task. A timeout leaves a pending stale projection and does not transfer ownership. A received task event updates the projection only when its origin is the owning peer. The event holds no output, so the first read of a finished remote task asks the owner for the task itself and stores the answer. A late cancel cannot overwrite an accepted completion.

After pairing, local events enqueue durable outbound rows for authorized peers. An event without a `projectId`, which includes every task event, reaches a peer limited to projects only when that peer submitted the task. Delivery retries with the original origin and event ID. The receiver stores the event before recording a receipt, refuses an `origin` that is not the authenticated peer, and a dropped receipt is replayed without a second inbox event. Revocation is rechecked before replay. Direct peers must be online together.

Device pairing is owner-only and off until used. `POST /v1/peers/offers` returns a single-use nonce, the other owner joins with `POST /v1/peers/join`, and both owners `POST /v1/peers/{deviceId}/confirm`. A peer is usable only after both sides have confirmed. Peer calls use `Authorization: Peer {deviceId}:{unixTime}:{hmac}` over method, path, body and timestamp, and do not treat the source address as identity. A confirmed device ID cannot be replaced until it is revoked. `POST /v1/peers/{deviceId}/revoke` rejects later peer calls. Permissions and project scopes are stored per device. Public hosts are refused; Tailscale or other private addresses are the intended transport, because the pairing nonce travels on that path. A single machine needs no pairing.

The native daemon also records local runtime events in `events.sqlite3`. Journal transitions emit reserved `task.*` events with status references only. The submitting conversation is auto-subscribed for the task lifetime through final delivery (`auto:<taskId>`). Owners can add observers with `POST /v1/subscriptions` scoped by `task`, `workflow`, `team`, `project` or `session`, using `lifetime` `session` (lease), `task`, or opt-in `persistent`. `GET /v1/events?subscriptionId=` returns unacknowledged authorized events; `POST /v1/events/ack` records receipt. Callers may publish only `custom.*` kinds with object payloads of at most 4096 bytes; Relay never executes those payloads and never calls a model. Runtime kinds and `task.*` event IDs are reserved. A reused custom event ID is accepted only from the same publisher stream. Project subscriptions receive events that carry that `projectId`; runtime task events currently have no project field. A worker may publish only for its own running task; Relay fills that task's scope and refuses a foreign `taskId` or any workflow, team, project, or mismatched session. Restart records `task.interrupted` for tasks the journal marks interrupted. A `lifetime=task` subscription ends only after its own task's terminal event is acknowledged and no earlier inbox rows remain unread. Session leases expire and then return `410 subscription_expired`. A single machine needs no extra setup.

The native daemon records a durable outcome row for every terminal task transition in `executions.sqlite3` (`task_outcomes`), keyed by the stable event ID `task-outcome:<taskId>`. The delegator is the authenticated principal that submitted the task: `owner` for owner requests, or the parent task ID for a worker token. Completed, failed, timed-out, cancelled and interrupted outcomes are stored once with references and state only (`eventId`, `taskId`, `delegator`, `status`, `finishedAt`); prompts, output, errors and credentials are excluded, repeated writes are ignored, and rows without a recorded delegator from older/Python-created journals are not emitted. `GET /v1/outcomes` returns the caller's own rows in insertion order, scoped to that authenticated delegator; a worker token reads only outcomes for child tasks it delegated, and an owner reads only `owner` outcomes. It takes no query parameters, and acknowledged rows remain in this legacy read. Stale rows (a completed child whose ancestor was later cancelled) also remain here with `stale: true`, and are the only replay surface that still returns them: pending and SSE replay below omit them. After a daemon restart, persisted outcomes remain readable with their original IDs; interrupted tasks produce an `interrupted` outcome once.

Delivery replay is native-only. `GET /v1/outcomes/pending?limit=N&cursor=C` returns only the caller's unacknowledged, non-stale rows selected by the effective `notify` mode (as in `GET /v1/outcomes`), oldest first, with the same minimal fields as above. Stale rows are omitted here even while unacknowledged; they remain only in the legacy read above, with `stale: true`. `limit` is optional, defaults to 50, and must be 1–100; unknown parameters are rejected with `400`. The response is `{"outcomes":[...],"nextCursor":<string|null>}`. `nextCursor` is an opaque signed cursor bound to the authenticated recipient and to the position after the last returned row; it stays valid across a daemon restart while that recipient's access holds and expires 7 days after it is issued (poll without a cursor to restart the scan and replay anything still unacknowledged). Polling without a cursor restarts the scan, so a client that disconnects after reading a row but before acknowledging it receives the same row again, with its original `eventId`, on reconnect. A malformed, tampered, or other recipient's cursor returns `400 {"error":"invalid_cursor"}` and no outcomes. `POST /v1/outcomes/ack` with body `{"eventId":"task-outcome:<taskId>"}` (exactly that one field) acknowledges one of the caller's outcomes and returns `200 {"ok":true,"eventId":...,"acknowledged":true}`; acknowledging the same event again returns the same `200`, an unknown or other recipient's event returns `404 {"error":"not_found"}`, and a malformed body returns `400`. Recipient access is rechecked on every pending read and every acknowledgement: only the owner token or a still-running worker token for the delegating task is accepted, and a revoked, finished, team, or unknown token gets `401`. Acknowledged rows leave the pending read durably, including across restarts, and unacknowledged rows remain available there. The Python relay has no equivalent routes, so clients on the Python relay keep reading tasks directly and fall back to `get_task`/`wait_task` or MCP resource subscriptions.

`GET /v1/outcomes/stream` is the optional native SSE form of the same replay, using the same `Authorization: Bearer` header (never a query token) and no query parameters. It sends `Content-Type: text/event-stream`, one frame per unacknowledged, non-stale outcome selected by the effective `notify` mode, oldest first (stale rows stay only in the legacy `GET /v1/outcomes` read): an `event: outcome` line, an `id:` line carrying that row's recipient-bound opaque cursor, and a `data:` line with the same minimal outcome object as above — never prompts, output, errors or credentials. `: heartbeat` comment frames carry no `id:` and never advance the resume position. Streaming never acknowledges; acknowledge with `POST /v1/outcomes/ack` as above, from the same or another connection. Resume is inclusive: send the last frame's `id:` as `Last-Event-ID` and that row is replayed first if it is still unacknowledged (deduplicate retries by the original `eventId`), then later rows follow with no gap; an acknowledged row named by `Last-Event-ID` is skipped, and omitting the header replays every unacknowledged row from the oldest. A pending `nextCursor` is also a valid `Last-Event-ID` and resumes at the row it points to. A malformed, tampered, expired or other recipient's `Last-Event-ID` returns `400 {"error":"invalid_cursor"}` before any frame. Recipient access is rechecked before every frame: a finished or revoked worker token ends the stream cleanly (reconnecting then returns `401`), and no later outcome is emitted after revocation. Streams are bounded: at most 16 concurrent streams globally and 4 per recipient (extra opens return `429 {"error":"stream_limit"}` before streaming), each stream ends cleanly after 5 minutes, heartbeats every 5 seconds, polling every 100 ms, and each frame is at most 8 KiB. `AGENT_RELAY_STREAM_MAX_GLOBAL`, `AGENT_RELAY_STREAM_MAX_PER_RECIPIENT`, `AGENT_RELAY_STREAM_HEARTBEAT_MS`, `AGENT_RELAY_STREAM_MAX_AGE_MS` and `AGENT_RELAY_STREAM_POLL_MS` override those bounds (clamped to 1–256, 1–64, 100–60000 ms, 100–3600000 ms and 10–1000 ms respectively). A slow or unread stream occupies only its own slot and thread; other requests keep working, and disconnecting frees the slot once the next write notices. Writes are also bounded by the stream max age and a 2-second per-write deadline (capped by the remaining max age): a client that stops reading blocks only the detached writer thread, and its permit is released at the deadline so a replacement stream is accepted within the configured bounds. Reconnect with `Last-Event-ID` after a clean end (max age or revocation is not a failure to retry blindly — recheck the token first). The Python relay has no equivalent route: there, and whenever streaming is unavailable, fall back to `GET /v1/outcomes/pending` plus ack polling above, or to the existing `get_task`/`wait_task` reads. Existing wait APIs are unchanged.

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

Cancelling a task (`DELETE /v1/tasks/{id}`, `POST /v1/tasks/{id}/cancel`, or MCP `cancel_task`) cancels the target and every in-memory descendant found through `parentTaskId` lineage, revokes each newly cancelled task's worker/team credential, and removes queued descendants without starting them. The target response and later reads carry `cancelledBy` (the cancelled target's id), `cancellationConfirmed`, and, for a task that was running, `cancellation`: `process_signal` for command/stdio adapters or `request_only` for HTTP adapters, mirroring the Python relay's field names. A queued task reports `cancellationConfirmed: true` because it never started. A local running task reports `false` in the cancel response and `true` once its adapter thread has reaped the process group. An HTTP task reports `request_only` and `cancellationConfirmed: false` permanently: this protocol has no remote cancellation endpoint, the in-flight request is not aborted, and the relay does not claim the remote work stopped. Its reads also carry `remoteRequestMayStillRun: true`: cancelling frees the caller and the engine slot at once, but the HTTP adapter keeps one of its 32 capacity slots until the request thread actually finishes, and the late reply is dropped. No worker or owner token is ever sent to an HTTP adapter; local command/stdio workers run with a scoped task credential instead (revoked on finish or cancel, and absent for read-only non-team tasks). Late adapter results for an already-cancelled task are discarded (`lateResultSuppressed: true` when a differing result arrives locally), the task stays `cancelled`, and no `completed` outcome replaces the cancelled one. Already-terminal non-cancelled descendants keep their status, output and `finishedAt` for audit, but gain `stale: true` and `supersededBy: <cancelled target id>`; their durable outcome rows keep the original status and gain `stale: true` in `GET /v1/outcomes`. Newly cancelled descendants' outcomes are `cancelled` with `stale: false`. Repeated cancellation is idempotent: it returns the same task with the same `finishedAt` and does not duplicate outcome rows. Siblings and ancestors outside the cancelled subtree are untouched, and a descendant whose ancestor is cancelled is rejected (`401`) even if a credential is presented again. MCP task subscriptions do not notify for tasks marked `stale`. This cascade is native-only and covers tasks still in memory; audit rows in the execution journal and team attempt records are preserved, not deleted or rewritten.

The same stdio connection exposes task resources and subscriptions. `initialize` advertises `resources.subscribe`, `resources/templates/list` returns the `relay://tasks/{taskId}` template, and a successful `delegate` result adds a `resource_link` content item with that URI beside the existing text and `structuredContent`. `resources/read` returns the same task JSON as `get_task` (input omitted by default), with one uniform error for missing and unauthorized tasks; `resources/list` is empty for legacy clients and returns the bundled skill resources in modern discovery mode. `resources/subscribe` adds a connection-local watch; when the task reaches `completed`, `failed`, `cancelled` or `timed_out`, the server sends one `notifications/resources/updated` carrying only the URI. A subscription to an already-terminal task sends one update after its acknowledgment, repeated subscriptions are deduplicated, and `resources/unsubscribe` stops the watch. Authorization is checked when subscribing and again before delivery, so revoked or out-of-scope access stops without an update. Watches use the `GET /v1/tasks/{id}?waitMs=` long wait in bounded chunks on background threads, at most 16 active per connection, so the MCP input loop keeps answering requests; closing stdin disconnects and stops them. The daemon reserves HTTP capacity for ordinary requests beside these watches (8 ordinary workers plus 16 watch workers), so blocking watches cannot starve requests such as status reads or cancellation. The task's effective `notify` mode filters these updates the same way it filters outcome alerts, so a `silent` task sends none and a `failure` task sends one only on failure; subscribing and reading still work for every mode. Tasks marked `stale` send no subscription update. Notifications are not replayed after disconnect; clients without subscriptions keep using `get_task` and `wait_task`, and clients that miss an update can read the task again or resubscribe while it remains available.

Workflow MCP tools are `run_workflow`, `get_workflow`, `list_workflows`, `cancel_workflow`, `resume_workflow`, and `wait_workflow_events`, which reads or long-polls `GET /v1/workflows/events`: one in-memory, ordered feed of run and step status changes per session, holding the newest 4096 events. A workflow spec contains a list of steps with `id`, `agentId`, and `input`, with optional dependencies (`needs`), fan-out (`foreach`), retries, repeat rules, and output matching. Inputs can reference outputs of ancestor steps with `{{stepId}}` or `{{stepId.output}}`; foreach steps also accept `{{item}}` and `{{index}}`. For example, submit a two-step pipeline where the second step consumes the first step's output:

```json
{"spec":{"name":"review","steps":[{"id":"draft","agentId":"writer","input":"Draft a short note about workflow automation."},{"id":"review","agentId":"reviewer","needs":["draft"],"input":"Review this draft: {{draft.output}}"}]},"waitMs":1000}
```

Workflow placeholders resolve only to ancestor step output or foreach values. A workflow run persists native JSON snapshots under `$AGENT_RELAY_STATE_DIR/workflows-native` (or `$A2A_RELAY_STATE_DIR/workflows-native`). Without either setting, the state directory defaults to `~/.local/state/agent-relay-native`, so workflow snapshots are stored in `~/.local/state/agent-relay-native/workflows-native`. Snapshots contain the spec and evolving run/step outputs. The native relay also reads Python JSONL journals from the same state directory’s `workflows` folder as read-only history. It leaves those journals untouched and never starts work during import. A native snapshot with the same ID takes precedence. Imported runs cannot be resumed or cancelled by the native relay; use the Python relay to resume them. A missing or truncated completion is reported as failed (`python_journal_incomplete`); malformed journals return an import error. Python journals do not contain request IDs or all failed-step details, so these cannot be recovered or used to deduplicate new submissions. Stop the Python relay before reading its journals to avoid an incomplete concurrent write; the native service caches imported views until restart or eviction. Journals larger than 16 MiB and non-regular files are rejected. `resume_workflow` resumes a stored run; completed steps are retained and unfinished steps are reset for execution. Per-step `retries` can retry failed tasks. If the relay restarts while a run is queued or running, loading its snapshot marks it failed with `relay_restarted`; resume it to continue unfinished steps. A `run_workflow` wait timeout returns the workflow ID so it can be checked or resumed later.

Workflow specs are limited to 64 steps and foreach lists to 32 items; retries are capped at five and repeat iterations at ten. A step's `cwd`, `options`, and `readOnly` are checked like those of `POST /v1/tasks`: a malformed value or a `cwd` outside the agent's roots refuses the run, and an option or `readOnly` the agent cannot honor fails the step. Workflow execution is local to the Rust relay.

Prototype and implementation dispatch requires `sourceRepo` and a full `baseCommit`, unless provenance is already recorded for that assignment revision. The source must be a repository root within the agent’s `allowedRoots` or its configured `cwd`; the native relay creates a worktree at that commit and runs the worker there. HTTP agents cannot use this local worktree for editing dispatch. With the run limit `auto_resume: true`, the native relay attempts to resume interrupted native-owned edits once at startup; permanent refusals receive one `resume_blocked` event, while transient failures can be retried on a later restart. Native team dispatch does not automatically wake work. Attempts are stored in SQLite. On restart, the native relay reconciles its own in-flight attempts without replaying tasks; it marks an attempt interrupted if its result cannot be confirmed. Existing Python-owned attempts are untouched. Automatic recovery never resumes Python-owned attempts.

## Client capabilities and fallbacks

Each feature below has its own issue: MCP task subscriptions (#606), durable
task outcomes (#626), pending replay and acknowledgement (#627), team request
replies (#628), notification preferences (#629), batched alerts (#630), the HTTP
outcome stream (#631), session capability reporting (#632), cascading
cancellation (#633), resume-once (#634), and opt-in steering (#635). The synthetic
end-to-end scenario `test_async_coordination_end_to_end` in `tests/service.py`
exercises the owner, tools-only, team, HTTP, resume, steering, restart-replay
and ack paths together against the native daemon.

| Client | Live hint | After disconnect / restart | Questions | Continuation | Steering | Fallback read |
| --- | --- | --- | --- | --- | --- | --- |
| Native MCP owner, resource subscriptions | One URI-only `notifications/resources/updated` per subscribed task whose effective `notify` mode selects its terminal status; stale and `silent` tasks send none | MCP notifications are not replayed. Resubscribe (a terminal task sends one update) or read the task; durable replay needs the HTTP owner row below | Owner team tools: `get_team_requests` lists unresolved requests you may see; reply with `replyTo` to resolve exactly that request | Not an MCP tool. HTTP `resume-once` only, for a bound, consented, idle session (see HTTP owner) | Not an MCP tool. HTTP `steer` only (see HTTP owner) | One `resources/read` (or `get_task`) per hint — never a status-poll loop |
| Native MCP tools-only (no subscribe) | None; no unsolicited output. `wait_task` waits only when the caller passes `maxWaitMs` | Same as above: read the task or history when ready; outcomes need the HTTP owner routes | Owner team tools as above | HTTP only | HTTP only | One `get_task` (or one explicit `wait_task`) per task when the lead is ready to read it |
| Bound worker (worker token, 8 MCP task tools) | May subscribe to its own child tasks; URI-only, same `notify` filtering, revoked when the worker task finishes | `GET /v1/outcomes` and pending/ack cover only its delegated children, and only while its worker token is still running; after it finishes the parent/owner reads instead | None on a worker token — questions travel on team-participant credentials (next row) | None: harness bindings and resume consent are owner-only | None: steering opt-in is owner-only | One scoped `get_task`/`list_tasks` read inside its own subtree |
| Team participant (5 MCP tools / participant HTTP) | No push: read the inbox when your turn runs | Team messages and unresolved requests persist in `teams.sqlite3` and survive a restart | `post_team_message` with `kind`/`requestKind` asks; `replyTo` answers the named request (first valid reply resolves it, a second gets `409 request_resolved`); only the addressed recipient or the lead may reply — see `docs/decisions.md` | None on a participant token | None on a participant token | One `get_team_inbox` / `get_team_requests` read per turn, then `ack_team_delivery` per event handled |
| HTTP owner (native daemon) | SSE `GET /v1/outcomes/stream` (`Last-Event-ID` resume, deduplicate by `eventId`) and urgent rows in `GET /v1/alerts` immediately; routine alerts batch for 60s | `GET /v1/outcomes/pending` replays unacknowledged, non-stale rows oldest-first across restarts (stale rows appear only in legacy `GET /v1/outcomes` with `stale: true`); ack with `POST /v1/outcomes/ack` (idempotent). Streaming never acknowledges | Owner team HTTP messages/requests as above | `POST /v1/sessions/{id}/resume-once`: attempts automatically on completion and manually on request, at most once per outcome, only for a bound + consented idle session; cancelled and notify-filtered outcomes are `suppressed` and stay in the pending inbox, stale outcomes are `suppressed` and omitted from pending/SSE replay | `POST /v1/sessions/{id}/steer`: only with registry `canSteer`, a busy probe that reports `canSteer`, and steering opt-in matching the binding (capability reads report `canSteer: true` for exactly that eligible busy case, `false` for idle/unsupported); every other outcome keeps `fallback: inbox` and reaches no model turn | One pending read (no cursor restarts the scan), then one ack per `eventId` handled |
| Python relay (Python MCP/HTTP, or the native client against it) | The native MCP client can still subscribe: its watch bridge uses the daemon's `?waitMs=` task reads. Python's own MCP server has no `resources/subscribe` | No `/v1/outcomes*`, `/v1/alerts` or stream routes: read tasks directly (`get_task` while in memory, task history after) | Plain team messages only: the Python server refuses `replyTo`, `requestKind` and the requests endpoint with `400 native_relay_required` | None (native-only) | None (native-only) | One `get_task`, or one explicit `wait_task`, per task |
| Offline inspect (native CLI) | None | Reads the local execution ledger only: `inspect tasks` / `inspect usage`. No local snapshot of inbox, outcomes, sessions or conversations | None | None | None | One offline ledger read; live questions still need the relay |

Fallback rules that hold for every row:

- A notification is a hint, never a result and never a turn: subscription
  updates carry only `relay://tasks/{taskId}`, and outcome/alert/SSE rows
  carry `eventId`, `taskId`, `delegator`, `status` and `finishedAt` only —
  no prompts, output, errors or credentials. Reading the task is always an
  authorized read of that one item.
- Deduplicate on the stable IDs: delegate `requestId`, outcome `eventId`
  (`task-outcome:<taskId>`), and the resume/steer ledger entries. Retrying a
  subscription, resume, steer or ack returns the recorded result and does
  not repeat the action.
- Cancelled and stale outcomes stay readable for audit (`get_task`, history,
  `/v1/outcomes`) but are suppressed by subscriptions, resume and steering,
  so a late result cannot restart cancelled work. Stale outcomes are also
  omitted from pending and SSE replay; the legacy `/v1/outcomes` read is
  the only replay surface that still returns them, with `stale: true`. HTTP-adapter cancellation
  stays `request_only` with `cancellationConfirmed: false`.
- `notify: silent` (or a stricter owner `notificationMode`) suppresses every
  alert surface including urgent streaming; the work remains retrievable by
  direct task/history reads.
- When a client cannot receive a hint (tools-only, disconnected, busy or
  unsupported session), the outcome simply stays unacknowledged in the
  pending inbox until the recipient reads and acks it. No fallback path
  starts or steers a model turn by itself.
`agent-relay doorway --state PATH pending` lists unexpired pending jobs in the
private Python lab doorway; `doorway --state PATH inspect JOB` checks the current
connector scope, expiry and profile fingerprint and shows the effective request
and approval digest. These owner-only commands read the existing private state
without creating files, approving jobs or contacting Relay. They require rollback-journal mode and refuse SQLite journal or WAL sidecars;
retry after the writer has finished and the database is in rollback-journal mode. The default state is `~/.agent-relay/doorway`.

The owner can run `doorway --state PATH --relay-port PORT approve JOB DIGEST`
to approve a local job, or `doorway --state PATH deny JOB` to deny it. Approval
rechecks the job and digest under the owner lock, durably claims it, and sends
one request to the loopback Relay using `AGENT_RELAY_TOKEN`. An uncertain
response leaves the job claimed; do not replay it. To approve an imported job,
provide `--inbox-port PORT` and a private `runner.key` in the state directory.
The inbox must authorize the claim before the local Relay is called. Imported
denials and unresolved origins remain unavailable.

Use `doorway --state PATH key-add NAME PROFILE...` to issue a connector token;
the token is printed once. `key-revoke NAME` revokes it and frees its name.
`refresh JOB` reads a Relay task status without regressing it, and
`resolve-unknown JOB` records an unresolved claim without dispatching it.

`doorway --state PATH init-runner-key` creates a private runner credential.
`doorway --state PATH --inbox-port PORT sync-once` imports pending inbox jobs
and reports local statuses; synchronization does not dispatch jobs.

`doorway --state PATH serve --port PORT` serves scoped MCP tools on numeric
IPv4 loopback. Submitted jobs remain pending for separate owner approval.

For an inbox, create a private `inbox-profiles.json` containing only an array of
aliases, initialize `runner.key`, and use `inbox-key-add NAME PROFILE...`.
`serve-inbox --port PORT` exposes the scoped inbox and runner protocol on loopback.

Launch `agent-relay console --inbox-state PATH --local-state PATH` from a private
terminal for the read-only owner console. Its one-use code starts a short-lived
browser session. Conversation text requires `--team-db PATH` and
`--show-conversation-text`. Connector management and pending job denial remain
disabled unless started with `--allow-key-management` and `--allow-job-denial`,
respectively. Connector secrets appear only in the creation or replacement response.

## Scope and limitations

This is an opt-in CLI with a subset of relay operations, not a drop-in replacement for every Python client feature. Live requests require the relay to be running and credentials to be configured. Task resource subscriptions are connection-local and in-memory: there is no durable notification replay, ask for the task again after reconnecting. Local inspection depends on the compatible local SQLite execution ledger and its schema. Offline inspection currently supports tasks and usage; it does not provide a local snapshot of inbox, sessions, or conversation history. The parity script covers selected behavior rather than exhaustive API equivalence.

## Release discovery

`agent-relay release discover --installed VERSION [--include-prereleases]` reads a JSON array of release metadata from standard input and prints the newest eligible offer as JSON, or `null` if none is newer. For example:

```sh
cargo run --locked -- release discover --installed 1.0.0 < releases.json
```

`agent-relay release inspect-checkout --installation PATH` inspects a clean,
user-owned canonical source checkout and returns its root, commit, and origin as
JSON. It runs locally without network access or checkout changes, and refuses
linked worktrees, package-managed locations, unsafe Git configuration, tracked
symlinks or submodules, and dirty trees. The command is owner-only and does not
stage or install an update. Git is selected from trusted system paths or the
absolute executable named by `AGENT_RELAY_GIT`; its environment is isolated.

`agent-relay release check [--installed VERSION] [--include-prereleases]` fetches metadata from the fixed GitHub API endpoint over TLS without credentials. It refuses redirects, limits requests to five seconds and responses to 512 KiB, and prints a JSON offer or `null`. It does not install updates or touch the notice cache. The offline discover command does not fetch releases, install updates, or change the release cache. It observes the same worker-context restrictions as other owner commands.

`agent-relay release validate-manifest --tag TAG --commit SHA` reads up to 512 KiB of raw manifest JSON from standard input and checks the stable tag, commit, repository, schema and file inventory. It prints a JSON object with `sha256` of the exact input bytes and `fileCount`. It rejects duplicate JSON keys, duplicate or unsafe paths, and path aliases. The supplied tag and commit are expectations, not independently verified release identity; this command does not establish authenticity, fetch files, or install anything. It is restricted to the relay owner.

`agent-relay release inspect --tag TAG` resolves a stable published release and its tag through the canonical GitHub API, validates its manifest, and prints the immutable release identity as JSON. It does not approve or install the release. Metadata redirects are refused; a manifest download may follow one HTTPS redirect to GitHub's designated asset hosts. This command requires the relay owner.

`agent-relay release approve --tag TAG --installation PATH` resolves and displays the exact stable release, then requires the release tag, full commit, and `approve` to be typed on a terminal. Specify the Python updater's installation root as `PATH`; consent is bound to its canonical path and expires after 15 minutes. The record uses the Python updater's private XDG state and can be consumed once by that updater. Approval alone does not stage, install, or activate anything, and cannot run noninteractively.

`agent-relay release verify-inventory --stage PATH --tag TAG --commit SHA` reads a manifest (up to 512 KiB) from standard input and verifies its file inventory against the private stage directory. It checks file paths, executable modes and SHA-256 content and refuses extra directories, unsafe file modes, links and special files. The stage's `.git` directory and `stage-receipt.json` are excluded. This owner-only command verifies content against the supplied manifest; the tag and commit are caller-supplied expectations, not independently authenticated. It does not check Git state, establish release identity, approve, stage, or install an update.

`agent-relay release stage --tag TAG --installation PATH` consumes matching, unexpired consent once and stages the approved commit in a private directory under XDG state. It checks the clean installation and manifest, clones only the canonical HTTPS repository with hooks and redirects disabled, verifies the detached tree, and writes a private receipt. The JSON output identifies the stage; failures remove the incomplete stage and require fresh approval. State must be outside the installation. This owner-only command does not activate or restart anything.

`agent-relay release verify-stage --stage PATH --commit SHA --tag TAG` reads a release manifest from standard input and verifies its inventory and Git state in a private stage. It requires a detached HEAD at the supplied commit, safe local Git configuration, and a working tree matching its index. It returns the manifest digest and file count. The caller must authenticate the tag, commit and manifest; this command does not read a receipt or install anything.

`agent-relay release verify-receipt --stage PATH` reads an independently obtained release identity JSON (up to 64 KiB), such as output from `release inspect`, from standard input. It checks the private stage receipt binds that identity, its exact manifest bytes and stage path, then verifies the stage inventory and Git state. This owner-only, read-only command does not obtain or authenticate the supplied identity, approve, or install an update.

### Rehearse an update drain

After staging a release, the owner can rehearse its drain against the running
loopback Python relay. Supply the independently obtained release identity JSON
on standard input:

```sh
agent-relay release rehearse-drain --stage /path/to/state/agent-relay/staging/stage-directory --installation /path/to/checkout < identity.json
```

The stage must be directly inside the configured state directory's `staging`
directory. The command verifies the stage, consumed consent, installation and
running revision before acquiring. It waits up to 15 seconds to acquire and
300 seconds for quiescence, then explicitly releases its own hold. Set
`AGENT_RELAY_URL` and `AGENT_RELAY_TOKEN` for the loopback relay. It does not
install or restart anything. If an acquire or release response is lost, a hold
may remain; an unrecoverable hold without a prepared transaction ends when the
relay restarts. Existing holds are left for their owners to recover.

### Prepare an update transaction

`agent-relay release prepare --tag TAG --stage PATH --installation PATH` resolves
and verifies the release again, checks the staged receipt, consumed consent and
clean installation, and acquires the running relay's exact-revision drain. It
writes the Python updater's private transaction journal and admission barrier;
the JSON result names the prepared transaction without exposing its capability.
Set `AGENT_RELAY_URL` and `AGENT_RELAY_TOKEN` for the loopback relay. The drain
remains held: use `agent-relay release status` and the Python updater's indicated
`recover-abort` command to inspect or abort it. This command does not activate,
install, or restart anything. If writing state fails, it attempts to release the
hold and reports any surviving journal or unreleased hold.

`agent-relay release recover-abort TRANSACTION_ID` aborts a prepared or draining
transaction after checking its private journal and state references, the running
revision, and its owned, quiescent drain. It restores and refreshes a missing
barrier before checking the drain, and accepts a relay restart that has ended the
hold. It then records the rollback, releases any remaining hold and clears the
journal after the relay confirms admission has reopened. If release or the final
refresh fails, the terminal journal is retained; use `agent-relay release recover TRANSACTION_ID` to finish recovery. No activation or restart is performed.

`agent-relay release activate --transaction-id ID --installation PATH` activates
a prepared transaction after checking the stage, checkout, owned quiescent drain,
and per-user service definition. It restarts the validated service and verifies
the exact new revision and admission barrier before completing. A failed attempt
returns a nonzero status; if automatic rollback cannot finish, use `agent-relay release recover TRANSACTION_ID` to inspect and finish recovery. Set `AGENT_RELAY_URL`
and `AGENT_RELAY_TOKEN` for the loopback relay.

`agent-relay release recover TRANSACTION_ID` finishes an activated or rolled-back
transaction, or rolls an interrupted activation back to its recorded prior
revision. It verifies drain release and admission before clearing the journal.
Prepared or draining transactions use `release recover-abort` instead.

The native server reads the updater's persistent state from
`$XDG_STATE_HOME/agent-relay` (or `~/.local/state/agent-relay`) at startup. A
live or invalid update state closes admission to new tasks, workflows and team
work; existing work can finish. Owner-only `GET /v1/admin/update/state` inspects
the loaded barrier, and `POST` refreshes it from disk after recovery. This
update state is separate from the native task journal directory.

The native server reports its build-time Git commit as `revision.commit` on
`/healthz` and the owner `/v1/agents` endpoint. The value is `null` when the
build could not verify clean native sources and lockfile against a Git commit.
The server does not run Git to determine its revision at runtime.

The native owner endpoint `/v1/admin/update/drain` acquires, inspects and
releases an in-memory exact-revision drain. It rejects new external admissions
while allowing accepted work to finish, and reports active task, queued task and
live workflow counts. A release requires the owning capability; a persistent
update barrier remains independent and can continue to block admission.

### Update a native package

Run the installed package's `agent-relay` (the executable named by the service
definition) with the native service's loopback URL and token:

```sh
export AGENT_RELAY_URL=http://127.0.0.1:43131
export AGENT_RELAY_TOKEN_FILE=/absolute/path/to/token
agent-relay release install    # download, prepare and apply the approved signed release
agent-relay release download   # or only fetch it; prints the next command
agent-relay release prepare-native --tag 1.2.3 --package /absolute/extracted-package
agent-relay release apply-native --transaction-id update-...
agent-relay release status-native
agent-relay release recover-native update-...
```

`download` fetches the package of the release approved with
`release approve-release` into the owner's state directory; see
[release updates](../../docs/release-updates.md#download). A package obtained
some other way can be passed to `prepare-native` once its release is approved.

`prepare-native` and `apply-native` need that approval, also for a package
installed by hand: run `release updates --check`, `release approve-release`,
then `release install`. Without it they refuse with `not_approved` before
anything is looked up, staged, paused or restarted. There is no way to skip
it. `status-native` and `recover-native` work without one, so a transaction
prepared by an older version can be cancelled. Until a release signing key is
compiled in, no release can be approved.

`prepare-native` resolves the stable release from the fixed GitHub metadata
(or reads an independently obtained release identity and manifest from private
`--identity PATH --manifest PATH` files) and verifies the candidate package
inventory, installed service definition, installed executable digest and
running revision. It acquires the owned quiescent drain and writes the private
journal and admission barrier; it does not swap or restart anything. A relay
that stays busy for `--wait-seconds` (1-600, default 120) defers the update.

`apply-native` takes the exclusive transaction lock, revalidates the service
and candidate, swaps the relay executable, restarts the service and verifies
the exact target revision with this transaction's barrier. After committing the
relay swap it updates `artifactd` from the approved package when both the
package and installation have it. An installed, unchanged artifact service is
restarted and checked for health. If the new artifact service fails, the old
artifact executable is restored and restarted, while the relay remains updated.
Recovery completes an interrupted artifact update. The command refreshes
admission and clears the journal, printing `"phase":"activated"`. Optional
`--wait-seconds` (1-600, default 120) bounds proofs. On failure it restores the
prior executable and returns nonzero; `status-native` reads the journal
without side effects, and `recover-native` finishes or rolls back a transaction
and is idempotent. Responses report `rolled_back`, `activated` or `cleared`.
When the release was approved through `release approve-release` or the console,
both commands also record `activated` or `failed` for it, which
`release updates` shows. A failed release can be approved again, explicitly.
When acquisition was interrupted before the journal was written,
`status-native` reports the persisted intent as `interrupted` with the
`recover-native` command that reconciles it without touching the drain.

Errors and recovery:

- `not_approved`: this exact release has no current approval; approve it, or cancel a prepared transaction with `release recover-native ID`.
- `command is available only to the relay owner`: unset `AGENT_RELAY_WORKER_TOKEN`, `AGENT_RELAY_TEAM_TOKEN` and `AGENT_RELAY_PARENT_TASK_ID`.
- `owner endpoint ... does not match`, `owner endpoint is unreachable` or `revision differs`: set `AGENT_RELAY_URL` to the service port and the token to the service's token file.
- `stale install`, `candidate ...` or `package ...`: the installed executable or candidate changed; re-extract a private package and prepare again.
- `native service definition changed` or `unsafe service`: restore the installer-owned definition before retrying; nothing was swapped.
- `another updater owns the transaction lock`: wait for or recover the existing transaction.
- `server stayed busy` or `drain is not quiescent`: active work prevented the pause; retry prepare when idle.
- `activation failed; the prior executable was restored`: verified rollback completed; confirm `status-native` reports no transaction and submit work.
- `outcome could not be recorded`: the update or rollback is complete, but the release notice store refused the write. Fix the named store error and run `release recover-native ID`.
- `recovery required; retry recovery`: the barrier, journal and backup were retained; fix the named condition and rerun `release recover-native ID` until it reports `recovered`. Never delete update state by hand.
- `acquisition intent is ... exceeding the 65536-byte limit`: prepare rejected the newly serialized intent before acquiring the drain; shorten the package or service paths and retry. This attempt did not pause or swap the service.
- `acquisition intent exceeds the 65536-byte limit`: status or recovery found an oversized intent already persisted on disk. A pause may already exist, so do not assume the service is accepting work or delete/replace update state. Preserve the state files, inspect the update directory and barrier, and escalate for operator-assisted recovery if the intent cannot be read; rerunning recovery will report the same error until the persisted state is safely resolved.
- `refusing recovery without exclusive ownership` or `foreign drain is held`: a reachable daemon or another hold prevents proving the old pause is gone. Stop the reachable daemon or release the foreign hold, then rerun `recover-native`; the barrier, journal and verified backup remain in place until recovery proves exclusive ownership.

## Immutable task outputs (#871, for #872/#873)

Opt-in only. `AGENT_RELAY_OUTPUT_STORE=persistent` (default: unset or any
other value = `transient`) stores a completed task's output once so several
authorized consumers can reference it without the lead copying it. Transient
mode keeps objects and references in memory only and creates no files, so
existing privacy-sensitive installs persist nothing new. Quota:
`AGENT_RELAY_OUTPUT_STORE_MAX_BYTES` (positive integer, default 67108864);
over-quota publishes fail with `quota_exceeded` and leave no payload or
reference. Only `completed` tasks with output publish, on the completion
path in `engine.rs`, before the terminal journal record; the task then gains
`outputObjectId`. A store failure is logged without output content and does
not fail the task. Existing capture limits apply upstream: `byteLen` is the
stored length and `truncated` (from `outputTruncated`) distinguishes a
capture-limited copy from full content. No prompts or credentials are stored
in metadata or logs; metadata holds only ids, lengths, SHA-256 (integrity
check, not content addressing or deduplication) and timestamps.

Storage (persistent, under `<state-dir>/outputs/`, dirs `0700`, files `0600`):

- `objects/<objectId>.bin` — the single immutable payload. Published by
  writing `<objectId>.tmp-<uuid>`, fsyncing it, renaming into place and
  fsyncing the directory, all before the metadata commit.
- `outputs.sqlite3` — SQLite (`synchronous=FULL`) metadata:
  `objects(object_id PK, task_id, attempt_id, delegator, byte_len,
  truncated, sha256, created_at, UNIQUE(task_id,attempt_id))` binds one
  task+attempt to exactly one object version; a retry with identical bytes
  returns the same object, different bytes fail with `conflict`, and a new
  attempt (new `attemptId`; non-team tasks use their task id) gets a new
  object and can never mutate an existing reference.
  `refs(ref_id PK, object_id FK, scope_kind, scope_id, created_by,
  created_at, UNIQUE(object_id,scope_kind,scope_id))` — reference IDs are
  separate opaque UUIDs. On open, tmp files and payload files with no
  committed row are removed, and rows whose file is missing are deleted with
  their references, so a crash before commit never exposes a broken
  reference (#872 can add expiry/retention/pin columns to `refs`/`objects`).

Reference API (`rust/relay/src/output_store.rs`, exposed in `service.rs`;
an ID or path never grants permission — reads check the authenticated
principal server-side: owner, or exact `(scopeKind, scopeId)` match;
object-level reads additionally allow the object's own delegator/task
principal):

- `POST /v1/output-references` (owner only) `{objectId | taskId+attemptId,
  scopeKind: owner|delegator|task|worker, scopeId}` → `201` reference JSON
  (`refId`, `objectId`, `taskId`, `attemptId`, `byteLen`, `truncated`, …).
  Repeating a scope returns the existing reference.
- `GET /v1/output-references/{refId}` → one bounded page (see below).
  With no paging params it returns the first page (default limit 65536),
  not the whole object, so large outputs are never loaded unbounded.
- `GET /v1/output-references/{refId}/metadata` (alias `/inspect`) →
  metadata only, no bytes: `objectId`, `version` (= objectId, the
  immutable version identity), `refId`, `taskId`, `attemptId`,
  `byteLen` (size in bytes), `contentType`/`type`, `truncated`/`complete`,
  `sha256`, `createdAt`, `expiresAt` (nullable; #872 lifecycle pending),
  `scopeKind`, `scopeId`. Inspect before reading.

Bounded pages (#873): offsets and limits are **bytes**, not chars. A page
may end inside a multibyte UTF-8 sequence; concatenate `contentBase64`
across pages and decode only then. `text` is present only when that exact
slice is valid UTF-8 (else `null`) — no bytes are dropped or repeated.
Page fields: `offset`, effective `limit` (clamped to 1048576),
`bytesReturned`, `nextOffset` (`null` at EOF), `eof`, `contentBase64`,
plus all metadata above. `limit=0`, negative/non-numeric ranges and
`offset > byteLen` → `400 invalid_request`; `offset == byteLen` → empty
EOF page. Pages are read with seek + a bounded read of only the slice,
never a full-file load, and the served `version` never changes when a
newer attempt publishes. Every inspect/page re-checks scope, expiry
(`410 expired`) and revocation: a running worker token (`task/<own id>`,
`worker/<own id>`, or team `worker/<participant>`) reads only references
granted to it, and cancellation/revocation denies the next page. Errors
map `forbidden`→403, `not_found`→404, `expired`→410, `conflict`→409,
`quota_exceeded`→413, `invalid_request`→400. No raw filesystem paths ever
appear in responses. MCP (owner and worker): `inspect_output {refId}`,
`read_output_page {refId, offset?, limit?}`.

Client example:

```bash
AUTH="authorization: Bearer $(cat ~/.config/agent-relay/token)"
curl -sS -H "$AUTH" http://127.0.0.1:43124/v1/output-references/$REF/metadata
curl -sS -H "$AUTH" "http://127.0.0.1:43124/v1/output-references/$REF?offset=0&limit=65536"
# follow nextOffset until eof=true; base64-decode and concatenate bytes
```
- Rust: `OutputStore::open/open_with`, `publish(task, attempt, delegator,
  bytes, truncated)`, `create_reference`, `resolve`, `read_by_reference`,
  `read_range(ref, principal, offset, max_len)`, `inspect`, `read_page(ref, principal, offset, limit) -> Page`, `revoke_reference`, `publish_typed(..., content_type, expires_at)`, `read_by_object`,
  `get_by_task_attempt`, `Principal::{owner,new}`.

### Retention, expiry and cleanup (#872, for #873/#874)

Retention is **per reference**, on top of the immutable object binding above.
Kinds: `transient` (process lifetime / until explicit removal),
`task_lifetime` (no time expiry; expires when `revoke_task_lifetime(taskId)`
ends the task's lifetime), `ttl_seconds` (fixed deadline), and `pinned`
(never expires until unpinned or removed). Defaults and limits:

- Persistent store: a reference created without a retention gets
  `ttl_seconds = 86400` counted **from the object's completion**
  (`objects.expires_at_ms`), and the object itself carries that same default
  deadline for object-level reads. `MAX_TTL_SECS = 2592000` (30 days) caps
  any TTL and any extension, counted from when it is set.
- Transient mode (`AGENT_RELAY_OUTPUT_STORE` unset/other) never silently
  persists: references default to `transient`, objects have no deadline,
  and nothing is written to disk. Persistence is still opt-in only.

Schema (additive, migrated idempotently on open — no data loss for #871
databases; existing references become `ttl_seconds` expiring 86,400 s after
their object's completion):

- `objects` gains `created_at_ms`, `expires_at_ms`.
- `refs` gains `retention_kind` (default `'ttl_seconds'`),
  `expires_at_ms` (NULL for transient/task-lifetime/pinned), `pinned`,
  `revoked`.
- `leases(lease_id PK, object_id, ref_id, expires_at_ms)` — read leases,
  300 s each; all leases are dropped on restart (a dead process holds
  no read).
- `dependency_holds(hold_id PK, workflow_id, step_id, object_id,
  created_at_ms, UNIQUE(workflow_id, step_id, object_id))` — workflow
  dependency holds (below).

Expiry is enforced **at access time**, before any cleanup: `resolve`, reads
and range reads check liveness against the store clock (injectable via
`OutputStore::open_with_clock(state_dir, mode, quota, clock)` for tests;
production uses the current time). An expired or revoked reference fails
with `expired: …` → HTTP **410** (`{"error":"expired"}`), immediately and
identically before and after cleanup runs. Expired references can never be
extended, pinned or re-created into life — re-creating the same scope
returns the existing (still expired) reference. Object-level reads follow
the object's default deadline unless a live reference or dependency hold
still protects the bytes.

Owner-authorized policy changes only (workers/delegators get `forbidden`;
pinning at creation likewise requires the owner principal):

- `POST /v1/output-references/{refId}/extend` `{ttlSeconds}` — owner;
  `ttl_seconds` references only; new deadline must be later and within
  30 days from now.
- `POST /v1/output-references/{refId}/pin` — owner; live references only.
- `POST /v1/output-references/{refId}/unpin` `{ttlSeconds?}` — owner;
  pinned references only; defaults to 86,400 s from now.
- `DELETE /v1/output-references/{refId}` — owner; unlinks that reference.
- `POST /v1/output-references/cleanup` — owner; runs one reclaim pass and
  returns `{objectsDeleted, refsDeleted, bytesReclaimed, objectsKept}`.
- Creation accepts `{retention:{kind, ttlSeconds}}` (or top-level
  `retentionKind`/`ttlSeconds`) on `POST /v1/output-references`.
- Rust: `Retention::{Transient,TaskLifetime,TtlSeconds,Pinned}` +
  `Retention::parse`, `create_reference_for(..., retention, principal)`,
  `extend_reference`, `pin_reference`, `unpin_reference`,
  `remove_reference`, `revoke_task_lifetime`, `acquire_read_lease` /
  `release_read_lease` / `begin_read` (RAII `ReadGuard`),
  `acquire_dependency_hold` / `release_dependency_holds_for_step|_workflow`,
  `cleanup() -> CleanupReport`.

Cleanup/reclaim: bytes (and the object's rows) are deleted only when no
live reference, no dependency hold and no live read lease remains — an
object with no references is reclaimed once its default deadline passes.
Cleanup runs on engine open (persistent mode) and on demand via the owner
route; it is restart-safe because protection is recomputed from the
persisted rows each pass. Quota pressure never evicts protected data:
publishing over quota fails with `quota_exceeded` (413) and leaves pinned,
unexpired and held content intact. Unlinking one reference does **not**
erase other permitted copies: other references to the same object, other
objects, and any content already exported outside the store are unaffected;
the unlinked object's bytes are reclaimed only when nothing protects them
any more.

Workflow dependency holds: when a workflow step starts, for each completed
`needs` step the runner (`workflow_run.rs`) looks up each task's
`outputObjectId` and acquires a hold on that exact immutable object version
for `(workflowId, stepId)`. Holds are persisted additively in the step
record as `_outputDeps` (`[{holdId, workflowId, stepId, objectId,
createdAtMs, fromStep}]`, hidden from the public workflow projection like
`_current`), re-acquired idempotently on recovery/retry, and released when
the step reaches a terminal state (or the workflow is cancelled/failed).
A hold blocks cleanup so an already-authorized downstream step cannot lose
its upstream bytes mid-run; it grants no read access by itself and never
resurrects an expired reference. With the store transient/off, no holds are
taken and behavior is unchanged; old workflow records remain readable.

## Large swarm handoffs by reference (#874)

Small prompts stay inline and validate exactly as before. When a report is
too large for the selected adapter's command-line limit
(`AGENT_RELAY_MAX_COMMAND_INPUT_BYTES`), the lead never copies the body into
a prompt. The lead creates references to completed task outputs, previews the
submission, and submits a short synthesis input with `inputReferences`. The
relay mints an independent consumer reference per admitted task (scoped to
`worker/<taskId>`, bound to the exact immutable object version) and injects
a small manifest of granted refs (refId, version, byteLen, truncated,
contentType — never a body) into the worker input. The manifest counts
toward the encoded-size validation at preview, admission and dispatch, and
consumer grants are revoked when the task reaches a terminal state.

Managed workflow steps in `GET /v1/workflows/{id}` report `lastProgress`,
opt-in live/peak `resources` (`rssBytes`, `peakRssBytes`, `cpuSeconds`), `timings`
(`queueMs`, `runtimeMs`), and provider-reported token `usage` (explicitly
marked `{ "available": false, "reason": "provider_usage_unavailable" }` when
the adapter reports none), plus an aggregated workflow `summary`. Set
`AGENT_RELAY_WORKFLOW_RESOURCE_SAMPLING=1` on the daemon to sample process CPU
and RAM; sampling is off by default. Missing usage fields remain null, including
aggregates when any contributing task or step did not report the field.


`POST /v1/tasks/preview` (and MCP `preview_task`) runs the same validation as
admission with zero launches. It returns the effective identity from the
agent view (provider/model/harness, adapter, readOnly/launchability), the
actual encoded bytes (role-prepended input plus manifest), `allowedBytes`,
`overBy`, a stable refusal code when the task cannot run, the selected
reference metadata only, the delivery plan (local vs external transfer; HTTP
adapters are flagged external with approval required and are never offered
reference delivery), and supported alternatives. Oversized submissions still
fail with the old codes (`command_input_too_large` / `role_input_too_large`),
now carrying `actualBytes`, `allowedBytes`, `overBy`, `limit`/`limitEnv` and
`supportedAlternatives`. `includeOutput=false` on `GET /v1/tasks`,
`GET /v1/tasks/{id}` (and MCP `get_task`/`wait_task`) returns
`outputObjectId`/`outputBytes` without the `output` body; the default (`true`)
preserves existing clients.

```sh
AUTH="Authorization: Bearer $TOKEN"
BASE=http://127.0.0.1:43124

# Preview an oversized inline prompt (no task is created):
curl -sS -X POST -H "$AUTH" -H 'Content-Type: application/json' $BASE/v1/tasks/preview \
  -d '{"agentId":"synth","input":"<large text>"}'

# Create references from completed task-output metadata (no bodies read):
curl -sS -X POST -H "$AUTH" -H 'Content-Type: application/json' $BASE/v1/output-references \
  -d '{"objectId":"<objectId>","scopeKind":"delegator","scopeId":"lead"}'

# Preview the short synthesis task with the selected references:
curl -sS -X POST -H "$AUTH" -H 'Content-Type: application/json' $BASE/v1/tasks/preview \
  -d '{"agentId":"synth","input":"Synthesize the selected reports.","inputReferences":["<refId>"]}'

# Submit it (retrying the same requestId replays the same pinned versions):
curl -sS -X POST -H "$AUTH" -H 'Content-Type: application/json' $BASE/v1/tasks \
  -d '{"agentId":"synth","input":"Synthesize the selected reports.","requestId":"synth-1","inputReferences":["<refId>"]}'

# Poll without ever receiving report bodies:
curl -sS -H "$AUTH" "$BASE/v1/tasks/<taskId>?includeOutput=false"

# Inside the worker (scoped token in AGENT_RELAY_WORKER_TOKEN):
curl -sS -H "Authorization: Bearer $AGENT_RELAY_WORKER_TOKEN" \
  "$AGENT_RELAY_URL/v1/output-references/<consumerRefId>/metadata"
curl -sS -H "Authorization: Bearer $AGENT_RELAY_WORKER_TOKEN" \
  "$AGENT_RELAY_URL/v1/output-references/<consumerRefId>?offset=0&limit=8192"
```

Expired source references deny preview, submission, metadata and pages with
`410` before cleanup; an already-admitted task's consumer grant still reads
its exact pinned version after the source expires. Revoked references deny
with `403`. The whole flow is proven end to end by
`rust/relay/tests/large_handoff_e2e.rs` (five 50 KiB reports, a synthesis
worker reading 8 KiB pages, an unrelated sixth reference denied).

### Local PTY detach proof (Unix)

Run `cargo run --manifest-path rust/relay/Cargo.toml --example pty_detach` from
repository root. The local fixture increments an in-memory value in a real PTY
child. The first viewer detaches, the owner resizes the PTY, and the second
viewer checks the same PID, value, and new dimensions before a clean exit.
Responses are limited to 1024 bytes and three seconds; failure kills and reaps
the child. No model, network service, or production dispatch is involved.
This is a single-process lifetime proof, not a persistent service: it does not
support owner restarts, multiple simultaneous viewers, automatic replay,
terminal rendering, or cross-harness subscription reuse.
