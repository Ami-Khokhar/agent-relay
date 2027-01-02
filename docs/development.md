# Working on Agent Relay

Use the checkout's Python 3.9+ from the root. Normal runtime and Python tests
use the standard library. Integration tests need Git, temporary files, child
processes and loopback sockets. Use synthetic fixtures and leave installed
services alone.

Use [verify-work](../.agents/skills/verify-work/SKILL.md) to judge whether a
change is good, and not only correct, before you build it and before delivery.

## First feedback

Start with the closest check for what you changed.

- Rust under `rust/relay/` or `rust/`: the closest Cargo test first (below).
- Python under `src/` or `test/`: the owning `verify.py` group or file.
- CLI, API or service behavior in either runtime: also exercise the affected
  flow against a freshly built binary with disposable state (below).

```sh
# Rust: closest test first (see the next section for targets and filters)
cargo test --locked --manifest-path rust/relay/Cargo.toml --bin agent-relay <name-substring>

# Python: syntax, live-path docs and small policy tests
python3 scripts/verify.py fast
python3 scripts/verify.py test/test_queued_reload.py -k lost_the_profile
python3 scripts/verify.py src/teams.py
python3 scripts/verify.py native
```

`fast` checks Python syntax against the minimum grammar, confirms agent docs
and skills still name live paths and symbols, and runs small tests of this
script and of stored preferences. The second selects a case by substring. The
third runs the whole teams group. `native` needs a checkout-local debug binary
and runs a short smoke; `-k` selects native cases by name. Combine
Python groups and paths in one call. For inbox, claim, lease or
acknowledgement changes, run the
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

## CLI, API and service changes: try the program

Unit tests alone do not prove what a person or an agent sees. For a change of the
CLI, the API or the service, use the program itself. One command builds this
checkout, starts its relay with an `echo` agent in a throwaway home, runs your
command against it and removes everything again:

```sh
python3 scripts/try_relay.py agent-relay status
python3 scripts/try_relay.py sh -c 'agent-relay tasks submit --agent echo --input hello --wait-ms 5000 && agent-relay status'
python3 scripts/try_relay.py        # a shell, for as long as you like
```

`agent-relay` is the program of this checkout there, and `$AGENT_RELAY_PORT` and
`$AGENT_RELAY_TOKEN` reach its HTTP interface.

A development build cannot reach your own relay: it refuses your real home, its
default ports are ten higher than those of an installed relay, and it talks to no
real launchd or systemd. So a test that forgets a setting fails and harms nothing.
A build from changes that are not committed reports forty `d` as its commit. A
release build reports none, and cannot be installed.

## When the Python checks still apply

Python checks are not the first step for a Rust-only internal change, but they
stay required when the change touches what Python still owns or shares:

- Python runtime surfaces (`src/*.py`): `python3 scripts/verify.py fast` plus
  the owning group, and `python3 scripts/python_suite.py` before a PR.
- Shared contracts: a team MCP tool is defined twice until Python is removed.
  Rust reads `rust/relay/src/team_schemas.json`, and Python keeps its own list
  in `src/mcp_server.py`.
- Behavior of the built relay: `python3 scripts/verify.py native` builds it and
  runs a few quick tests. `python3 scripts/ci_tests.py` runs every test in
  `rust/relay/tests` in parallel against the debug build, or against `--binary PATH`.
  It takes file names and `-k TEXT`, prints the slowest tests, and fails when a
  file there ran no test. `helper.py` in that folder gives each run a private home
  and ends what it leaves. These tests do not need `src/`, except the tests of the
  checkout updater.
- CI gates on every PR: Ruff, `verify.py fast`, the page tests and the full
  Python suite, plus the Cargo suites for touched crates. A Rust-only change
  still owes the gates CI selects for its paths.

Report the exact command, the observed behavior or output, pass/fail counts,
and every skip or gap (platform, missing binary, unverified environment) so a
reviewer can judge the evidence.

## Where to start

