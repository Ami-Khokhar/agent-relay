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

## Portable native archive

From the repository root, run `scripts/package-native.sh --output-dir DIR` to
build a host release with the locked Cargo dependencies and write a tarball plus
its SHA-256 checksum. The archive contains the native binary, license, usage
notes, and checksums for its contents. Use `--debug` for a development build.
The binary does not require Python at runtime; it requires a compatible host OS,
architecture, and system libraries. Building does not install or start a service.

The archive records its top directory as owner-only (mode 0700). The internal
executable swap primitive requires that private mode. For older archives or
extractors that change permissions, inspect the extracted directory and use
`chmod 700` on it before any future swap. It replaces only `agent-relay`; it does not
update `SHA256SUMS`, the installer, license, or other archive files. No CLI
currently exposes this primitive, and it does not restart a service.

After extracting the archive, a non-root owner can opt in to a separate user
service with `./install-native-service.sh install --token-file /absolute/token
--agents-file /absolute/agents.json`. Provide an owner-only token file and a
native agent registry before running it. The package must remain at the same
path. The service uses loopback port 43125 by default (`--port` overrides it),
a separate native state directory, and a separate service identity. The manager
accepting the request does not prove the daemon started or authenticated; check
its user service status. Run `./install-native-service.sh uninstall` to remove
the service definition while retaining credentials and state.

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

Workflow MCP tools are `run_workflow`, `get_workflow`, `list_workflows`, `cancel_workflow`, and `resume_workflow`. A workflow spec contains a list of steps with `id`, `agentId`, and `input`, with optional dependencies (`needs`), fan-out (`foreach`), retries, repeat rules, and output matching. Inputs can reference outputs of ancestor steps with `{{stepId}}` or `{{stepId.output}}`; foreach steps also accept `{{item}}` and `{{index}}`. For example, submit a two-step pipeline where the second step consumes the first step's output:

```json
{"spec":{"name":"review","steps":[{"id":"draft","agentId":"writer","input":"Draft a short note about workflow automation."},{"id":"review","agentId":"reviewer","needs":["draft"],"input":"Review this draft: {{draft.output}}"}]},"waitMs":1000}
```

Workflow placeholders resolve only to ancestor step output or foreach values. A workflow run persists native JSON snapshots under `$AGENT_RELAY_STATE_DIR/workflows-native` (or `$A2A_RELAY_STATE_DIR/workflows-native`). Without either setting, the state directory defaults to `~/.local/state/agent-relay-native`, so workflow snapshots are stored in `~/.local/state/agent-relay-native/workflows-native`. Snapshots contain the spec and evolving run/step outputs. The native relay also reads Python JSONL journals from the same state directory’s `workflows` folder as read-only history. It leaves those journals untouched and never starts work during import. A native snapshot with the same ID takes precedence. Imported runs cannot be resumed or cancelled by the native relay; use the Python relay to resume them. A missing or truncated completion is reported as failed (`python_journal_incomplete`); malformed journals return an import error. Python journals do not contain request IDs or all failed-step details, so these cannot be recovered or used to deduplicate new submissions. Stop the Python relay before reading its journals to avoid an incomplete concurrent write; the native service caches imported views until restart or eviction. Journals larger than 16 MiB and non-regular files are rejected. `resume_workflow` resumes a stored run; completed steps are retained and unfinished steps are reset for execution. Per-step `retries` can retry failed tasks. If the relay restarts while a run is queued or running, loading its snapshot marks it failed with `relay_restarted`; resume it to continue unfinished steps. A `run_workflow` wait timeout returns the workflow ID so it can be checked or resumed later.

Workflow specs are limited to 64 steps and foreach lists to 32 items; retries are capped at five and repeat iterations at ten. Step `cwd`, `options`, and `readOnly` are rejected. Workflow execution is local to the Rust relay.

Prototype and implementation dispatch requires `sourceRepo` and a full `baseCommit`, unless provenance is already recorded for that assignment revision. The source must be a repository root within the agent’s `allowedRoots` or its configured `cwd`; the native relay creates a worktree at that commit and runs the worker there. HTTP agents cannot use this local worktree for editing dispatch. With the run limit `auto_resume: true`, the native relay attempts to resume interrupted native-owned edits once at startup; permanent refusals receive one `resume_blocked` event, while transient failures can be retried on a later restart. Native team dispatch does not automatically wake work. Attempts are stored in SQLite. On restart, the native relay reconciles its own in-flight attempts without replaying tasks; it marks an attempt interrupted if its result cannot be confirmed. Existing Python-owned attempts are untouched. Automatic recovery never resumes Python-owned attempts.

