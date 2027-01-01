# Local agent relay

One agent can submit a task to another agent through a small local HTTP service. The relay owns task IDs, status, cancellation, timeouts, and a registry of adapters. An MCP stdio entry point exposes the same service as tools to orchestrating agents.

## Install on macOS or Linux

Fresh installs use the Rust relay, MCP server and artifact service. From a checkout, run these commands as your regular user with stable Rust (Cargo), a C compiler, Python 3.9+ for setup, and curl available.

```bash
bash scripts/install-service.sh
~/.local/bin/agent-relay info
~/.local/bin/agent-relay release check
```

The first install builds the binaries locally. Configure your coding client to run the absolute path to `~/.local/bin/agent-relay` with the argument `mcp`. For onboarding and registration examples, run `bash skills/agent-relay/scripts/setup.sh`.

**Existing Python installs** keep their runtime. To migrate, finish active work, close MCP clients and follow the [switch and switch-back instructions](docs/cutover-inventory.md#2-scriptsinstall-native-servicesh-native-service-installer). For a new Python installation use `bash scripts/install-service.sh --python`. See [native setup and limitations](rust/relay/README.md) before switching a machine that uses Cloud Doorway.

### Compare launch paths

All three paths listen on loopback by default. Check which path started the
relay before you send a verification request.

| Launch path | Runtime | Default port and override | Default state |
|---|---|---|---|
| `bash scripts/install-service.sh` | Rust for a fresh install on Linux and macOS. An existing Python service stays on Python. Use `--python` for a new Python install. | `43124`. Set `A2A_RELAY_PORT`, which takes precedence over `AGENT_RELAY_PORT`. | Rust uses `~/.local/state/agent-relay-native-service`. Python uses `~/.local/state/agent-relay`. |
| `./install-native-service.sh install --token-file PATH --agents-file PATH` from an unpacked native package | Rust, in a separate service. | `43131`. Use `--port PORT`. This installer ignores port environment variables. | `~/.local/state/agent-relay-native-service`, with `XDG_STATE_HOME` set to its `xdg/` subdirectory. |
| Manual `agent-relay serve` or `python3 src/server.py` | Rust or Python, depending on the command. | `43124`. Set `AGENT_RELAY_PORT`, which takes precedence over `A2A_RELAY_PORT`. | Rust uses `~/.local/state/agent-relay-native`. Python uses `~/.local/state/agent-relay`. |

For a manual launch, set `AGENT_RELAY_STATE_DIR` to override the state directory.
The alias `A2A_RELAY_STATE_DIR` has lower priority. Neither installer saves a
caller-supplied state directory into the service. A rerun of
`scripts/install-service.sh` leaves an existing native service unchanged, so it
does not apply a new port to that service. The standalone `switch` command
differs from `install`: it keeps the previous Python service's port and state.
See the [cutover inventory](docs/cutover-inventory.md) and the
[native package instructions](rust/relay/README.md#portable-native-archive).

### Identify the responding runtime

Call the unauthenticated health endpoint on the port you intend to verify.
This request sends no token:

```bash
curl --noproxy '*' --silent --show-error --fail http://127.0.0.1:43124/healthz
```

- Rust returns `revision.commit` and a `schema` field. The commit is the one
  recorded when the binary was built. It is `null` if the build could not
  establish a clean revision.
- Python returns `revision.commit`, `revision.short`, `revision.date`, and an
  `update` field. Python records the checkout's commit when the server starts.
  It returns `"unknown"` if it cannot read that commit.

Compare `revision.commit` with `git rev-parse HEAD` in the checkout you are
checking. Health responses do not authenticate the responding process. Set
`AGENT_RELAY_URL` to the same endpoint before running a native verification
client. The installed `~/.local/bin/agent-relay` wrapper can set its own relay
settings, so use a directly built binary when checking a disposable endpoint.

For longer projects, [agent teams](docs/team-board.md) add a lead-managed roster,
durable assignments and addressed discussions, separate editing worktrees, and a
read-only browser board at `/board/`. The user continues talking to the lead in
their existing client; worker discussions are available in the board's side panel.

## Owner delivery inbox

The owner has one unified inbox for addressed team messages and artifact thread messages. `--as` names the addressed participant (for example, `codex`); it does not change the owner-only authorization.
Use `agent-relay inbox peek --as codex` to inspect, or `agent-relay inbox claim --as codex`
to claim pending deliveries. Each item identifies its `surface`, source and id. A thread
acknowledgment records the latest activity in that thread, so new replies can make it appear
pending again. Reply or resolve the conversation in its native team or artifact thread; inbox
acknowledgment only records receipt. Claims expire and can be retried after a 2–300 second
lease; keep receipts private and provide them only to `ack` or `release` (prefer `--receipt-stdin`).
The inbox merges native stores; it does not replace them or move their data. See the [inbox API](skills/agent-relay/references/api.md#owner-delivery-inbox).

## Start here

### Owner history

The owner can read a federated history of tasks, conversations, and usage with
`GET /v1/history/tasks`, `/v1/history/conversations`, and `/v1/history/usage`,
or the matching owner MCP tools. These are read-only views over Relay records
and native team/artifact delivery state. They do not rerun work. Task history
contains durable execution metadata only; prompts, outputs, and errors are not
included. Conversation delivery reflects the native acknowledgement or
claim/resolution state. Usage includes task counts, runtime, and input/output
character totals. Token totals and missing-report counts appear when an adapter
reports structured `inputTokens` and/or `outputTokens`; token coverage can vary.
See the [history API](skills/agent-relay/references/api.md#owner-history).



[Development map and checks](docs/development.md) helps contributors and agents
find the right tests. Run `python3 scripts/verify.py fast` from the repository root.

[Cloud Doorway lab](docs/cloud-doorway.md) covers the opt-in loopback MCP
listener and its local approvals. Relay has no public entrance for cloud
clients. The offline console below is a design preview.

[Agent Relay system explainer](docs/agent-relay-explainer.html) maps how a task
moves through the local system and separates current behavior from proposals.
Download the HTML file and open it in a browser for the interactive version.

[Console design prototype](docs/prototypes/agent-relay-console/README.md) is a
standalone, offline preview of the Team Board, Conversations, API Keys, and
Cloud Doorway. It is separate from the shipped read-only `/board/`.

## Run

`agent-relay status` shows in one look what needs you, what is stuck, what runs and
what is done, under the project it belongs to. `agent-relay status --json`,
`GET /v1/status` and the owner MCP tool `get_relay_status` give the same answer.

- **Needs you**: open questions, recovery offers, policy proposals and unread notices.
- **Stuck**: tasks and workflows that failed, timed out or were interrupted, blockers
  and questions to a lead without an answer, and messages to a worker that Relay cannot wake.
- **Running**: queued and running work.
- **Done**: completed tasks and workflows.

Each group has a complete count and its ten newest items. A workflow is one item, and
a failed team task that waits for your decision appears only under Needs you. Stuck and
done cover the last 72 hours; `--since 12h` changes that, and `--project NAME` shows one
project. The answer repeats what Relay recorded and shows no prompt or output of a task.

The command never starts a service. When Relay does not run, it says so and ends with
exit code 1. Workers and team participants do not receive this answer.
Use the status to orient first, then consult [delegation preferences](docs/delegation-preferences.md)
before multi-step delegation. Use [agent teams](docs/team-board.md) for lead-managed
assignments, discussions, and review outcomes. Publish supporting files through the
[artifact service](docs/artifacts.md) so review evidence stays linked to the work.

To run the Rust service manually without a service manager, build it with `cargo build --locked --manifest-path rust/relay/Cargo.toml`, configure your registry and run `rust/relay/target/debug/agent-relay serve`. For the Python runtime, use `python3 src/server.py` and `python3 src/mcp_server.py`.

If the service is installed and the installer's bin directory (`~/.local/bin`) is on your `PATH`, `agent-relay info` reports what a person needs to know without touching the source tree: the relay URL, the artifact release page, the token path and the checkout in use.

See [Compare launch paths](#compare-launch-paths) for the port and state directory of each service. Every `/v1/` request needs the API token (see [Local security model](#local-security-model)); the relay creates it on first start at `~/.config/agent-relay/token`, and the MCP interface and `scripts/smoke.sh` read it from there. Start the MCP interface in a second process when the orchestrating client supports MCP:

```bash
~/.local/bin/agent-relay mcp
```

Use the `check_updates` tool to check for a newer stable release without downloading or installing it. It reports `installedVersion` (on disk), `runningMcpVersion` (loaded at startup), `mcpRestartRequired` and `updateAvailable` as separate facts. The native MCP server can start the loopback relay on first use when a registry is present. Set `A2A_RELAY_AUTOSTART=0` to disable this behavior.

Register the MCP server once with copy-paste commands (use absolute paths; `bash skills/agent-relay/scripts/setup.sh` prints these for your checkout):

```bash
# Claude Code
claude mcp add --scope user agent-relay \
  -e A2A_RELAY_URL=http://127.0.0.1:43124 \
  -- "$HOME/.local/bin/agent-relay" mcp
```

```toml
# Codex: ~/.codex/config.toml
[mcp_servers.agent-relay]
command = "/absolute/home/.local/bin/agent-relay"
args = ["mcp"]
env = { A2A_RELAY_URL = "http://127.0.0.1:43124" }
```

```json
// omp: ~/.omp/agent/mcp.json
{ "mcpServers": { "agent-relay": {
  "command": "/absolute/home/.local/bin/agent-relay",
  "args": ["mcp"],
  "env": { "A2A_RELAY_URL": "http://127.0.0.1:43124" }
} } }
```

```json
// OpenCode: opencode.json
{ "mcp": { "agent-relay": { "type": "local",
  "command": ["/absolute/home/.local/bin/agent-relay", "mcp"],
  "environment": { "A2A_RELAY_URL": "http://127.0.0.1:43124" }, "enabled": true } } }
```

The local stdio MCP server also serves the bundled Relay playbook to compatible clients by default. Set `AGENT_RELAY_MCP_SKILLS=0` to disable skill methods. Existing MCP tools and the local `--install-skill` workflow still work. See [Skills over MCP](docs/mcp-skills.md).

To keep the HTTP services up across reboots, install them as per-user services:

```bash
bash scripts/install-service.sh          # install native relay and artifact services
bash scripts/install-service.sh --no-update-timer   # do not create a separate release-check timer
bash scripts/install-service.sh --update-timer-only  # replace the release check without restarting the services
bash scripts/install-service.sh --doctor  # report whether the artifact ports (43126/43127) answer
bash scripts/install-service.sh --uninstall
```

The Python installer supervises the relay and, when the checkout contains `src/artifact_server.py`, the artifact service beside it (API on 43126, artifact content on 43127). A checkout without the artifact service prints where artifacts live and how to start them instead of omitting them. The installer writes an `agent-relay` command into `~/.local/bin`. If that directory is not on your `PATH` (the macOS default), it prints the `export PATH="$HOME/.local/bin:$PATH"` line to add. In one call, `agent-relay info` prints the relay URL the service was installed with, the artifact release page, the token path and the checkout the relay runs from. `--uninstall` removes the wrapper and services it installed and leaves a file it did not write. The command does not start the MCP server. Register the MCP server separately with the commands above. See [Compare launch paths](#compare-launch-paths) for the ports and state directories each installer uses.

### Choose delegation preferences

On first setup, `agent-relay preferences configure` opens a short profile choice. Press Enter
for Medium. A fresh unattended setup also initializes Medium. Existing users keep the relay's
previous delegation behavior until they configure preferences. To configure from a source
checkout without `agent-relay` on your `PATH`, run `python3 src/cli.py preferences configure`.
For example, set preferred workers with
`agent-relay preferences set routing '{"light":"pi","review":"codex"}'`.
Agents can propose changes but cannot apply them. Review pending suggestions with
`agent-relay preferences proposals`, then approve one with
`agent-relay preferences approve ID` from an interactive owner terminal. See
[Delegation preferences](docs/delegation-preferences.md) for profiles, scopes, and limits.

The Python compatibility install (`--python`) schedules a release check that runs the checkout's
`src/release_discovery.py`, so a checkout missing that file is rejected before
anything is created or scheduled. When the checkout contains `scripts/update.sh`
and a `.git` directory, the error prints a command in this template:
`AGENT_RELAY_DIR=<checkout> bash <checkout>/scripts/update.sh --no-restart`.
This is a template, not a command to paste: use the installer's already shell-quoted
command, which sets the absolute target explicitly, then rerun the installer.
If the updater is missing or `.git` is not a directory, the error instead names the
missing updater or unsupported Git layout and asks you to re-clone or restore a
complete checkout at that target. A `.git` file is reported as present but unsupported
by this updater, rather than as a missing path.
Or pass `--no-update-timer` to install the service only.
If the target lacks `src/server.py`, set `AGENT_RELAY_DIR` to an existing checkout
containing that file and rerun the installer; setup run inside a different checkout
selects that checkout rather than cloning the missing target.

A service does not inherit your login shell `PATH`. The installer writes a `PATH` that includes `~/.local/bin`, `~/bin`, `/opt/homebrew/bin`, and `/usr/local/bin` so agent CLIs resolve; override with `AGENT_RELAY_PATH`.

## Check for a release

Run `agent-relay release check` with the native CLI or ask your MCP client to call `check_updates`. Both read public release information. A version listed on GitHub may not yet have a trusted native package. Checking does not install anything.

Run `python3 src/release_discovery.py` to compare the installed version with published stable GitHub releases. Add `--include-prereleases` to include prereleases, or `--notify` to print each offered version once using a private device-local cache. On POSIX, the cache uses restrictive directory and file permissions and serializes whole notice transactions across processes; elsewhere it relies on operating-system user-cache defaults and atomic file replacement, without cross-process deduplication. The check reads only canonical GitHub release metadata over HTTPS; it does not download release content or restart the relay. With `--notify`, it writes the private notice cache under `~/.cache/agent-relay` (or the absolute `XDG_CACHE_HOME` directory). It prints bounded release notes and the canonical release page. An empty release list is a normal no-update result. Package-managed installs should use their package manager's documented commands; this release check does not claim package-manager update support. The native CLI also offers `agent-relay release check --installed VERSION` (add `--include-prereleases` to include prereleases); it prints a JSON offer or `null`, fetches only release metadata from the fixed GitHub API endpoint, and does not use a GitHub token.

## Inspect a release and approve it on this device

`python3 src/safe_update.py inspect 1.2.3` resolves one exact stable release identity from the canonical GitHub releases API: the tagged release, the immutable 40-hex commit peeled from `refs/tags/` (lightweight or annotated; `target_commitish` is never proof), the `agent-relay-manifest.json` asset and its sha256 digest, and the release/asset timestamps. It then validates the manifest (`agent-relay.update/v1`), which binds the repository, version/tag and commit plus a path/mode/SHA256 inventory of every tracked file. Anything noncanonical — a different repository, a draft or prerelease, a redirect to another host, a missing or mutated manifest — is refused; no release matches is a clear refusal. The manifest asset is requested with `Accept: application/octet-stream`; GitHub answers that with one redirect to a signed canonical download host, which alone may be followed — metadata endpoints follow no redirect at all. `inspect` is metadata only: it writes nothing and runs nothing.

`python3 src/safe_update.py approve 1.2.3` requires a real interactive terminal and asks you to type the exact version and the full 40-character commit. On a match it records a private device-local consent file (mode 0600, owned by you, under a lock file, bound to the canonical installation realpath, a locally generated device id, the full identity digest, a fresh nonce, and a 15-minute expiry). `python3 src/safe_update.py consume 1.2.3` validates that record — rejecting expired, future, replayed, mutated, wrong-device or changed-path consent — and burns it. `inspect`, `approve`, `consume` and `stage` install, activate and restart nothing; `activate` is the only safe-update command that swaps the checkout's source and restarts the per-user service, and `recover` rolls a failed activation back through the same boundaries. The manifest digest authenticates content only because canonical GitHub maintainers publish it over HTTPS, not through a separate signature. Later stages of the update work will consume the consent through the same CLI.

The whole flow — staging, the drain rehearsal, the prepared transaction, exact activation, rollback and recovery — is documented with exact commands in `docs/safe-updater.md`, together with the supported checkout and service layout. Its acceptance suite (`test/test_safe_update_acceptance.py`) runs the real CLI, the real relay HTTP server and the real workflow engine inside temporary HOME, state and install trees, faking only the canonical GitHub HTTPS transport, the git process boundary, the TTY and the service-manager restart. That is implementation verification on isolated synthetic boundaries: it publishes no release, performs no live install and changes no host service, and it is not deployment evidence — an owner deploys by running the commands above on their own device.

## Register an agent

The relay reads, in order: `A2A_AGENTS_FILE` (or `AGENT_RELAY_AGENTS_FILE`) when set, then `~/.config/agent-relay/agents.json` when it exists, then `config/agents.json` in the checkout. Copy `config/agents.example.json`, edit it, and reload (see below). Use a `stdio` or `http` adapter for harness-independent integration. A `command` adapter remains available as a convenience for CLIs that accept a prompt as their final argument and print the result.

```json
{
  "agents": [
    { "id": "claude", "name": "Claude Code", "command": "claude", "args": ["--print"], "cwd": "/path/to/project" },
    { "id": "codex", "name": "Codex", "command": "codex", "args": ["exec", "--skip-git-repo-check", "-s", "workspace-write"], "cwd": "/path/to/git/project", "allowedRoots": ["/path/to/git/project", "/path/to/another/project"], "options": { "network": { "on": ["-c", "sandbox_workspace_write.network_access=true"] } } },
    { "id": "pi", "name": "Pi", "command": "pi", "args": ["--print"], "cwd": "/path/to/project" },
    { "id": "opencode", "name": "OpenCode", "command": "opencode", "args": ["run"], "cwd": "/path/to/project" },
    { "id": "wrapped", "name": "Any wrapped harness", "type": "stdio", "command": "python3", "args": ["/path/to/adapter.py"], "cwd": "/path/to/project" },
    { "id": "hosted", "name": "Harness on its own port", "type": "http", "url": "http://127.0.0.1:9000/run" }
  ]
}
```

Per-agent fields:

| Field | Notes |
| --- | --- |
| `timeoutMs` | Timeout for this agent's tasks. It is no longer capped by the global default. |
| `cwd` | Working directory when no per-task `cwd` is given. It is always an allowed per-task target. |
| `allowedRoots` | Directories a caller may select with a per-task `cwd`. A per-task `cwd` outside every root is rejected with `400 cwd_not_allowed`. |
| `env` / `inheritEnv` | Extra environment for the child, or names of relay variables to pass through. |
| `description` | Free text shown by `GET /v1/agents`. |
| `model` | The model this worker runs (for example `glm-5.3-flash`), returned by `GET /v1/agents` so a caller selects by data instead of substring-matching the `name` prose. Must be a non-blank string; it is stored trimmed, so the listing shows the value that was validated. Omit it and the listing omits the key. |
| `tags` | Labels for this worker (for example `["reviewer"]`), returned by `GET /v1/agents`. Each tag must be a non-blank string, and tags are stored trimmed, so the listing shows the values that were validated — which is why `?tag=%20reviewer` matches nothing. `GET /v1/agents?tag=reviewer` lists only the agents that carry that tag, and an unknown tag returns an empty list rather than an error. Omit it and the listing omits the key. |
| `url` | Endpoint of an `http` adapter. It receives the full prompt; use `https://` for any non-loopback host. |
| `allowInsecureHttp` | Set `true` to allow a cleartext `http://` `url` on a non-loopback host; otherwise the registry is rejected. |
| `delegateTo` | Agent IDs this agent's tasks may delegate to; `[]` forbids delegation. See [Recursive delegation](#recursive-delegation). |
| `options` | Named per-task options, each value mapped to fixed args. `command` and `stdio` agents only. See [Per-task options](#per-task-options). |
| `readOnly` | What a read-only task means for this agent: extra `args` and, on macOS, an optional `sandbox`. `command` and `stdio` agents only. See [Read-only tasks](#read-only-tasks). |
| `sessionResume` | Opt-in native session identification for the native relay: `{"enabled": true, "canSteer": false}`. Only `stdio` and `http` agents can be probed; a `command` agent stays unsupported even when enabled. `canSteer` requires `enabled: true`. An invalid profile rejects the registry at load. See [Session capability](#session-capability-native-opt-in). |
| `roles` | Role ids from the registry's top-level `roles` block, in order; the first is the default for a direct task. `GET /v1/agents` returns the full list as `roles`, plus `role`/`roleDescription` for the first. Team participants resolve their run role from this map, and an agent's list bounds the roles it may play. The older `role` string is accepted as a one-role alias; do not set both. An empty list, a duplicate, an unknown id, or a non-list value rejects the registry at load with `Invalid roles` naming the agent. See [Worker roles](#worker-roles). |
| `communication` | How this participant declares team messaging capability: `push`, `poll` (the default for `command` and `stdio`), or `none`. HTTP adapters only support `none` because they receive no worker MCP credential. Relay currently uses durable inbox reads and process wakes for both communicable declarations, not live native-session push. The value is returned by `GET /v1/agents` and MCP `list_agents`, and recorded on every team attempt. A `none` participant is not issued a team token or MCP config, may not take `implementation` or `prototype` assignments (team dispatch refuses it with `409 communication_none` before a task is created), and may run `research` or `review` only as a recorded downgrade (`communication: none`, `degraded: true`); its prompt says it cannot receive team messages. An unknown or non-string value rejects the registry at load with `Invalid communication` naming the agent. The shipped example keeps general workers on `poll` and includes `pi-deaf` with `none` to show the value. |

Codex notes: `codex exec` refuses to run outside a git repository unless `--skip-git-repo-check` is given, and it uses a read-only sandbox unless `-s workspace-write` is added. Both flags are in the example above (checked against codex-cli 0.172.0). Other example flags are entry points; verify them against your installed CLI versions.

The relay only starts new tasks; continuing an existing agent session needs a native adapter for that agent. Freebuff's current installed CLI does not advertise a noninteractive output mode, so it is not registered as an automatic command adapter.

`stdio` and JSON `http` adapters share one small, harness-neutral contract. The relay sends one document:

```json
{"protocolVersion":"relay.adapter/v1","task":{"id":"relay-task-id","sessionId":"correlation-id","input":"do the work","timeoutMs":120000}}
```

The adapter returns exactly one result document:

```json
{"protocolVersion":"relay.adapter/v1","status":"completed","output":"result text"}
```

When the agent's role asks for `"delivery": "adapter"`, the request carries the instructions as its own field, so the wrapper can pass them to the harness as a system prompt:

```json
{"protocolVersion":"relay.adapter/v1","task":{"id":"relay-task-id","sessionId":"correlation-id","input":"do the work","timeoutMs":120000},"role":{"id":"reviewer","instructions":"You review the change against the intent that was stated."}}
```

With the default `"delivery": "prepend"` the instructions are already part of `task.input` and no `role` field is sent. An adapter that ignores `role` still receives the task, and an agent without a role sends a document with no `role` field at all, exactly as before.

For a harness failure, return `{"protocolVersion":"relay.adapter/v1","status":"failed","error":"reason"}`. A stdio adapter reads the request from stdin, writes only the result to stdout, and sends diagnostics to stderr. See [examples/stdio_adapter.py](examples/stdio_adapter.py); replace its `run_harness` function with the harness's supported API. This lets a new harness be added through config plus a small external wrapper, without changing relay or MCP code.

An HTTP adapter accepts the same request as a `POST` and returns the same result with `content-type: application/json`. It can run on a separate localhost port for each harness. The relay still gives MCP clients one stable HTTP port and handles the common queue and task lifecycle. Separate harness ports are optional and require running those adapter services. For compatibility, an HTTP adapter response without a JSON content type is still treated as a successful raw-text result when its status is 2xx.

The `sessionId` is relay correlation data and does not claim native harness session continuity. This version advertises `nativeSessions: false` and `streaming: false`. Cancelling a spawned (`command` or `stdio`) adapter sends `SIGTERM`, then `SIGKILL` after 1 s, to its whole process group, so processes the adapter started are stopped too (on Windows only the direct process is signalled). Once the adapter process itself has exited and been reaped, the relay signals its group again only where it can confirm the group is still the task's (Linux, by the leader's start time); elsewhere descendants left behind are not signalled. A descendant that leaves the group (for example with `setsid`) is not tracked; once the adapter exits, the relay waits about 2 s for pipes such a process holds, signals the group again, waits up to 1.5 s more, then finishes the task with the output captured so far (about 3.5 s in total). Cancelling an HTTP adapter only marks the task `cancelled` and discards the result: the in-flight request is not aborted and the remote service is not told to stop. `/v1/agents` reports these as `process_signal` and `request_only`, and a cancelled running task carries the same value in its `cancellation` field. A cancelled task keeps its active slot until its process exits or its HTTP request returns, so `/healthz` `active` counts work that is still running.

### Reload the registry

Edit the registry, then reload without losing in-memory tasks:

```bash
AUTH="authorization: Bearer $(cat ~/.config/agent-relay/token)"
curl -sS -X POST -H "$AUTH" http://127.0.0.1:43124/v1/admin/reload
kill -HUP <relay-pid>
```

The reload endpoint needs the token and is accepted only from loopback. An invalid registry is rejected and the running registry is kept.

### The update drain (rehearsal)

`/v1/admin/update/drain` is the shared lock a safe update holds across an activation: while it is held, the relay refuses every new external admission — task submissions, workflow submissions and resumes — but already accepted work finishes normally: running tasks, queued tasks, and the child tasks of live workflows (whose engine uses an internal admission path no request field can select). It needs the token and is accepted only from loopback.

- `POST` acquires it: body `{"transactionId": "<name>", "revision": "<40-hex commit of this running relay>"}`. It answers `200` with an opaque `capability` (a token only the relay mints), `held: true`, and the counts that are still running; `409 drain_held` when another transaction already holds it, `409 revision_mismatch` when the body does not name this relay's exact commit, `400` for malformed fields. Repeating the request for the transaction that already holds the drain answers `200` with the same hold, marked `reacquired: true` — a fresh acquire answers `false` — and carries the capability the relay already minted (never a second one) only when the repeat presents the creating call's `requestId`, so an acquire whose answer was lost is recovered by repeating it instead of stranding the hold. An acquire call may name itself once in the optional `requestId` and repeat that name on every attempt; the relay keeps it with the hold and adds `recovered: true` when a reissue presents the name of the request that created it, so that call knows the hold is its own. The `requestId` is what the reissue is bound to: a caller that only names the transaction (the holder is public as `heldBy` in `409 drain_held`) is shown the hold but never the capability, so releasing stays the creating call's act — the client acts only on a hold its own acquire call created (`createdHere`), and a replay of another call's hold is reported and left in place. The acquire and the admission gate are decided under the same server lock, so a racing submission either lands fully or refuses with `503 drain_active`; an idempotent replay of a known `requestId` still returns its prior answer.
- `GET` asks the holder's status: query `transactionId`, `revision` and `capability`. Only the relay's own answer says whether the held drain is `quiesced` (`active` adapter slots, including cancelled adapters still running, `queued` accepted tasks, and each nonterminal workflow once — a run in a step gap, a retry delay or awaiting fanout still counts). A wrong or replayed capability answers `403 capability_mismatch`, a wrong transaction or revision `409`, a free drain `409 drain_not_held`, and malformed input `400`; no error ever reads as idle, and a status answer never carries a new token.
- `DELETE` releases it: body `{"transactionId": "...", "revision": "...", "capability": "..."}` with the exact held pair. Admission reopens at once; there is no expiry that reopens it meanwhile, so only its explicit release ends the hold — a lost acquire answer is recovered by repeating the acquire for the same transaction with the same `requestId`, which returns the capability marked `reacquired` and `recovered`, and a caller releases only a hold it created.

`python3 src/safe_update.py drain 1.2.3 --install-dir PATH` is the rehearsal consumer: it verifies the recorded stage receipt and the consumed approval consent for the exact release, acquires the drain, waits a bounded time (`--base-url` or `AGENT_RELAY_URL`/`A2A_RELAY_URL`; token from `AGENT_RELAY_TOKEN`, else `A2A_RELAY_TOKEN`; `--transaction-id` names the hold, defaulting to a fresh local name) until the server acknowledges quiescence, prints the result and releases. It installs nothing and calls no service control. A rehearsal whose own acquire answer was lost still recovers that hold (same `requestId`, same call) and releases it, while repeating a name another call already holds returns that hold as a replay, which the rehearsal reports and leaves in place because releasing it would reopen admission for a live transaction it did not create.

### Prepare an activation transaction without touching the running relay

`python3 src/safe_update.py prepare-activation 1.2.3 --install-dir PATH` is the first durable stage of activation, and it still installs nothing, activates nothing and calls no service control. It revalidates everything again at the effect boundary — the currently published release identity and manifest bytes must still equal what was approved and staged, the stage must still verify against its own bound manifest, the original checkout must still be clean and canonical at the exact commit the stage recorded for this install, and the durable single-use consent record (burned exactly once by `stage`) must still be intact — and only then acquires the exact-revision drain — refusing, with that hold released and nothing journaled, when the running relay reports any commit but the one the stage recorded, as a checkout fast-forwarded past the relay would — and writes a private, atomic, fsynced activation transaction journal (`<state dir>/update/transaction.json`) plus an admission barrier (`<state dir>/update/admission-barrier.json`) that binds the transaction, the old exact commit, the target identity, the stage path with its receipt bound by hash, hashed references to the external state it relies on, and the drain ownership (including the opaque capability, never the relay token). The drain is held after the command returns.

At startup the relay reads this private update state before serving any work: while a transaction is live — or the state is unreadable, malformed, torn, stale or bound to another device/install — every new external admission (tasks, workflow submissions, resumes, including from an autostarted relay or MCP client) refuses with `503 update_barrier_active`, so a crash can never silently reopen admission inside an activation gap. A relay restart no longer reopens admission once a transaction is prepared. The write order keeps the pair consistent at every crash point, and which order a finished transaction uses depends on what held admission closed before it: a live phase journals first and then commands its barrier (a crash between the two leaves a live journal that refuses admission on its own, and the command that owns the phase repairs it — `recover` for `quiescent`, `activating` and `restarted`, `recover-abort` for `prepared` and `draining`); a barrier-free end written after such a live record removes its barrier *before* the journal records that terminal phase, and a crash between that unlink and the write leaves a live record without its barrier, which refuses admission on the journal alone — `recover` rebuilds the barrier from the record, advances the interrupted activation to `recovery_required` and rolls it back; a barrier-free end written after `recovery_required` — a phase held closed only by its barrier — lands the terminal record first and unlinks the barrier after, so a crash between the two leaves the finished record beside its barrier, which `recover` removes before expunging. `recover-abort` rebuilds the same missing barrier before it proves a prepared or draining abort, and expunging a finished record removes the barrier that still named it. No crash in either direction is repaired by hand.

### Activate a prepared transaction through the restricted service boundary

`python3 src/safe_update.py activate <transaction-id> --install-dir PATH` is the first activation consumer. Before any effect it re-proves the hashed external state references, the relay's exact starting revision, the held, quiesced drain of this transaction, the verifying stage, the clean canonical checkout at the prepared revision, and the per-user service boundary. That boundary accepts only positively validated definitions — a macOS launchd `com.agent-relay.plist` or a systemd `--user` `agent-relay.service` — whose plain, non-symlinked, user-owned definition names this install's own `src/server.py` under the interpreter and working directory, with external configuration (configuration inside the checkout, shell wrappers, sudo, or systemd `ExecStartPre`-style directives are refused). The executable must be the relay script itself or its immediately preceding Python interpreter; wrappers are refused. A launchd `Program`, when present, must be absolute and equal `ProgramArguments[0]`. Systemd inspection checks an absolute `XDG_CONFIG_HOME` under `systemd/user/agent-relay.service` and the installer's `~/.config/systemd/user/agent-relay.service`; relative XDG values are ignored. Aliases of one resolved unit location count once; multiple distinct definitions are refused as ambiguous, and existing installer output remains supported. Original definitions, PATH, port and configuration are preserved; the boundary runs only the plain per-user manager verbs (`launchctl bootout`/`bootstrap` on the login user's GUI domain, or `systemctl --user restart`), never as root, never an installer, a pull, a force mode, and never a kill whose quiescence is not already held. Systemd environment inspection accepts repeated `Environment=` directives in `[Service]`, including backslash continuations (an empty line within one is refused). Comment-only lines inside a pending continuation are skipped, so following text stays in the same Environment value rather than becoming a separate directive. An empty `Environment=` directive resets earlier assignments. Environment values inherited through `[DEFAULT]` or written with a colon delimiter are refused as unsupported, rather than silently omitted from the receipt.

Then, inside the transaction/install lock, the flow walks the durable journal through `draining` → `quiescent` → `activating` → `restarted`: it records the rollback metadata (the old commit and the exact service definition it will restart) before the single source effect, keeps the previous commit object available (also as `refs/agent-relay/update-rollback/<transaction>`), and swaps the checkout with trusted, hook- and filter-disabled git by fetching the staged object locally and checking out the exact staged commit detached. The restarted relay must then report the exact full target commit through an authenticated endpoint, and the new relay must still name this transaction's admission barrier — a mere `ok:true` or an open port is never a verdict. Only then does the journal record the terminal `activated` phase, the barrier and the record are expunged and admission reopens.

For a prepared transaction, a refusal during activation preflight leaves it `prepared`, for `recover-abort`. Once activation advances the journal, a failed or uncertain step *before* the journal is durably finalized to `activated` writes a durable `recovery_required` end and keeps the barrier closed, and is then recovered automatically to the exact prior revision the journal names: the rollback re-proves the hashed external references and the held drain, restores the journaled prior commit only when the checkout still inspects clean (never overwriting an intervening user edit), restarts the same inspected service boundary only when the running relay does not already report the restored revision, and holds the barrier until the authenticated endpoint again reports that exact prior revision. The one post-advancement failure that is not recovered automatically is a failure of the barrier refresh after the journal is already durably `activated`: the activation stands, no rollback runs and the record stays `activated`, so the operator runs `python3 src/safe_update.py recover <transaction-id>` — it retries that refresh and expunges the record only once admission is verifiably open. A rollback step that itself fails keeps the `recovery_required` record, its barrier and an actionable remedy; the operator finishes it with `python3 src/safe_update.py recover <transaction-id>`.

`/v1/admin/update/state` (authenticated, loopback) reports whether the running relay holds admission closed through the persisted activation barrier, and re-reads the private barrier state from disk on an authenticated POST; the activation flow uses both to verify the restarted relay.

`python3 src/safe_update.py status` prints the recorded transaction and its evidence; nothing else is implied. `python3 src/safe_update.py recover <transaction-id>` rolls a failed (`recovery_required`) activation back through the same restricted boundaries `activate` used — the journal is the only source of the exact prior revision, the record is finalized durable and read-only once the restored revision is verified, and repeated recovery never repeats a service action or reuses a consent; it is idempotent on an already rolled-back or activated record. Recovery of a terminal `rolled_back` transaction releases its recorded drain and requires an explicit `drain_not_held` status proof before refreshing admission and removing the record. A release error, unreachable status or remaining hold retains the capability for `safe_update recover <transaction-id>` to retry. Recovery of an `activated` record only retries the pending barrier refresh; when that refresh still reports admission closed, `recover` removes the leftover barrier that still names this finished transaction (never another transaction's, never a malformed one) and retries the refresh once, naming which of the two happened. A live record that lost its barrier is accepted too: the barrier is rebuilt from the record, then an interrupted activation is advanced to `recovery_required` and rolled back (a `prepared` or `draining` record is still `recover-abort`'s to end, after the same rebuild) — so the interrupted write of either record is repaired by the shipped commands, never by hand-deleting a file. Neither terminal path repeats a service action. `python3 src/safe_update.py recover-abort <transaction-id>` is the operator path for a prepared transaction whose source never moved: it proves, in order, that the recorded external state is byte-unchanged, that the relay still runs the transaction's exact starting revision, that this transaction still owns the held drain (by its stored revision and capability), and that the relay has quiesced — then it records the `rolled_back` phase, releases the drain with its own capability and expunges the record. Because a held drain lives only in server memory, a relay restarted with the barrier closed answers `drain_not_held` instead: after the same revision and unchanged-state proofs, that answer is accepted as proof that the hold no longer exists, so admission reopens without a release — for a relay that reads the barrier at startup. A relay that already read the closed barrier keeps answering `503 update_barrier_active` until it is restarted or its barrier is refreshed through the authenticated update-state endpoint. Any failed proof is a refusal for manual recovery that leaves the barrier closed; nothing is ever reopened on a guess.


### Per-task options

An agent may declare named options. Each option maps its allowed values to a fixed list of arguments, so a caller chooses among what the owner allows without editing the registry:

```json
{ "id": "codex", "name": "Codex", "command": "codex", "args": ["exec", "--skip-git-repo-check", "-s", "workspace-write"],
  "options": {
    "effort": {
      "low":  ["-c", "model_reasoning_effort=low"],
      "high": ["-c", "model_reasoning_effort=high"]
    }
  } }
```

A task passes `"options": {"effort": "high"}` (the MCP `delegate` tool and `POST /v1/tasks` take the same field). The relay runs the agent's `args`, then the arguments mapped to each chosen option, then the task input. With several options, their arguments follow the order the registry declares them in, not the order the caller sent. A value may map to an empty list.

- Only registry text reaches the command line. The caller's value selects an entry; it is never passed on. An option name the agent does not declare returns `400 unknown_option`, a value it does not allow returns `400 invalid_option_value`, and a value that is not an object of strings returns `400 invalid_options`. In each case no task is created.
- `GET /v1/agents` lists each agent's options and their allowed values.
- The task record carries the chosen `options`. They are part of the `requestId` comparison: a retry with different options returns `409 idempotency_conflict`, like a different `input`.
- The relay resolves the arguments again when a queued task is dispatched, from the registry entry as it is then. A reload that changed what a value maps to changes the arguments that task runs with. A reload that removed the option or the value fails the task before it runs, with the error code submission would have given (`unknown_option` or `invalid_option_value`) at the start of its `error`.
- `command` and `stdio` agents get the arguments on their command line. The `relay.adapter/v1` request is unchanged. An `http` agent has no command line, so `options` on an `http` entry is a registry error.
- A malformed `options` entry is a registry error: the relay refuses to start with a timestamped `Configuration error: Invalid options: agent <id>: ...` line, and a reload rejects it and keeps the running registry.

### Worker roles

A worker is a harness plus the arguments that choose its model and effort. A **role** adds the job that worker is for and carries the instructions for it, so the same harness can be registered twice — once as a reviewer, once as an implementer — with arguments choosing each worker's model and effort, while the caller sends only the task. Roles are declared at the top level of the registry, and each agent names the roles it can play; the first is its default for a direct task:

```json
{
  "roles": {
    "reviewer": { "description": "Reviews a change against the stated intent; never edits.",
                  "prompt": "You review the change against the stated intent. Report defects with file and line; do not edit files.",
                  "inputHeader": "Review this work:" },
    "implementer": { "description": "Implements the change and proves it.",
                     "prompt": "You implement the change and prove it with a real check." }
  },
  "agents": [
    { "id": "pi-reviewer", "command": "pi", "args": ["--print"], "cwd": "/path/to/project", "roles": ["reviewer"] },
    { "id": "pi-implementer", "command": "pi", "args": ["--print", "--model", "glm-5.3-flash"], "cwd": "/path/to/project", "roles": ["reviewer", "implementer"] }
  ]
}
```

- `roles` is a non-empty list of role ids. The first is the default for a direct task. `role` remains a one-role alias for an existing registry, but setting both is an error. Every id must exist in the top-level map; duplicates, unknown ids, and non-list values are registry errors.
- `description` is required. `GET /v1/agents` shows `roles`, plus `role` and `roleDescription` for the first role, so an orchestrating agent chooses a worker by the job it does instead of remembering which id means "reviewer".
- `prompt` (inline text) or `promptFile` (a path) supplies the instructions: set exactly one. A relative `promptFile` resolves against the directory of the registry file that names it, never the relay's working directory, so `"promptFile": "reviewer.md"` is the file beside your `agents.json`; a nested path needs that directory beside it, and an absolute path needs nothing. The relay reads the instructions once per load, so a reload is the only way they change.
- `inputHeader` (optional) is a line the relay puts between the instructions and the caller's input. It only applies to `prepend` delivery, so it is a registry error with `adapter`.
- `delivery` is `prepend` (the default) or `adapter`. `prepend` puts the instructions in front of the task text in the one place the agent receives it: the last `command` argument, or `task.input` in a `stdio`/`http` request. `adapter` sends them as their own `role` field in the `relay.adapter/v1` request (see [the adapter contract](#register-an-agent)), so a wrapper can use the harness's real system prompt; it needs an adapter that reads a document, so it is a registry error on a `command` agent. A team dispatch honors the same rule: `prepend` instructions are composed into the participant prompt, and `adapter` instructions travel only in the adapter `role` field. A registry role with `adapter` delivery assigned to a command agent is refused for a team.
- The role changes instructions, not model choice: the worker's `args` still decide the model and effort. A direct task uses the agent's first role; `POST /v1/tasks` gains no task-level role selector, so a caller cannot reshape another owner's worker.
- A team participant's run role is resolved from the top-level map. If the agent declares `roles`, the participant role must be one of them or team creation and dispatch refuse with `role_not_supported` before a task. An agent that declares no roles keeps the documented compatibility path: when the registry defines roles, a registry role is allowed, an explicitly named role it does not define is refused with `unknown_role`, and an omitted role defaults to `worker`. If the registry defines `worker`, its instructions apply; otherwise the role is recorded as `roleUnresolved` with no instructions rather than crashing an existing team.
- The task record carries `role` and `rolePromptSha256` (the first 12 hex characters of the instructions that run the task), never the prompt text, and `inputChars` still counts only the caller's input. Both are refreshed at dispatch, so after a reload they describe the entry that actually ran the task, not the one that accepted it.
- A queued task runs with the instructions of the entry that dispatches it, as with `options`: a reload replaces the instructions of a waiting task too. A reload that removed the role, or made the instructions too long for the command line, fails the waiting task instead: it ends `failed` with an `error` that starts `role_removed:` or `role_input_too_large:` and never runs with other instructions or none.
- A `command` agent takes its input as its last argument, so the instructions and the input share the `AGENT_RELAY_MAX_COMMAND_INPUT_BYTES` budget (64 KiB). A task that would not fit is refused at submission with `413 role_input_too_large` and no task is created. `stdio` and `http` agents read a document and have no such limit.
- Role problems are registry errors, so the relay refuses to start or rejects the reload and keeps the running registry: a missing or empty description, both `prompt` and `promptFile` or neither, a file that cannot be read or is not UTF-8, empty instructions, instructions over `AGENT_RELAY_MAX_ROLE_PROMPT_BYTES` (default 32768, also in `GET /healthz` `limits`), an unknown field, `inputHeader` with `adapter` delivery, a `delivery` that is neither value, `adapter` delivery on a `command` agent, and an agent naming a role the registry does not define.

### Team communication

A team run assigns a registry role to each participant. Roster views report the participant's role, the roles its agent declares, and its declared `communication` capability (`push`, `poll`, or `none`). A `none` participant is never given implementation or prototype work silently, and the attempt records the downgrade when it does research or review. A queued attempt retains its admitted channel: a registry reload between `poll` and `push` is compatible, while changing to or from `none` fails before launch. See [the team board runbook](docs/team-board.md#discussions-inbox-and-authority) for failure codes and recovery.

The native server supports owner-authenticated `GET /v1/teams` and `GET /v1/teams/{teamId}` for persisted team snapshots. These reads do not refresh live task state or resolve current registry roles; a missing team database yields an empty list. The native server also supports owner-authenticated `POST /v1/teams` for worker roles without registry role resolution; Owner history export, attempt reads, assignments, lifecycle changes, summaries, questions and answers, artifacts, conclusions, team messages, inbox reads, and acknowledgments are also supported. Of these, only a team message can start an idle participant. Owner-minted participant credentials permit reading the participant’s own team snapshot and inbox, posting messages, and acknowledging deliveries. Other team mutations remain available through the Python server.

Team messages are read with MCP `get_team_inbox` or `GET /v1/teams/{teamId}/inbox?unreadOnly=true`. Both return immediately and never wait. There is no blocking wait tool: a participant reads at its turn boundaries, and a reply waits for that next turn or for an idle wake. An empty read is not evidence of silence. Delivery is relay-to-participant; acknowledging a message never starts work, and the board shows recorded state without reply or approval controls. See [team-board.md](docs/team-board.md) for the run and board rules.

A native team message can open a tracked request with `requestKind` (`question`, `blocker`, `review_request`, or the generic `request`) on `POST /v1/teams/{teamId}/messages` or MCP `post_team_message`. Omitting `requestKind` derives it from `kind` for `question`, `request`, `blocker`, and `review_request` (the last two are new message kinds); other kinds stay untracked. Answering a request sets `replyTo` to the request's event ID and acknowledges the request for the participant it was addressed to. After the time limit of the run, Relay refuses new work and messages, except an answer to a user question and a reply with the owner credential to an open request. Such a late reply may not open a request of its own. The reply must name a request in the same run (`404 reply_not_found` otherwise, including an event ID from another team), be addressed back to the request author (`400 reply_recipient_mismatch`), and come from that request's recipient or the lead (`403 not_reply_recipient`); a supplied `threadId` must equal the request thread (`400 thread_mismatch`), and a request that already has a reply refuses a second one (`409 request_resolved`). Rejections insert nothing. A successful reply keeps the request thread and assignment (when the caller supplies neither) and resolves only that request. `GET /v1/teams/{teamId}/requests` and MCP `get_team_requests` return `{"requests":[...]}` with the still-unresolved request events only: the lead sees every request in the run, a participant sees only requests they sent or were addressed in, and automatic relay turns (for example `attempt` events from actor `relay`) are never requests. Stored events carry `request_kind` and `reply_to`; owner conversation history reports them as `requestKind` and `status` (`pending`/`answered`), with `replyTo` naming the answered request. This is native Rust only: the openings are stored as two nullable event columns, migrated on the first native write-open of an existing database (legacy participant `question`/`request` rows are backfilled as requests, relay rows are not). The Python server keeps no request state: it refuses `requestKind`, `replyTo` and `GET /requests` with `400 native_relay_required` and inserts nothing, and rejects the new `blocker`/`review_request` kinds as `invalid_message`. A plain `question` posted through Python needs a native reply to resolve.

#### Worker MCP registration

For every spawned team task with a communicable participant, the relay writes a private client config under its state directory (mode `0600`, one file per task) and injects its path as `AGENT_RELAY_MCP_CONFIG`. The file contains the participant credential, never the owner token:

```json
{
  "mcpServers": {
    "agent-relay": {
      "command": "/usr/bin/python3",
      "args": ["/path/to/agent-relay/src/mcp_server.py"],
      "env": {
        "AGENT_RELAY_URL": "http://127.0.0.1:43124",
        "AGENT_RELAY_TEAM_TOKEN": "<participant token>",
        "AGENT_RELAY_TEAM_ID": "<team run id>",
        "AGENT_RELAY_TEAM_PARTICIPANT_ID": "<participant id>"
      }
    }
  }
}
```

The relay removes the file when the task reaches a terminal state and the worker has exited, and also on eviction. A crash can leave it under the private state directory; it is credential material with `0600` permissions and must be treated as such. A `communication: none` participant gets no team token and no config, because it may not receive team messages; supported read-only research or review runs without a relay or MCP channel.

**Trust boundary:** Use only trusted local workers. File mode `0600` protects against other OS users, not sibling processes under the same UID. The read-only sandbox protects repository writes and the owner token file; it does not establish isolation of every participant credential. Do not combine mutually untrusted workers or grant cloud-triggered jobs access to this local team channel until worker isolation is implemented and verified.

Harness launch or registration, verified against the installed CLIs:

- **Claude Code** (`2.1.336`): `claude --mcp-config "$AGENT_RELAY_MCP_CONFIG"` loads the JSON file. Add `--strict-mcp-config` if the session must use only this server.
- **Codex** (`codex-cli 0.172.0`): there is no verified flag that loads this JSON file. Register the same server manually with `codex mcp add`, using the values in the file:
  ```bash
  codex mcp add agent-relay \
    --env AGENT_RELAY_URL="$AGENT_RELAY_URL" \
    --env AGENT_RELAY_TEAM_TOKEN="$AGENT_RELAY_TEAM_TOKEN" \
    --env AGENT_RELAY_TEAM_ID="$AGENT_RELAY_TEAM_ID" \
    --env AGENT_RELAY_TEAM_PARTICIPANT_ID="$AGENT_RELAY_TEAM_PARTICIPANT_ID" \
    -- python3 /path/to/agent-relay/src/mcp_server.py
  ```
- **pi** (`1.5.0`): there is no verified flag that loads this JSON file. Register the server manually with `pi mcp add`, using the same values:
  ```bash
  pi mcp add agent-relay \
    --env AGENT_RELAY_URL="$AGENT_RELAY_URL" \
    --env AGENT_RELAY_TEAM_TOKEN="$AGENT_RELAY_TEAM_TOKEN" \
    --env AGENT_RELAY_TEAM_ID="$AGENT_RELAY_TEAM_ID" \
    --env AGENT_RELAY_TEAM_PARTICIPANT_ID="$AGENT_RELAY_TEAM_PARTICIPANT_ID" \
    -- python3 /path/to/agent-relay/src/mcp_server.py
  ```

A harness that accepts a standard `mcpServers` JSON file can point at `AGENT_RELAY_MCP_CONFIG` directly. The per-task file is not a project config and must not be committed, copied into another task, or shared between participants.

### Read-only tasks

A caller can require that a task does not change files: `"readOnly": true` on `POST /v1/tasks` or the MCP `delegate` tool. The owner declares what that means for each agent with a `readOnly` profile:

```json
{ "id": "pi", "name": "Pi", "command": "pi", "args": ["--print"],
  "cwd": "/path/to/project", "allowedRoots": ["/path/to/project"],
  "readOnly": { "args": ["--exclude-tools", "edit,write"], "sandbox": true } }
```

- `args` are extra arguments. The relay adds them after the agent's `args` and any chosen options, and before the input, so no option's arguments can follow and override them.
- `inputSeparator` (`command` agents only) is an argument the relay puts after those `args` and before the input, for example `"--"`. A `command` agent gets the input as its last argument, so without a boundary an input that starts with `-` is read as an option, and with most parsers the last option wins: with `"args": ["--access=read"]`, the input `--access=write` would select write mode. The profile therefore states how the input is separated, and there are two cases. With an `inputSeparator`, any input is passed as data after it, and the agent must treat the separator as the end of its options (`--` is the convention). Without one, a read-only task whose profile has `args` and whose input starts with `-` is refused with `400 invalid_input` and nothing runs; the caller starts the input with another character. The check reads the text the command receives, so on a worker whose role prepends instructions (`prepend`, the default) the instructions come first and an input that starts with `-` is accepted: it can no longer be read as an option. The rule applies when `sandbox` is also set, because the `args` are part of the contract. It does not apply to a `stdio` agent, whose input goes on stdin, or to a profile that has only `sandbox`, which has no argument for the input to override. A task that is not read-only is never checked.
- `sandbox: true` runs the agent under `/usr/bin/sandbox-exec` with a profile that allows everything except the blocks listed under "What the sandbox blocks" below. A tool such as `bash` cannot write under the protected directories either, but the agent can still write its own state elsewhere (session files, caches, the temp directory). On a host without `sandbox-exec` (any platform but macOS) the agent refuses read-only tasks.
- A profile must set `args`, `sandbox`, or both. An empty profile would enforce nothing, so it is a registry error. So is a `readOnly` entry on an `http` agent, an unknown field in the profile, an `inputSeparator` that is not a non-empty string, or an `inputSeparator` on a `stdio` agent.
- An agent without a profile refuses a read-only task with `400 read_only_unsupported` and nothing runs. A sandboxed profile needs somewhere to protect: without a `cwd` on the task or the agent the task is refused with `400 cwd_required`. A `readOnly` value that is not `true` or `false` (including `null`) returns `400 invalid_read_only`, so a mistyped flag never falls back to a writable run.
- The registry is checked again when a queued task is dispatched. If `POST /v1/admin/reload` changed the agent while the task waited (for example the agent became an `http` adapter, lost its profile, or no longer declares a chosen option), the task does not run. It ends `failed` with the error the submission would have returned as its code, for example `read_only_unsupported: ...`, `unknown_option: ...`, `cwd_required: ...` or `invalid_input: ...` (an input that was accepted behind an `inputSeparator` the entry no longer declares). A task that still passes runs with the option and profile `args` of the entry as it is now.
- `GET /v1/agents` shows `"readOnly": "supported"` or `"unsupported"` for each agent, and `"readOnlySandboxed": true` or `false` for a supported one. A sandboxed profile on a host without `sandbox-exec` is listed as `unsupported`.
- The task record carries `"readOnly": true`. It is part of the `requestId` comparison: a retry that changes it returns `409 idempotency_conflict`.

#### What the sandbox blocks, and what it does not

The sandboxed agent runs as the relay's OS user, so a write block alone would not be enough: it could read the relay token and ask the relay to run a writable agent in the protected tree, and that write would happen outside the sandbox. The profile therefore blocks these:

- File writes under the task's `cwd` and under the agent's `allowedRoots`, by any tool, `bash` included. A new hard link to a file in those directories is refused too.
- File writes, deletes and renames under the git metadata of the `cwd`. Before the run the relay asks git for the repository around the `cwd` (`git rev-parse --absolute-git-dir` and `--git-common-dir`) and protects both directories. For a plain checkout they sit under the `cwd` already. For a linked worktree they do not: the worktree's index, `HEAD` and reflog live in `<main checkout>/.git/worktrees/<name>`, and the refs, objects and config in `<main checkout>/.git`. Without this block a command such as `git --work-tree=/tmp/x checkout <rev> -- <path>` leaves the files alone and rewrites the real worktree's index, and `git add`, `git commit` or `git branch` change it too. A bare repository counts too: with the `cwd` inside `mirror.git/hooks`, the relay protects `mirror.git` (its `HEAD`, `refs` and `objects`) and the directories above it. Reads stay allowed, so `git log`, `git diff`, `git show` and `git status` still work. The lookup runs outside the sandbox, so it uses a git a task cannot replace and a configuration a task cannot write: see "The git the relay runs" below.
- The git lookup fails closed. The relay first looks for a sign of a repository at or above the real path of the `cwd`: a `.git` file or directory, or a directory that looks like a git directory the way git checks it, with a `HEAD` file and `objects` and `refs` directories (a bare repository has no `.git`). If there is none, the `cwd` is outside any repository: git is not run, and the task runs with the `cwd` protected. If there is one, git must answer. When git is missing or cannot start, takes longer than five seconds or the time the task has left, exits non-zero (for example because it does not trust the repository's owner), or prints something that is not a directory, the task does not run with less protection. A directory that only looks like a git directory, and that git does not accept, is refused the same way. The task ends `failed` at dispatch with an error that starts `read_only_git_unknown:` and names the place where git metadata was expected and git's message. It is a failed task and not a `400`, because the lookup runs when the sandbox is built, after the task was accepted, so it describes the repository at the moment the agent would start. Fix git for that directory, or submit without `readOnly`.
- Renaming or deleting any directory above a protected tree, the `cwd`, each of the `allowedRoots` and each git directory. Without this rule an agent with the `cwd` `/tmp/review/tree` could rename `/tmp/review` and write through the new path, which no rule on `/tmp/review/tree` matches. Writes beside a protected tree, inside such a directory, stay allowed.
- Reading, changing or deleting the relay's token file (the `AGENT_RELAY_TOKEN_FILE` path, default `~/.config/agent-relay/token`), and renaming it or any directory above it, so the file cannot be moved to a name the read block does not cover. The token's ancestors follow the same rule as the protected trees above.
- Connecting to the relay's own TCP port, on `127.0.0.1`, `::1` or any other address, so an ordinary read-only task cannot call the relay API. A team task carrying a communicable participant capability is the one exception: it may reach the port to read its own filtered team view, use team messages, read its inbox, and acknowledge, while the read-only token scope keeps assignments, phase, dispatch, close/reopen, questions, summary, artifacts, history, other participants' records, and the legacy task and workflow APIs out of reach. All file and git write denials stay in force, including for that team task.
- The environment variables `AGENT_RELAY_TOKEN` and `A2A_RELAY_TOKEN`: a sandboxed task never receives them, even when `inheritEnv` or `env` lists them for the agent's ordinary runs.

It does not block these:

- A hard link that already exists outside the protected directories and points to a file inside them. The sandbox matches paths, not files, so a write through that other name changes the protected file.
- Writes made for the agent by another local service it can reach, for example the Docker socket (`docker run -v` of the protected tree), a local daemon on a Unix socket or another TCP port, or a proxy in front of the relay on a different port. A network block on one port does not stop these.
- Reads. The agent can read any file its user can read, except the relay token file.
- Other network access. The agent can reach its model API, the internet and other ports on localhost.
- Writes anywhere outside the protected directories, including through a symlink in the `cwd` that points outside. That includes planting a file that another program trusts later: an executable in a directory on your `PATH`, `~/.gitconfig`, a shell start-up file. The relay's own git lookup and revision check ignore all of these (see below), but your shell, your editor and other agents do not.
- Reading the relay's environment. If the relay got its token from `AGENT_RELAY_TOKEN` instead of the token file, a sandboxed agent can still read that process's environment with a `sysctl` call (`kern.procargs2`). An ordinary sandboxed task cannot use the token because the relay port is blocked. A read-only team task would have the port open, so the relay refuses to dispatch one with `409 team_owner_token_exposed` while its own environment carries the owner token; start the relay with the variable unset and the token file instead.
- The git metadata of any repository other than the one around the `cwd`, for example a superproject above a submodule, or a repository the agent reaches with `git -C` or `--git-dir`. List its directory in `allowedRoots` to protect it.

The sandbox is therefore not general confinement. The git metadata of the `cwd` is protected without any setting, a worktree's included, so a read-only review in a worktree cannot change its index, refs or objects, and the directories above every protected tree cannot be moved aside. `sandbox-exec` is deprecated by Apple but ships with macOS, and macOS does not nest sandboxes: an agent that applies its own sandbox (Codex does) fails under `"sandbox": true`, so give such an agent `args` that select its own read-only mode instead. If the relay itself runs inside a sandbox, sandboxed tasks fail the same way.

#### The git the relay runs

The git lookup above, and the `git log` that reads the relay's own `revision` at startup, run outside the sandbox as the relay's user, which is also the user a read-only task runs as. A task may write anywhere outside the protected directories, so it could plant an executable named `git` in a writable directory on the relay's `PATH`, or a `~/.gitconfig`, and the next read-only task's lookup (or the next relay start) would run or obey it with no sandbox. The relay closes that route:

- **A trusted git, by absolute path.** The relay never searches `PATH` for git. On macOS and Linux it runs `/usr/bin/git` (on macOS a SIP-protected shim) or, where that is missing, `/bin/git`. On Windows it runs the machine-wide Git for Windows installation, `%ProgramFiles%\Git\cmd\git.exe`, and only when `ProgramFiles` is absolute. A per-user install (`%LOCALAPPDATA%\Programs\Git\cmd\git.exe`) is deliberately refused even when it exists: that directory lives in the relay user's own profile, which a task can write, so the next relay start would run a planted git unsandboxed; a host without an absolute `ProgramFiles` therefore has no Windows candidate and reports `revision` as `unknown`. Those are the only paths it will run, so a git installed anywhere else needs the next paragraph's setting; the safe updater keeps its own POSIX-only roster (`/usr/bin/git`, `/bin/git`, or `AGENT_RELAY_GIT`) because its install and service boundaries are launchd and systemd. Git for Windows is launched in the minimal environment described next, so a launcher that needs extra Windows variables reports `revision` as `unknown` rather than running something else. To use another git, set `AGENT_RELAY_GIT` in the relay's own environment (for example in the service definition): the value must be an absolute path to an existing executable file, or the relay exits at startup with an error. The relay resolves it once, at startup, and a task cannot change the environment of the running relay. Name a file that agents cannot write: a git under your home directory, or in a Homebrew prefix that your user owns, can be replaced by a task. On macOS the `/usr/bin/git` shim finds the real git through `xcrun`, which keeps a lookup cache (`xcrun_db`) in your user's temporary directory, and a task can write there. Whether `xcrun` would follow a changed cache is not tested here. To skip the shim, set `AGENT_RELAY_GIT` to the real binary that `xcrun --find git` prints, which is root-owned in a standard Xcode or Command Line Tools install. When the relay has no usable git, a read-only task in a repository is refused (`read_only_git_unknown`, naming `AGENT_RELAY_GIT`), a read-only task outside any repository still runs, and `revision` reads `unknown`.
- **A minimal environment.** The relay builds git's environment from nothing: `PATH=/usr/bin:/bin`, `HOME` as the relay's own, `GIT_CONFIG_NOSYSTEM=1` and `GIT_CONFIG_GLOBAL=/dev/null`. No other variable passes, so no `GIT_*` variable, `DEVELOPER_DIR` (which would redirect the `/usr/bin/git` shim), `XDG_CONFIG_HOME` or loader variable of the relay's can change which git runs or what it reads. `GIT_CONFIG_GLOBAL` needs git 2.32 or newer; an older git would still read `~/.gitconfig`.
- **The global git configuration is not read.** A read-only task can write `~/.gitconfig`, so the relay's git ignores it, the XDG config file and the system config. The cost: a repository that git accepts only because `safe.directory` is set in your global config is refused (the lookup fails closed, as above). Fix the ownership of the directory, or submit without `readOnly`. The repository's own `.git/config` is still read, and it is inside the protected tree.

Example registry entries for Codex and Pi (flags checked against codex-cli 0.162.1 and pi 1.0.4):

```json
{ "agents": [
  { "id": "codex", "name": "Codex", "command": "codex", "args": ["exec", "--skip-git-repo-check"],
    "cwd": "/path/to/git/project", "allowedRoots": ["/path/to/git/project"],
    "options": {
      "effort": { "low": ["-c", "model_reasoning_effort=low"], "high": ["-c", "model_reasoning_effort=high"] },
      "access": { "write": ["-s", "workspace-write"] }
    },
    "readOnly": { "args": ["--sandbox", "read-only"] } },
  { "id": "pi", "name": "Pi", "command": "pi", "args": ["--print"],
    "cwd": "/path/to/project", "allowedRoots": ["/path/to/project"],
    "readOnly": { "args": ["--exclude-tools", "edit,write"], "sandbox": true } }
] }
```

Codex rejects a repeated `--sandbox`/`-s` (`the argument '--sandbox <SANDBOX_MODE>' cannot be used multiple times`), so a Codex entry with a read-only profile cannot also have `-s workspace-write` in its base `args`. The example leaves `-s` out of `args` (`codex exec` then runs read-only) and offers it as the `access` option: a task that needs to edit files passes `"options": {"access": "write"}`. A task that asks for both `readOnly` and `access: write` fails with Codex's error instead of running writable. Codex enforces `readOnly` through its own sandbox (`--sandbox read-only`), so the entry does not set `"sandbox": true`.

## Diagnose connection, daemon, and worker problems

`agent-relay diagnose` (native binary) separates the three layers that are usually confused: whether this caller can authenticate to the relay, whether the daemon itself is healthy, and whether one worker is ready. The same report is available from MCP `get_relay_status` with any of `agentId`, `require`, or `check`; without them that tool returns the status described under [Run](#run).

```bash
agent-relay diagnose --json
agent-relay diagnose --agent pi-coder --require resume --json
agent-relay diagnose --agent pi-coder --check   # explicit, non-inference Pi auth check
```

The report carries a stable `diagnosis.reason`, a short safe `nextAction`, `ownerInputRequired` (only the device owner can fix it) and `retrySafe` (safe to retry once the stated fix is done). Caller problems (`caller_cannot_reach_relay`, `caller_auth_invalid`, `caller_token_unavailable`, `caller_invalid_url`) never claim daemon health; worker problems (`worker_missing_executable`, `worker_invalid_cwd`, `worker_sign_in_required`, `worker_capability_unsupported`, `worker_busy`, `worker_auth_unknown`, `worker_unknown`, `worker_unavailable`, `worker_unknown_agent`) override a stale-MCP note. `mcp_stale` means reconnect the MCP server or start a new session; nothing restarts automatically. Sign-in happens inside the harness (for example `pi auth login <provider>`); Relay never stores provider credentials, and executable presence never proves sign-in. Diagnostics never starts a relay, creates a task, or retries a submission, and it never prints a token, command, args, env, or URL. For an ambiguous submission, do not retry blindly: reuse the original `requestId` or read the task back with `get_task`.

## Report a relay problem

Feedback stays quiet unless agent-relay itself blocks a concrete action. First use a concrete
workaround and resume work; only the user-facing orchestrator may offer a report at a natural
checkpoint, at most once per work session. Normal errors, warnings, retries, worker-code failures,
and provider/configuration issues alone are not triggers. Decline, defer, or silence ends the flow.

If wanted, MCP `prepare_feedback` creates a small local draft and a prefilled canonical GitHub
issue page. It requires both the blocked action and workaround actually used. Missing either yields
no draft. The tool does not contact GitHub or submit anything. A user must open the page, review
the public contents, and click Submit in their own GitHub session.

Use only the bounded error category, operation, OS family, version, blocked action, and workaround.
The version must be SemVer, a 7-40 character hexadecimal revision, or `unknown`. The draft omits
task prompts, outputs, paths, environment values, and IDs by default. Credential-shaped values
and control or bidirectional characters in free text are refused, but that check cannot guarantee
arbitrary prose is private. A report does not authorize repairs or updates.

## Authentication

Every `/v1/` route — listing agents, submitting, reading and cancelling tasks, reloading the registry — requires `Authorization: Bearer <token>`; `/healthz` needs none. The relay takes the token from `AGENT_RELAY_TOKEN`, else from the file named by `AGENT_RELAY_TOKEN_FILE` (default `~/.config/agent-relay/token`), which it creates with mode `0600` on first start. The MCP interface and `scripts/smoke.sh` read that same file or variable, so a client that starts through MCP needs no separate setup.

```bash
AUTH="authorization: Bearer $(cat ~/.config/agent-relay/token)"
curl -sS -H "$AUTH" http://127.0.0.1:43124/v1/agents
```

A request without the token is refused with `401` whose message names that file, so a tool that fails authentication is pointed at the credential instead of having to find it by listing the config directory:

```bash
$ curl -s http://127.0.0.1:43124/v1/agents
{"error":"unauthorized","message":"send Authorization: Bearer <token>; the relay takes it from AGENT_RELAY_TOKEN, else the token file ~/.config/agent-relay/token (/Users/you/.config/agent-relay/token)"}
```

The relay reads the token once at startup, so restart it after rotating. Who may hold the token and what holding it grants is in [Local security model](#local-security-model).

## Submit and inspect work

```bash
AUTH="authorization: Bearer $(cat ~/.config/agent-relay/token)"
curl -sS -H "$AUTH" http://127.0.0.1:43124/v1/agents
curl -sS -H "$AUTH" 'http://127.0.0.1:43124/v1/agents?tag=reviewer'
curl -sS -H "$AUTH" http://127.0.0.1:43124/v1/tasks \
  -H 'content-type: application/json' \
  -d '{"agentId":"codex","requestId":"review-2026-09-23-1","input":"Inspect this project and report the main risks","cwd":"/path/to/git/project"}'
curl -sS -H "$AUTH" 'http://127.0.0.1:43124/v1/tasks?sessionId=review-2026-09-23-1'
curl -sS -H "$AUTH" 'http://127.0.0.1:43124/v1/tasks/TASK_ID?waitMs=600000'
curl -sS -H "$AUTH" 'http://127.0.0.1:43124/v1/tasks/TASK_ID?includeInput=true'
curl -sS -H "$AUTH" -X DELETE http://127.0.0.1:43124/v1/tasks/TASK_ID
```

Each `GET /v1/agents` entry carries `model` and `tags` when the registry declares them, and `?tag=<name>` keeps only the agents carrying that tag — an unknown tag returns an empty list, not an error — so a caller picks a worker by query instead of substring-matching the `name` prose (see [Register an agent](#register-an-agent)).

Each entry also reports `launchability.status`: `launchable`, `blocked`, or
`unverified`. For local command and stdio workers on POSIX the relay checks the
configured executable using the worker's effective PATH and **default** working
directory without starting it. A blocked worker stays listed with a stable
reason and an explanation. An allowed task-specific `cwd` can make a worker
launchable even when its default directory is blocked; discovery does not test
task overrides. HTTP adapters and platforms without a local check remain
unverified. Launchable does not certify startup, provider login, quota, model
access, sandbox success, or capacity.

Discovery is advisory and uncached: each matching entry may need a PATH scan.
A new direct task is refused with `503 agent_not_launchable` when its effective
local command or cwd is known to be blocked; no task is created. An existing
idempotent replay still returns its original task. Checks run outside the shared
lock and may become stale before launch. Actual process startup is the final
check, including for queued work. Path or executable startup errors record a
failed attempt with `worker_start_failed`, so workflows keep their configured
retries. Other startup errors retain their existing error text.

Add `"options": {"<name>": "<value>"}` to choose among the options the agent declares (see [Per-task options](#per-task-options)), and `"readOnly": true` to require a run that cannot change files (see [Read-only tasks](#read-only-tasks)). Submission returns `202` with a task ID and session ID. Poll the task URL for `queued`, `running`, `completed`, `failed`, `timed_out`, or `cancelled`. `GET /v1/tasks/TASK_ID?waitMs=<ms>` long-polls until the task is terminal or the wait elapses. A `waitMs` that is not an integer from 1 to `A2A_RELAY_MAX_WAIT_MS` (default 600000) returns `400 invalid_wait`, and its message names that range. If the wait elapses while the task is still `queued` or `running`, the `200` response carries `waitExpired: true`, `waitedMs` (the wait that elapsed), and a `hint` to wait again; a terminal task carries none of these. `POST /v1/tasks` also accepts `waitMs` and checks it the same way before it creates the task, so a refused wait on a new submission leaves no task behind. A valid `waitMs` then long-polls the submission itself, the way the GET does: the call returns `200` with the task once it is terminal, or the current task with `waitExpired: true`, `waitedMs` and the same `hint` when the wait elapses first (a submission without `waitMs` still answers `202` at once). The check sits after the idempotent-replay decision: a `requestId` that matches a stored task with identical fields replays it (and never duplicates the work), so the replay ignores an invalid `waitMs` — the wait is advisory and never stored — while a replay with changed fields still returns `409`. The MCP `wait_task` tool clamps a `maxWaitMs` above the relay's limit to that limit (read from `/healthz` `limits.maxWaitMs`) and adds `waitMs` and `waitClamped: true` to the result; the MCP `delegate` tool does the same for `waitMs`, retrying once with the limit, and clamps the follow-up long poll the same way when that poll's wait is refused and `/healthz` reports a usable limit — including after a `requestId` replay returns `200` without re-checking the wait. If the submission created the task but `delegate`'s follow-up long poll then fails with no clamp available — a relay that refuses that wait while its `/healthz` reports no usable limit, an unreachable `/healthz`, or a transport error — `delegate` returns the created task with `waitFailed: true` and a `waitError` naming the failure and pointing at `wait_task` with the same `taskId`; it never resubmits after a successful submission. Claude Code moves an MCP call that runs longer than 120 s to the background, so with it use a `maxWaitMs` of about 110000 or less and call `wait_task` again while `waitExpired` is true. `GET /v1/tasks?sessionId=...&status=...&limit=...` lists stored tasks (most recent first). Supply a unique `requestId` and reuse it when retrying a submission; the relay returns the original task instead of starting duplicate work. Reusing it with different task fields returns `409`. Without a request ID, callers must not automatically retry a submission whose response was lost. The session ID currently groups work for the caller; generic command adapters do not continue native agent conversations.

Task objects (the submit, get, wait, list and cancel responses, and the MCP tools behind them) leave out `input` and carry `inputChars`, its length in characters, so a poll does not echo the prompt the caller already holds. `GET /v1/tasks/TASK_ID?includeInput=true` (MCP `get_task` with `includeInput: true`) returns it. This keeps replies small and is not access control: any token holder can still read every stored input. The request a `stdio` or `http` adapter receives still carries `input`, with the role's instructions already composed into it unless the role asked for `adapter` delivery. A task on a worker that carries a role also carries `role` and `rolePromptSha256` (12 hex characters of the instructions in force), so a caller can tell two runs of the same model apart without the prompt being echoed.

Named sessions give a reusable label to a generated session ID for grouping tasks and workflows. Create, list, or rename them with `agent-relay sessions create NAME`, `agent-relay sessions list [NAME]`, and `agent-relay sessions rename ID NAME`. The MCP tools are `create_session`, `list_sessions`, and `rename_session`. Pass the returned session ID in later submissions to group work. Names persist locally in `named-sessions.json` under the relay state directory (default `~/.local/state/agent-relay`). Activity reflects create/rename times and retained task records. Workers still start fresh and do not resume a native conversation.

### Session capability (native, opt-in)

The native relay can identify a harness session that may safely resume. Identifying it never starts a turn; the opt-in resume-once and steering routes below are the only routes that may start or steer one. The Python relay is unchanged and has no such endpoint.

Opt an agent in with `"sessionResume": {"enabled": true, "canSteer": false}` (`stdio`/`http` only; `command` agents stay unsupported, `canSteer: true` requires `enabled: true`, and an invalid profile rejects the registry at load). Then bind a harness reference to a named session, owner-only: `POST /v1/sessions/{id}/harness-bindings` with `{"agentId": "...", "harnessRef": "...", "workspace": "/absolute/dir"}`. The workspace must be an existing directory and is stored canonicalized. Read it with `GET /v1/sessions/{id}/capability?agentId=...`, and revoke with `POST /v1/sessions/{id}/harness-bindings/{agentId}/revoke` (idempotent; frees the reference). Bindings persist in `harness_sessions.json` in the state directory, keyed by session and agent, with one active reference, the auth-derived owner, and a revision. Rebinding a pair differently, or reusing an active reference elsewhere, is `409 harness_session_conflict`. Only a missing `harness_sessions.json` is an empty store: an unreadable or invalid one returns `500` on every binding, capability, consent, resume and steer call and is left untouched.

The capability response carries `sessionId`, `agentId`, `bound`, `revoked`, `supported`, `canResume`, `canSteer`, `state`, `reason`, `harnessRef`, `workspace`, `revision`, `relayActiveTasks`, `checkedAt`, and `probeTimeoutMs` (2000). States: `unbound`, `revoked`, `unsupported`, `busy`, `idle`, `unknown`. `canResume` is true only for `idle`/`ok`: an active owner binding, a supported agent, no queued or running relay task on the session (which vetoes resume as `busy`/`relay_busy`), and a live probe confirming the exact bound reference and workspace are idle. `canSteer` is true only for an active, non-revoked binding to a `stdio` agent whose registry profile is `sessionResume.enabled` with `canSteer`, when a live probe matching the bound reference and workspace reports `busy` with `canSteer: true`; an idle matching probe reports `canSteer: false` with `canResume: true`, and unsupported, `http`/`command`, mismatched, unknown or revoked cases report `canSteer: false`. When relay tasks on the session veto resume as `busy`/`relay_busy`, `canSteer` is still computed from that matching live busy probe for a steer-supported agent. Steering additionally requires the separate steering opt-in below, which this read does not grant.

The probe is a distinct `probeSession` adapter operation, never a task document, so it cannot start a turn: `{"protocolVersion": "relay.adapter/v1", "operation": "probeSession", "sessionId": ..., "harnessRef": ..., "workspace": ..., "timeoutMs": 2000}`. The adapter replies with `status` `idle` or `busy` plus the same `harnessRef` and `workspace`. Any other status, a missing or mismatched identity, garbage or oversized output, a timeout, or a transport error fails closed as `unknown` (`probe_unknown`, or `probe_mismatch` when the reply names a different reference or workspace). Every read probes live, with no cached verdict; `checkedAt` is set only when a probe ran. Bindings survive a restart; answers do not.

Fallback is always a fresh task. Task history, Git checkpoints, and worktree provenance never create a binding and never qualify a session, so an unbound session reads `unbound` however much history it has. Only the owner sees a harness reference: no token is `401`, and any other token is a generic `403` carrying no reference. An unknown named session is `404 unknown_session`, and a missing or extra capability query parameter is `400`.

### Resume once when work finishes (native, opt-in)

After binding, the owner may consent to resume that harness session once per finished delegated task: `POST /v1/sessions/{id}/resume-consent` with `{"agentId": "...", "enabled": true|false}` (owner-only; enabling requires an active binding and a supported `stdio` agent, otherwise `409 unsupported_agent`, `unbound_binding` or `binding_revoked`; consent snapshots the binding revision, reference and workspace, so a rebind needs fresh consent). Only the `stdio` adapter path supports resume: there is one bounded `resumeSession` operation, `{"protocolVersion": "relay.adapter/v1", "operation": "resumeSession", "sessionId": ..., "agentId": ..., "harnessRef": ..., "workspace": ..., "triggerId": "task-outcome:<taskId>", "taskId": ..., "message": ..., "timeoutMs": 2000}`, and only an `accepted` reply naming the exact bound reference and workspace counts. `http` and `command` agents stay unsupported and keep the pending-outcome fallback.

The trigger is a terminal outcome (`completed`, `failed`, `timed_out`, `interrupted`) recorded for a task in the consented session, attempted automatically by the live engine and also explicitly with `POST /v1/sessions/{id}/resume-once` `{"agentId": "...", "taskId": "..."}` (owner-only; the explicit call is also the retry for outcomes a restart interrupted, which get no automatic attempt). Both paths recheck the binding, consent snapshot, journal cancelled/stale state (including a cancelled ancestor), the effective `notify` mode (a filtered-out outcome never wakes the session), relay tasks on the session, and a live idle probe, once before claiming and again after the probe before dispatch. Resume is also bound to the authenticated delegator: an owner-delegated outcome is trusted, and a worker-delegated child is trusted only when its parent task is the delegator and every ancestor up to the root task is in this session — a worker-supplied session ID naming another consented session makes no adapter call and no acknowledgement, and a manual `resume-once` for it returns `403 untrusted_session`. The final rechecks and the adapter launch run under one dispatch gate shared with consent changes, binding bind/revoke and task cancellation, so a revocation, opt-out or parent cancellation that completes after the probe but before launch prevents the launch (the attempt stays retryable `pending`, or `suppressed` for a cancelled/stale outcome) and acknowledges nothing. While the resume is being dispatched, a new task in that session is accepted but stays `queued` until the adapter has answered. Attempts persist in `session_resume.json` keyed by `task-outcome:<taskId>`: a `claimed` or `dispatching` row holds the lease for its session and agent, so racing deliveries collapse onto one row and a second trigger waits as `pending`/`session_lease_held`; `dispatching` is written before the operation is sent, and a restart rewrites in-flight `claimed`/`dispatching` rows to `unknown` (`restart_unknown`), which is never replayed. The ledger fails closed: only a missing `session_resume.json` loads as empty, while a malformed or unreadable ledger returns `500 session_ledger_unavailable` from `resume-consent`, `steering-opt-in`, `resume-once` and `steer` without overwriting the prior file bytes or dispatching anything, and startup refuses to serve on a malformed ledger. Restoring the valid ledger and retrying returns the stored row for an accepted or unknown trigger, which is never launched again. Pre-dispatch refusals persist as retryable `pending` (`relay_busy`, `probe_busy`, `probe_unknown`, `probe_mismatch`, `revoked`, `unbound`, `consent_stale`, `unsupported`); cancelled, stale, cancelled-lineage and notify-filtered triggers persist as `suppressed`. Racing deliveries of one trigger, and any later call for a claimed, dispatching, accepted, unknown or suppressed trigger, return the stored row without dispatching again, so at most one turn starts. The outcome is acknowledged only when the adapter accepts, which removes it from `GET /v1/outcomes/pending`; every other state leaves it unacknowledged for a manual ack or a fresh task (pending/SSE replay omit it entirely when it is stale), and no state here steers a busy session.

### Steering an active session (native, opt-in)

Steering is disabled by default and nothing steers automatically: an urgent task, alert or outcome never starts this route, and `urgency` only records metadata on the attempt. One explicit owner call may steer a bound harness session only when every layer passes: the registry owner policy (`sessionResume: {"enabled": true, "canSteer": true}` on a `stdio` agent), a separate explicit opt-in, a live busy probe whose `canSteer` is true for the exact bound reference and workspace, and no cancelled or stale associated outcome. The owner opts in and revokes with `POST /v1/sessions/{id}/steering-opt-in` `{"agentId": "...", "enabled": true|false}` (owner-only; enabling requires a supported `stdio` agent with `canSteer`, otherwise `409 unsupported_agent` or `policy_disabled`, and an active binding, otherwise `409 unbound_binding` or `binding_revoked`; like resume consent it snapshots the binding revision, reference and workspace in `session_resume.json` under a separate key, so a rebind needs fresh consent). The owner then sends one update with `POST /v1/sessions/{id}/steer` `{"agentId": "...", "eventId": "...", "message": "...", "urgency": "urgent"}` (`urgency` optional, default `routine`; `eventId` is the caller's stable id, 1–512 chars of `[A-Za-z0-9_.:-]`, and `message` is 1–4096 chars; missing, mistyped or extra fields are `400`, an unknown session or agent is `404`, and a non-owner token is `401`/`403` before any probe).

There is one bounded `steerSession` operation, `{"protocolVersion": "relay.adapter/v1", "operation": "steerSession", "sessionId": ..., "agentId": ..., "harnessRef": ..., "workspace": ..., "eventId": ..., "message": ..., "urgency": ..., "timeoutMs": 2000}`, and only a reply naming the exact bound reference, workspace and `eventId` counts: `accepted` steers once, `refused` is the adapter's explicit refusal, and anything else (garbage, mismatch, timeout, transport error) is `unknown`. `http` and `command` agents never reach an adapter call and keep the fallback. Attempts share the resume store and its per-session-and-agent lease in `session_resume.json`, keyed `steer:<eventId>`: the binding, steering consent snapshot, registry policy and (for a `task-outcome:<taskId>` event id) journal cancelled/stale state and cancelled lineage are rechecked before claiming and again after the probe under the same dispatch gate as resume, so a steering opt-out, binding change or cancellation completing after the probe but before launch prevents the `steerSession` call and leaves the attempt `pending` or `suppressed` with `fallback: inbox`, and `dispatching` is written before the operation is sent, so a restart rewrites in-flight rows to `unknown` and steer and resume cannot race. Pre-dispatch refusals persist as retryable `pending` (`unsupported`, `policy_disabled`, `unbound`, `revoked`, `no_consent`, `consent_stale`, `probe_idle`, `probe_unknown`, `probe_mismatch`, `harness_no_steer`, `session_lease_held`); a cancelled or stale associated outcome persists as terminal `suppressed`; an explicit adapter refusal persists as terminal `refused` and an unconfirmed submission as terminal `unknown`. Every non-`accepted` state carries `"fallback": "inbox"` and consumes and acknowledges nothing, so the caller keeps the message for the inbox, pending outcomes, or a fresh task, and outcome history is preserved in all states. A later call with a `pending` event id rechecks and may retry it; a later call with a claimed, dispatching, accepted, refused, unknown or suppressed event id returns the stored row with `"duplicate": true` and sends nothing again, so one authorized update is applied at most once and a new message needs a new `eventId`. The message itself is sent only to the adapter operation and is not stored in the ledger or echoed in any response.

Stale outcomes are not replayed as actionable work: `GET /v1/outcomes/pending` and `GET /v1/outcomes/stream` omit stale rows entirely (their payloads keep only `eventId`, `taskId`, `delegator`, `status`, `finishedAt`), while legacy `GET /v1/outcomes` still returns them with `stale: true` for audit; acknowledgement and cursor rules are unchanged. Two availability bounds keep blocked clients from starving everyone else. The daemon's HTTP workers are 8 ordinary workers plus 16 watch slots, so eight blocking MCP task watches (each a `waitMs` long poll) cannot occupy the whole pool and ordinary requests such as `GET /v1/status` and cancellation still complete promptly. SSE writes are bounded by the stream's max age and a per-write deadline (2 seconds, capped by the remaining max age): a client that stops reading holds its stream permit only until that deadline, after which the permit is released and a replacement stream (per-recipient cap permitting) is accepted even though the detached writer may still be blocked on the unread socket.

## Run a workflow

A workflow is one JSON document: named steps, each bound to a registered agent, wired together with `needs`. By default, the relay starts a step only once every step it needs has completed and threads each output into the next prompt, so a pipeline, a fan-out, or a review loop is one submission instead of a state machine in the caller.

```bash
AUTH="authorization: Bearer $(cat ~/.config/agent-relay/token)"
curl -sS -H "$AUTH" http://127.0.0.1:43124/v1/workflows \
  -H 'content-type: application/json' \
  -d '{"name":"review-loop","steps":[
        {"id":"write","agentId":"claude","input":"Fix the failing test"},
        {"id":"review","agentId":"codex","needs":["write"],"input":"Review this change and report findings:\n\n{{write.output}}"},
        {"id":"prove","agentId":"claude","needs":["review"],"input":"Address the review of:\n\n{{write.output}}"}]}'
curl -sS -H "$AUTH" 'http://127.0.0.1:43124/v1/workflows/WORKFLOW_ID?waitMs=600000'
curl -sS -H "$AUTH" 'http://127.0.0.1:43124/v1/workflows/WORKFLOW_ID?view=summary'
curl -sS -H "$AUTH" 'http://127.0.0.1:43124/v1/workflows/WORKFLOW_ID?step=STEP_ID'
curl -sS -H "$AUTH" 'http://127.0.0.1:43124/v1/workflows/events?sessionId=SESSION_ID&after=0&waitMs=600000'
curl -sS -H "$AUTH" 'http://127.0.0.1:43124/v1/workflows?status=completed'
curl -sS -H "$AUTH" -X DELETE http://127.0.0.1:43124/v1/workflows/WORKFLOW_ID
curl -sS -H "$AUTH" -X POST http://127.0.0.1:43124/v1/workflows/WORKFLOW_ID/resume
```

Step fields:

| Field | Notes |
| --- | --- |
| `id` | Unique in the workflow. Matches `[A-Za-z0-9_.~-]`, at most 128 characters. |
| `agentId` | A registered agent. |
| `input` | Prompt for that agent. May contain `{{stepId.output}}`, and `{{item}}` and `{{index}}` on a `foreach` step. A reference must name a step in `needs`, directly or through another step. |
| `needs` | Step ids that must complete first. The graph must be acyclic. |
| `needsPolicy` | `"all"` (default) or `"any"`; `any` requires at least one `needs` entry, otherwise `400 invalid_needs_policy`. See fan-in behavior below. |
| `foreach` | Fans the step out over an array of strings. The step completes when every item does, and `{{stepId.output}}` then reads as a JSON array of the item outputs. |
| `retries` | Extra attempts after the task fails or times out, `0` to `5`. |
| `repeat` | `{"max": 1..10, "untilOutputMatches": "regex"}` re-runs the step until its output matches. Spending `max` without matching fails the step with `repeat_limit_reached`. |
| `failIfOutputMatches` | A Python regular expression. When a completed task's output matches it, the step fails with `output_matched_fail_pattern` and its dependents are skipped — an agent that reports `BLOCKED: ...` while exiting 0 cannot feed a later step. Each task's own output is tested: on a `foreach` step every item is matched separately, never the JSON array the step aggregates, so `^BLOCKED` fails the step for one blocked item and `^\[` cannot fail a fan-out on the serialization alone. A malformed pattern is refused at submit time. |
| `timeoutMs` / `cwd` | Per step, checked exactly like a task submission, including `allowedRoots`. |
| `options` | `{"<name>": "<value>"}` for that agent, exactly as for a task submission. An option the agent does not declare fails the step with `unknown_option` or `invalid_option_value`. |
| `readOnly` | `true` runs that step read-only, exactly as for a task submission. An agent with no read-only profile fails the step with `read_only_unsupported`. |

Submission returns `202` with a run ID and a step list; `GET /v1/workflows/:id?waitMs=<ms>` long-polls until the run is terminal or the wait elapses, and a wait that expires reports `waitExpired: true` exactly as a task wait does. `GET /v1/workflows` lists runs. Every step carries `needsPolicy` (`"any"` or `"all"` as submitted, or `null` when omitted), plus `startedAt` and `finishedAt`: `startedAt` is stamped when the relay begins the step's attempt (rendering and submitting its tasks) and `finishedAt` when the step becomes terminal. A step that never started — `pending`, `skipped` with `dependency_not_completed`, or `cancelled` with the run before its attempt began — keeps both `null`; a step whose attempt failed before submitting every task (an unresolved template reference, or a submission the relay refuses, such as `read_only_unsupported: ...`, including a `foreach` item refused after earlier items were submitted) is `failed` with both stamped and `attempts` `0`. A full run view also carries `attemptTimes`, one `{startedAt, finishedAt}` window per attempt whose every task was submitted (none when no attempt got that far), so a `retries` or `repeat` step reports each try separately instead of only the run's own window. A step whose dependency did not succeed is `skipped`, and the run finishes as `failed` with `error` naming the first failed step in document order (falling back to the first skipped step when none failed) and its short cause: the last non-empty lines of its error text and output. `agent_quota: ` marks diagnostic usage/rate-limit reports, quota exceeded/reached, "too many requests" or HTTP 429; classification uses only the task error, with HTTP, status, error or code context required for 429. Stdout-only limit text is retained in the displayed cause but does not set the quota label — except on a timed-out task, whose error carries the bounded tail of both captured streams, so a `429 too many requests` printed on stdout does set `agent_quota: ` there. Classification reads the diagnostic before tail truncation, so a following traceback does not hide a limit report. A single-run view also carries `errorDetail` on a failed step: the failing child task's own `error` — its stderr when it printed some, otherwise the relay's or adapter's message for that failure (for example `Agent exited with N` or `Adapter exited with N`); for a timed-out task, `Agent exceeded <n> ms` followed by the bounded tail of both the captured stdout and stderr. It is absent when no child task failed — a step that failed before starting one, or that detected the failure itself (`output_matched_fail_pattern`) — and on a `foreach` step it holds only the first failing item's error; `taskIds` lists every child and `GET /v1/tasks/:id` returns each one's full error. A step may set `needsPolicy: "any"` instead of the default `"all"`: it requires at least one `needs` entry (otherwise `400 invalid_needs_policy`) and starts once every need is terminal and at least one completed — the common case for a review that should survive one timed-out branch of a parallel fan-out. In an `any` step's rendered input, failed (including timed-out), skipped or cancelled ancestors produce status/error markers; unfinished ancestor outputs remain empty under either policy, and `all` also keeps non-completed terminal ancestors empty. With no completed need, the `any` step is skipped with `dependency_not_completed`. This policy changes step admission, not the run outcome: a failed or skipped branch still makes the run `failed`, and cancelling the run still ends it as `cancelled`. When an orchestrator only needs to know which step finished, `?view=summary` leaves out the `spec` and every full output: each step then carries `outputChars` and `firstLine` (at most 200 characters, including a trailing `…` when truncated) alongside its identity, status, attempts and time windows instead, so a long-poll that ends does not re-deliver every transcript. `?step=<stepId>` fetches that one step alone with its full output and `errorDetail`, and no `spec`; both selectors combine with `?waitMs=`. With both selectors, `view=summary` determines the selected step's shape, replacing full output and task IDs with `outputChars` and bounded `firstLine`. An unknown `view` is `400 invalid_view`, a malformed `step` id is `400 invalid_step`, and a step the run does not have is `404 unknown_step`, returned before long-polling. `DELETE` cancels the run and every task it has started. `requestId` gives a submission the same idempotency it has for tasks. Every child task shares the run's `sessionId` unless the document sets one.

To react to whichever run in a session finishes first, without polling each run, read the session's change feed: `GET /v1/workflows/events?sessionId=<id>&after=<seq>&waitMs=<ms>` long-polls for the next step or run status change and returns `{"events": [...]}`, oldest first. Each event carries `workflowId`, `stepId` (`null` for a run-level change), `oldStatus`, `newStatus`, and a `seq` that rises across the relay; pass the last `seq` you saw as `after` to continue the feed, and a wait that ends with no change returns an empty list. A `waitMs` outside `1..A2A_RELAY_MAX_WAIT_MS` is refused exactly as on `GET /v1/workflows/:id`, and the MCP `wait_workflow_events` tool clamps an overlong `maxWaitMs` as the other wait tools do. The feed lives in relay memory and keeps at most 4096 events in total, so the oldest events fall off; an `after` older than that still works and simply skips what is gone.

Runs are journaled to `<state dir>/workflows/<id>.jsonl` (`AGENT_RELAY_STATE_DIR`, default `~/.local/state/agent-relay`), so a step that completed keeps its output and its time window across a relay restart. `POST /v1/workflows/:id/resume` continues such a run under the same stored-run bound as a submission (a finished run that is still stored is resumed in place; a journal-only run evicts the oldest finished run, or is refused with `503 workflow_capacity_reached` when every stored run is unfinished), re-running only the steps that never finished, and a resume continues the session's change feed instead of replaying it: a step restored from the journal publishes no event, so an `after` cursor taken before the resume never re-reports its completion. A run with nothing left to run (every step was restored) publishes no run-level event while its previous run is still in relay memory, because it only finishes at the status the feed already reported; a run with work left — and one whose previous object is gone — publishes its own run-level movement from `queued` to its terminal status, which may go straight there. `GET /v1/workflows/:id` for a run that is no longer active returns `404` with a message pointing at resume. When the store fills, the oldest finished run is evicted — but not its idempotency key: the relay remembers the `requestId`, a digest of the submitted document and the final view of the most recent `A2A_RELAY_MAX_WORKFLOWS` evicted runs, so replaying one returns `200` with that finished run instead of starting a second run that repeats its agent work (a different document for the same id is still `409 idempotency_conflict`). Only an id evicted longer ago than that is forgotten, and its replay starts new work. Resuming an evicted run from its journal takes the remembered `requestId` back, so a replay after the resume answers the resumed run rather than the evicted view. A step whose child task was evicted or expired before the run could read it fails with `task_evicted_from_the_relay_store`, so set `AGENT_RELAY_TASK_RETENTION_MS` with care if you rely on long runs: the default keeps finished tasks until the store fills or the relay restarts.

## Device pressure

A long multi-agent run is the most expensive thing the relay starts, so it can read the host's
pressure before and during a run.

```bash
AUTH="authorization: Bearer $(cat ~/.config/agent-relay/token)"
curl -sS -H "$AUTH" http://127.0.0.1:43124/v1/pressure
curl -sS -H "$AUTH" -X POST http://127.0.0.1:43124/v1/pressure/kill
```

```json
{ "verdict": "ok", "reasons": [],
  "admitBelow": "critical",
  "memory": { "pressureLevel": "normal", "freePercent": 47 },
  "swap": { "usedBytes": 955451965, "totalBytes": 2147483648, "usedPercent": 44 },
  "thermal": { "speedLimitPercent": null },
  "temperatureC": null,
  "temperatureReason": "macOS exposes no unprivileged CPU temperature; powermetrics needs root",
  "sampledAt": "2026-10-25T11:23:38.461Z",
  "guard": { "enabled": true, "stopsAt": "critical", "holdMs": 30000 } }
```

The verdict is `critical` when the kernel reports critical memory pressure, less than 4% of
memory is free, swap is 90% used or more, or the CPU is throttled below 40% of its speed; `warn`
uses the softer version of the same readings (kernel warning, 12% free, 70% swap, 75%
throttled); otherwise `ok`. `reasons` names the reading that decided it, and each signal is
`null` when the host cannot report it. The numbers are read from `vm.memory_pressure`,
`kern.memorystatus_level`, `vm.swapusage` and `pmset -g therm`, so a verdict always names a
number rather than an opaque flag. `admitBelow` is the owner's admission line: the verdict at or
above which a new workflow is refused, `AGENT_RELAY_ADMIT_BELOW` read from the relay's own
environment, `critical` unless the owner sets `warn` or `ok`.

Both probes run outside the sandbox as the relay's user, so the relay runs them by absolute path
and never through `PATH`: `/usr/sbin/sysctl` and `/usr/bin/pmset`, or the first trusted path that
exists. A task may write anywhere outside the protected directories, and a `sysctl` it planted on
`PATH` must not become the program the relay runs every few seconds. `AGENT_RELAY_SYSCTL` and
`AGENT_RELAY_PMSET` in the relay's own environment name another absolute executable, which is how
the tests drive each reading without a busy machine.

- **Before a run.** `POST /v1/workflows` returns `503 device_pressure` while the verdict is at
  or above `AGENT_RELAY_ADMIT_BELOW` (`critical` by default, `warn` or `ok` if the owner sets
  it), naming the reading that decided it and carrying the whole reading, so nothing starts on a
  machine that cannot take it. With the default a `warn` verdict still runs work;
  `AGENT_RELAY_ADMIT_BELOW=warn` refuses at `warn` too, for a host whose kernel warns well
  before it turns critical, and `=ok` refuses every verdict, naming the setting instead of a
  reading when the host is calm. `A2A_RELAY_ADMIT_BELOW` is an alias; a nonempty
  `AGENT_RELAY_ADMIT_BELOW` takes precedence. Refusals ask the owner to address the reported
  readings and retry, rather than assuming every cause can be fixed by freeing memory.
- **During a run.** With `AGENT_RELAY_PRESSURE_GUARD` on (the default) the relay samples every
  `AGENT_RELAY_PRESSURE_INTERVAL_MS` (default 5000) but only while at least one run is active, so an
  idle relay never shells out. It stops every active run only once the verdict has been `critical`
  for `AGENT_RELAY_PRESSURE_HOLD_MS` milliseconds (default 30000) and has been read at least twice,
  so one critical reading between normal ones costs a running step nothing while a state that
  lasts does. `AGENT_RELAY_PRESSURE_HOLD_MS=0` keeps stop-at-once: the first critical reading ends
  the run.
- **The kill button.** `POST /v1/pressure/kill` is the same stop on demand, whether or not the
  verdict is critical, and reports the reading it saw.

A run the guard stops and a run the kill button stops are both `cancelled` with
`device_pressure:` at the start of `error`, but the two messages carry different detail. The
guard reports the state that held: `critical for <seconds>s across <n> reading(s); decided by
<sampledAt> <reasons> | …`, one entry per reading that counted. The kill button reports only the
verdict it saw and that verdict's reasons — `stopped on request while the verdict was <verdict>
(<reasons>)`, with no parenthetical when the verdict is `ok` — because no hold elapsed, so there
is no duration to report; the full reading is in its HTTP response instead.
`POST /v1/workflows/:id/resume` continues either run from the last step that finished: only the
step that was running is repeated. The checkpoint is the step, so a killed adapter's own partial
work is lost — the relay cannot checkpoint inside another agent's process.

The probes are macOS-only. On another host every signal is null, the verdict is `ok`, and the
guard never stops a run, so `ok` there means "not measured" rather than "healthy".

`temperatureC` is null unless the owner allowlists an unprivileged reader: `powermetrics` needs
root and macOS exposes no unprivileged sensor, but `macmon` reads the sensors through IOKit
without root. Name it in the relay's own environment as a command line whose first word is an
absolute path to an executable, and the relay runs it on each sample and takes the Celsius
`temp.cpu_temp_avg` from its `macmon pipe` JSON line. The reader must answer within the 2 s probe
timeout, so pass one-sample flags:

```bash
AGENT_RELAY_TEMP_READER="/opt/homebrew/bin/macmon pipe -s 1 -i 200"
```

An installed service does not inherit your shell environment. Add the reader and optional
warning threshold to its systemd unit (`Environment=AGENT_RELAY_TEMP_READER=...` and
`Environment=AGENT_RELAY_TEMP_WARN_C=75`) or launchd plist (`EnvironmentVariables`), then
restart that service.

With no reader, an invalid command/path, or a reader that does not answer, `temperatureC`
is null and `temperatureReason` distinguishes absence, configuration errors and no
response. `AGENT_RELAY_TEMP_WARN_C` (for example `75`) adds a `warn` reason when the
temperature reaches it; it must be a finite number or startup refuses the setting by
name. Like every other warn reason, temperature alone does not stop work.
`pmset -g therm` reports a throttle only after macOS records one, so a null
`speedLimitPercent` means no throttle was recorded, not that the reading failed.

## Data access and retention

- **What is stored.** Each task keeps its full `input` (the prompt), `output`, `error`, `cwd`, `sessionId`, and `requestId` in the relay's memory. Task content is not written to disk and the relay does not log it, except that the native relay keeps the prompt of a task queued during an update until that task is dispatched, failed or cancelled (see [the intake queue](docs/intake-queue.md#prompts-on-disk)); the one team exception is the per-task MCP config, which holds the participant credential and identity but no prompt or result, lives under the private state directory with `0600`, and is removed when the worker exits. The operational log (`relay.log` for MCP autostart and the macOS launchd service; the systemd journal for the installed Linux service) holds one line per event: each line starts with a UTC ISO 8601 timestamp (`2026-10-26T16:33:00+00:00`) and lines about work name the ids they concern — the shutdown line lists the task ids it cancelled, the device-pressure stop lists the workflow run ids it stopped — so a restart or a forced stop can be read back from the log alone. The one exception is a workflow run: it journals the submitted document and every completed step's output and time window to `<state dir>/workflows/<id>.jsonl` (`AGENT_RELAY_STATE_DIR`, default `~/.local/state/agent-relay`), so a resumed run can skip the steps that finished and still report when they ran. That file holds prompts and results, so treat it as task content and remove it when you no longer need to resume the run. The native relay keeps the folder of each project, which is usually the repository its tasks run in, in `<state dir>/teams.sqlite3`; the task history holds only the project ID.
- **Who can read it.** Anyone holding the API token, through `GET /v1/tasks` and `GET /v1/tasks/:id`, which returns the `input` only with `?includeInput=true` (see [Local security model](#local-security-model)); a `sessionId` is a filter, not access control. The adapter request carries only its own task, but an agent the relay started runs as your OS user, can read the token file, and so can read every stored task.
- **When it is removed.** On relay restart; when the store reaches `A2A_RELAY_MAX_TASKS` (the task that finished longest ago is evicted to make room for each new submission); or, when `AGENT_RELAY_TASK_RETENTION_MS` is set, once that period has passed since the task finished. Expiry is checked on every `/v1/` request and in the background at least once a minute (or once per period, if shorter). Removing a task also releases its `requestId`, so a retry after the period starts new work: keep the period longer than your clients' retry window. The defaults (1000 tasks, 1 MiB bodies, 256 KiB output, no retention period) can hold a lot of sensitive text; if prompts or results are sensitive, set a short retention period. An installed service does not inherit your shell environment, so add the variable to its unit (`Environment=AGENT_RELAY_TASK_RETENTION_MS=...`) or plist (`EnvironmentVariables`) and restart it.
- **Environment filtering is not a sandbox.** `command` and `stdio` adapters receive only basic environment variables plus `inheritEnv`/`env`, but they run as the relay's OS user, with its permissions. An agent can read any file that user can (home directory, SSH keys, other projects). `cwd` and `allowedRoots` choose where an agent starts; they do not confine it. For isolation, use the agent's own sandbox (for example `codex -s workspace-write`), a separate OS user, or a container. A `readOnly` profile with `"sandbox": true` (macOS) blocks writes under the task's `cwd`, the agent's `allowedRoots` and the git metadata of the `cwd` (a worktree's too), reading the relay token and, for an ordinary task, connecting to the relay port; a team task with a communicable participant capability may reach only the team-message surface on that port. It does not block reads, other network access, a hard link that already exists outside the tree, or writes made for the agent by other local services such as a Docker socket (see [What the sandbox blocks, and what it does not](#what-the-sandbox-blocks-and-what-it-does-not)).

## Local security model

The relay is a **single-user local service**. Its trust boundary is one bearer token:

- Every `/v1/` route (agents, task submission, reads, listing, cancellation, reload) requires `Authorization: Bearer <token>`; otherwise it returns `401`. `/healthz` stays open and returns no task data. The token comes from `AGENT_RELAY_TOKEN`, else the file at `AGENT_RELAY_TOKEN_FILE` (default `~/.config/agent-relay/token`). If you set `AGENT_RELAY_TOKEN`, the relay writes no token file, so give every client the same value: the MCP server's environment and, for agents that delegate, `"inheritEnv": ["AGENT_RELAY_TOKEN"]`. The relay creates the file with mode `0600` on first start and refuses a symlinked file or, on POSIX, one other users can read. The token is read once at startup: after rotating it, restart the relay. `scripts/smoke.sh` accepts only the letters, digits, `-` and `_` the relay generates. The MCP client refuses (`insecure_relay_url`) to send the token over `http://` to a non-loopback relay. The token is never returned by the API or logged. `curl -H` puts it in the process list, so on a shared machine pass it with `curl -K` instead (as `scripts/smoke.sh` does).
- Anyone holding the token is the owner: they can run every registered agent and read every stored task's `input`, `output`, `error`, and `cwd`. A `sessionId` is a filter, not an access-control boundary. There is no per-client task ownership; do not share the token with clients that must not see each other's prompts and results.
- Browser requests are refused. A request with an `Origin` header gets `403 origin_not_allowed` unless that origin is listed in `AGENT_RELAY_ALLOWED_ORIGINS` (comma-separated). The list is for non-browser clients that happen to send `Origin`: the relay sends no CORS headers and does not answer preflight `OPTIONS`, so a browser page cannot use the API even when its origin is listed. `POST /v1/tasks` requires `content-type: application/json` (`415` otherwise), so a cross-site "simple" form or `text/plain` POST cannot submit work.
- The listener binds to loopback (`A2A_RELAY_HOST`, default `127.0.0.1`), which still lets other local processes connect, so they need the token too. The relay has no TLS. It refuses a non-loopback `A2A_RELAY_HOST` unless `AGENT_RELAY_UNSAFE_ALLOW_NON_LOOPBACK=1` is set, and then prints a warning at startup. Use that only behind an authenticated HTTPS proxy.
- An `http` adapter receives the complete task prompt. The relay refuses a registry entry that sends it over cleartext `http://` to a non-loopback host unless the entry sets `"allowInsecureHttp": true`; use `https://` for any remote adapter, and register only endpoints you trust. The relay never follows adapter redirects: a `3xx` response fails the task, so the prompt only reaches the configured URL.

## Recursive delegation

An agent the relay started can delegate further. For local `command` and `stdio` workers, Relay injects a short lived `AGENT_RELAY_WORKER_TOKEN` and `AGENT_RELAY_URL`. The credential binds API access to the live parent task. The worker MCP tools are `list_agents`, `delegate`, `get_task`, `list_tasks`, `wait_task`, `cancel_task`, `get_usage`, and `get_delegation_policy`. Task reads and cancellation are limited to direct children, and submissions are attached to the parent automatically. Supplying another `parentTaskId` is refused. Finished or cancelled parents lose authority. Delegated tasks report `parentTaskId` and `depth`.
- `delegateTo` on an agent lists the agent IDs its tasks may delegate to (`[]` forbids delegation); otherwise `403 delegation_not_allowed`. Without `delegateTo`, any registered agent is allowed.
- A target already in the chain (`a > b > a`, or `a > a`) is refused with `409 delegation_cycle`.
- `AGENT_RELAY_MAX_DELEGATION_DEPTH` (default `2`; `0` forbids delegation) caps levels below the root task (`409 delegation_depth_exceeded`), and `AGENT_RELAY_MAX_DELEGATED_TASKS` (default `20`) caps the tasks one root's tree can create (`429 delegation_budget_exhausted`).

The worker credential makes these API restrictions relay-enforced, but it is not an OS isolation boundary. Workers run as the relay owner's OS user and may access files and credentials available to that user, including the owner token file when permissions allow. A same-user worker could use the owner token directly. Use trusted workers, a separate OS account, or a container for isolation. HTTP adapters receive no worker credential or local MCP channel. The configured delegation policy, cycle, depth, concurrency, and descendant-task budgets continue to apply to worker submissions.

Delegation preferences help an orchestrator judge when and how much to delegate. Small, clear tasks are usually best handled directly. Delegate when requested or when parallel work, specialist knowledge, or independent review is likely to improve the result. Read `get_delegation_policy` and `get_usage` before planning multi-step delegation. Agents can propose preference changes for owner review, but cannot approve them. The owner manages preferences with `agent-relay preferences`. See [Delegation preferences](docs/delegation-preferences.md) for profiles, scopes, tools, and API routes. These preferences have no dollar or spend limits. Worker MCP submissions are bound to a live parent credential, although the shared OS user remains outside that API boundary.

## Scope and operation

HTTP is the core transport because callers can use it locally or across machines and do not need to share a runtime. MCP stdio is a client interface for agents that discover tools. A2A can be added as a protocol adapter if an A2A client is required. The former A2A shaped endpoint is not part of this HTTP task API.

Tasks are held in memory and disappear on restart, so a workflow run's journal is the only thing that outlives a restart and it exists solely so a run can be resumed. At most four tasks run at once by default (`A2A_RELAY_MAX_ACTIVE`); the rest queue. Results are bounded, and completed tasks may be evicted when the task store fills. For a durable single-host deployment, add SQLite task storage. Command adapters inherit only basic process variables by default. If an adapter needs a credential already in the relay's environment, list its name in that agent's `inheritEnv` array rather than putting the secret value in the registry file. A task's timeout is one deadline that covers process startup, writing the request to a stdio adapter, execution, and reading an HTTP adapter's response. Collecting a spawned adapter's output is bounded by a short grace after it exits, so a timed-out task can be reported a few seconds after its deadline. On `SIGTERM` or `SIGINT` the relay cancels running tasks and waits briefly for adapter processes to terminate before exiting.

Resource limits can be changed with `AGENT_RELAY_TASK_RETENTION_MS` (`0`, the default, keeps finished tasks until eviction or restart), `A2A_RELAY_MAX_BODY_BYTES`, `A2A_RELAY_MAX_COMMAND_INPUT_BYTES`, `A2A_RELAY_MAX_OUTPUT_BYTES`, `A2A_RELAY_MAX_TASKS`, `A2A_RELAY_MAX_ACTIVE`, `A2A_RELAY_MAX_WAIT_MS`, `A2A_RELAY_MAX_STEPS` (workflow steps per run, default 64), `A2A_RELAY_MAX_WORKFLOWS` (stored runs, submissions and resumes alike, default 200, and the number of evicted runs whose `requestId` still answers a replay), `A2A_RELAY_PRESSURE_INTERVAL_MS` (how often an active run's host pressure is re-read, default 5000), `A2A_RELAY_PRESSURE_HOLD_MS` (how long pressure must stay critical before a running step is stopped, default 30000), `AGENT_RELAY_PRESSURE_GUARD` (`1`, the default; `0` disables the pressure stop), `AGENT_RELAY_ADMIT_BELOW` (the verdict at or above which a new workflow is refused; `critical`, the default, `warn`, or `ok`), `AGENT_RELAY_TEMP_READER` (unset by default; otherwise a command line whose first word is an absolute path to the owner's allowlisted unprivileged temperature reader, for example `macmon`), `AGENT_RELAY_TEMP_WARN_C` (unset by default; otherwise the Celsius degrees at which the reading adds a `warn` reason), `A2A_RELAY_MAX_FOREACH` (items per fan-out, default 32), `A2A_RELAY_STATE_DIR` (a path, default `~/.local/state/agent-relay`, holding the workflow journals), `A2A_RELAY_TIMEOUT_MS` (default timeout, 15 minutes), `AGENT_RELAY_MAX_DELEGATION_DEPTH`, `AGENT_RELAY_MAX_DELEGATED_TASKS`, and `A2A_RELAY_MAX_TIMEOUT_MS` (optional hard cap; unset means no cap). Each must be a positive integer except `A2A_RELAY_MAX_TIMEOUT_MS`, `AGENT_RELAY_TASK_RETENTION_MS`, `A2A_RELAY_PRESSURE_HOLD_MS` (default 30000; `0` stops on the first critical reading), and `AGENT_RELAY_MAX_DELEGATION_DEPTH`, which accept `0` (no cap; keep until eviction; stop at once; no delegation), and `A2A_RELAY_STATE_DIR`, which is a path, and `AGENT_RELAY_PRESSURE_GUARD`, which is `0` or `1`, and `AGENT_RELAY_TEMP_READER`, which is a command line, and `AGENT_RELAY_TEMP_WARN_C`, which is a finite number of degrees (invalid or non-finite values stop startup, naming the variable), and `AGENT_RELAY_ADMIT_BELOW`, which is `ok`, `warn` or `critical`. A value for `A2A_RELAY_PRESSURE_HOLD_MS` that is not a non-negative integer, or for `AGENT_RELAY_ADMIT_BELOW` (or its `A2A_RELAY_ADMIT_BELOW` alias) that is not `ok`, `warn` or `critical`, stops the relay at startup, naming the variable. Command input defaults to 64 KiB because it is passed as one argument and operating systems cap the combined argument and environment size; a role's instructions count against that same budget, and `AGENT_RELAY_MAX_ROLE_PROMPT_BYTES` (default 32 KiB) bounds the instructions alone. The output limit applies to the combined stdout and stderr captured from a command and to the body read from an HTTP adapter. The listener also honors `A2A_RELAY_PORT` (default `43124`) and `A2A_RELAY_HOST`; the MCP process honors `A2A_RELAY_URL`, `A2A_RELAY_HTTP_TIMEOUT_MS`, and `A2A_RELAY_AUTOSTART`. Every variable also accepts an `AGENT_RELAY_*` spelling (for example `AGENT_RELAY_TIMEOUT_MS`); the `A2A_*` names remain as aliases.

Manual updating with `bash scripts/update.sh` fast-forwards the source checkout at `~/.local/share/agent-relay` to `main` and restarts the service only when code changed, then verifies `/healthz`. Tasks and sessions live in memory, so the first restart is skipped while tasks are in flight; the deferral is recorded and the next run escalates unless tasks are visibly busy. `--force` restarts immediately and `--no-restart` records a deferral without restarting. Every run that reaches the checkout records what it did — the outcome, the commits it moved between, and whether a restart is still pending — in `.git/agent-relay-update-status.json` inside the checkout, renamed into place so a reader never sees a half-written record; `GET /healthz` reports it as `update`, including a `reason` on failed fetches, fast-forwards, or diverged history, and `null` means no attempt is recorded for this checkout (the script has never run here, or its record could not be read), so a deferred restart or a failed pull is visible without a dive into the log.

The native daemon performs its own signed release checks while running. The installer
preserves the existing native check preference; `--no-update-timer` does not disable
those checks. Use `agent-relay release updates-disable` or `updates-enable` to change
that preference. The legacy `update.sh` refuses to pull or restart when a native
service or switch record exists; use the native `agent-relay release` commands.

### Migrate an existing automatic update job to notifications

Run this from a version of Agent Relay that already includes
`src/release_discovery.py`, pointing to the checkout the timer should read:

```bash
AGENT_RELAY_DIR=/absolute/path/to/agent-relay bash scripts/install-service.sh --update-timer-only
```

For a Python service, this replaces only the existing per-user update job with
`release_discovery.py --cache-offer`. For a native default install it retires an
unchanged installer-owned timer after checking the service manager, and refuses
custom or modified definitions for manual review. It saves retired definitions under
`~/.local/state/agent-relay/retired-timers` and prints their location. For a switched installation it
pauses the legacy job and retains its definition and enablement for switch-back.
Neither native path changes the native update-check preference.

The Python migration does not run the old updater, pull or
download code, activate a version, change the command wrapper, or operate on the
Relay and artifact services. The job may run once when scheduled, but it only
checks release metadata and writes a local offer. No Git checkout metadata is
needed merely to install the timer. Re-running uses the same unit names rather
than creating a second timer. The interval is six hours unless you pass
`AGENT_RELAY_UPDATE_INTERVAL_SECS`; re-supply any old custom interval, checkout,
or Python path with the existing environment settings. The installer does not
copy legacy unit settings. On Linux, `systemctl --user daemon-reload` picks up
the update units; it does not restart the existing services. The migration
refuses noncanonical fragments and drop-ins that can change the effective
command or schedule. Review a refused unit with `systemctl --user cat` before
retrying; the installer never removes an override.

If the legacy update job is already in flight, the installer refuses to replace
it. Wait for it to finish and retry. On Linux the timer is stopped first and
stays paused for the current user-manager session when this happens. A failed
migration does not disable the old timer across a later login. On macOS a
visibly active job is left intact. Do not start the old timer while migrating.
On macOS the activity check and detach are separate operations; migrate when
the legacy job is idle. If the service manager fails during replacement, the
timer may be inactive until a successful rerun.

Check the installed command and schedule without running the job:

```bash
# macOS
plutil -p "$HOME/Library/LaunchAgents/com.agent-relay.update.plist"
launchctl print "gui/$(id -u)/com.agent-relay.update"

# Linux
systemctl --user cat agent-relay-update.service agent-relay-update.timer
systemctl --user list-timers agent-relay-update.timer
```

The configured command should end with `src/release_discovery.py --cache-offer`,
not `scripts/update.sh`. The job only caches release metadata: nothing reports it
on its own, and MCP `initialize` never mentions a release. Use `check_updates` or
`python3 src/release_discovery.py` to ask.

A Python compatibility install installs the Relay/artifact services and checker.
Its `--no-update-timer` option removes a timer left by an earlier install.
`--with-update-timer` remains accepted for compatibility. Native installs use
the daemon's check instead of creating another timer. `--uninstall` removes the
services and an installer-owned timer. An older job can still
run the legacy updater until it is replaced or removed; this command does not
migrate other devices.


`GET /healthz` reports the effective limits, and `GET /v1/agents` reports each agent's effective `timeoutMs`. Both also report the deployed `revision`, and so does the MCP `list_agents` result (it returns the `GET /v1/agents` payload):

```json
{"revision": {"commit": "131c0c0a3be70175e4bedaf4ef6074d0527f9cb9", "short": "131c0c0", "date": "2026-10-02T19:10:52Z"}}
```

It names the git commit that the relay process started from and that commit's date (ISO 8601, in the committer's time zone). The relay reads it once at startup, with its trusted git and minimal environment (see "The git the relay runs"), so a pulled update shows only after the restart: a `date` that is weeks old means the running relay is stale. Each field is `"unknown"` when the relay does not run from a git checkout or git cannot answer; that never stops the relay from starting. A relay older than this field omits `revision`.

`GET /healthz` also reports `update`: the last `scripts/update.sh` attempt recorded for this checkout, or `null` when no attempt is recorded here. It carries `at`, `outcome` (`up_to_date`, `updated`, `restarted` or `failed`), `from`, `to` and `pendingRestart`, and it is read on every request, so a restart deferred while tasks were busy shows up while the relay keeps running. For `diverged_history`, the updater prints a recovery command: first preserve or stash all uncommitted and ignored files, then run the command to save the old HEAD on `agent-relay-before-recovery-<old commit>` and move to the fetched main. Inspect the saved branch and restore wanted changes separately. The command marks a restart pending; rerun the updater to complete it. A pre-existing backup branch must be renamed or removed by the owner before retrying. A running MCP server reports the same movement from the other side: when a source file it imported has changed on disk since it started, its `initialize` instructions name the checkout's current commit and the commit it loaded and ask the client to restart that MCP server (a new session or an MCP reconnect), because the server never restarts itself — the client owns that process. `check_updates` reports the same distinction independently: `installedVersion` is read from the checkout now, `runningMcpVersion` is the version the MCP server loaded at startup, and `mcpRestartRequired` says whether the two differ or a loaded source file changed.

Run `python3 -m unittest discover -s test -p 'test_*.py'` to exercise the relay and MCP interface. The tests use fake `command`, `stdio`, and `http` adapters and never call a real agent. The CLI entry points in the registry example (`claude --print`, `codex exec`, `pi --print`, `opencode run`) are starting points, not tested integrations: verify each against your installed version with `bash scripts/smoke.sh <agentId>`.

The native Rust relay supports owner team management and assignment dispatch, including phase and approval gates and idempotent request replay. A team participant defaults to the registry agent whose ID matches the participant ID when `agentId` is omitted. Prototype and implementation dispatch requires a repository root within the agent’s `allowedRoots` or configured `cwd` and a full base commit, unless the assignment revision already has provenance. The relay creates a worktree for the worker; HTTP agents cannot use it for editing dispatch. With the run limit `auto_resume: true`, the native relay attempts to resume interrupted native-owned edits once at startup; permanent refusals receive one `resume_blocked` event, while transient failures can be retried on a later restart. Native team dispatch does not automatically wake work. Attempts persist in SQLite. On restart, the native relay reconciles its own in-flight attempts without replaying tasks; it marks an attempt interrupted if its result cannot be confirmed. Existing Python-owned attempts are untouched. See the [native relay README](rust/relay/README.md) for its scope.

`agent-relay release status-native` reads the local update journal and admission barrier without changing state or contacting the relay. It reports the transaction ID, phase, starting revision and a `next` field containing the command that finishes or cancels it. For a transaction of the Python updater that is a `src/safe_update.py` command, which needs `AGENT_RELAY_TOKEN`. The command is an instruction to run manually; status never executes it. Status refuses malformed, inconsistent or foreign state. A missing barrier on a live transaction can be repaired by the indicated recovery command. The output does not include the device ID or drain capability.
