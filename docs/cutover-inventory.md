# Launch-path cutover inventory (#705, part of #698/#564)

New service installs on Linux and macOS use Rust. Existing Python services stay on Python until an owner explicitly switches them. The sections below describe the Python compatibility paths alongside their native equivalents.

Run `bash scripts/install-service.sh` from the checkout. The installer builds `agent-relay` and `artifactd`, keeps the package in `~/.local/share/agent-relay-native`, and installs a CLI wrapper in `~/.local/bin`. The default service port is 43124. The MCP command is `agent-relay mcp`. Choose `--python` for a fresh compatibility installation. Fresh native installs use OpenSSL to generate a private owner token when one is missing. The installer and CLI wrapper do not need Python.

"Missing" means: not found in `rust/` and the native scripts, or not listed by
the built program's `--help`. `test/test_cutover_inventory.py` pins behaviour in
a temporary `HOME` and some facts read from source, so that it fails if a path
moves without this document changing with it.

## 1. scripts/install-service.sh (Python compatibility mode)

- **Current command:** `bash scripts/install-service.sh --python [--no-update-timer | --with-update-timer | --update-timer-only | --doctor | --uninstall]`.
  Defaults: update timer on (every 21600s), relay port 43124, artifact ports
  43126 and 43127. It installs launchd `com.agent-relay` (running
  `src/server.py`) and `com.agent-relay.artifacts` when the checkout has the
  artifact server, or the systemd `--user` equivalents. It also installs the
  `~/.local/bin/agent-relay` wrapper for `src/cli.py`.
- **Rust replacement:** `agent-relay serve` runs the daemon by hand.
  `scripts/install-native-service.sh` (section 2) installs it as a service.
  `agent-relay release inspect-native-service` checks that definition.
- **State location:** checkout `${AGENT_RELAY_DIR:-~/.local/share/agent-relay}`;
  relay state `${AGENT_RELAY_STATE_DIR:-~/.local/state/agent-relay}`;
  token `~/.config/agent-relay/token`; registry
  `~/.config/agent-relay/agents.json`, else checkout `config/agents.json`;
  logs `~/.local/state/agent-relay/relay.log` and `artifacts.log`.
- **Missing behavior:** the daemon itself differs from `src/server.py`.
  - The checkout registry fallback needs a binary that is still inside its
    checkout. An installed binary needs the user registry or a named one.
  - Its default state directory is `~/.local/state/agent-relay-native`, so it
    does not see Python history unless it is pointed at the Python directory.
  - `/healthz` has no `update` field. Python's value is what `update.sh`
    recorded in its checkout, and that script does not update the native binary.
  - `allowInsecureHttp: true` and unknown registry fields stop it at startup.
- **Smoke command:** `HOME=$(mktemp -d) AGENT_RELAY_DIR=$HOME/missing bash scripts/install-service.sh --doctor`
  (read-only). The installer only warns on an unknown flag and continues
  (pinned).

## 2. scripts/install-native-service.sh (native service installer)

- **Current command:** the default installer calls the packaged service installer with `--artifacts --port 43124` on fresh installs.
- **Rust replacement:** direct installation from the unpacked package uses
  `./install-native-service.sh install --token-file PATH --agents-file PATH [--port PORT] [--artifacts]`
  and `... uninstall`, run from the archive that `scripts/package-native.sh`
  builds (`agent-relay` and `artifactd`). The default port is 43131. The
  installer waits about ten seconds for `GET /healthz` of each service it
  installed, says whether it answers and exits 3 if one does not. It needs
  `curl`, and refuses a port that already answers.
- **State location:** launchd `~/Library/LaunchAgents/com.agent-relay.native.plist`
  or systemd `~/.config/systemd/user/agent-relay-native.service`; daemon state
  `~/.local/state/agent-relay-native-service`, with its `xdg` subdirectory set
  as `XDG_STATE_HOME`; token and registry are the files named on the command
  line. With `--artifacts`, also
  `~/Library/LaunchAgents/com.agent-relay.native.artifacts.plist` or
  `~/.config/systemd/user/agent-relay-native-artifacts.service`, running
  `artifactd serve` on its default ports and state folder (section 8).
- **Missing behavior:** it refuses to replace an existing definition, so
  reinstall is uninstall then install. It has no doctor, and its health check
  does not authenticate. It installs no CLI wrapper
  and no timer, and the artifact service only when `--artifacts` is given.
  `install` does not carry over Python state; `switch` keeps it. The published
  release 0.3.1 carries no native archive, so the owner has to build one.
- **Smoke command:** `python3 rust/relay/tests/service_install.py` (temporary
  `HOME` and a fake service manager).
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
- **Rust replacement:** `agent-relay release`. For a checkout install:
  `inspect`, `approve`, `stage`, `rehearse-drain`, `prepare`, `activate`,
  `status`, `recover`, `recover-abort`. For a native package:
  `prepare-native`, `apply-native`, `status-native`, `recover-native`. Signed
  notices: `updates`, `notice`, `approve-release`, `updates-enable`,
  `updates-disable`.
- **State location:** `update.sh` writes `.git/agent-relay-pending-restart` and
  `.git/agent-relay-update-status.json` in the checkout. The checkout release
  flows keep consent, journal and staging under
  `${XDG_STATE_HOME:-~/.local/state}/agent-relay`. A native install keeps its
  notice store and package update records with the service state.
- **Missing behavior:** there is no one-command "pull main and restart when
  idle", and nothing that bootstraps a missing checkout. The Rust flows are
  release based. No production signing key is compiled in
  (`PRODUCTION_PUBLIC_KEYS` is empty), so every signed release record is
  rejected.
