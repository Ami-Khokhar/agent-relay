# Launch-path cutover inventory (#705, part of #698/#564)

Every service install on Linux and macOS uses Rust. Existing Python services stay on Python until their owner switches them. The sections below describe the Python paths alongside their Rust equivalents.

Run `bash scripts/install-service.sh` from the checkout. It builds `agent-relay` and `artifactd` and runs `agent-relay install`, which keeps the programs in `~/.local/share/agent-relay-native` and writes the `~/.local/bin/agent-relay` command. The default service port is 43124. The MCP command is `agent-relay mcp`. Nothing in it needs Python.

"Missing" means: not found in `rust/` and the native scripts, or not listed by
the built program's `--help`. `test/test_cutover_inventory.py` pins behaviour in
a temporary `HOME` and some facts read from source, so that it fails if a path
moves without this document changing with it.

## 1. scripts/install-service.sh (the Python service)

- **Current command:** none. Earlier versions of this script installed launchd
  `com.agent-relay` (running `src/server.py`), `com.agent-relay.artifacts` and a
  release check timer, or the systemd `--user` equivalents, on relay port 43124
  and artifact ports 43126 and 43127. Those services keep running.
- **Rust replacement:** `bash scripts/install-service.sh`, which runs
  `agent-relay install`; `agent-relay uninstall` removes it. For a Python service
  it changes nothing and prints the steps of section 2.
- **State location:** Python: relay state `~/.local/state/agent-relay`;
  token `~/.config/agent-relay/token`; registry
  `~/.config/agent-relay/agents.json`, else checkout `config/agents.json`;
  logs `~/.local/state/agent-relay/relay.log` and `artifacts.log`. Rust: the same
  token and registry, and state and logs in
  `~/.local/state/agent-relay-native-service`. A switched relay keeps its state folder.
- **Missing behavior:** the daemon itself differs from `src/server.py`.
  - The checkout registry fallback needs a binary that is still inside its
    checkout. An installed binary needs the user registry or a named one.
  - Started by hand, its default state directory is
    `~/.local/state/agent-relay-native`, so it does not see Python history unless
    it is pointed at the Python directory.
  - `/healthz` has no `update` field. Python's value is what `update.sh`
    recorded in its checkout, and that script does not update the native binary.
  - `allowInsecureHttp: true` and unknown registry fields stop it at startup.
- **Smoke command:** `python3 rust/relay/tests/service_install.py` (temporary
  `HOME` and a fake service manager).

## 2. scripts/install-native-service.sh (switch from Python)

- **Current command:** `./install-native-service.sh switch` and `switch-back`, next
  to a built `agent-relay`.
- **Rust replacement:** none. It goes with the Python service. After a switch,
  `bash scripts/install-service.sh` from the newest commit takes the relay over.
- **State location:** launchd `com.agent-relay.native.switched` or systemd
  `agent-relay-native-switched.service`; the record and the copies of the database
  files in `~/.local/state/agent-relay-switch`. The takeover moves the record and
  the Python service files to a `replaced` folder in the relay's state folder, so
  `switch-back` is not possible after it.
- **Missing behavior:** it installs no artifact service; the takeover does.
- **Smoke command:** `python3 rust/relay/tests/service_switch_from_python.py`
  (temporary `HOME` and a fake service manager).
- **Switch from section 1:** `./install-native-service.sh switch` serves the same
  port, token, registry and state folder (made 0700) with the native relay, under
  `com.agent-relay.native.switched`, and `switch-back` restores Python. It stops
  on running tasks or an admission barrier. Team worktrees must be clean
  and match Relay's dispatch records. History must be a clean, dedicated
  local repository. Linked history worktrees and remotes block switching. It
  tries the binary first, copies the SQLite files to
  `~/.local/state/agent-relay-switch`, turns off the Python service and release
  check timer, and goes back by itself if the native relay does not answer.
  After an authenticated health check, the installer switches its own CLI
  wrapper to the native package or creates a command if one was absent.
  Custom commands and symlinks stay untouched. Switch-back restores the
  prior wrapper and mode or removes a command created during the switch.
  If the switched command has been edited, reconcile it before retrying.
  `switch-back` stops on running work too, unless the native relay is silent.
  Quit the clients of the Python MCP server first: when nothing answers on the
  port, it starts `server.py`. A task submitted during the switch is cut off.
  Use `agent-relay release` while switched. The updater checks the completed
  switch record and service definition. It accepts only verified releases
  that read and write the current data schema so Python can resume.
  Finish or recover an update before switching back. If the original
  switch record predates these checks, switch back and switch again with
  the current installer. Tests use simulated service managers.

## 3. scripts/update.sh (and the safe updater)

- **Current command:** `bash scripts/update.sh [--force | --no-restart]`
  fast-forwards the checkout to `origin/main`, then restarts the service only
  when code changed, and waits while tasks are active or queued. The separate
  release flow is
  `python3 src/safe_update.py inspect|approve|consume|stage|drain|prepare-activation|activate|status|recover|recover-abort`.