| Group | Implementation | Useful tests |
|---|---|---|
| core | `src/server.py`, `cli.py`, `pressure.py`, `relay_status.py`, `named_sessions.py` | `test_relay`, `test_queued_reload`, `test_readonly`, `test_worker_lineage`, `test_relay_status`, `test_security`, `test_preference_admission`, `test_named_sessions` |
| mcp | `src/mcp_server.py`, `mcp_skills.py`, `feedback.py` | `test_mcp`, `test_mcp_skills`, `test_e2e`, `test_preferences_mcp` |
| preferences | `src/delegation_preferences.py`, `preferences_cli.py` | `test_delegation_preferences`, `test_preference_admission`, `test_preferences_cli`, `test_preferences_mcp` |
| doorway | `src/cloud_doorway.py`, `doorway_poll.py`, `owner_console.py` | `test_cloud_doorway`, `test_doorway_poll`, `test_owner_console` |
| console | `rust/relay/src/web/console/console.js`, `src/owner_console.py` | `test_owner_console`, `node --test rust/tests/*.test.cjs rust/relay/tests/*.test.cjs` |
| teams | `src/teams.py`, `team_execution.py`, `team_worktrees.py`, `team_wake.py`, `team_history.py` | `test_teams`, `test_team_api`, `test_team_execution_api`, `test_team_worktrees`, `test_team_wake`, `test_team_mcp` |
| delivery | `src/delivery.py`, `inbox_cli.py`, `mcp_server.py` | `test_delivery_api`, `test_inbox_clients`, `test_artifact_delivery`, `test_team_delivery` |
| workflows | `src/workflows.py` | `test_workflows` |
| history | `src/execution_history.py`, `conversation_history.py`, `history_cli.py` | `test_execution_history`, `test_conversation_history`, `test_history_api`, `test_history_clients` |
| updates | `src/safe_update.py`, `update_staging.py`, `update_transaction.py`, `release_identity.py`, `release_discovery.py` | `test_update_staging`, `test_update_transaction`, `test_update_activation`, `test_safe_update`, `test_release_discovery` |
| artifacts | `src/artifact_server.py`, `artifact_store.py`, `artifact_cli.py` | `test_artifacts`, `test_artifact_core`, `test_artifact_cli`, `test_artifact_web` |
| artifactd | `rust/` | `cargo test --locked --manifest-path rust/Cargo.toml`, `node --test rust/tests/*.test.cjs rust/relay/tests/*.test.cjs` for the pages in `rust/src/web/` |
| native relay | `rust/relay/` | `cargo test --locked --manifest-path rust/relay/Cargo.toml`, `python3 scripts/verify.py native`, `python3 scripts/ci_tests.py` |

The map names starting points. When a change spans a contract, test both sides.
For example, run `python3 scripts/verify.py core mcp` for a new task field, or `python3 scripts/verify.py delivery` for the unified owner inbox.
See [decisions](decisions.md), [doorway](cloud-doorway.md), [updates](safe-updater.md)
and [artifacts](artifacts.md) for the corresponding operational contracts.

## Before a PR

```sh
git diff --check
git diff --cached --check
python3 scripts/ci_tests.py
python3 scripts/python_suite.py
```

`python3 scripts/python_suite.py` is the parallel suite of the Python service.
Both use four processes by default. Use `--jobs 2` on constrained machines.
`python3 -m unittest discover -s test -p 'test_*.py'` is the serial equivalent.
Run `node --test rust/tests/*.test.cjs rust/relay/tests/*.test.cjs` with Node 20+ for the console and review pages.
On Python 3.12+ append to the serial command `--durations 15`
to investigate slow cases. Report failures and skips separately. The sandbox
cases in `test_readonly` and `test_queued_reload` require a Mac with sandbox-exec.
Linux skips them; a fully skipped selection fails.

PR checks run Ruff, `verify.py fast`, the page tests and the full Python
suite. To reproduce lint locally, install Ruff 0.12.12 and run
`ruff check src scripts test`. The rules catch undefined names, unused imports
and accidental redefinitions. There is no automatic formatting step.

Rust builds and runs without Python. The checkout-local target above
(`CARGO_TARGET_DIR=$PWD/rust/relay/target`) is the one the Python native checks
read, so build there before running them.
