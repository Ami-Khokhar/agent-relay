# Working on Agent Relay

Use the checkout's Python 3.9+ from the root. Normal runtime and Python tests
use the standard library. Integration tests need Git, temporary files, child
processes and loopback sockets. Use synthetic fixtures and leave installed
services alone.

Use [verify-work](../.agents/skills/verify-work/SKILL.md) to check the
requested outcome and product quality before delivery.

## First feedback

```sh
python3 scripts/verify.py fast
python3 scripts/verify.py test/test_native_worker.py -k queued_registry
python3 scripts/verify.py src/funnel_doorway.py
python3 scripts/verify.py native
```

The first command checks Python syntax against the minimum grammar, confirms
agent docs and skills still name live paths and symbols, checks the native team
schema snapshot, and runs small tests of policy and pinning. The second selects
a case by substring.
The third runs the whole doorway group. `native` needs a checkout-local debug
binary and runs a short parity/service smoke; `-k` selects one native case.
Combine Python groups and paths in one call. For manual approval changes, run
the [bounded claim check](../.agents/skills/verify-doorway-claims/SKILL.md). For
inbox, claim, lease or acknowledgement changes, run the
[message delivery model](../.agents/skills/verify-message-delivery/SKILL.md).
Unknown targets, an empty selection and a fully skipped selection fail. Choose
a test file directly for shared helpers and cross-cutting changes.

## Where to start

| Group | Implementation | Useful tests |
|---|---|---|
| core | `src/server.py`, `cli.py`, `pressure.py`, `relay_status.py`, `named_sessions.py` | `test_relay`, `test_queued_reload`, `test_readonly`, `test_worker_lineage`, `test_relay_status`, `test_security`, `test_preference_admission`, `test_named_sessions` |
| mcp | `src/mcp_server.py`, `mcp_skills.py`, `feedback.py` | `test_mcp`, `test_mcp_skills`, `test_e2e`, `test_preferences_mcp`, `test_skill` |
| preferences | `src/delegation_preferences.py`, `preferences_cli.py` | `test_delegation_preferences`, `test_preference_admission`, `test_preferences_cli`, `test_preferences_mcp` |
| doorway | `src/funnel_doorway.py`, `doorway_edge.py`, `doorway_jev.py`, `doorway_poll.py`, `cloud_doorway.py`, `native_worker.py`, `owner_console.py` | `test_screened_intake`, `test_doorway_edge`, `test_doorway_poll`, `test_doorway_claims`, `test_cloud_doorway`, `test_native_worker`, `test_owner_console`, `test_funnel_mcp_probe` |
| console | `src/console/console.js`, `src/owner_console.py` | `test_owner_console`; overlay JS is `node test/overlay.test.cjs` |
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
python3 scripts/ci_tests.py
```

`python3 scripts/ci_tests.py` is the parallel full Python suite. It uses four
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

Build the native relay into the checkout target the Python tests read:

```sh
export CARGO_TARGET_DIR="$PWD/rust/relay/target"
cargo test --locked --manifest-path rust/relay/Cargo.toml
python3 scripts/verify.py native
python3 rust/relay/tests/parity.py
python3 rust/relay/tests/service.py
```

The separate Rust artifact daemon lives under `rust/`. With Cargo installed,
use `cargo test --locked --manifest-path rust/Cargo.toml`. Cargo may download
locked dependencies on first use. After changing Python team MCP tool
definitions, run `python3 scripts/generate_team_schemas.py` and commit the
native snapshot. `--check` fails when the snapshot is stale. Rust builds and
runs without Python.

## Track first-round review results

For an optional read-only sample, use an authenticated GitHub CLI or pipe
an existing export of the same shape into the script.

```sh
gh pr list --state all --limit 30 --json comments | python3 scripts/review_metrics.py
```

The percentage is first-round MERGE decisions divided by PRs with a known
round-one GitHub Actions decision. CHANGES and HUMAN are counted separately.
Missing, truncated or unavailable round-one records count as unknown. A
later successful revision cannot replace the first verdict. Compare similar
PR cohorts and inspect actual findings before attributing changes to agent
quality. The script performs no network calls or model inference.
