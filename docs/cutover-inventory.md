# Launch-path cutover inventory (#705, part of #698/#564)

Inventory only. This document changes no default, launcher, timer, or
workflow selection. It records, for each launch path on `main`
(`d4ee0db2f897ecf1d338738fd534781efe9656e8`), the current command, the Rust
replacement, the state location, what is still missing, and a smoke command.

Rust evidence was read with `git show` / `git grep` at two commits, neither
merged here:

- `feat/native-managed-restart` @ `1432ad326d4e057582b7a7e448897f0ddc204f1e`
  (native package, installer, service inspection, release updater)
- `feat/native-console-controls` @ `9eb9a39ee34e5066c6c2d9e270da4455ca9e64ec`
  (console and Doorway)

Absence claims below mean: no hit in `rust/relay/src/` (or the named
installer) at that revision. `test/test_cutover_inventory.py` pins the
current behaviour in a temporary `HOME` and fails if a path moves without
this document changing with it.

## 1. scripts/install-service.sh (Python relay service)

- **Current command:** `bash scripts/install-service.sh [--no-update-timer | --with-update-timer | --update-timer-only | --doctor | --uninstall]`.
  Defaults: update timer on (`WITH_UPDATE_TIMER=1`, every 21600s), relay
  port 43124, artifact ports 43126/43127. Installs launchd
  `com.agent-relay` (KeepAlive, `python3 src/server.py`) plus
  `com.agent-relay.artifacts` when the checkout has one, or the systemd
  `--user` equivalents; also installs the `~/.local/bin/agent-relay` wrapper
  execing `python3 src/cli.py`.
- **Rust replacement:** on `main`, manual `agent-relay serve`
  (`rust/relay/src/main.rs` `Command::Serve` -> `service::run`) with no
  installer. On `feat/native-managed-restart` @ `1432ad3`:
  `scripts/install-native-service.sh` (section 2) and
  `agent-relay release inspect-native-service`
  (`release_native_service.rs`).
- **State location:** checkout `${AGENT_RELAY_DIR:-~/.local/share/agent-relay}`;
  relay state `${AGENT_RELAY_STATE_DIR:-~/.local/state/agent-relay}`;
  token `~/.config/agent-relay/token`; registry
  `~/.config/agent-relay/agents.json` else checkout `config/agents.json`;
  logs `~/.local/state/agent-relay/relay.log` and `artifacts.log`.
- **Missing behavior:** the native installer refuses to overwrite or
  reinstall an existing definition, has no `--doctor`, installs no CLI
  wrapper, no artifact service, and no update timer; it also prints that
  authenticated startup was not verified. The Python installer itself only
  warns on an unknown flag and continues (pinned in
  `test_install_service_doctor_is_read_only...`).
- **Smoke command:** `HOME=$(mktemp -d) AGENT_RELAY_DIR=$HOME/missing bash scripts/install-service.sh --doctor`
  (read-only; then, on a real install only,
  `curl -sS http://127.0.0.1:43124/healthz`).

## 2. scripts/install-native-service.sh (native service installer)

- **Current command:** none by default on `main` — the default installer
  in section 1 installs the Python service and CLI wrapper and does not
  invoke this script, whether or not it exists in the checkout (pinned by
  `test_default_installer_installs_python_runtime_not_native`).
- **Rust replacement:** on `feat/native-managed-restart` @ `1432ad3` only:
  `./install-native-service.sh install --token-file PATH --agents-file PATH [--port PORT]`
  and `... uninstall`, for the binary shipped by
  `scripts/package-native.sh` (`agent-relay-native-{linux,macos}-{x86_64,arm64}.tar.gz`), plus `agent-relay release
  check-running` (`release_running.rs`) to check the running build revision.
- **State location:** launchd `~/Library/LaunchAgents/com.agent-relay.native.plist`
  or systemd `~/.config/systemd/user/agent-relay-native.service`; daemon
  state `$HOME/.local/state/agent-relay-native-service` (plus an `xdg`
  subdir set as `XDG_STATE_HOME`); token and registry are the absolute
  files named on the command line. Python state and units are untouched.
- **Missing behavior:** no upgrade path (an existing definition or a loaded
  identity is refused, never replaced), no status/doctor/health check, no
  artifact service, timer, or CLI wrapper, the packaged binary must sit
  beside the script as `./agent-relay`, and uninstall deliberately retains
  state and credentials. Root and worker/team contexts are refused.
- **Smoke command:** the pinned default-install test above (temporary
  HOME, fake service manager) proves the native path is not the default.
  On the managed branch, the temporary-HOME, fake-manager run in
  `rust/relay/tests/service_install.py`.

