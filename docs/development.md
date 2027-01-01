# Working on Agent Relay

Use the checkout's Python 3.9+ from the root. Normal runtime and Python tests
use the standard library. Integration tests need Git, temporary files, child
processes and loopback sockets. Use synthetic fixtures and leave installed
services alone.

Use [verify-work](../.agents/skills/verify-work/SKILL.md) to check the
requested outcome and product quality before delivery.

## First feedback

Start with the closest check for what you changed.

- Rust under `rust/relay/` or `rust/`: the closest Cargo test first (below).
- Python under `src/` or `test/`: the owning `verify.py` group or file.
- CLI, API or service behavior in either runtime: also exercise the affected
  flow against a freshly built binary with disposable state (below).

```sh
# Rust: closest test first (see the next section for targets and filters)
cargo test --locked --manifest-path rust/relay/Cargo.toml --bin agent-relay <name-substring>

# Python: syntax, live-path docs, schema snapshot and small policy tests
python3 scripts/verify.py fast
python3 scripts/verify.py test/test_native_worker.py -k queued_registry
python3 scripts/verify.py src/funnel_doorway.py
python3 scripts/verify.py native
```

`fast` checks Python syntax against the minimum grammar, confirms agent docs
and skills still name live paths and symbols, checks the native team schema
snapshot, and runs small tests of policy and pinning. The second selects a case
by substring. The third runs the whole doorway group. `native` needs a
checkout-local debug binary and runs a short parity/service smoke; `-k` selects
one native case. Combine Python groups and paths in one call. For manual
approval changes, run the
[bounded claim check](../.agents/skills/verify-doorway-claims/SKILL.md). For
inbox, claim, lease or acknowledgement changes, run the
[message delivery model](../.agents/skills/verify-message-delivery/SKILL.md).
Unknown targets, an empty selection and a fully skipped selection fail. Choose
a test file directly for shared helpers and cross-cutting changes.

## Rust changes: closest Cargo test first

The repo has two Rust crates. Neither has a library target, so unit tests live
in the binary target and integration tests in `tests/`:

| Crate | Unit tests (in the binary) | Integration tests |
|---|---|---|
| Native Relay `rust/relay/` (`agent-relay`) | `cargo test --locked --manifest-path rust/relay/Cargo.toml --bin agent-relay <substring>` | `cargo test --locked --manifest-path rust/relay/Cargo.toml --test <target> [<substring>]` |
| Artifact daemon `rust/` (`artifactd`) | `cargo test --locked --manifest-path rust/Cargo.toml --bin artifactd <substring>` | `cargo test --locked --manifest-path rust/Cargo.toml --test cli [<substring>]` |

Find the nearest test first (same module, or the `tests/` file for the behavior),
then run just it:

```sh
export CARGO_TARGET_DIR="$PWD/rust/relay/target"   # checkout-local, so verify.py native finds the fresh binary
cargo test --locked --manifest-path rust/relay/Cargo.toml --bin agent-relay run_observed_reports_real_child_pid
cargo test --locked --manifest-path rust/relay/Cargo.toml --test diagnostics
cargo test --locked --manifest-path rust/Cargo.toml --test cli asking_a_command_for_help_runs_nothing
```

The substring after the target filters by test name. `--bin` / `--test` also
limits what Cargo compiles, which a bare name filter does not. Use
`-- --list` after the same target flags to see names. Widen to the whole crate
suite (`cargo test --locked --manifest-path <manifest>`) before a PR, and
whenever `build.rs`, a manifest, `Cargo.lock`, or a module many others import
changes. CI runs the full suite for the touched crate on `rust/` changes.
Cargo may download locked dependencies on first use.

## CLI, API and service changes: fresh binary, disposable state

Unit tests alone do not prove the binary you built is the one serving. For a
CLI, API or service behavior change, build from this checkout and exercise the
affected flow against that binary on loopback with a disposable home, registry,
token file and state dir. This smoke proves freshness three ways: `ps` shows
the checkout-local binary path, `GET /healthz` reports `revision.commit`
(equal to `git rev-parse HEAD` when the watched Rust sources are clean; `null`
when they are dirty, which the report must then say), and an echo task submitted
to the disposable registry completes with the submitted marker as its output.

