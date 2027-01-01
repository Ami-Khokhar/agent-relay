# Writing a regression test

Run from the repository root with `python3 scripts/verify.py test/test_FILE.py -k NAME`.
Use unittest discovery for the full suite. An unrelated installed package can
shadow `test` when using dotted imports.

- Start with a valid request. Change one condition and assert the particular
  refusal and absence of side effects. Make sure earlier guards still pass.
- Reuse `relay_helpers.Relay` for loopback integration, and `Relay` from
  `rust/relay/tests/helper.py` for the Rust relay. Register cleanup
  immediately. Use temporary state, synthetic credentials and fake provider
  transports. Never use the developer's agent registry or live accounts.
- Use bounded readiness signals instead of fixed delays for ordering. Keep
  real deadline tests where elapsed time is the behavior under test.
- Restore globals and environment changes. Isolate process-wide file masks in
  child processes.
- Report skipped cases. A Linux refusal test cannot validate Mac containment.