- **Smoke command:** `AGENT_RELAY_DIR=<temp git checkout with no origin> bash scripts/update.sh`
  must exit 1 and record `"outcome":"failed"` (pinned);
  `bash scripts/update.sh --bogus` must exit 2 (pinned).

## 4. CLI (`agent-relay` command)

- **Current command:** in compatibility mode `~/.local/bin/agent-relay` runs `src/cli.py` with `info`,
  `doorway-pin`, `sessions`, `preferences`, `status`, `history`, `usage`,
  `inbox`, `tasks`.
- **Rust replacement:** the `agent-relay` binary has all nine, plus `serve`,
  `mcp`, `setup`, `inspect`, `release`, `console`, `doorway`, `diagnose`.
  `diagnose` reports caller connectivity, daemon health and one worker's
  readiness with a safe next action; it never starts a relay by itself. `setup`
  links `~/.local/bin/agent-relay` to the binary it runs from.
  The native-only `team` command gives dispatched team workers scoped messaging; see [team board](team-board.md#worker-shell-fallback).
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

- **Current command:** installed by section 1 unless `--no-update-timer`:
  launchd `com.agent-relay.update` or systemd `agent-relay-update.timer`,
  every 21600s, running `python3 src/release_discovery.py --cache-offer`. It
  reads release metadata only. `--update-timer-only` moves an old timer without
  restarting the services, and refuses while the timer job is running or its
  state is unknown.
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
- **Migration:** on a native install, `bash scripts/install-service.sh --update-timer-only`
  checks ownership and manager state, then backs up and retires the old installer timer.
  A switched installation keeps the paused Python job for switch-back. Native release
  preferences are independent of the timer. Use `agent-relay release updates-disable`
  to disable native checks. The checkout updater refuses to pull or restart a native service.
- **Smoke command:** `HOME=$(mktemp -d) agent-relay release updates` for the
  Rust notice view. The Python timer defaults are pinned by
  `test_python_installer_defaults_are_unchanged`.

## 8. Artifacts (artifact service)

- **Current command:** `python3 src/artifact_server.py`, installed beside the
  relay by section 1. API port 43126; untrusted HTML is served from a second
  origin on 43127 (`AGENT_ARTIFACTS_CONTENT_PORT`).
- **Rust replacement:** `artifactd serve` (`rust/`), with the same ports and the
  same default store, and a CLI (`artifactd publish|list|inbox|reply|...`). The
  relay daemon also reads that store for inbox and history.
- **State location:** `${AGENT_ARTIFACTS_DIR:-${XDG_STATE_HOME:-~/.local/state}/agent-relay/artifacts}`.
  The native service sets its own `XDG_STATE_HOME` (section 2), so it reads a
  different store unless `AGENT_ARTIFACTS_DIR` points at this one. The
  `artifactd` service of section 2 sets neither variable, so it uses the Python
  service's store: the same `<slug>/artifact.json` and
  `<slug>/versions/N.html` files and the same `flock` on `.lock`
  (`rust/src/store.rs`, `src/artifact_store.py`). Nothing is migrated. The
  installer refuses while either port answers, so stop the Python artifact
  service first.
- **Missing behavior:** `artifactd` is installed as a service only with
  `--artifacts`.
- **Smoke command:** `cargo test --locked --manifest-path rust/Cargo.toml`; on a
  real install, `curl -sS http://127.0.0.1:43126/healthz`.

## 9. Doorway (and owner console)

- **Current command:** Python only, none installed by the service installer:
  `python3 -m src.funnel_doorway serve` (port 43125, plus
  `key-add|key-revoke|key-list|key-rotate|pending|jobs|inspect|approve|deny|refresh|resolve-unknown|archive|history|watch|route`)
  with `src/doorway_edge.py broker|serve`; the cloud lab
  `python3 -m src.cloud_doorway serve` (43128) with
  `src/doorway_poll.py serve-inbox|sync-once` (43129); and
  `python3 -m src.owner_console` (43130). `agent-relay doorway-pin` prints the
  pin a Funnel profile needs. `scripts/funnel_mcp_probe.py` is a reachability
  probe.
- **Rust replacement:** for the cloud lab,
  `agent-relay doorway --state PATH serve|serve-inbox|pending|inspect|approve|deny|refresh|resolve-unknown|key-add|key-revoke|init-runner-key|sync-once|inbox-key-add`.
  For the console,
  `agent-relay console --inbox-state PATH --local-state PATH`. The Rust daemon
  accepts `POST /v1/doorway-tasks` and Rust has `doorway-pin`, so the Python
  Funnel Doorway can submit to it.
- **State location:** Funnel `~/.agent-relay/funnel-doorway/`; cloud lab
  `~/.agent-relay/doorway/`. The Rust doorway reads the lab state but needs
  rollback-journal mode and refuses WAL or journal sidecar files.
- **Missing behavior:** the Funnel Doorway has no Rust version: its ingress and
  broker, screening (`route`), `watch`, `archive`, `history`, `key-rotate`,
  `key-list` and the reachability probe are Python. No doorway or console is
  installed as a service. Conversation text, key management and job denial are
  off unless their flags are given.
- **Smoke command:** in a temporary state directory, follow
  `docs/cloud-doorway.md`: `key-add toy-connector toy-check`, then `pending`,
  with `python3 -m src.cloud_doorway --state <temp>` or
  `agent-relay doorway --state <temp>`.

## Remaining work for existing installations

The list is in the order the work should be done.

1. Verify switch, update and switch-back with real systemd and launchd services (#698).
2. `scripts/package-native.sh` and releases: provision the production signing key and publish a signed release that carries native archives (#751).
3. `funnel_doorway` and `doorway_edge`: port them or decide that they stay in Python (#698, #544).