- **Rust replacement:** `agent-relay release`, for a native package only:
  `download`, `install`, `prepare-native`, `apply-native`, `status-native`,
  `recover-native`. `check` reads the public release list. Signed notices:
  `updates`, `notice`, `approve-release`, `updates-enable`, `updates-disable`.
- **State location:** `update.sh` writes `.git/agent-relay-pending-restart` and
  `.git/agent-relay-update-status.json` in the checkout. The Python release
  flow keeps consent, journal and staging under
  `${XDG_STATE_HOME:-~/.local/state}/agent-relay`. A native install keeps its
  notice store and package update records with the service state.
- **Missing behavior:** there is no one-command "pull main and restart when
  idle", and nothing that bootstraps or updates a checkout. The Rust flow is
  release based. No production signing key is compiled in
  (`PRODUCTION_PUBLIC_KEYS` is empty), so every signed release record is
  rejected.
- **Smoke command:** `AGENT_RELAY_DIR=<temp git checkout with no origin> bash scripts/update.sh`
  must exit 1 and record `"outcome":"failed"` (pinned);
  `bash scripts/update.sh --bogus` must exit 2 (pinned).

## 4. CLI (`agent-relay` command)

- **Current command:** in compatibility mode `~/.local/bin/agent-relay` runs `src/cli.py` with `info`,
  `sessions`, `preferences`, `status`, `history`, `usage`, `inbox`, `tasks`.