## 3. scripts/update.sh (and the safe updater)

- **Current command:** `bash scripts/update.sh [--force | --no-restart]`
  fast-forwards `$AGENT_RELAY_DIR` to `origin/main`, then restarts the
  per-user service only when code changed, deferring while `/healthz`
  reports active or queued tasks. The separate release flow is
  `python3 src/safe_update.py inspect|approve|stage|drain|prepare-activation|activate|status|recover|recover-abort`.
- **Rust replacement:** on `main`, `agent-relay release check|discover`
  (`release_discovery.rs`) is metadata only and installs nothing. On
  `feat/native-managed-restart` @ `1432ad3`: `agent-relay release
  inspect|approve|stage|prepare|rehearse-drain|activate|recover|recover-abort|status`
  (`release_operations.rs`, `release_coordinator.rs`,
  `release_activation.rs`, `release_consent.rs`, `release_drain.rs`).
  At the current base tip `221291a` (which adds the native package
  update workflow) it also has `release prepare-native|apply-native|status-native|recover-native`
  (`release_package_operations.rs`, `release_binding.rs`).
- **State location:** `update.sh` writes `.git/agent-relay-pending-restart`
  and `.git/agent-relay-update-status.json` inside the checkout (the latter
  is what `GET /healthz` reports as `update`). The safe/Rust updater writes
  its journal under the state dir, e.g. `update/transaction.json` plus
  `staging/`, bound to a device id — a different shape from the
  `update.sh` status file.
- **Missing behavior:** no Rust equivalent of `update.sh` as one command:
  the managed-branch flow is tag/release based (exact revision, consent,
  stage, drain, activate), not "fast-forward to main and restart when
  idle", and it does not bootstrap a missing checkout via `setup.sh`.
  At `1432ad3`, `release_package_swap.rs` / `release_package_files.rs` were
  declared `#[allow(dead_code)]` and `release_native_restart.rs` had only a fixture
  caller, so the native binary swap was not reachable from the CLI. At the
  current base tip `221291a` that is stale: `release_package_operations::prepare_native|activate_native`
  are called from `main.rs` and use `release_package_swap::Swap`
  (`release_binding.rs`), so the swap is reachable via
  `prepare-native`/`apply-native`, and `release_native_restart::NativeService::capture_with`
  is called from `release_package_operations.rs` on that path (its module
  declaration still carries `#[allow(dead_code)]`).
- **Smoke command:** `AGENT_RELAY_DIR=<temp git checkout with no origin> bash scripts/update.sh`
  must exit 1 and record `"outcome":"failed"` in
  `.git/agent-relay-update-status.json` (pinned), and
  `bash scripts/update.sh --bogus` must exit 2.

## 4. CLI (`agent-relay` command)

- **Current command:** the wrapper installed by section 1,
  `~/.local/bin/agent-relay`, execs `python3 src/cli.py` with subcommands
  `info`, `doorway-pin`, `sessions`, `preferences`, `status`, `history`,
  `usage`, `inbox`. Unknown commands exit 2.
- **Rust replacement:** on `main`, the Cargo binary `agent-relay`
  (`rust/relay/src/main.rs` `Command`): `serve`, `inbox`, `history`,
  `usage`, `sessions`, `status`, `inspect`, `mcp`, `preferences`,
  `release check|discover`. `feat/native-managed-restart` @ `1432ad3`
  adds the `release` updater subcommands of section 3;
  `feat/native-console-controls` @ `9eb9a39` adds `console` and `doorway`
  (section 9).
- **State location:** CLI itself is stateless; it reads the token at
  `~/.config/agent-relay/token` (or `AGENT_RELAY_TOKEN_FILE`) and the
  ledger at `~/.local/state/agent-relay/executions.sqlite3`. The Rust
  daemon's own default state is separate:
  `~/.local/state/agent-relay-native` (`service.rs`).
- **Missing behavior:** Rust `main` has no `info` (relay URL, token path,
  checkout) and no `doorway-pin <agent-id> <absolute-cwd>`; neither branch
  adds them. Switching the wrapper to the Rust binary would silently drop
  both subcommands.
- **Smoke command:** `HOME=$(mktemp -d) AGENT_RELAY_PORT=43199 python3 src/cli.py info`
  (pinned: prints the temp-HOME token path), and
  `python3 src/cli.py boguscmd` exits 2.

## 5. MCP startup

- **Current command:** `python3 src/mcp_server.py` over stdio, registered
  per client by the snippets `setup.sh` prints (section 6). It exposes 57
  tools. For a loopback relay URL it autostarts `src/server.py` detached
  on first use unless `A2A_RELAY_AUTOSTART=0`, logging to
  `~/.local/state/agent-relay/relay.log`, and its `initialize` reply warns
  when its own sources changed on disk since it started.
