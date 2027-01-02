# Local agent relay

One agent can submit a task to another agent through a small local HTTP service. The relay owns task IDs, status, cancellation, timeouts, and a registry of adapters. An MCP stdio entry point exposes the same service as tools to orchestrating agents.

## Install on macOS or Linux

One command installs the relay and the artifact service, and updates them later. You need stable Rust (Cargo) and a C compiler. Run it as your regular user, in a checkout without uncommitted changes:

```bash
bash scripts/install-service.sh
~/.local/bin/agent-relay info
```

It builds both programs and runs `agent-relay install` from that build. That command looks at what is there:

- **Nothing.** It creates a private token and an agent registry when they are missing, installs the programs, the `~/.local/bin/agent-relay` command and both services, and proves that the relay answers with its token and runs this commit.
- **An installed relay.** It shows the running commit and the new one, asks for a typed `yes`, waits until no task runs, and replaces the program. Tasks, teams, agents, token and port stay. When the new program does not answer, the earlier one is put back. When nothing would change, it says so.

`agent-relay rollback` goes back to the version before the last install or update. It shows both versions, asks for a typed `yes`, waits until no task runs, and proves that the earlier version answers. When it does not, the version that ran comes back. Relay keeps one other version, and a rollback swaps the two, so a second rollback undoes the first. Tasks and teams stay. An update that changes the shape of the stored data is the exception: the earlier version cannot read that data, so the copy from before the update comes back too, and work recorded since then is lost. The command says so, with the age of the copy, before it asks. The newer data is set aside, and a second rollback brings it back. To install a repaired version and keep that data, run `agent-relay rollback` first and then install. Before `install` removes data that was set aside, it names the time in which that data was recorded. Answer `yes` when you need nothing from that time.

`agent-relay uninstall` removes both services, the command, the programs and the kept version. It keeps the state, token and registry and prints where they are. Data that a rollback set aside stays too. When one of these commands is cut off, run it again. It finishes what was left, or undoes it first.

Without a terminal, or as a worker or team member, nobody can replace or remove a relay. `agent-relay diagnose` shows which version runs and since when, which version a rollback brings back, and where the state and the log are. Configure your coding client to run the absolute path to `~/.local/bin/agent-relay` with the argument `mcp`. `~/.local/bin/agent-relay setup` prints the registration for each client. See the [reference of the program](rust/relay/README.md) for its commands and limits.

### Two ways to start it

Both listen on loopback by default. Check which one started the relay before you send a verification request.

| Start | Default port and override | Default state |
|---|---|---|
| The installed service | `43124`. Set `A2A_RELAY_PORT`, which takes precedence over `AGENT_RELAY_PORT`, for the first install. An update keeps the port. | `~/.local/state/agent-relay`. An installed relay keeps the folder that it has. |
| `agent-relay serve` by hand | `43124`. Set `AGENT_RELAY_PORT`, which takes precedence over `A2A_RELAY_PORT`. | `~/.local/state/agent-relay` |

Earlier versions kept their state in `~/.local/state/agent-relay-native` (started by hand)
or `~/.local/state/agent-relay-native-service` (installed). When one of these has the last
history, `serve` and a new install go on with it. `serve` names its state folder when it
starts. With a service installed, `serve` uses the folder of that service, and a second
relay on the same folder does not start.

For a start by hand, set `AGENT_RELAY_STATE_DIR` to use another state directory.
The alias `A2A_RELAY_STATE_DIR` has lower priority. The installer does not save
a state directory that you set into the service.

### Go back to an earlier version

`agent-relay rollback` goes back one version, and a second one undoes it. For an older
version, check out its commit and run `bash scripts/install-service.sh` again. It shows
both commits and asks for your `yes`. The earlier commit must have
`rust/relay/src/install/mod.rs`, and there is no way back to the Python relay.

### You still run the Python relay

Relay was a Python service until January 2027. Move it once, in your checkout:

```bash
git fetch origin
git checkout 3947264c
scripts/package-native.sh --output-dir /tmp/agent-relay-switch
(cd /tmp/agent-relay-switch && tar -xzf agent-relay-native-*.tar.gz && agent-relay-native-*/install-native-service.sh switch)
git checkout main && git pull
bash scripts/install-service.sh
~/.local/bin/agent-relay setup
```

The switch hands over the tasks, teams, token and settings, and the relay must run and be
idle for it. When it does not run, start it after the second command with
`launchctl kickstart -k gui/$(id -u)/com.agent-relay` on a Mac or
`systemctl --user restart agent-relay` on Linux. The last command prints how to connect
your clients to the new program. Their old registration names a Python file, which only
tells you to do this.

### See which relay answers

Call the health endpoint on the port you intend to verify. This request sends no token:

```bash
curl --noproxy '*' --silent --show-error --fail http://127.0.0.1:43124/healthz
```

`revision.commit` is the commit that the program was built from, or `null` when it was
built from changes that were not committed. Compare it with `git rev-parse HEAD` in the
checkout you are checking. Health responses do not authenticate the responding process.
Set `AGENT_RELAY_URL` to the same endpoint before you run a verification client. The
installed `~/.local/bin/agent-relay` command can set its own relay settings, so use a
program that you built when you check a separate relay.

For longer projects, [agent teams](docs/team-board.md) add a lead-managed roster,
durable assignments and addressed discussions, separate editing worktrees, and a
read-only browser board that `agent-relay open` links to. The user continues talking to the lead in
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
find the right tests. `python3 scripts/verify.py` runs every check.

