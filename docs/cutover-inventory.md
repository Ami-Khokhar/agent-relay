# Launch-path cutover inventory (#705, part of #698/#564)

Inventory only. This document changes no default, launcher, timer, or
workflow selection. It records, for each launch path in this tree, the current
command, the Rust replacement, the state location, what is still missing, and a
smoke command.

The Python relay is the default everywhere. The Rust code is in this tree and
is opt-in. It builds two programs: `agent-relay` (`rust/relay`) and `artifactd`
(`rust`). Both run on macOS and Linux only.

"Missing" means: not found in `rust/` and the native scripts, or not listed by
the built program's `--help`. `test/test_cutover_inventory.py` pins behaviour in
a temporary `HOME` and some facts read from source, so that it fails if a path
moves without this document changing with it.

## 1. scripts/install-service.sh (Python relay service)

- **Current command:** `bash scripts/install-service.sh [--no-update-timer | --with-update-timer | --update-timer-only | --doctor | --uninstall]`.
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
  - In progress on #698: the read-only sandbox (a `"sandbox": true` profile
    refuses read-only tasks with `read_only_unsupported`), workflow step
    fields, `/healthz` limits (it answers `ok`, `revision` and `schema` only),
    and reload on `SIGHUP` (`POST /v1/admin/reload` already works).
  - The team board web page under `/board/` is not served. The team data routes
    under `/v1/teams/` exist.
  - The checkout registry fallback needs a binary that is still inside its
    checkout. An installed binary needs the user registry or a named one.
  - Its default state directory is `~/.local/state/agent-relay-native`, so it
    does not see Python history unless it is pointed at the Python directory.
  - `/healthz` has no `update` field.
  - `allowInsecureHttp: true` and unknown registry fields stop it at startup.
- **Smoke command:** `HOME=$(mktemp -d) AGENT_RELAY_DIR=$HOME/missing bash scripts/install-service.sh --doctor`
  (read-only). The installer only warns on an unknown flag and continues
  (pinned).

## 2. scripts/install-native-service.sh (native service installer)

- **Current command:** none by default. The installer in section 1 does not call
  this script (pinned by
  `test_default_installer_installs_python_runtime_not_native`).
- **Rust replacement:** this is the replacement for section 1:
  `./install-native-service.sh install --token-file PATH --agents-file PATH [--port PORT]`
  and `... uninstall`, run from the archive that `scripts/package-native.sh`
  builds. The default port is 43125.
- **State location:** launchd `~/Library/LaunchAgents/com.agent-relay.native.plist`
  or systemd `~/.config/systemd/user/agent-relay-native.service`; daemon state
  `~/.local/state/agent-relay-native-service`, with its `xdg` subdirectory set
  as `XDG_STATE_HOME`; token and registry are the files named on the command
  line.
- **Missing behavior:** it refuses to replace an existing definition, so
  reinstall is uninstall then install. It has no doctor or health check and
  says that authenticated startup was not verified. It installs no CLI wrapper,
  no artifact service and no timer. It does not carry over Python state. Its
  default port 43125 is also the default port of the Funnel Doorway
  (section 9). The published release 0.3.1 carries no native archive, so the
  owner has to build one.
- **Smoke command:** `python3 rust/relay/tests/service_install.py` (temporary
  `HOME` and a fake service manager).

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

- **Current command:** `~/.local/bin/agent-relay` runs `src/cli.py` with `info`,
  `doorway-pin`, `sessions`, `preferences`, `status`, `history`, `usage`,
  `inbox`.
- **Rust replacement:** the `agent-relay` binary has all eight, plus `serve`,
  `mcp`, `inspect`, `release`, `console`, `doorway`.
- **State location:** token `~/.config/agent-relay/token` (or
  `AGENT_RELAY_TOKEN_FILE`); ledger
  `~/.local/state/agent-relay/executions.sqlite3`.
- **Missing behavior:** nothing installs the binary as `agent-relay` in
  `~/.local/bin`. The Rust client refuses `localhost` and any non-loopback relay
  URL; it needs a numeric loopback address. `info` prints
  `checkout: none` with the binary path. Output was not compared flag by flag
  for this inventory.
- **Smoke command:** `HOME=$(mktemp -d) AGENT_RELAY_PORT=43199 python3 src/cli.py info`
  (pinned), and the same with the built binary.

## 5. MCP startup

- **Current command:** `python3 src/mcp_server.py` over stdio, registered per
  client with the snippets `setup.sh` prints. It exposes 58 tools to the owner.
  For a loopback relay URL it starts `src/server.py` on first use unless
  `A2A_RELAY_AUTOSTART=0`. It warns when its own sources changed since it
  started.