- **Rust replacement:** on `main`, `agent-relay mcp`
  (`rust/relay/src/main.rs` `Command::Mcp` -> `mcp::run`): 44 owner tools,
  protocol `2026-07-28` only, skills embedded in the binary. Neither
  feature branch changes MCP startup.
- **State location:** client config (command, env, `A2A_RELAY_URL`); the
  relay token file as in section 4; autostart log above (Python only).
- **Missing behavior:** no autostart — `git grep autostart` in
  `rust/relay/src/mcp.rs`/`main.rs` is empty at `d4ee0db`, `1432ad3`, and
  `9eb9a39`, so a Rust MCP client against a stopped relay fails instead of
  starting one. Legacy-protocol requests and skill resources are also
  absent, and 44 tools are not the Python 57 (see `rust/relay/README.md`).
- **Smoke command:** `printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' | A2A_RELAY_AUTOSTART=0 python3 src/mcp_server.py`
  (autostart guards pinned in `test_autostart_off_and_nonloopback...`).

## 6. Onboarding (`setup.sh`)

- **Current command:** `bash skills/agent-relay/scripts/setup.sh [--install-skill]`.
  It verifies Python 3.9+, locates or clones the checkout at
  `~/.local/share/agent-relay`, scaffolds
  `~/.config/agent-relay/agents.json` from the example on first install
  (then offers the preferences wizard), runs the self-test unless
  `AGENT_RELAY_SKIP_SELF_TEST=1`, optionally links the skill, and prints
  the copy-paste MCP registration plus the manual start steps.
  `scripts/update.sh` bootstraps a missing checkout through this script.
- **Rust replacement:** only the preferences piece exists on `main`:
  `agent-relay preferences configure|wizard`
  (`rust/relay/src/preferences_cli.rs`). No onboarding/setup command
  exists in `rust/relay/src/` at `d4ee0db`, `1432ad3`, or `9eb9a39`
  (`git grep -i onboard` is empty).
- **State location:** checkout above; user config
  `~/.config/agent-relay/`; skill links in `~/.claude/skills`,
  `~/.codex/skills`, `~/.agents/skills` with `--install-skill`.
- **Missing behavior:** cloning/locating a checkout, the Python version
  check, registry scaffolding and the first-install wizard offer, the
  self-test, the printed client registrations, and the artifact URL block
  are all Python-only. An unknown flag only warns and setup continues
  (pinned), so a typo does not stop onboarding.
- **Smoke command:** with a pre-created temp `agents.json`,
  `AGENT_RELAY_SOURCE=$PWD AGENT_RELAY_SKIP_SELF_TEST=1 bash skills/agent-relay/scripts/setup.sh --bogus-typo`
  exits 0, prints the MCP registration, and installs no service
  (pinned).

## 7. Timers (scheduled release check)

- **Current command:** installed by section 1 unless `--no-update-timer`:
  launchd `com.agent-relay.update` (`StartInterval` 21600, `RunAtLoad`,
  log `~/Library/Logs/agent-relay/update.log`) or systemd
  `agent-relay-update.timer` (`OnBootSec=10min`,
  `OnUnitActiveSec=$AGENT_RELAY_UPDATE_INTERVAL_SECS`), each running
  `python3 src/release_discovery.py --cache-offer`. Metadata only: it
  never pulls source or restarts the relay. `--update-timer-only`
  migrates the timer without restarting the services, and refuses to
  detach a timer whose job is running or in unknown state.
- **Rust replacement:** on `main`, one-shot `agent-relay release check`
  (`release_discovery.rs`): fetch, print an offer, touch no cache and
  schedule nothing. No timer unit generation exists at `d4ee0db`,
  `1432ad3`, or `9eb9a39` (`git grep StartInterval|OnUnitActiveSec` in
  `rust/` and the native scripts is empty).
- **State location:** launchd `~/Library/LaunchAgents/com.agent-relay.update.plist`
  or `~/.config/systemd/user/agent-relay-update.{service,timer}`; notice
  cache `${XDG_CACHE_HOME:-~/.cache}/agent-relay/release-notices.json`.
- **Missing behavior:** the schedule itself — unit/plist generation, the
  interval setting, `--update-timer-only` migration of an existing Python
  timer, the running-job refusal, and uninstall removal. Dropping the
  Python installer drops the 6-hour check unless this is rebuilt first.
