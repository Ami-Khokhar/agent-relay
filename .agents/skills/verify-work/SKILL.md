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

Use the repository's existing checks where relevant. From the checkout root,
`python3 scripts/verify.py fast` gives quick feedback and
`python3 scripts/verify.py delivery` runs the delivery group. Select other groups
or a test file for the affected behavior as described in
[development](../../../docs/development.md). For the Rust artifact service,
run `cargo test --locked --manifest-path rust/Cargo.toml`. For the native Relay,
use the checkout-local target so the reference checks exercise the fresh binary
at `rust/relay/target/debug/agent-relay`. Warm native smoke is
`python3 scripts/verify.py native`.

```sh
( set -e
  export CARGO_TARGET_DIR="$PWD/rust/relay/target"
  cargo test --locked --manifest-path rust/relay/Cargo.toml
  python3 scripts/verify.py native
  python3 rust/relay/tests/parity.py
  python3 rust/relay/tests/service.py
)
```

Disposable native daemon (loopback only, temporary state):

```sh
export CARGO_TARGET_DIR="$PWD/rust/relay/target"
cargo build --locked --manifest-path rust/relay/Cargo.toml
RELAY_DIR=$(mktemp -d)
chmod 700 "$RELAY_DIR"
RELAY_TOKEN=$(openssl rand -hex 32)
printf '%s\n' '{"agents":[{"id":"echo","command":"/bin/echo"}]}' > "$RELAY_DIR/agents.json"
AGENT_RELAY_HOST=127.0.0.1 AGENT_RELAY_PORT=43125 \
AGENT_RELAY_TOKEN="$RELAY_TOKEN" AGENT_RELAY_AGENTS_FILE="$RELAY_DIR/agents.json" \
AGENT_RELAY_STATE_DIR="$RELAY_DIR/state" \
rust/relay/target/debug/agent-relay serve
```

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

Compare behavior with the Python reference and its relevant tests when changing
a Rust counterpart. Inspect differences against the documented contract rather
than assuming either implementation is correct.

For Relay changes to manual Doorway approval or claims, also consult
[verify-doorway-claims](../verify-doorway-claims/SKILL.md). For Relay addressed
message delivery, claims or acknowledgments, consult
[verify-message-delivery](../verify-message-delivery/SKILL.md).