## Scope and limitations

This is an opt-in CLI with a subset of relay operations, not a drop-in replacement for every Python client feature. Live requests require the relay to be running and credentials to be configured. Local inspection depends on the compatible local SQLite execution ledger and its schema. Offline inspection currently supports tasks and usage; it does not provide a local snapshot of inbox, sessions, or conversation history. The parity script covers selected behavior rather than exhaustive API equivalence.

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

`agent-relay release check --installed VERSION [--include-prereleases]` fetches metadata from the fixed GitHub API endpoint over TLS without credentials. It refuses redirects, limits requests to five seconds and responses to 512 KiB, and prints a JSON offer or `null`. It does not install updates or touch the notice cache. The offline discover command does not fetch releases, install updates, or change the release cache. It observes the same worker-context restrictions as other owner commands.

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
export AGENT_RELAY_URL=http://127.0.0.1:43125
export AGENT_RELAY_TOKEN_FILE=/absolute/path/to/token
agent-relay release prepare-native --tag 1.2.3 --package /absolute/extracted-package
agent-relay release apply-native --transaction-id update-...
agent-relay release status-native
agent-relay release recover-native update-...
```

`prepare-native` resolves the stable release from the fixed GitHub metadata
(or reads an independently obtained release identity and manifest from private
`--identity PATH --manifest PATH` files) and verifies the candidate package
inventory, installed service definition, installed executable digest and
running revision. It acquires the owned quiescent drain and writes the private
journal and admission barrier; it does not swap or restart anything.

`apply-native` takes the exclusive transaction lock, revalidates the service
and candidate, swaps only the executable, restarts the service and verifies
the exact target revision with this transaction's barrier. It refreshes
admission and clears the journal, printing `"phase":"activated"`. Optional
`--wait-seconds` (1-600, default 120) bounds proofs. On failure it restores the
prior executable and returns nonzero; `status-native` reads the journal
without side effects, and `recover-native` finishes or rolls back a transaction
and is idempotent. Responses report `rolled_back`, `activated` or `cleared`.
When acquisition was interrupted before the journal was written,
`status-native` reports the persisted intent as `interrupted` with the
`recover-native` command that reconciles it without touching the drain.

Errors and recovery:

- `command is available only to the relay owner`: unset `AGENT_RELAY_WORKER_TOKEN`, `AGENT_RELAY_TEAM_TOKEN` and `AGENT_RELAY_PARENT_TASK_ID`.
- `owner endpoint ... does not match`, `owner endpoint is unreachable` or `revision differs`: set `AGENT_RELAY_URL` to the service port and the token to the service's token file.
- `stale install`, `candidate ...` or `package ...`: the installed executable or candidate changed; re-extract a private package and prepare again.
- `native service definition changed` or `unsafe service`: restore the installer-owned definition before retrying; nothing was swapped.
- `another updater owns the transaction lock`: wait for or recover the existing transaction.
- `server stayed busy` or `drain is not quiescent`: active work prevented the pause; retry prepare when idle.
- `activation failed; the prior executable was restored`: verified rollback completed; confirm `status-native` reports no transaction and submit work.
- `recovery required; retry recovery`: the barrier, journal and backup were retained; fix the named condition and rerun `release recover-native ID` until it reports `recovered`. Never delete update state by hand.
- `acquisition intent is ... exceeding the 65536-byte limit`: prepare rejected the newly serialized intent before acquiring the drain; shorten the package or service paths and retry. This attempt did not pause or swap the service.
- `acquisition intent exceeds the 65536-byte limit`: status or recovery found an oversized intent already persisted on disk. A pause may already exist, so do not assume the service is accepting work or delete/replace update state. Preserve the state files, inspect the update directory and barrier, and escalate for operator-assisted recovery if the intent cannot be read; rerunning recovery will report the same error until the persisted state is safely resolved.
- `refusing recovery without exclusive ownership` or `foreign drain is held`: a reachable daemon or another hold prevents proving the old pause is gone. Stop the reachable daemon or release the foreign hold, then rerun `recover-native`; the barrier, journal and verified backup remain in place until recovery proves exclusive ownership.