```sh
export CARGO_TARGET_DIR="$PWD/rust/relay/target"
cargo build --locked --manifest-path rust/relay/Cargo.toml
BIN="$PWD/rust/relay/target/debug/agent-relay"
# macOS: /var is a symlink to /private/var and SQLite NOFOLLOW opens fail under
# it, so resolve TMPDIR to a real path. Linux /tmp is fine either way.
TMPDIR=$(cd "${TMPDIR:-/tmp}" && pwd -P); export TMPDIR
SMOKE=$(mktemp -d "$TMPDIR/agent-relay-smoke.XXXXXX"); chmod 700 "$SMOKE"
mkdir -p "$SMOKE/home" "$SMOKE/state"
printf '%s\n' '{"agents":[{"id":"echo","command":"/bin/echo"}]}' > "$SMOKE/agents.json"
PORT=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')
# serve refuses team/worker context, so strip inherited relay variables.
env -u AGENT_RELAY_TEAM_TOKEN -u AGENT_RELAY_TEAM_PARTICIPANT_ID -u AGENT_RELAY_WORKER_TOKEN \
    -u AGENT_RELAY_PARENT_TASK_ID -u AGENT_RELAY_TOKEN -u A2A_RELAY_TOKEN \
    -u AGENT_RELAY_URL -u A2A_RELAY_URL -u AGENT_RELAY_MCP_CONFIG \
    HOME="$SMOKE/home" XDG_STATE_HOME="$SMOKE/home/.local/state" \
    AGENT_RELAY_HOST=127.0.0.1 AGENT_RELAY_PORT="$PORT" \
    AGENT_RELAY_TOKEN_FILE="$SMOKE/token" AGENT_RELAY_AGENTS_FILE="$SMOKE/agents.json" \
    AGENT_RELAY_PREFERENCES_FILE="$SMOKE/preferences.json" AGENT_RELAY_STATE_DIR="$SMOKE/state" \
    AGENT_ARTIFACTS_DIR="$SMOKE/artifacts" AGENT_RELAY_PRESSURE_GUARD=0 \
    "$BIN" serve >"$SMOKE/serve.out" 2>"$SMOKE/serve.err" &
SERVER_PID=$!
cleanup() { kill "$SERVER_PID" 2>/dev/null; wait "$SERVER_PID" 2>/dev/null; case "$SMOKE" in */agent-relay-smoke.*) rm -rf "$SMOKE";; esac; }
trap cleanup EXIT INT TERM
for _ in $(seq 1 50); do curl -fsS "http://127.0.0.1:$PORT/healthz" >/dev/null 2>&1 && break; sleep 0.2; done
ps -o command= -p "$SERVER_PID"   # must print $BIN serve, not an installed daemon
curl -s "http://127.0.0.1:$PORT/healthz"   # revision.commit must equal git rev-parse HEAD (clean Rust tree)
git rev-parse HEAD
TOKEN=$(cat "$SMOKE/token")   # never print the token itself
curl -s -o /dev/null -w '%{http_code}\n' "http://127.0.0.1:$PORT/v1/status"   # expect 401 without auth
TASK=$(curl -fsS -X POST "http://127.0.0.1:$PORT/v1/tasks" -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' -d '{"agentId":"echo","input":"smoke-marker"}')
TASK_ID=$(printf '%s' "$TASK" | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')
for _ in $(seq 1 50); do
  curl -fsS "http://127.0.0.1:$PORT/v1/tasks/$TASK_ID" -H "Authorization: Bearer $TOKEN" > "$SMOKE/task.json"
  grep -q '"status":"completed"' "$SMOKE/task.json" && break; sleep 0.2
done
grep -o '"output":"[^"]*"' "$SMOKE/task.json"   # expect "output":"smoke-marker"
env -u AGENT_RELAY_TEAM_TOKEN -u AGENT_RELAY_WORKER_TOKEN -u AGENT_RELAY_PARENT_TASK_ID \
    AGENT_RELAY_URL="http://127.0.0.1:$PORT" AGENT_RELAY_TOKEN_FILE="$SMOKE/token" "$BIN" status
cleanup; trap - EXIT INT TERM
```

