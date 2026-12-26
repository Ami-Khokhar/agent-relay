---
name: verify-doorway-claims
description: Check manual Funnel Doorway dispatch safety when changing job approval, SQLite claims, expiry, key revocation, denial or retry behavior.
---

# Verify manual Doorway claims

A valid manual approval of an eligible job must dispatch once, after committing
the claim. A lost reply must never make that job dispatchable again. A duplicate
could repeat a worker's side effects even when the owner saw no reply.

Run from the repository root with CPython 3.9+ (CI `fast` uses 3.9; a 3.12
reference run used SQLite 3.53.1). No package install, live Relay or credentials
are required.

```sh
python3 -m unittest discover -s test -p test_doorway_claims.py -f
```

One passing unittest covers 258 nonempty sequences of length one through three
over approve, lost reply, deny, revoke, wrong digest and expiry. Each sequence
starts with a fresh in-memory SQLite database, one connector, one fixed profile
and one pending job. Expiry advances time to the exact deadline. Lost reply
returns an empty response after recording the outbound call. Only that call
is simulated. The independent oracle names the expected refusal and counts the
expected calls at every prefix. Deny, expiry and a dispatch settle the job. A
revoke ends the key, so a later approval is refused as `unauthorized`. A wrong
digest changes nothing.

## Coverage and synchronization

Last reviewed at `306df37341fe0e3c8aff6ea180843813b292a2dc`.
Compare the working tree before relying on this result.

```sh
git diff 306df37341fe0e3c8aff6ea180843813b292a2dc -- src/funnel_doorway.py
```

In `src/funnel_doorway.py`, trace `issue`, `authenticate`, and `dispatch_tool`
through `inspect_job` and `approval_view`. Check that `approve` still checks
`scoped`, expiry and the digest inside `transaction` and commits before Relay.
Compare `deny` and `revoke` with the actions in `test/test_doorway_claims.py`.
The histories serialize complete calls. They cover neither concurrent overlap
during a call nor process crashes, disk durability, screened or automatic jobs,
multiple principals, worker execution or longer histories.

## Investigate a failure

Read the first failing history left to right. For example, revoke then approve
means a previously issued approval reached Relay after key revocation. Check
the real job state, current authorization rules and call boundary. If the
contract still holds, keep the counterexample and report the broken guard.
For an intentional contract change, update the oracle, actions, bounds and
documentation together. Never discard a failing history just to pass.

In a disposable worktree remove the pending-status check in `inspect_job`
while retaining expiry. Run the command and expect approve then approve to
dispatch twice. Drop the scratch edit and rerun. Advance both commit references
only after comparing the production code, confirming the bound still describes
it and observing both failure and recovery. Revisit the 258-sequence bound after
any change to approve, deny, revoke, expiry, or digest checks.