- **Rust replacement:** `agent-relay mcp`. It answers `initialize` with
  protocol `2025-06-18`, also serves `2026-07-28`, and embeds the skill files.
- **State location:** client config (command, environment, `A2A_RELAY_URL`); the
  token file as in section 4; autostart log
  `~/.local/state/agent-relay/relay.log` (Python only).
- **Missing behavior:** no autostart, so a tool call against a stopped relay
  fails. Six artifact tools are missing: `list_artifacts`, `get_artifact`,
  `publish_artifact`, `artifact_inbox`, `reply_to_comment`, `resolve_comment`.
- **Smoke command:** `printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' | A2A_RELAY_AUTOSTART=0 python3 src/mcp_server.py`,
  and the same piped into `agent-relay mcp`.

## 6. Onboarding (`setup.sh`)

- **Current command:** `bash skills/agent-relay/scripts/setup.sh [--install-skill]`.
  It checks Python 3.9+, locates or clones the checkout, creates the registry
  from the example on first install and offers the preferences wizard, runs
  the self-test unless `AGENT_RELAY_SKIP_SELF_TEST=1`, optionally links the
  skill, and prints the MCP registrations and manual start steps.
- **Rust replacement:** only `agent-relay preferences configure|wizard`.
- **State location:** the checkout; `~/.config/agent-relay/`; skill links in
  `~/.claude/skills`, `~/.codex/skills`, `~/.agents/skills`.
- **Missing behavior:** no setup command. Token and registry creation, the
  wizard offer on first install, the self-test, skill linking and the printed
  client registrations are all in the script, and the registrations point at
  `src/mcp_server.py`.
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
  never checks for updates. Nothing removes or moves the Python timer when the
  service changes. The native check also stops when the daemon is stopped.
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
  different store unless `AGENT_ARTIFACTS_DIR` points at this one.
- **Missing behavior:** `artifactd` is not packaged or installed as a service;
  `package-native.sh` ships only `agent-relay`. It does not check the `Host`
  header, which the Python server does (#776). The six MCP artifact tools are
  missing from `agent-relay mcp` (section 5).
- **Smoke command:** `cargo test --locked --manifest-path rust/Cargo.toml`; on a
  real install, `curl -sS http://127.0.0.1:43126/healthz`. Do not use
  `artifactd serve --help` as a probe: it starts the server.

## 9. Doorway (and owner console)

- **Current command:** Python only, none installed by the service installer:
  `python3 -m src.funnel_doorway serve` (port 43125, plus
  `key-add|key-revoke|key-list|key-rotate|pending|jobs|inspect|approve|deny|refresh|resolve-unknown|archive|history|watch|route`)
  with `src/doorway_edge.py broker|serve`; the cloud lab
  `python3 -m src.cloud_doorway serve` (43128) with
  `src/doorway_poll.py serve-inbox|sync-once` (43129); and
  `python3 -m src.owner_console` (43127). `agent-relay doorway-pin` prints the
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
  installed as a service. The console defaults to 43127, which the artifact
  service uses for content, so one of them needs another port. Conversation
  text, key management and job denial are off unless their flags are given.
- **Smoke command:** in a temporary state directory, follow
  `docs/cloud-doorway.md`: `key-add toy-connector toy-check`, then `pending`,
  with `python3 -m src.cloud_doorway --state <temp>` or
  `agent-relay doorway --state <temp>`.

## What is left before Rust can be the default

The list is in the order the work should be done.

1. `agent-relay serve`: finish the read-only sandbox, the workflow step fields, the `/healthz` limits and `SIGHUP` reload (in progress on #698).
2. `agent-relay serve`: decide how it serves the `/board/` page and picks up the Python state directory (#698).
3. `agent-relay mcp`: add relay autostart and the six artifact tools (#698).
4. `agent-relay` command: install the binary as the wrapper and handle configs that use `localhost` (#698).
5. `artifactd`: check the `Host` header before anything runs it by default (#776).
6. `artifactd`: package it and install it as a service (#698).
7. `install-native-service.sh`: add an upgrade path from the Python service that keeps state, installs the wrapper, offers a health check and does not take the Funnel Doorway's port (#698).
8. `scripts/package-native.sh` and releases: provision the production signing key and publish a signed release that carries native archives (#751).
9. `scripts/update.sh` and the update timer: replace pull and restart with the release flow, and remove the old timer during the switch (#698, #751).
10. `setup.sh`: provide setup without Python, with registrations that start `agent-relay mcp` (#698).
11. `funnel_doorway` and `doorway_edge`: port them or decide that they stay in Python (#698, #544).
12. `agent-relay console`: give it a default port that does not clash with the artifact content port (#698).