- **Rust replacement:** the `agent-relay` binary has all eight, plus `serve`,
  `mcp`, `setup`, `install`, `uninstall`, `inspect`, `release`, `console`, `doorway`, `diagnose`.
  `diagnose` reports caller connectivity, daemon health and one worker's
  readiness with a safe next action; it never starts a relay by itself. `setup`
  links `~/.local/bin/agent-relay` to the binary it runs from.
  The native-only `team` command gives dispatched team workers scoped messaging; see [team board](team-board.md#worker-shell-fallback). The native-only `ask` and `answer` commands put a question to the owner and record the answer (D156).
- **State location:** token `~/.config/agent-relay/token` (or
  `AGENT_RELAY_TOKEN_FILE`); ledger
  `~/.local/state/agent-relay/executions.sqlite3`.
- **Missing behavior:** `setup` leaves an existing command, the Python
  wrapper included. Use the service switch in section 2 for an existing
  Python installation. The Rust client refuses any non-loopback relay URL,
  and connects to 127.0.0.1 for `localhost` without resolving it. `info` prints
  `checkout: none` with the binary path. Output was not compared flag by flag
  for this inventory.
- **Smoke command:** `HOME=$(mktemp -d) AGENT_RELAY_PORT=43199 python3 src/cli.py info`
  (pinned), and the same with the built binary.

## 5. MCP startup

- **Current command:** in compatibility mode `python3 src/mcp_server.py` over stdio, registered per
  client with the snippets `setup.sh` prints. It exposes 58 tools to the owner.
  For a loopback relay URL it starts `src/server.py` on first use unless
  `A2A_RELAY_AUTOSTART=0`. It warns when its own sources changed since it
  started.
- **Rust replacement:** `agent-relay mcp`. It answers `initialize` with
  protocol `2025-06-18`, also serves `2026-07-28`, and embeds the skill files.
- **State location:** client config (command, environment, `A2A_RELAY_URL`); the
  token file as in section 4; autostart log
  `~/.local/state/agent-relay/relay.log` (Python) or
  `~/.local/state/agent-relay-native/relay.log` (Rust).
- **Missing behavior:** it starts `agent-relay serve` as Python starts
  `server.py`, but only when there is a registry; without one it says which file
  to create. It has the same 58 tools and answers tool calls in parallel, at
  most 32 at a time. When stdin ends it gives running calls 10 seconds, while
  Python waits for all of them. It refuses a line over 1 MiB, which Python
  reads. Its artifact calls ignore `AGENT_RELAY_HTTP_TIMEOUT_MS` and proxy
  variables.
- **Smoke command:** `printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' | A2A_RELAY_AUTOSTART=0 python3 src/mcp_server.py`,
  and the same piped into `agent-relay mcp`.

## 6. Onboarding (`setup.sh`)

- **Current command:** `bash skills/agent-relay/scripts/setup.sh [--install-skill] [--python]`.
  It locates or clones the checkout, creates the registry from the example on
  first install, optionally links the skill, and prints the MCP registrations
  and manual start steps. Native mode does not require Python; `--python`
  (or an existing Python install) requires Python 3.9+, offers the Python
  preferences wizard on first install, and runs the Python self-test unless
  `AGENT_RELAY_SKIP_SELF_TEST=1`.
- **Rust replacement:** `agent-relay setup [--install-skill]` from the native
  package. It creates a private registry from the embedded example when there
  is none, links the command, prints the registrations with the binary's own
  path and `mcp`, and copies the embedded skill files when asked. It asks,
  starts and contacts nothing. The daemon creates the token.
- **State location:** the checkout; `~/.config/agent-relay/`; skill links in
  `~/.claude/skills`, `~/.codex/skills`, `~/.agents/skills`.
- **Missing behavior:** it does not offer the preferences wizard on first
  install, only names `preferences configure`. The skill is copied, not linked:
  a file that differs is left, so an update needs it removed first. The checkout
  setup script prints native MCP registration for fresh installs, switched
  installs and native services, and Python registration for compatibility
  installs.
- **Smoke command:** with a temporary `agents.json`,
  `AGENT_RELAY_SOURCE=$PWD AGENT_RELAY_SKIP_SELF_TEST=1 bash skills/agent-relay/scripts/setup.sh`
  prints the MCP registration and installs no service (pinned).

## 7. Timers (scheduled release check)

- **Current command:** none. Earlier installers created launchd
  `com.agent-relay.update` or systemd `agent-relay-update.timer`, every 21600s,
  running `python3 src/release_discovery.py --cache-offer`. It reads release
  metadata only.
- **Rust replacement:** there is no timer. The daemon from `agent-relay serve`
  runs its own check thread for signed releases, about once a day. It does
  nothing while no trust key is configured. `agent-relay release check` is a
  one-shot lookup.
- **State location:** launchd `~/Library/LaunchAgents/com.agent-relay.update.plist`
  or `~/.config/systemd/user/agent-relay-update.{service,timer}`; notice cache
  `${XDG_CACHE_HOME:-~/.cache}/agent-relay/release-notices.json`. The Rust
  check writes `release-notices.sqlite3` (section 3).
- **Missing behavior:** with the compiled keys empty, a normal Rust install
  never checks for updates. The native check also stops when the daemon is stopped.
- **Migration:** `agent-relay install` stops the timer of an earlier native
  installer and the one of a switched relay, and moves their files to a backup
  folder. Native release preferences are independent of the timer. Use
  `agent-relay release updates-disable` to disable native checks.
- **Smoke command:** `HOME=$(mktemp -d) agent-relay release updates` for the
  Rust notice view.

## 8. Artifacts (artifact service)

- **Current command:** `python3 src/artifact_server.py`, a service on machines with
  the Python relay. API port 43126; untrusted HTML is served from a second
  origin on 43127 (`AGENT_ARTIFACTS_CONTENT_PORT`).
- **Rust replacement:** `artifactd serve` (`rust/`), with the same ports and the
  same default store, and a CLI (`artifactd publish|list|inbox|reply|...`). The
  relay daemon also reads that store for inbox and history.
- **State location:** `${AGENT_ARTIFACTS_DIR:-${XDG_STATE_HOME:-~/.local/state}/agent-relay/artifacts}`.
  The native service sets its own `XDG_STATE_HOME` (section 2), so it reads a
  different store unless `AGENT_ARTIFACTS_DIR` points at this one. The
  installed `artifactd` service sets neither variable, so it uses the Python
  service's store: the same `<slug>/artifact.json` and
  `<slug>/versions/N.html` files and the same `flock` on `.lock`
  (`rust/src/store.rs`, `src/artifact_store.py`). Nothing is migrated. The
  takeover of a switched relay stops the Python artifact service first.
- **Missing behavior:** none known.
- **Smoke command:** `cargo test --locked --manifest-path rust/Cargo.toml`; on a
  real install, `curl -sS http://127.0.0.1:43126/healthz`.

## 9. Doorway (and owner console)

- **Current command:** Python only, none installed by the service installer:
  the cloud lab `python3 -m src.cloud_doorway serve` (43128) with
  `src/doorway_poll.py serve-inbox|sync-once` (43129); and
  `python3 -m src.owner_console` (43130).
- **Rust replacement:** for the cloud lab,
  `agent-relay doorway --state PATH serve|serve-inbox|pending|inspect|approve|deny|refresh|resolve-unknown|key-add|key-revoke|init-runner-key|sync-once|inbox-key-add`.
  For the console,
  `agent-relay console --inbox-state PATH --local-state PATH`.
- **State location:** `~/.agent-relay/doorway/`. The Rust doorway reads the lab
  state but needs rollback-journal mode and refuses WAL or journal sidecar
  files.
- **Missing behavior:** no doorway or console is installed as a service.
  Conversation text, key management and job denial are off unless their flags
  are given.
- **Smoke command:** in a temporary state directory, follow
  `docs/cloud-doorway.md`: `key-add toy-connector toy-check`, then `pending`,
  with `python3 -m src.cloud_doorway --state <temp>` or
  `agent-relay doorway --state <temp>`.

## Remaining work for existing installations

The list is in the order the work should be done.

1. Verify switch, update and switch-back with real systemd and launchd services (#698).
2. `scripts/package-native.sh` and releases: provision the production signing key and publish a signed release that carries native archives (#751).