- **Smoke command:** after a real install,
  `plutil -p ~/Library/LaunchAgents/com.agent-relay.update.plist`
  (macOS) must show `StartInterval` 21600; the defaults are pinned by
  `test_python_installer_defaults_are_unchanged_on_main`.

## 8. Artifacts (artifact service)

- **Current command:** `python3 src/artifact_server.py`, installed and
  supervised beside the relay by section 1 when the checkout has it
  (launchd `com.agent-relay.artifacts` / systemd
  `agent-relay-artifacts.service`). API port 43126; untrusted HTML is
  served from a second origin on 43127 (`AGENT_ARTIFACTS_CONTENT_PORT`).
- **Rust replacement:** on `main`, `rust/relay/src/artifact_delivery.rs`
  reads and writes the shared artifact store for inbox/comment surfaces,
  and the daemon serves inbox/history routes over that store. No Rust
  artifact HTTP server exists at `d4ee0db`, `1432ad3`, or `9eb9a39`
  (`git grep AGENT_ARTIFACTS_PORT|43126 rust/relay/src/` is empty).
- **State location:** `${AGENT_ARTIFACTS_DIR:-${XDG_STATE_HOME:-~/.local/state}/agent-relay/artifacts}`;
  the native installer instead uses
  `~/.local/state/agent-relay-native-service/xdg` as its `XDG_STATE_HOME`
  (section 2), so native artifacts would not land in the Python store
  unless pointed there.
- **Missing behavior:** the artifact API and content servers, the review
  pages they serve, supervised installation beside the relay, and the
  installer's `--doctor` port probe. Note the port trap in section 9:
  the Rust console also defaults to 43127, the artifact content port.
- **Smoke command:** `bash scripts/install-service.sh --doctor` reports
  whether 43126/43127 answer (read-only, pinned for the absent case);
  on a real install, `curl -sS http://127.0.0.1:43126/healthz`.

## 9. Doorway (and owner console)

- **Current command:** three Python surfaces, none installed by the
  service installer: `python3 -m src.funnel_doorway serve` (port 43125,
  plus `key-add|pending|inspect|approve|watch|route|history|archive|key-rotate|key-list|resolve-unknown`)
  with `src/doorway_edge.py broker|serve`; the cloud lab
  `python3 -m src.cloud_doorway serve` (43128) with
  `src/doorway_poll.py serve-inbox|sync-once` (43129); and
  `python3 -m src.owner_console` (default port 43127). `agent-relay
  doorway-pin` (section 4) mints the pin a native Funnel profile needs.
- **Rust replacement:** on `feat/native-console-controls` @ `9eb9a39`
  only: `agent-relay doorway --state PATH serve|serve-inbox|pending|inspect|approve|deny|refresh|resolve-unknown|key-add|key-revoke|init-runner-key|sync-once|inbox-key-add`
  (`doorway_read.rs`, `doorway_lifecycle.rs`, `doorway_server.rs`,
  `doorway_sync.rs`, `doorway_authority.rs`, `doorway_dispatch.rs`,
  `doorway_inbox.rs`, `doorway_tools.rs`) and `agent-relay console
  --inbox-state PATH --local-state PATH` (`console_server.rs`,
  `console_data.rs`, `console_mutation.rs`, `console_session.rs`).
  Defaults match the Python lab (serve 43128, serve-inbox 43129) — and
  like the Python console, `console` defaults to 43127. On `main` and
  on the managed branch there is no doorway or console command.
- **State location:** Funnel `~/.agent-relay/funnel-doorway/`; cloud lab
  `~/.agent-relay/doorway/` (`lab.sqlite3`, `runner.key`,
  `inbox-profiles.json`). The Rust doorway reads that same lab state but
  requires rollback-journal mode and refuses WAL/journal sidecars.
- **Missing behavior:** Funnel entirely — `git grep -i funnel` in
  `rust/relay/src/` at `9eb9a39` is empty, so `funnel_doorway`,
  `doorway_edge`, and Jev screening (`route`) have no Rust replacement,
  nor do Python `watch`, `archive`, `history`, `key-rotate`, or
  `key-list`. `doorway-pin` is also absent (section 4). No doorway or
  console is service-installed on any revision; all are
  terminal-launched. Conversation text in the Rust console needs
  explicit `--team-db PATH --show-conversation-text`, and key
  management / job denial need `--allow-key-management` /
  `--allow-job-denial`.
- **Smoke command:** in a temp state dir, follow `docs/cloud-doorway.md`:
  `python3 -m src.cloud_doorway --state <temp> key-add toy-connector toy-check`
  then `python3 -m src.cloud_doorway --state <temp> pending`; that this
  Rust command is not the default is pinned by
  `test_default_installer_installs_python_runtime_not_native`.