[Cloud Doorway lab](docs/cloud-doorway.md) covers the opt-in loopback MCP
listener and its local approvals. Relay has no public entrance for cloud
clients yet. [#544](https://github.com/Ami-Khokhar/agent-relay/issues/544) keeps that goal. The offline console below is a design preview.

[Agent Relay system explainer](docs/agent-relay-explainer.html) maps how a task
moves through the local system and separates current behavior from proposals.
Download the HTML file and open it in a browser for the interactive version.

[Console design prototype](docs/prototypes/agent-relay-console/README.md) is a
standalone, offline preview of the Team Board, Conversations, API Keys, and
Cloud Doorway. It is separate from the shipped read-only `/board/`.

## Run

`agent-relay status` shows in one look what needs you, what is stuck, what runs,
what is done and what you decided, under the project it belongs to. `agent-relay status --json`,
`GET /v1/status` and the owner MCP tool `get_relay_status` give the same answer.

- **Needs you**: open questions, recovery offers, policy proposals and unread notices.
- **Stuck**: tasks and workflows that failed, timed out or were interrupted, blockers
  and questions to a lead without an answer, and messages to a worker that Relay cannot wake.
- **Running**: queued and running work.
- **Done**: completed tasks and workflows.
- **Decided**: questions that have an answer, in the exact words. `reported by` names the
  agent when you did not type the answer yourself.

Each group has a complete count and its ten newest items, and Needs you has the ten that
wait longest. A workflow is one item, and a failed team task that waits for your decision
appears only under Needs you. Stuck, done and decided cover the last 72 hours;
`--since 12h` changes that, and `--project NAME` shows one project. The answer repeats what Relay recorded and shows no prompt or output of a task.

`agent-relay open` opens the same answer as a page in your browser. It stays current while you
look at it, shows the choices of each open question as buttons and records your answer as
`agent-relay answer` does. You enter no token: the command gets a code that works once within
one minute, and the page trades it for a session that reads the status and the teams and
answers questions, and does nothing else. The session ends after twelve hours or when Relay
restarts. Then run the command again. When no browser can be opened, the command prints the
address and the code, and the page has a field for the code.

Neither command starts a service. When Relay does not run, they say so and end with
exit code 1. Workers and team participants do not receive this answer.

An agent that needs you to decide something asks with the MCP tool `request_decision`, or with
`agent-relay ask "Question?" -o yes -o no` in a shell, where `--wait` waits for the answer and
prints it. `-r` adds a link, a file or a task ID that shows the background. In a team, each member can do this too, and its lead gets a copy of the answer. You
answer with `agent-relay answer ID "your answer"`, also when the agent, its team or Relay has
stopped in the meantime. The choices are only an offer: your words count, and the first answer
stays. When the agent changes an open question, with `--revises ID`, it gets a new ID. An answer
to the earlier ID is refused and shows the changed question, so your yes never counts for a text
that you did not see. When you answer in a chat instead, the agent there records your exact words with
`settle_decision`, and Relay shows them as reported by that agent. It can add where you said them and
what it takes them to mean, and both stay apart from your words. An agent that you added to
the [project](#add-an-agent-to-a-project) can do this for the questions of its project, with or
without a lead. An agent that Relay started, for a task or in a team, cannot. In
Codex, Relay knows a worker only by the `env_vars` line of the registration below. In a worker,
`agent-relay status` shows the open questions and the 20 newest answers of its project, so the
next worker knows what you decided.

Use the status to orient first, then consult [delegation preferences](docs/delegation-preferences.md)
before multi-step delegation. Use [agent teams](docs/team-board.md) for lead-managed
assignments, discussions, and review outcomes. Publish supporting files through the
[artifact service](docs/artifacts.md) so review evidence stays linked to the work.

To run Relay by hand, without a service manager, build it with `cargo build --locked --manifest-path rust/relay/Cargo.toml`, configure your registry and run `rust/relay/target/debug/agent-relay serve`.

If the service is installed and the installer's bin directory (`~/.local/bin`) is on your `PATH`, `agent-relay info` reports what a person needs to know without touching the source tree: the relay URL, the artifact release page, the token path and the checkout in use.

See [Two ways to start it](#two-ways-to-start-it) for the port and state directory of each service. Every `/v1/` request needs the API token (see [Local security model](#local-security-model)); the relay creates it on first start at `~/.config/agent-relay/token`, and the MCP interface and `scripts/smoke.sh` read it from there. Start the MCP interface in a second process when the orchestrating client supports MCP:

```bash
~/.local/bin/agent-relay mcp
```

Use the `check_updates` tool to check for a newer stable release without downloading or installing it. It reports `installedVersion` (on disk), `runningMcpVersion` (loaded at startup), `mcpRestartRequired` and `updateAvailable` as separate facts. Without an installed service, the MCP server starts the relay on first use when a registry is present. With one, it waits for that service and never starts a second relay. Set `A2A_RELAY_AUTOSTART=0` to disable this behavior.

Register the MCP server once with copy-paste commands (use absolute paths; `agent-relay setup` prints these for your computer):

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
env_vars = ["AGENT_RELAY_URL", "AGENT_RELAY_WORKER_TOKEN", "AGENT_RELAY_PARENT_TASK_ID", "AGENT_RELAY_TEAM_TOKEN", "AGENT_RELAY_PROJECT_TOKEN"]
env = { A2A_RELAY_URL = "http://127.0.0.1:43124" }
```

Codex gives this server no variable of Relay that `env_vars` does not name. Without that line, a worker that Relay starts in Codex gets your tools and can answer your questions. The same happens to an agent of a [project](#add-an-agent-to-a-project) when the line does not name `AGENT_RELAY_PROJECT_TOKEN`. An update does not change `~/.codex/config.toml`, so compare the line of a registration from before with this one: it needs all five names.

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

The [installed services](#install-on-macos-or-linux) start again at login. The relay and the artifact service (API on 43126, artifact content on 43127) write their logs to `relay.log` and `artifacts.log` in the state folder. If `~/.local/bin` is not on your `PATH` (the macOS default), the installer prints the `export PATH="$HOME/.local/bin:$PATH"` line to add. In one call, `agent-relay info` prints the relay URL, the artifact release page and the token path. Register the MCP server separately with the commands above.

### Add an agent to a project

An agent that you start yourself, without your token, can take part in one project. It asks you, records what you answer in its chat, and sees the questions and decisions of this project. The first command shows the IDs of your projects. The second one prints a credential once.

```bash
AUTH="authorization: Bearer $(cat ~/.config/agent-relay/token)"
curl -sS -H "$AUTH" http://127.0.0.1:43124/v1/projects
curl -sS -H "$AUTH" http://127.0.0.1:43124/v1/projects/PROJECT_ID/participants -d '{"participantId":"reviewer"}'
```

Start the agent with this credential in `AGENT_RELAY_PROJECT_TOKEN`, for example `AGENT_RELAY_PROJECT_TOKEN=project_... claude`. Relay then offers it two tools, `request_decision` and `settle_decision`, and your own commands refuse. This takes the credential away again:

```bash
AUTH="authorization: Bearer $(cat ~/.config/agent-relay/token)"
curl -sS -H "$AUTH" -X DELETE http://127.0.0.1:43124/v1/projects/PROJECT_ID/participants/reviewer
```

### Choose delegation preferences

On first setup, `agent-relay preferences configure` opens a short profile choice. Press Enter
for Medium. `setup` and `install` write no preferences. Until you configure them, Relay's own
limits hold: 4 tasks at once, 20 delegated tasks and a depth of 2. `agent-relay preferences show`
prints the limits that hold. Your first `set` also brings in the other values of Medium, and the
command lists each change before it asks for your `yes`.
For example, set preferred workers with
`agent-relay preferences set routing '{"light":"pi","review":"codex"}'`.
Agents can propose changes but cannot apply them. Review pending suggestions with
`agent-relay preferences proposals`, then approve one with
`agent-relay preferences approve ID` from an interactive owner terminal. See
[Delegation preferences](docs/delegation-preferences.md) for profiles, scopes, and limits.

A service does not inherit your login shell `PATH`. The installer writes a `PATH` that includes `~/.local/bin`, `~/bin`, `/opt/homebrew/bin`, and `/usr/local/bin` so agent CLIs resolve. When `claude`, `codex`, `pi` or `opencode` is on your own `PATH` in another folder, it adds that folder. An update keeps the `PATH` of the installed service.

## Check for a release

Run `agent-relay release check` or ask your MCP client to call `check_updates`. Both read public release information over HTTPS, without a GitHub token. A version listed on GitHub may not yet have a trusted package. Checking does not install anything. Add `--include-prereleases` to include prereleases. The command prints a JSON offer or `null`.

This build has no release key yet, so Relay cannot check for signed releases. To update, pull the newest commit and run `bash scripts/install-service.sh` again. In a build with a key, Relay checks for signed releases by itself while it runs, and `agent-relay release updates-disable` and `updates-enable` change that. See [Release updates](docs/release-updates.md) for notices and consent, and the [reference of the program](rust/relay/README.md) for the commands that download, apply and recover a release.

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
| `url` | Endpoint of an `http` adapter, `http://` with a loopback address such as `127.0.0.1`. It receives the full prompt. |
| `delegateTo` | Agent IDs this agent's tasks may delegate to, or `*` for all. Without it they may delegate to nobody. See [Recursive delegation](#recursive-delegation). |
| `options` | Named per-task options, each value mapped to fixed args. `command` and `stdio` agents only. See [Per-task options](#per-task-options). |
| `readOnly` | What a read-only task means for this agent: extra `args` and, on macOS, an optional `sandbox`. `command` and `stdio` agents only. See [Read-only tasks](#read-only-tasks). |
| `sessionResume` | Opt-in native session identification: `{"enabled": true, "canSteer": false}`. Only `stdio` and `http` agents can be probed; a `command` agent stays unsupported even when enabled. `canSteer` requires `enabled: true`. An invalid profile rejects the registry at load. See [Session capability](#session-capability-opt-in). |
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

An HTTP adapter accepts the same request as a `POST` and returns the same result with `content-type: application/json`. Its `url` must be an `http` address on this computer, and `localhost` means `127.0.0.1`. A registry with any other address is refused. It can run on a separate port for each harness. The relay still gives MCP clients one stable HTTP port and handles the common queue and task lifecycle. Separate harness ports are optional and require running those adapter services. For compatibility, an HTTP adapter response without a JSON content type is still treated as a successful raw-text result when its status is 2xx.

The `sessionId` is relay correlation data and does not claim native harness session continuity. This version advertises `nativeSessions: false` and `streaming: false`. Cancelling a spawned (`command` or `stdio`) adapter sends `SIGKILL` to its whole process group at once, so processes the adapter started are stopped too, and none of them gets time to clean up. A descendant that leaves the group (for example with `setsid`) is not tracked and keeps running. Once the adapter exits, the relay waits at most 250 ms for pipes such a process holds, then finishes the task with the output captured so far. Cancelling an HTTP adapter only marks the task `cancelled` and discards the result: the in-flight request is not aborted and the remote service is not told to stop. `/v1/agents` reports these as `process_signal` and `request_only`, and a cancelled running task carries the same value in its `cancellation` field. A cancelled task keeps its active slot until its process exits or its HTTP request returns, so `active` in `/v1/status` counts work that is still running.

### Reload the registry

Edit the registry, then reload without losing in-memory tasks:

```bash
AUTH="authorization: Bearer $(cat ~/.config/agent-relay/token)"
curl -sS -X POST -H "$AUTH" http://127.0.0.1:43124/v1/admin/reload
kill -HUP <relay-pid>
```

The reload endpoint needs the token and is accepted only from loopback. An invalid registry is rejected and the running registry is kept.

### The update drain

`/v1/admin/update/drain` is the shared lock an update holds while it replaces the program: while it is held, the relay refuses every new external admission — task submissions, workflow submissions and resumes — but already accepted work finishes normally: running tasks, queued tasks, and the child tasks of live workflows (whose engine uses an internal admission path no request field can select). It needs the token and is accepted only from loopback.

- `POST` acquires it: body `{"transactionId": "<name>", "revision": "<40-hex commit of this running relay>"}`. It answers `200` with an opaque `capability` (a token only the relay mints), `held: true`, and the counts that are still running; `409 drain_held` when another transaction already holds it, `409 revision_mismatch` when the body does not name this relay's exact commit, `400` for malformed fields. Repeating the request for the transaction that already holds the drain answers `200` with the same hold, marked `reacquired: true` — a fresh acquire answers `false` — and carries the capability the relay already minted (never a second one) only when the repeat presents the creating call's `requestId`, so an acquire whose answer was lost is recovered by repeating it instead of stranding the hold. An acquire call may name itself once in the optional `requestId` and repeat that name on every attempt; the relay keeps it with the hold and adds `recovered: true` when a reissue presents the name of the request that created it, so that call knows the hold is its own. The `requestId` is what the reissue is bound to: a caller that only names the transaction (the holder is public as `heldBy` in `409 drain_held`) is shown the hold but never the capability, so releasing stays the creating call's act — the client acts only on a hold its own acquire call created (`createdHere`), and a replay of another call's hold is reported and left in place. The acquire and the admission gate are decided under the same server lock, so a racing submission either lands fully or refuses with `503 drain_active`; an idempotent replay of a known `requestId` still returns its prior answer.
- `GET` asks the holder's status: query `transactionId`, `revision` and `capability`. Only the relay's own answer says whether the held drain is `quiesced` (`active` adapter slots, including cancelled adapters still running, `queued` accepted tasks, and each nonterminal workflow once — a run in a step gap, a retry delay or awaiting fanout still counts). A wrong or replayed capability answers `403 capability_mismatch`, a wrong transaction or revision `409`, a free drain `409 drain_not_held`, and malformed input `400`; no error ever reads as idle, and a status answer never carries a new token.
- `DELETE` releases it: body `{"transactionId": "...", "revision": "...", "capability": "..."}` with the exact held pair. Admission reopens at once; there is no expiry that reopens it meanwhile, so only its explicit release ends the hold — a lost acquire answer is recovered by repeating the acquire for the same transaction with the same `requestId`, which returns the capability marked `reacquired` and `recovered`, and a caller releases only a hold it created.

`agent-relay install` and `agent-relay release apply-native` hold this drain while they replace the program. While an update is recorded as unfinished, every new admission refuses with `503 update_barrier_active`, also after a restart. `agent-relay release status-native` prints the command that finishes or cancels it.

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
- The task record carries the chosen `options`. They are part of the `requestId` comparison: a retry with different options returns `409 request_id_conflict`, like a different `input`.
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

The server supports owner-authenticated `GET /v1/teams` and `GET /v1/teams/{teamId}` for persisted team snapshots. These reads do not refresh live task state or resolve current registry roles; a missing team database yields an empty list. `POST /v1/teams` with the owner token creates a team. Owner history export, attempt reads, assignments, lifecycle changes, summaries, questions and answers, artifacts, conclusions, team messages, inbox reads, and acknowledgments are also supported. Of these, only a team message can start an idle participant. Owner-minted participant credentials permit reading the participant’s own team snapshot and inbox, posting messages, and acknowledging deliveries. Every other change of a team needs the owner token.

Team messages are read with MCP `get_team_inbox` or `GET /v1/teams/{teamId}/inbox?unreadOnly=true`. Both return immediately and never wait. There is no blocking wait tool: a participant reads at its turn boundaries, and a reply waits for that next turn or for an idle wake. An empty read is not evidence of silence. Delivery is relay-to-participant; acknowledging a message never starts work, and the board shows recorded state without reply or approval controls. See [team-board.md](docs/team-board.md) for the run and board rules.

A team message can open a tracked request with `requestKind` (`question`, `blocker`, `review_request`, or the generic `request`) on `POST /v1/teams/{teamId}/messages` or MCP `post_team_message`. Omitting `requestKind` derives it from `kind` for `question`, `request`, `blocker`, and `review_request` (the last two are new message kinds); other kinds stay untracked. Answering a request sets `replyTo` to the request's event ID and acknowledges the request for the participant it was addressed to. After the time limit of the run, Relay refuses new work and messages, except an answer to a user question and a reply with the owner credential to an open request. Such a late reply may not open a request of its own. The reply must name a request in the same run (`404 reply_not_found` otherwise, including an event ID from another team), be addressed back to the request author (`400 reply_recipient_mismatch`), and come from that request's recipient or the lead (`403 not_reply_recipient`); a supplied `threadId` must equal the request thread (`400 thread_mismatch`), and a request that already has a reply refuses a second one (`409 request_resolved`). Rejections insert nothing. A successful reply keeps the request thread and assignment (when the caller supplies neither) and resolves only that request. `GET /v1/teams/{teamId}/requests` and MCP `get_team_requests` return `{"requests":[...]}` with the still-unresolved request events only: the lead sees every request in the run, a participant sees only requests they sent or were addressed in, and automatic relay turns (for example `attempt` events from actor `relay`) are never requests. Stored events carry `request_kind` and `reply_to`; owner conversation history reports them as `requestKind` and `status` (`pending`/`answered`), with `replyTo` naming the answered request. An existing database gets the two columns the first time the relay opens it for writing, and its participant `question` and `request` rows become requests.

#### Messages from inside a worker

Every spawned team task of a participant that can communicate gets its own credential in its environment, never the owner token: `AGENT_RELAY_URL`, `AGENT_RELAY_TEAM_TOKEN`, `AGENT_RELAY_TEAM_ID` and `AGENT_RELAY_TEAM_PARTICIPANT_ID`. Relay also puts its own `agent-relay` command first on the worker's `PATH`. The worker uses it from a shell:

```bash
agent-relay team status
agent-relay team inbox
agent-relay team reply <request-event-id> "<text>"
agent-relay team send <participant-id> "<text>"
agent-relay team ack <event-id>
```

A harness that already starts `agent-relay mcp` gets the same as MCP tools, because that command reads the same environment and then offers only the tools of a participant. A `communication: none` participant gets no credential, because it may not receive team messages. Supported read-only research or review runs without a relay or MCP channel.

**Trust boundary:** Use only trusted local workers. Another process of the same OS user can read a worker's environment. The read-only sandbox protects repository writes and the owner token file; it does not establish isolation of every participant credential. Do not combine mutually untrusted workers or grant cloud-triggered jobs access to this local team channel until worker isolation is implemented and verified.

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
- The task record carries `"readOnly": true`. It is part of the `requestId` comparison: a retry that changes it returns `409 request_id_conflict`.

#### What the sandbox blocks, and what it does not

The sandboxed agent runs as the relay's OS user, so a write block alone would not be enough: it could read the relay token and ask the relay to run a writable agent in the protected tree, and that write would happen outside the sandbox. The profile therefore blocks these:

- File writes under the task's `cwd` and under the agent's `allowedRoots`, by any tool, `bash` included. A new hard link to a file in those directories is refused too.
- File writes, deletes and renames under the git metadata of the `cwd`. Before the run the relay asks git for the repository around the `cwd` (`git rev-parse --absolute-git-dir` and `--git-common-dir`) and protects both directories. For a plain checkout they sit under the `cwd` already. For a linked worktree they do not: the worktree's index, `HEAD` and reflog live in `<main checkout>/.git/worktrees/<name>`, and the refs, objects and config in `<main checkout>/.git`. Without this block a command such as `git --work-tree=/tmp/x checkout <rev> -- <path>` leaves the files alone and rewrites the real worktree's index, and `git add`, `git commit` or `git branch` change it too. A bare repository counts too: with the `cwd` inside `mirror.git/hooks`, the relay protects `mirror.git` (its `HEAD`, `refs` and `objects`) and the directories above it. Reads stay allowed, so `git log`, `git diff`, `git show` and `git status` still work. The lookup runs outside the sandbox, so it uses a git a task cannot replace and a configuration a task cannot write: see "The git the relay runs" below.
- The git lookup fails closed. The relay first looks for a sign of a repository at or above the real path of the `cwd`: a `.git` file or directory, or a directory that looks like a git directory the way git checks it, with a `HEAD` file and `objects` and `refs` directories (a bare repository has no `.git`). If there is none, the `cwd` is outside any repository: git is not run, and the task runs with the `cwd` protected. If there is one, git must answer. When git is missing or cannot start, takes longer than five seconds or the time the task has left, exits non-zero (for example because it does not trust the repository's owner), or prints something that is not a directory, the task does not run with less protection. A directory that only looks like a git directory, and that git does not accept, is refused the same way. The task ends `failed` at dispatch with an error that starts `read_only_git_unknown:` and names the place where git metadata was expected and git's message. It is a failed task and not a `400`, because the lookup runs when the sandbox is built, after the task was accepted, so it describes the repository at the moment the agent would start. Fix git for that directory, or submit without `readOnly`.
- Renaming or deleting any directory above a protected tree, the `cwd`, each of the `allowedRoots` and each git directory. Without this rule an agent with the `cwd` `/tmp/review/tree` could rename `/tmp/review` and write through the new path, which no rule on `/tmp/review/tree` matches. Writes beside a protected tree, inside such a directory, stay allowed.
- Reading, changing or deleting the relay's token file (the `AGENT_RELAY_TOKEN_FILE` path, default `~/.config/agent-relay/token`), and renaming it or any directory above it, so the file cannot be moved to a name the read block does not cover. The token's ancestors follow the same rule as the protected trees above.
- Connecting to the relay's own TCP port, on `127.0.0.1`, `::1` or any other address, so an ordinary read-only task cannot call the relay API. A team task carrying a communicable participant capability is the one exception: it may reach the port to read its own filtered team view, use team messages, read its inbox, acknowledge, ask the owner, and read the questions of its team and project, while the token scope keeps assignments, phase, dispatch, close/reopen, summary, artifacts, history, other participants' records, and the legacy task and workflow APIs out of reach. All file and git write denials stay in force, including for that team task.
- The environment variables `AGENT_RELAY_TOKEN` and `A2A_RELAY_TOKEN`: a sandboxed task never receives them, even when `inheritEnv` or `env` lists them for the agent's ordinary runs.

It does not block these:

- A hard link that already exists outside the protected directories and points to a file inside them. The sandbox matches paths, not files, so a write through that other name changes the protected file.
- Writes made for the agent by another local service it can reach, for example the Docker socket (`docker run -v` of the protected tree), a local daemon on a Unix socket or another TCP port, or a proxy in front of the relay on a different port. A network block on one port does not stop these.
- Reads. The agent can read any file its user can read, except the relay token file.
- Other network access. The agent can reach its model API, the internet and other ports on localhost.
- Writes anywhere outside the protected directories, including through a symlink in the `cwd` that points outside. That includes planting a file that another program trusts later: an executable in a directory on your `PATH`, `~/.gitconfig`, a shell start-up file. The relay's own git lookup ignores all of these (see below), but your shell, your editor and other agents do not.
- Reading the relay's environment. If the relay got its token from `AGENT_RELAY_TOKEN` instead of the token file, a sandboxed agent can still read that process's environment with a `sysctl` call (`kern.procargs2`). An ordinary sandboxed task cannot use the token because the relay port is blocked. A read-only team task would have the port open, so the relay refuses to dispatch one with `409 team_owner_token_exposed` while its own environment carries the owner token; start the relay with the variable unset and the token file instead.
- The git metadata of any repository other than the one around the `cwd`, for example a superproject above a submodule, or a repository the agent reaches with `git -C` or `--git-dir`. List its directory in `allowedRoots` to protect it.

The sandbox is therefore not general confinement. The git metadata of the `cwd` is protected without any setting, a worktree's included, so a read-only review in a worktree cannot change its index, refs or objects, and the directories above every protected tree cannot be moved aside. `sandbox-exec` is deprecated by Apple but ships with macOS, and macOS does not nest sandboxes: an agent that applies its own sandbox (Codex does) fails under `"sandbox": true`, so give such an agent `args` that select its own read-only mode instead. If the relay itself runs inside a sandbox, sandboxed tasks fail the same way.

#### The git the relay runs

The git lookup above runs outside the sandbox as the relay's user, which is also the user a read-only task runs as. A task may write anywhere outside the protected directories, so it could plant an executable named `git` in a writable directory on the relay's `PATH`, or a `~/.gitconfig`, and the next read-only task's lookup would run or obey it with no sandbox. The relay closes that route:

- **A trusted git, by absolute path.** The relay never searches `PATH` for git. On macOS and Linux it runs `/usr/bin/git` (on macOS a SIP-protected shim) or, where that is missing, `/bin/git`. Those are the only paths it will run. To use another git, set `AGENT_RELAY_GIT` in the relay's own environment (for example in the service definition): the value must be an absolute path to an existing executable file, or the lookup fails closed. A task cannot change the environment of the running relay. Name a file that agents cannot write: a git under your home directory, or in a Homebrew prefix that your user owns, can be replaced by a task. On macOS the `/usr/bin/git` shim finds the real git through `xcrun`, which keeps a lookup cache (`xcrun_db`) in your user's temporary directory, and a task can write there. Whether `xcrun` would follow a changed cache is not tested here. To skip the shim, set `AGENT_RELAY_GIT` to the real binary that `xcrun --find git` prints, which is root-owned in a standard Xcode or Command Line Tools install. When the relay has no usable git, a read-only task in a repository is refused (`read_only_git_unknown`, naming `AGENT_RELAY_GIT`), and a read-only task outside any repository still runs.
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

`agent-relay diagnose` separates the three layers that are usually confused: whether this caller can authenticate to the relay, whether the daemon itself is healthy, and whether one worker is ready. It starts with the version that runs, the version that a rollback brings back, the state folder and the log. The same report is available from MCP `get_relay_status` with any of `agentId`, `require`, or `check`; without them that tool returns the status described under [Run](#run).

```bash
agent-relay diagnose --json
agent-relay diagnose --agent pi-coder --require resume --json
agent-relay diagnose --agent pi-coder --check   # explicit, non-inference Pi auth check
```

The report carries a stable `diagnosis.reason`, a short safe `nextAction`, `ownerInputRequired` (only the device owner can fix it) and `retrySafe` (safe to retry once the stated fix is done). Caller problems (`caller_cannot_reach_relay`, `caller_auth_invalid`, `caller_token_unavailable`, `caller_invalid_url`) come first, and only a relay that answered is called healthy; worker problems (`worker_missing_executable`, `worker_invalid_cwd`, `worker_sign_in_required`, `worker_capability_unsupported`, `worker_busy`, `worker_auth_unknown`, `worker_unknown`, `worker_unavailable`, `worker_unknown_agent`) override a stale-MCP note. `mcp_stale` means reconnect the MCP server or start a new session; nothing restarts automatically. Sign-in happens inside the harness (for example `pi auth login <provider>`); Relay never stores provider credentials, and executable presence never proves sign-in. Diagnostics never starts a relay, creates a task, or retries a submission, and it never prints a token, command, args, env, or URL. For an ambiguous submission, do not retry blindly: reuse the original `requestId` or read the task back with `get_task`.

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

Every `/v1/` route — listing agents, submitting, reading and cancelling tasks, reloading the registry — requires `Authorization: Bearer <token>`; `/healthz` needs none, and `POST /v1/page/sessions` takes a code instead. The relay takes the token from `AGENT_RELAY_TOKEN`, else from the file named by `AGENT_RELAY_TOKEN_FILE` (default `~/.config/agent-relay/token`), which it creates with mode `0600` on first start. The MCP interface and `scripts/smoke.sh` read that same file or variable, so a client that starts through MCP needs no separate setup.

```bash
AUTH="authorization: Bearer $(cat ~/.config/agent-relay/token)"
curl -sS -H "$AUTH" http://127.0.0.1:43124/v1/agents
```

A request without the token is refused with `401 unauthorized`. The relay reads the token once at startup, so restart it after rotating. Who may hold the token and what holding it grants is in [Local security model](#local-security-model).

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
check, including for queued work. A start that fails then ends the task as
`failed` with `Could not start adapter:` and the reason, so workflows keep their
configured retries.

Add `"options": {"<name>": "<value>"}` to choose among the options the agent declares (see [Per-task options](#per-task-options)), and `"readOnly": true` to require a run that cannot change files (see [Read-only tasks](#read-only-tasks)). Submission returns `202` with a task ID and session ID. Poll the task URL for `queued`, `running`, `completed`, `failed`, `timed_out`, or `cancelled`. `GET /v1/tasks/TASK_ID?waitMs=<ms>` long-polls until the task is terminal or the wait elapses. A `waitMs` that is not an integer from 1 to `A2A_RELAY_MAX_WAIT_MS` (default 600000) returns `400 invalid_wait`, and its message names that range. If the wait elapses while the task is still `queued` or `running`, the `200` response carries `waitExpired: true`, `waitedMs` (the wait that elapsed), and a `hint` to wait again; a terminal task carries none of these. `POST /v1/tasks` also accepts `waitMs` and checks it the same way before it creates the task, so a refused wait on a new submission leaves no task behind. A valid `waitMs` then long-polls the submission itself, the way the GET does: the call returns `200` with the task once it is terminal, or the current task with `waitExpired: true`, `waitedMs` and the same `hint` when the wait elapses first (a submission without `waitMs` still answers `202` at once). The check sits after the idempotent-replay decision: a `requestId` that matches a stored task with identical fields replays it (and never duplicates the work), so the replay ignores an invalid `waitMs` — the wait is advisory and never stored — while a replay with changed fields still returns `409`. The MCP `wait_task` tool clamps a `maxWaitMs` above the relay's limit to that limit (read from `/healthz` `limits.maxWaitMs`) and adds `waitMs` and `waitClamped: true` to the result; the MCP `delegate` tool does the same for `waitMs`, retrying once with the limit, and clamps the follow-up long poll the same way when that poll's wait is refused and `/healthz` reports a usable limit — including after a `requestId` replay returns `200` without re-checking the wait. If the submission created the task but `delegate`'s follow-up long poll then fails with no clamp available — a relay that refuses that wait while its `/healthz` reports no usable limit, an unreachable `/healthz`, or a transport error — `delegate` returns the created task with `waitFailed: true` and a `waitError` naming the failure and pointing at `wait_task` with the same `taskId`; it never resubmits after a successful submission. Claude Code moves an MCP call that runs longer than 120 s to the background, so with it use a `maxWaitMs` of about 110000 or less and call `wait_task` again while `waitExpired` is true. `GET /v1/tasks?sessionId=...&status=...&limit=...` lists stored tasks (most recent first). Supply a unique `requestId` and reuse it when retrying a submission; the relay returns the original task instead of starting duplicate work. Reusing it with different task fields returns `409`. Without a request ID, callers must not automatically retry a submission whose response was lost. The session ID currently groups work for the caller; generic command adapters do not continue native agent conversations.

Task objects (the submit, get, wait, list and cancel responses, and the MCP tools behind them) leave out `input` and carry `inputChars`, its length in characters, so a poll does not echo the prompt the caller already holds. `GET /v1/tasks/TASK_ID?includeInput=true` (MCP `get_task` with `includeInput: true`) returns it. This keeps replies small and is not access control: any token holder can still read every stored input. The request a `stdio` or `http` adapter receives still carries `input`, with the role's instructions already composed into it unless the role asked for `adapter` delivery. A task on a worker that carries a role also carries `role` and `rolePromptSha256` (12 hex characters of the instructions in force), so a caller can tell two runs of the same model apart without the prompt being echoed.

Named sessions give a reusable label to a generated session ID for grouping tasks and workflows. Create, list, or rename them with `agent-relay sessions create NAME`, `agent-relay sessions list [NAME]`, and `agent-relay sessions rename ID NAME`. The MCP tools are `create_session`, `list_sessions`, and `rename_session`. Pass the returned session ID in later submissions to group work. Names persist locally in `named-sessions.json` under the relay's state directory. Activity reflects create/rename times and retained task records. Workers still start fresh and do not resume a native conversation.

### Session capability (opt-in)

The relay can identify a harness session that may safely resume. Identifying it never starts a turn; the opt-in resume-once and steering routes below are the only routes that may start or steer one.

Opt an agent in with `"sessionResume": {"enabled": true, "canSteer": false}` (`stdio`/`http` only; `command` agents stay unsupported, `canSteer: true` requires `enabled: true`, and an invalid profile rejects the registry at load). Then bind a harness reference to a named session, owner-only: `POST /v1/sessions/{id}/harness-bindings` with `{"agentId": "...", "harnessRef": "...", "workspace": "/absolute/dir"}`. The workspace must be an existing directory and is stored canonicalized. Read it with `GET /v1/sessions/{id}/capability?agentId=...`, and revoke with `POST /v1/sessions/{id}/harness-bindings/{agentId}/revoke` (idempotent; frees the reference). Bindings persist in `harness_sessions.json` in the state directory, keyed by session and agent, with one active reference, the auth-derived owner, and a revision. Rebinding a pair differently, or reusing an active reference elsewhere, is `409 harness_session_conflict`. Only a missing `harness_sessions.json` is an empty store: an unreadable or invalid one returns `500` on every binding, capability, consent, resume and steer call and is left untouched.

The capability response carries `sessionId`, `agentId`, `bound`, `revoked`, `supported`, `canResume`, `canSteer`, `state`, `reason`, `harnessRef`, `workspace`, `revision`, `relayActiveTasks`, `checkedAt`, and `probeTimeoutMs` (2000). States: `unbound`, `revoked`, `unsupported`, `busy`, `idle`, `unknown`. `canResume` is true only for `idle`/`ok`: an active owner binding, a supported agent, no queued or running relay task on the session (which vetoes resume as `busy`/`relay_busy`), and a live probe confirming the exact bound reference and workspace are idle. `canSteer` is true only for an active, non-revoked binding to a `stdio` agent whose registry profile is `sessionResume.enabled` with `canSteer`, when a live probe matching the bound reference and workspace reports `busy` with `canSteer: true`; an idle matching probe reports `canSteer: false` with `canResume: true`, and unsupported, `http`/`command`, mismatched, unknown or revoked cases report `canSteer: false`. When relay tasks on the session veto resume as `busy`/`relay_busy`, `canSteer` is still computed from that matching live busy probe for a steer-supported agent. Steering additionally requires the separate steering opt-in below, which this read does not grant.

The probe is a distinct `probeSession` adapter operation, never a task document, so it cannot start a turn: `{"protocolVersion": "relay.adapter/v1", "operation": "probeSession", "sessionId": ..., "harnessRef": ..., "workspace": ..., "timeoutMs": 2000}`. The adapter replies with `status` `idle` or `busy` plus the same `harnessRef` and `workspace`. Any other status, a missing or mismatched identity, garbage or oversized output, a timeout, or a transport error fails closed as `unknown` (`probe_unknown`, or `probe_mismatch` when the reply names a different reference or workspace). Every read probes live, with no cached verdict; `checkedAt` is set only when a probe ran. Bindings survive a restart; answers do not.

Fallback is always a fresh task. Task history, Git checkpoints, and worktree provenance never create a binding and never qualify a session, so an unbound session reads `unbound` however much history it has. Only the owner sees a harness reference: no token is `401`, and any other token is a generic `403` carrying no reference. An unknown named session is `404 unknown_session`, and a missing or extra capability query parameter is `400`.

### Resume once when work finishes (opt-in)

After binding, the owner may consent to resume that harness session once per finished delegated task: `POST /v1/sessions/{id}/resume-consent` with `{"agentId": "...", "enabled": true|false}` (owner-only; enabling requires an active binding and a supported `stdio` agent, otherwise `409 unsupported_agent`, `unbound_binding` or `binding_revoked`; consent snapshots the binding revision, reference and workspace, so a rebind needs fresh consent). Only the `stdio` adapter path supports resume: there is one bounded `resumeSession` operation, `{"protocolVersion": "relay.adapter/v1", "operation": "resumeSession", "sessionId": ..., "agentId": ..., "harnessRef": ..., "workspace": ..., "triggerId": "task-outcome:<taskId>", "taskId": ..., "message": ..., "timeoutMs": 2000}`, and only an `accepted` reply naming the exact bound reference and workspace counts. `http` and `command` agents stay unsupported and keep the pending-outcome fallback.

The trigger is a terminal outcome (`completed`, `failed`, `timed_out`, `interrupted`) recorded for a task in the consented session, attempted automatically by the live engine and also explicitly with `POST /v1/sessions/{id}/resume-once` `{"agentId": "...", "taskId": "..."}` (owner-only; the explicit call is also the retry for outcomes a restart interrupted, which get no automatic attempt). Both paths recheck the binding, consent snapshot, journal cancelled/stale state (including a cancelled ancestor), the effective `notify` mode (a filtered-out outcome never wakes the session), relay tasks on the session, and a live idle probe, once before claiming and again after the probe before dispatch. Resume is also bound to the authenticated delegator: an owner-delegated outcome is trusted, and a worker-delegated child is trusted only when its parent task is the delegator and every ancestor up to the root task is in this session — a worker-supplied session ID naming another consented session makes no adapter call and no acknowledgement, and a manual `resume-once` for it returns `403 untrusted_session`. The final rechecks and the adapter launch run under one dispatch gate shared with consent changes, binding bind/revoke and task cancellation, so a revocation, opt-out or parent cancellation that completes after the probe but before launch prevents the launch (the attempt stays retryable `pending`, or `suppressed` for a cancelled/stale outcome) and acknowledges nothing. While the resume is being dispatched, a new task in that session is accepted but stays `queued` until the adapter has answered. Attempts persist in `session_resume.json` keyed by `task-outcome:<taskId>`: a `claimed` or `dispatching` row holds the lease for its session and agent, so racing deliveries collapse onto one row and a second trigger waits as `pending`/`session_lease_held`; `dispatching` is written before the operation is sent, and a restart rewrites in-flight `claimed`/`dispatching` rows to `unknown` (`restart_unknown`), which is never replayed. The ledger fails closed: only a missing `session_resume.json` loads as empty, while a malformed or unreadable ledger returns `500 session_ledger_unavailable` from `resume-consent`, `steering-opt-in`, `resume-once` and `steer` without overwriting the prior file bytes or dispatching anything, and startup refuses to serve on a malformed ledger. Restoring the valid ledger and retrying returns the stored row for an accepted or unknown trigger, which is never launched again. Pre-dispatch refusals persist as retryable `pending` (`relay_busy`, `probe_busy`, `probe_unknown`, `probe_mismatch`, `revoked`, `unbound`, `consent_stale`, `unsupported`); cancelled, stale, cancelled-lineage and notify-filtered triggers persist as `suppressed`. Racing deliveries of one trigger, and any later call for a claimed, dispatching, accepted, unknown or suppressed trigger, return the stored row without dispatching again, so at most one turn starts. The outcome is acknowledged only when the adapter accepts, which removes it from `GET /v1/outcomes/pending`; every other state leaves it unacknowledged for a manual ack or a fresh task (pending/SSE replay omit it entirely when it is stale), and no state here steers a busy session.

### Steering an active session (opt-in)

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
| `needsPolicy` | `"all"` (default) or `"any"`; `any` requires at least one `needs` entry, otherwise `400 invalid_request`. See fan-in behavior below. |
| `foreach` | Fans the step out over an array of strings. The step completes when every item does, and `{{stepId.output}}` then reads as a JSON array of the item outputs. |
| `retries` | Extra attempts after the task fails or times out, `0` to `5`. |
| `repeat` | `{"max": 1..10, "untilOutputMatches": "regex"}` re-runs the step until its output matches. Spending `max` without matching fails the step with `repeat_limit_reached`. |
| `failIfOutputMatches` | A regular expression in the [syntax of Rust](https://docs.rs/regex/latest/regex/#syntax), without lookaround and backreferences. When a completed task's output matches it, the step fails with `output_matched_fail_pattern` and its dependents are skipped — an agent that reports `BLOCKED: ...` while exiting 0 cannot feed a later step. Each task's own output is tested: on a `foreach` step every item is matched separately, never the JSON array the step aggregates, so `^BLOCKED` fails the step for one blocked item and `^\[` cannot fail a fan-out on the serialization alone. A malformed pattern is refused at submit time. |
| `timeoutMs` / `cwd` | Per step, checked exactly like a task submission, including `allowedRoots`. |
| `options` | `{"<name>": "<value>"}` for that agent, exactly as for a task submission. An option the agent does not declare fails the step with `unknown_option` or `invalid_option_value`. |
| `readOnly` | `true` runs that step read-only, exactly as for a task submission. An agent with no read-only profile fails the step with `read_only_unsupported`. |

Submission returns `202` with a run ID and a step list; `GET /v1/workflows/:id?waitMs=<ms>` long-polls until the run is terminal or the wait elapses, and a wait that expires reports `waitExpired: true` exactly as a task wait does. `GET /v1/workflows` lists runs. Every step carries `needsPolicy` (`"any"` or `"all"` as submitted, or `null` when omitted), plus `startedAt` and `finishedAt`: `startedAt` is stamped when the relay begins the step's attempt (rendering and submitting its tasks) and `finishedAt` when the step becomes terminal. A step that never started — `pending`, `skipped` with `dependency_not_completed`, or `cancelled` with the run before its attempt began — keeps both `null`; a step whose attempt failed before submitting every task (an unresolved template reference, or a submission the relay refuses, such as `read_only_unsupported: ...`, including a `foreach` item refused after earlier items were submitted) is `failed` with both stamped and `attempts` `0`. A full run view also carries `attemptTimes`, one `{startedAt, finishedAt}` window per attempt whose every task was submitted (none when no attempt got that far), so a `retries` or `repeat` step reports each try separately instead of only the run's own window. A step whose dependency did not succeed is `skipped`, and the run finishes as `failed` with `error` naming the first failed step in document order (falling back to the first skipped step when none failed) and its short cause: the last non-empty lines of its error text and output. `agent_quota: ` marks diagnostic usage/rate-limit reports, quota exceeded/reached, "too many requests" or HTTP 429; classification uses only the task error, with HTTP, status, error or code context required for 429. Stdout-only limit text is retained in the displayed cause but does not set the quota label — except on a timed-out task, whose error carries the bounded tail of both captured streams, so a `429 too many requests` printed on stdout does set `agent_quota: ` there. Classification reads the diagnostic before tail truncation, so a following traceback does not hide a limit report. A single-run view also carries `errorDetail` on a failed step: the failing child task's own `error` — its stderr when it printed some, otherwise the relay's or adapter's message for that failure (for example `Agent exited with N` or `Adapter exited with N`); for a timed-out task, `Agent exceeded <n> ms` followed by the bounded tail of both the captured stdout and stderr. It is absent when no child task failed — a step that failed before starting one, or that detected the failure itself (`output_matched_fail_pattern`) — and on a `foreach` step it holds only the first failing item's error; `taskIds` lists every child and `GET /v1/tasks/:id` returns each one's full error. A step may set `needsPolicy: "any"` instead of the default `"all"`: it requires at least one `needs` entry (otherwise `400 invalid_request`) and starts once every need is terminal and at least one completed — the common case for a review that should survive one timed-out branch of a parallel fan-out. In an `any` step's rendered input, failed (including timed-out), skipped or cancelled ancestors produce status/error markers; unfinished ancestor outputs remain empty under either policy, and `all` also keeps non-completed terminal ancestors empty. With no completed need, the `any` step is skipped with `dependency_not_completed`. This policy changes step admission, not the run outcome: a failed or skipped branch still makes the run `failed`, and cancelling the run still ends it as `cancelled`. When an orchestrator only needs to know which step finished, `?view=summary` leaves out the `spec` and every full output: each step then carries `outputChars` and `firstLine` (at most 200 characters, including a trailing `…` when truncated) alongside its identity, status, attempts and time windows instead, so a long-poll that ends does not re-deliver every transcript. `?step=<stepId>` fetches that one step alone with its full output and `errorDetail`, and no `spec`; both selectors combine with `?waitMs=`. With both selectors, `view=summary` determines the selected step's shape, replacing full output and task IDs with `outputChars` and bounded `firstLine`. A step the run does not have is `404 not_found`. `DELETE` cancels the run and every task it has started. `requestId` gives a submission the same idempotency it has for tasks. Every child task shares the run's `sessionId` unless the document sets one.

To react to whichever run in a session finishes first, without polling each run, read the session's change feed: `GET /v1/workflows/events?sessionId=<id>&after=<seq>&waitMs=<ms>` long-polls for the next step or run status change and returns `{"events": [...]}`, oldest first. Each event carries `workflowId`, `stepId` (`null` for a run-level change), `oldStatus`, `newStatus`, and a `seq` that rises across the relay; pass the last `seq` you saw as `after` to continue the feed, and a wait that ends with no change returns an empty list. A `waitMs` outside `1..A2A_RELAY_MAX_WAIT_MS` is refused exactly as on `GET /v1/workflows/:id`, and the MCP `wait_workflow_events` tool clamps an overlong `maxWaitMs` as the other wait tools do. The feed lives in relay memory and keeps at most 4096 events in total, so the oldest events fall off; an `after` older than that still works and simply skips what is gone.

Every run is kept in a file under `<state dir>/workflows-native`, so `GET /v1/workflows/:id` still answers after a restart, and a step that completed keeps its output and its time window. A run that was not finished when the relay stopped reads `failed` with `relay_restarted`. `POST /v1/workflows/:id/resume` continues it and runs only the steps that did not complete. It is refused with `409 workflow_active` while the run is still going, and with `503 workflow_capacity_reached` while 100 runs are unfinished. A resume continues the session's change feed instead of replaying it: a step that had completed publishes no event, so an `after` cursor taken before the resume never reports it twice. Replaying the `requestId` of a run answers that run, also after a restart, and never repeats its work; a different document for the same id is `409 request_id_conflict`. A step whose child task was evicted before the run could read it fails with `task_evicted_from_the_relay_store`. A run that the earlier Python service recorded can be read, but not resumed.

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

- **What is stored.** Each task keeps its full `input` (the prompt), `output`, `error`, `cwd`, `sessionId`, and `requestId` in the relay's memory. Task content is not written to disk and the relay does not log it, except that it keeps the prompt of a task queued during an update until that task is dispatched, failed or cancelled (see [the intake queue](docs/intake-queue.md#prompts-on-disk)). The operational log, `relay.log` in the state folder, holds one line per event: each line starts with a UTC ISO 8601 timestamp (`2026-10-26T16:33:00+00:00`) and lines about work name the ids they concern — the shutdown line lists the tasks that it ended, the device-pressure stop lists the workflow runs that it stopped — so a restart or a forced stop can be read back from the log alone. After a crash or a `SIGKILL` there is only the line of the next start. The one exception is a workflow run: it keeps the submitted document and every completed step's output and time window under `<state dir>/workflows-native` (`AGENT_RELAY_STATE_DIR`), so a resumed run can skip the steps that finished and still report when they ran. That file holds prompts and results, so treat it as task content and remove it when you no longer need the run. The relay keeps the folder of each project, which is usually the repository its tasks run in, in `<state dir>/teams.sqlite3`; the task history holds only the project ID.
- **Who can read it.** Anyone holding the API token, through `GET /v1/tasks` and `GET /v1/tasks/:id`, which returns the `input` only with `?includeInput=true` (see [Local security model](#local-security-model)); a `sessionId` is a filter, not access control. The adapter request carries only its own task, but an agent the relay started runs as your OS user, can read the token file, and so can read every stored task.
- **When it is removed.** On relay restart, or when the store reaches `A2A_RELAY_MAX_TASKS`: the finished work that ended longest ago makes room for a new submission. Its `requestId` stays taken for seven days, also after a restart: the same request again returns the earlier task without its output, and starts nothing. New work needs a new `requestId`. The defaults (1000 tasks, 1 MiB bodies, 1 MiB output) can hold a lot of sensitive text.
- **Environment filtering is not a sandbox.** `command` and `stdio` adapters receive only basic environment variables plus `inheritEnv`/`env`, but they run as the relay's OS user, with its permissions. An agent can read any file that user can (home directory, SSH keys, other projects). `cwd` and `allowedRoots` choose where an agent starts; they do not confine it. For isolation, use the agent's own sandbox (for example `codex -s workspace-write`), a separate OS user, or a container. A `readOnly` profile with `"sandbox": true` (macOS) blocks writes under the task's `cwd`, the agent's `allowedRoots` and the git metadata of the `cwd` (a worktree's too), reading the relay token and, for an ordinary task, connecting to the relay port; a team task with a communicable participant capability may reach only the team-message surface on that port. It does not block reads, other network access, a hard link that already exists outside the tree, or writes made for the agent by other local services such as a Docker socket (see [What the sandbox blocks, and what it does not](#what-the-sandbox-blocks-and-what-it-does-not)).

## Local security model

The relay is a **single-user local service**. Its trust boundary is one bearer token:

- Every `/v1/` route (agents, task submission, reads, listing, cancellation, reload) requires `Authorization: Bearer <token>`; otherwise it returns `401`. `POST /v1/page/sessions` takes the code of `agent-relay open` instead, and the page session that it returns is a second, narrower credential ([D160](docs/decisions/a-page-session-reads-the-status-and-the-teams-answers-questions-and-does-nothing.md)). `/healthz` stays open and returns no task data. The token comes from `AGENT_RELAY_TOKEN`, else the file at `AGENT_RELAY_TOKEN_FILE` (default `~/.config/agent-relay/token`). If you set `AGENT_RELAY_TOKEN`, the relay writes no token file, so give every client the same value: the MCP server's environment and, for agents that delegate, `"inheritEnv": ["AGENT_RELAY_TOKEN"]`. The relay creates the file with mode `0600` on first start and refuses a symlinked file or, on POSIX, one other users can read. The token is read once at startup: after rotating it, restart the relay. `scripts/smoke.sh` accepts only the letters, digits, `-` and `_` the relay generates. The MCP client sends the token only to a relay on this computer. The token is never returned by the API or logged. `curl -H` puts it in the process list, so on a shared machine pass it with `curl -K` instead (as `scripts/smoke.sh` does).
- Anyone holding the token is the owner: they can run every registered agent and read every stored task's `input`, `output`, `error`, and `cwd`. A `sessionId` is a filter, not an access-control boundary. There is no per-client task ownership; do not share the token with clients that must not see each other's prompts and results.
- Requests from other sites are refused. The only browser origin that Relay accepts without a setting is its own address, where only the built-in pages run. Any other `Origin` header gets `403 forbidden` unless that origin is listed in `AGENT_RELAY_ALLOWED_ORIGINS` (comma-separated). The list is for non-browser clients that happen to send `Origin`: the relay sends no CORS headers and does not answer preflight `OPTIONS`, so the page of another site cannot use the API even when its origin is listed.
- The listener binds to loopback (`A2A_RELAY_HOST`, default `127.0.0.1`), which still lets other local processes connect, so they need the token too. The relay has no TLS and refuses to start on any other address.
- An `http` adapter receives the complete task prompt. It must listen on this computer, and register only endpoints you trust. The relay never follows adapter redirects: a `3xx` response fails the task, so the prompt only reaches the configured URL.

## Recursive delegation

An agent the relay started can delegate further. For local `command` and `stdio` workers, Relay injects a short lived `AGENT_RELAY_WORKER_TOKEN` and `AGENT_RELAY_URL`. The credential binds API access to the live parent task. The [API reference](skills/agent-relay/references/api.md#worker-credentials-and-child-task-apis) lists the worker MCP tools. Task reads and cancellation are limited to direct children, and submissions are attached to the parent automatically. Supplying another `parentTaskId` is refused. Finished or cancelled parents lose authority. Delegated tasks report `parentTaskId` and `depth`.
- `delegateTo` on an agent lists the agent IDs its tasks may delegate to and `*` allows all. Otherwise, and without `delegateTo`, the relay answers `403 delegation_not_allowed`.
- A target already in the chain (`a > b > a`, or `a > a`) is refused with `409 delegation_cycle`.
- `AGENT_RELAY_MAX_DELEGATION_DEPTH` (default `2`; `0` forbids delegation) caps levels below the root task (`409 delegation_depth_exceeded`), and `AGENT_RELAY_MAX_DELEGATED_TASKS` (default `20`) caps the tasks one root's tree can create (`429 delegation_budget_exhausted`).

The worker credential makes these API restrictions relay-enforced, but it is not an OS isolation boundary. Workers run as the relay owner's OS user and may access files and credentials available to that user, including the owner token file when permissions allow. A same-user worker could use the owner token directly. Use trusted workers, a separate OS account, or a container for isolation. HTTP adapters receive no worker credential or local MCP channel. The configured delegation policy, cycle, depth, concurrency, and descendant-task budgets continue to apply to worker submissions.

Delegation preferences help an orchestrator judge when and how much to delegate. Small, clear tasks are usually best handled directly. Delegate when requested or when parallel work, specialist knowledge, or independent review is likely to improve the result. Read `get_delegation_policy` and `get_usage` before planning multi-step delegation. Agents can propose preference changes for owner review, but cannot approve them. The owner manages preferences with `agent-relay preferences`. See [Delegation preferences](docs/delegation-preferences.md) for profiles, scopes, tools, and API routes. These preferences have no dollar or spend limits. Worker MCP submissions are bound to a live parent credential, although the shared OS user remains outside that API boundary.

## Scope and operation

HTTP is the core transport because callers do not need to share a runtime. MCP stdio is a client interface for agents that discover tools. A2A can be added as a protocol adapter if an A2A client is required. The former A2A shaped endpoint is not part of this HTTP task API.

The prompt and the result of a task are held in memory and are gone after a restart. Its record stays in the history, teams keep their messages, and a workflow run keeps its own file so that it can be resumed. At most four tasks run at once by default (`A2A_RELAY_MAX_ACTIVE`); the rest queue. Results are bounded, and completed tasks may be evicted when the task store fills. Command adapters inherit only basic process variables by default. If an adapter needs a credential already in the relay's environment, list its name in that agent's `inheritEnv` array rather than putting the secret value in the registry file. A task's timeout is one deadline that covers process startup, writing the request to a stdio adapter, execution, and reading an HTTP adapter's response. Collecting a spawned adapter's output is bounded by a short grace after it exits, so a timed-out task can be reported a few seconds after its deadline. On `SIGTERM` or `SIGINT` the relay stops the processes of running tasks and exits. After a restart, the history shows those tasks as `interrupted`.

Resource limits can be changed with `A2A_RELAY_MAX_BODY_BYTES`, `A2A_RELAY_MAX_COMMAND_INPUT_BYTES`, `A2A_RELAY_MAX_TASKS`, `A2A_RELAY_MAX_ACTIVE`, `A2A_RELAY_MAX_WAIT_MS`, `A2A_RELAY_PRESSURE_INTERVAL_MS` (how often an active run's host pressure is re-read, default 5000), `A2A_RELAY_PRESSURE_HOLD_MS` (how long pressure must stay critical before a running step is stopped, default 30000), `AGENT_RELAY_PRESSURE_GUARD` (`1`, the default; `0` disables the pressure stop), `AGENT_RELAY_ADMIT_BELOW` (the verdict at or above which a new workflow is refused; `critical`, the default, `warn`, or `ok`), `AGENT_RELAY_TEMP_READER` (unset by default; otherwise a command line whose first word is an absolute path to the owner's allowlisted unprivileged temperature reader, for example `macmon`), `AGENT_RELAY_TEMP_WARN_C` (unset by default; otherwise the Celsius degrees at which the reading adds a `warn` reason), `A2A_RELAY_STATE_DIR` (a path, see [Two ways to start it](#two-ways-to-start-it), holding everything the relay stores), `A2A_RELAY_TIMEOUT_MS` (default timeout, 15 minutes), `AGENT_RELAY_MAX_DELEGATION_DEPTH`, `AGENT_RELAY_MAX_DELEGATED_TASKS`, and `A2A_RELAY_MAX_TIMEOUT_MS` (optional hard cap; unset means no cap). Each must be a positive integer except `A2A_RELAY_MAX_TIMEOUT_MS`, `A2A_RELAY_PRESSURE_HOLD_MS` (default 30000; `0` stops on the first critical reading), and `AGENT_RELAY_MAX_DELEGATION_DEPTH`, which accept `0` (no cap; stop at once; no delegation), and `A2A_RELAY_STATE_DIR`, which is a path, and `AGENT_RELAY_PRESSURE_GUARD`, which is `0` or `1`, and `AGENT_RELAY_TEMP_READER`, which is a command line, and `AGENT_RELAY_TEMP_WARN_C`, which is a finite number of degrees (invalid or non-finite values stop startup, naming the variable), and `AGENT_RELAY_ADMIT_BELOW`, which is `ok`, `warn` or `critical`. A value for `A2A_RELAY_PRESSURE_HOLD_MS` that is not a non-negative integer, or for `AGENT_RELAY_ADMIT_BELOW` (or its `A2A_RELAY_ADMIT_BELOW` alias) that is not `ok`, `warn` or `critical`, stops the relay at startup, naming the variable. Command input defaults to 64 KiB because it is passed as one argument and operating systems cap the combined argument and environment size; a role's instructions count against that same budget, and `AGENT_RELAY_MAX_ROLE_PROMPT_BYTES` (default 32 KiB) bounds the instructions alone. The output limit applies to the combined stdout and stderr captured from a command and to the body read from an HTTP adapter. The listener also honors `A2A_RELAY_PORT` (default `43124`) and `A2A_RELAY_HOST`; the MCP process honors `A2A_RELAY_URL` and `A2A_RELAY_AUTOSTART`. Every variable also accepts an `AGENT_RELAY_*` spelling (for example `AGENT_RELAY_TIMEOUT_MS`); the `A2A_*` names remain as aliases. Four limits are fixed and shown in `GET /healthz`: 64 steps in a workflow, 32 items in a fan-out, 100 unfinished runs, and 1 MiB of output for each task.

`GET /healthz` reports the effective limits, and `GET /v1/agents` reports each agent's effective `timeoutMs`. Both also report the deployed `revision`, and so does the MCP `list_agents` result (it returns the `GET /v1/agents` payload):

```json
{"revision": {"commit": "131c0c0a3be70175e4bedaf4ef6074d0527f9cb9", "version": "0.4.0"}}
```

It names the git commit that the program was built from. `commit` is `null` when it was built from changes that were not committed.

An update replaces the program of the service, and an MCP server that is already running keeps the earlier one. `check_updates` reports that: `installedVersion` is the version on disk now, `runningMcpVersion` is the one the MCP server started with, and `mcpRestartRequired` says whether to reconnect it. The server never restarts itself, because the client owns that process.

`python3 scripts/verify.py` exercises the relay and its MCP interface with fake adapters and never calls a real agent. The CLI entry points in the registry example (`claude --print`, `codex exec`, `pi --print`, `opencode run`) are starting points, not tested integrations: verify each against your installed version with `bash scripts/smoke.sh <agentId>`.

The owner can manage teams and dispatch assignments, including phase and approval gates and idempotent request replay. A team participant defaults to the registry agent whose ID matches the participant ID when `agentId` is omitted. Prototype and implementation dispatch requires a repository root within the agent’s `allowedRoots` or configured `cwd` and a full base commit, unless the assignment revision already has provenance. The relay creates a worktree for the worker; HTTP agents cannot use it for editing dispatch. With the run limit `auto_resume: true`, the relay attempts to resume its interrupted edits once at startup; permanent refusals receive one `resume_blocked` event, while transient failures can be retried on a later restart. Attempts persist in SQLite. On restart, the relay reconciles its in-flight attempts without replaying tasks; it marks an attempt interrupted if its result cannot be confirmed. See the [reference of the program](rust/relay/README.md) for its scope.

`agent-relay release status-native` reads the local update journal and admission barrier without changing state or contacting the relay. It reports the transaction ID, phase, starting revision and a `next` field containing the command that finishes or cancels it. The command is an instruction to run manually; status never executes it. Status refuses malformed, inconsistent or foreign state. A missing barrier on a live transaction can be repaired by the indicated recovery command. The output does not include the device ID or drain capability.
