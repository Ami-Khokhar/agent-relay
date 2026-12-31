# Continue issue #895

Start at checkpoint/895-isolated-handoff (tested code a1b5c3c). This includes #915, #916 and #917 via #918 plus six follow-up commits. Use one integration path. Do not merge the stack twice or merge the older #918 as-is.

Relay preserves a saved point and enforces who can continue. The lead requests a handoff. The owner approves a different agent by default. Restore into a separate managed worktree. Leave the original workspace alone. A snapshot cannot undo external actions. Do not infer a stall or replay a potentially live execution.

The follow-ups guard ordinary resume of isolated successors and restore original authority atomically on definite queue refusal. Review rust/relay/src/team_handoff.rs, team_handoff_rules.rs, team_resume.rs and team_recovery.rs alongside rust/relay/tests/checkpoint_handoff.rs.

Local Linux result at a1b5c3c was 506 passed, zero failed with
`cargo test --locked --manifest-path rust/relay/Cargo.toml --no-fail-fast -- --test-threads=2`.

Before integration

1. Verify a repeated approval after refusal cannot dispatch twice. Verify a crash between recording a successor and submitting it leaves an interrupted attempt for explicit recovery.
2. Prove remembered permission works on a second eligible request and rejects changed workspace or agent scope. Keep one-time consent as the default.
3. Run python3 scripts/generate_team_schemas.py --check and python3 scripts/verify.py fast. Reconcile the failed Rust check on #918 and run CI on the exact final tree. Split oversized consent changes if landing separately.
