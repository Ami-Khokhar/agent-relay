---
name: verify-work
description: Verify coding work in the Agent Relay repository and assess its product quality before delivery. Use when implementing or reviewing a Relay change.
---

# Verify Agent Relay work

Coding agents working in the Agent Relay repository can use this workflow for
their own changes and reviews. Scale the effort to
what could go wrong and the evidence already available. A small copy edit needs
less evidence than a migration or a change that can lose user data.

1. Derive observable acceptance criteria from the request, existing contracts
   and affected users. Include important behavior that must stay unchanged.
   Resolve material ambiguity when possible and state assumptions that remain.
2. Choose evidence for each claim based on its risk. Exercise the real user
   workflow through the public interface when practical, including relevant
   boundaries and failure paths. Use existing checks where they fit. Inspect
   the actual output and side effects instead of relying only on an exit code.
3. Decide expected results independently from the implementation, using the
   request, a documented contract, a known example or a trusted reference.
   Avoid treating the code under test as its own oracle. Where useful, use a
   negative control that deliberately breaks or omits the behavior and confirm
   the check fails for the intended reason. Run negative controls only on
   disposable copies without overwriting user changes. Rerun the check on the
   intended change afterward.
4. Confirm the evidence applies to the intended build, revision, configuration
   and state. Watch for stale processes, caches, fixtures and skipped checks.
   Use disposable data and safe boundaries. Do not trigger irreversible or
   external side effects without authorization.
5. Critique the result as a user would. Consider whether it solves the problem,
   whether the flow is understandable and consistent, and whether errors and
   edge cases leave the user able to proceed. Inspect a rendered interface when
   visual quality matters. Fix material problems within scope and repeat the
   relevant checks after each fix. For a review-only request, report findings
   instead of editing. A handoff should leave the intended Relay workflow usable,
   its errors actionable and any remaining limitations clear.
6. Report each material claim as verified, failed or unverified with concise
   evidence and its limits. State actual failures, skips, assumptions and
   unavailable environments. Do not turn a partial check into a broader claim.
   Stop when the evidence is sufficient for the risk and avoid redundant work.

For a delivery change, exercise sending, claiming and acknowledging a message
through the relevant public interface with disposable state. Restart the service
where persistence matters and check pending or leased messages are recovered as
the contract requires. For permission changes, check both an authorized action
and a denied action, including the denial reason and absence of side effects.
For documentation, follow the changed instructions against the current checkout.
If an environment is unavailable, mark the affected claim unverified and describe
any substitute evidence.

## Rust-first checks

For a Rust change, the closest Cargo test is the first step, before any Python
check. Neither crate has a library target, so unit tests run through the
binary target and integration tests through `tests/`:

```sh
export CARGO_TARGET_DIR="$PWD/rust/relay/target"   # checkout-local fresh binary
cargo test --locked --manifest-path rust/relay/Cargo.toml --bin agent-relay <name-substring>
cargo test --locked --manifest-path rust/relay/Cargo.toml --test <target> [<name-substring>]
cargo test --locked --manifest-path rust/Cargo.toml --bin artifactd <name-substring>
cargo test --locked --manifest-path rust/Cargo.toml --test cli [<name-substring>]
```

`--bin` / `--test` limits what Cargo compiles, and the substring filters by
test name. Widen to the whole crate suite before a PR, and for `build.rs`,
manifest or `Cargo.lock` changes. Full commands and the group map are in
[development](../../../docs/development.md).

For a CLI, API or service behavior change, also exercise the affected flow
against a freshly built Relay with disposable state: build into the
checkout-local target, run `serve` on a free loopback port with a temporary
home, registry, token file and state dir, and prove the fresh binary is the
one serving. `ps -o command= -p <pid>` must show
`rust/relay/target/debug/agent-relay serve`, and `GET /healthz` must report
`revision.commit` equal to `git rev-parse HEAD` on a clean Rust tree (`null`
when the watched Rust sources are dirty — say so in the report). Then submit
a task to a disposable `echo` agent and confirm its output contains your
marker, and confirm an unauthenticated request is refused. The full runnable
smoke, including cleanup and the macOS `TMPDIR` symlink fix, is in
[development](../../../docs/development.md#cli-api-and-service-changes-fresh-binary-disposable-state).
Never smoke against the installed service, its real state, or a stale binary
from `PATH`.

Python checks still apply when the change touches Python surfaces
(`python3 scripts/verify.py fast` plus the owning group), shared contracts
(the team schema snapshot `--check`), native parity/service behavior
(`python3 scripts/verify.py native`, `rust/relay/tests/parity.py`,
`rust/relay/tests/service.py` against the fresh binary), and the CI gates for
the touched paths. They are not the first step for a Rust-only internal change.

## Report evidence a reviewer can judge

For each check, report: the exact command, the observed behavior or output
(pass/fail counts, the marker output, the healthz commit), and every skip or
gap (platform limits, missing binary, unverified environment). Name the binary
path when a smoke is the evidence. Do not report a partial check as a broader
claim.

## Diagnose a failed check

- **Timeout.** A native or updater case hung on a child, port, or lease. Re-run
  the single test with `-k`, confirm no leftover `agent-relay` or Python server
  owns the port, and check `service.py` / `test_update.py` durations before
  raising a CI cap.
- **Assertion.** Read the first failing assertion and the public response or
  stored row. Compare with the contract in `docs/decisions.md` and the nearest
  test, not with a second implementation.
- **Missing binary.** `verify.py native` fails when
  `rust/relay/target/debug/agent-relay` is absent. Build with
  `CARGO_TARGET_DIR=$PWD/rust/relay/target cargo build --locked --manifest-path rust/relay/Cargo.toml`.
- **Live-lock collision.** `state_dir_locked` or a preferences PTY hang usually
  means a real relay or terminal is using the owner's state. Re-run with
  disposable `HOME` / state dirs; do not point tests at the installed service.
- **SQLite cannot open under `/var` (macOS).** Database-open errors from
  a disposable state dir usually mean the path crosses the `/var` symlink and
  SQLite `NOFOLLOW` opens refuse it. Resolve `TMPDIR` with `pwd -P` (or use
  `/private/tmp`) and create the smoke dir under the resolved path.
- **Server refuses to start in a team/worker shell.** `serve` is owner-only.
  Strip `AGENT_RELAY_TEAM_TOKEN`, `AGENT_RELAY_WORKER_TOKEN`,
  `AGENT_RELAY_PARENT_TASK_ID`, inherited `AGENT_RELAY_TOKEN`/`AGENT_RELAY_URL`,
  and point `AGENT_RELAY_TOKEN_FILE` at the disposable dir.

Compare behavior with the Python reference and its relevant tests when changing
a Rust counterpart. Inspect differences against the documented contract rather
than assuming either implementation is correct.

For Relay changes to manual Doorway approval or claims, also consult
[verify-doorway-claims](../verify-doorway-claims/SKILL.md). For Relay addressed
message delivery, claims or acknowledgments, consult
[verify-message-delivery](../verify-message-delivery/SKILL.md).