For the artifact daemon, build and probe it the same way against
`rust/Cargo.toml` (`--bin artifactd`); its CLI tests in `rust/tests/cli.rs` are
the closest-test entry. Never point a smoke at the installed service, its real
state dir, or a stale binary from `PATH`. If the port is taken, the server
exits and `serve.err` says so; pick a fresh free port and retry.

## When the Python checks still apply

Python checks are not the first step for a Rust-only internal change, but they
stay required when the change touches what Python still owns or shares:

- Python runtime surfaces (`src/*.py`): `python3 scripts/verify.py fast` plus
  the owning group. The PR's `suite` job runs the full Python suite.
- Shared contracts: team MCP tool definitions feed the native schema snapshot.
  After changing them run `python3 scripts/generate_team_schemas.py` and
  commit the snapshot; `--check` fails when it is stale.
- Native parity and service behavior: `python3 scripts/verify.py native`,
  `python3 rust/relay/tests/parity.py` and `python3 rust/relay/tests/service.py`
  exercise the fresh checkout-local binary through its public surface. These
  need the build above with `CARGO_TARGET_DIR=$PWD/rust/relay/target` (or
  `AGENT_RELAY_NATIVE_BIN` pointing at the fresh binary).
- CI gates on every PR: Ruff, `verify.py fast`, overlay tests, schema
  `--check`, and the full Python suite, plus the Cargo suites for touched
  crates. A Rust-only change still owes the gates CI selects for its paths.

Report the exact command, the observed behavior or output, pass/fail counts,
and every skip or gap (platform, missing binary, unverified environment) so a
reviewer can judge the evidence. See [verify-work](../.agents/skills/verify-work/SKILL.md).

## Where to start

| Group | Implementation | Useful tests |
|---|---|---|
| core | `src/server.py`, `cli.py`, `pressure.py`, `relay_status.py`, `named_sessions.py` | `test_relay`, `test_queued_reload`, `test_readonly`, `test_worker_lineage`, `test_relay_status`, `test_security`, `test_preference_admission`, `test_named_sessions` |
| mcp | `src/mcp_server.py`, `mcp_skills.py`, `feedback.py` | `test_mcp`, `test_mcp_skills`, `test_e2e`, `test_preferences_mcp`, `test_skill` |
| preferences | `src/delegation_preferences.py`, `preferences_cli.py` | `test_delegation_preferences`, `test_preference_admission`, `test_preferences_cli`, `test_preferences_mcp` |
| doorway | `src/funnel_doorway.py`, `doorway_edge.py`, `doorway_jev.py`, `doorway_poll.py`, `cloud_doorway.py`, `native_worker.py`, `owner_console.py` | `test_screened_intake`, `test_doorway_edge`, `test_doorway_poll`, `test_doorway_claims`, `test_cloud_doorway`, `test_native_worker`, `test_owner_console`, `test_funnel_mcp_probe` |
| console | `src/console/console.js`, `src/owner_console.py` | `test_owner_console`; overlay JS is `node test/overlay.test.cjs`; trace JS is `node test/console-trace.test.cjs` |
| teams | `src/teams.py`, `team_execution.py`, `team_worktrees.py`, `team_wake.py`, `team_history.py` | `test_teams`, `test_team_api`, `test_team_execution_api`, `test_team_worktrees`, `test_team_wake`, `test_team_mcp` |
| delivery | `src/delivery.py`, `inbox_cli.py`, `mcp_server.py` | `test_delivery_api`, `test_inbox_clients`, `test_artifact_delivery`, `test_team_delivery` |
| workflows | `src/workflows.py` | `test_workflows` |
| history | `src/execution_history.py`, `conversation_history.py`, `history_cli.py` | `test_execution_history`, `test_conversation_history`, `test_history_api`, `test_history_clients` |
| updates | `src/safe_update.py`, `update_staging.py`, `update_transaction.py`, `release_identity.py`, `release_discovery.py` | `test_update_staging`, `test_update_transaction`, `test_update_activation`, `test_safe_update`, `test_release_discovery` |
| artifacts | `src/artifact_server.py`, `artifact_store.py`, `artifact_cli.py` | `test_artifacts`, `test_artifact_core`, `test_artifact_cli`, `test_artifact_web` |
| artifactd | `rust/` | `cargo test --locked --manifest-path rust/Cargo.toml` |
| native relay | `rust/relay/` | `cargo test --locked --manifest-path rust/relay/Cargo.toml`, `python3 rust/relay/tests/parity.py`, `python3 rust/relay/tests/service.py`, `python3 scripts/verify.py native` |

