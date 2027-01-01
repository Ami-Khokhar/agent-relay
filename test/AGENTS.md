# Writing a regression test

Run from the repository root with `python3 scripts/verify.py test/test_FILE.py -k NAME`.
Run the full suite with `python3 scripts/ci_tests.py`, or one process at a time
with `python3 -m unittest`. Set no variable first: [run_env.py](run_env.py) gives
each run a private home and temp folder and removes the Relay variables.

- Start with a valid request. Change one condition and assert the particular
  refusal and absence of side effects. Make sure earlier guards still pass.
- Reuse `relay_helpers.Relay` for loopback integration and register cleanup
  immediately. Use temporary state, synthetic credentials and fake provider
  transports. Never use the developer's agent registry or live accounts.
- Use bounded readiness signals instead of fixed delays for ordering. Keep
  real deadline tests where elapsed time is the behavior under test.
- Restore globals and environment changes. Isolate process-wide file masks in
  child processes.
- Report skipped cases. A Linux refusal test cannot validate Mac containment.
