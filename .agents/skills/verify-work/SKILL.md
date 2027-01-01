---
name: verify-work
description: Verify coding work in the Agent Relay repository before delivery. Use when implementing or reviewing a Relay change.
---

# Verify Agent Relay work

A change is verified when every row that it touches is proven on the build you ship.

## The states of a task

| State | Event | Next state | Must always hold | Proven by |
|---|---|---|---|---|
| none | the same request comes twice | one task | the second answer is the first task | `test_echo_and_idempotency` |
| queued | a slot is free | running | the oldest starts first | `test_fifo_and_cancel_running` |
| queued | the owner's limit is reached | queued | no task starts above the limit | `test_python_preferences_enforce_timeout_and_concurrency` |
| queued | its parent is cancelled | cancelled | it never starts | `drain_cancels_queued_child_of_cancelled_parent_without_starting_it` |
| queued | its agent can no longer run it | failed | it never starts, and it says why | `a_queued_read_only_task_is_not_run_once_a_reload_drops_the_profile` |
| running | the worker ends | completed or failed | its output is kept | `output_survives_a_descendant_that_keeps_the_pipes_open` |
| running | the time is up | timed_out | the process is stopped at once | `timeout_kills_process` |
| running | cancel | cancelled | a late result changes nothing | `test_cancel_branch_cancels_descendants_not_sibling` |
| queued or running | Relay restarts | interrupted | the sender is told once | `startup_records_interrupted_outcomes_once` |
| finished | cancel | the same | the result and the end time stay | `test_cancel_branch_cancels_descendants_not_sibling` |

Messages and Doorway claims have their own states. Use
[verify-message-delivery](../verify-message-delivery/SKILL.md) and
[verify-doorway-claims](../verify-doorway-claims/SKILL.md).

## Before you say done

1. **Find your rows.** New behavior gets a new row first. If the change is not about states, such
   as a limit, an order, a permission or a platform, write the rule in one sentence and treat it as a row.
2. **Take the expected result from outside the code:** the issue, [STANDARD.md](../../../STANDARD.md)
   or the [decisions](../../../docs/decisions.md). Never copy what the code returns.
3. **Break the code for each row.** If a test fails, add none. If no test fails, look for a second
   guard that hides the break, then strengthen the nearest test or write one. A test that no break
   needs can go.
4. **Use it for real.** Run the fresh build with [disposable state](../../../docs/development.md).
   Then stop the worker, restart Relay or send the same request twice.
5. **Ask a second reader** when the change can lose work, leave something running or widen access.
   Give them the change and the rows, and not your conclusion.
6. **Report each row** as verified, failed or not checked, with the command and what you saw.

## When you find a problem

- **Fix it** when you can reproduce it, and it breaks a row, STANDARD.md or a decision. Otherwise
  report it as a known limit.
- **Guard it once,** with the strongest thing that fits: a design in which it cannot happen, or else
  one test. Add a check for a whole kind of mistake when that kind has come back, and when the check
  is fast and gives no false alarms.

`python3 scripts/verify.py fast` fails when a test in the table no longer exists.