The map names starting points. When a change spans a contract, test both sides.
For example, run `python3 scripts/verify.py core mcp` for a new task field, or `python3 scripts/verify.py delivery` for the unified owner inbox.
See [decisions](decisions.md), [doorway](funnel-doorway.md), [updates](safe-updater.md)
and [artifacts](artifacts.md) for the corresponding operational contracts.

## Before a PR

```sh
git diff --check
git diff --cached --check
python3 scripts/generate_team_schemas.py --check
python3 scripts/verify.py fast
```

Then push. A draft PR is enough to start the full suites:

| PR job | Runs | When |
|---|---|---|
| `suite` | the full Python suite, on Linux | always |
| `rust` | the Cargo suites and the native Python checks, on Linux | `rust/` or native installer changes |
| `native` | the macOS sandbox, queue and read-only checks | changes to the worker and doorway files it lists |
| `package-macos` | the native archive, installer and package swap tests, on macOS | changes to those files |

No PR job runs the full Cargo suites or the full Python suite on macOS. When a
change depends on macOS, run the owning tests on a Mac and say so in the PR.

To run everything locally, for example without network access, use
`python3 scripts/ci_tests.py`, the parallel full Python suite. It uses four
subprocess slots by default. Use `--jobs 2` on constrained machines.
`python3 -m unittest discover -s test -p 'test_*.py'` is the serial equivalent.
Run `node test/overlay.test.cjs` with Node 20+ for the overlay tests.
On Python 3.12+ append to the serial command `--durations 15`
to investigate slow cases. Report failures and skips separately. For native
worker changes, `python3 scripts/verify.py mac` requires a Mac with sandbox-exec.
Linux skips those MacDoorwayTests; a fully skipped selection fails. The
synthetic worker must read its workspace, fail to write it and fail to
read private state. This checks selected paths only. It does not demonstrate
network isolation or readiness for unattended production work.

PR checks run Ruff, `verify.py fast`, overlay tests, schema `--check`, and the
full Python suite. To reproduce lint locally, install Ruff 0.12.12 and run
`ruff check src scripts test`. The rules catch undefined names, unused imports
and accidental redefinitions. There is no automatic formatting step.

Rust builds and runs without Python. The checkout-local target above
(`CARGO_TARGET_DIR=$PWD/rust/relay/target`) is the one the Python native checks
read, so build there before running them.

## Many worktrees on one machine

The first build in a new worktree compiles every dependency. Several at once can
overload a laptop and make timing tests fail. These steps are optional:

- Limit each build. Put a `.cargo/config.toml` with `[build]` and `jobs = 3` in
  the folder that holds the worktrees, outside the repository. Cargo reads it
  for every worktree below that folder.
- Share compiled dependencies. Install [sccache](https://github.com/mozilla/sccache)
  and add `rustc-wrapper = "sccache"` to the same file.
- Keep a separate target folder for each worktree. The Python checks read the
  binary from their own checkout, so a shared folder can test the wrong code.
- Delete `rust/relay/target` and `rust/target` when a worktree is finished.
