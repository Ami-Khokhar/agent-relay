# Delegation preferences

Handle small, clear requests directly without extra policy or worker calls unless the user asks for delegation. Otherwise delegate when a specialist, independent review, or parallel work can materially improve the result. Avoid duplicating work already done by the parent. Keep the parent responsible for integrating and checking worker results.

Before planning delegation, read MCP `get_delegation_policy` and `get_usage`. Honor the owner's `guidance`. `explicit` means delegate only when asked, `balanced` means delegate when it adds clear value, and `proactive` means look for useful parallel or specialist work. Check `list_agents` for valid IDs. Use a configured `routing` agent ID for its `light`, `scoped`, or `review` tier when suitable.

## Profiles

| Profile | Mode | Concurrent work | Tasks per tree | Nested depth | Timeout | Retries | Reviewers |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Conservative | explicit | 1 | 2 | 0 | 5 min | 0 | 0 |
| Medium (default) | balanced | 3 | 6 | 1 | 15 min | 1 | 1 |
| Aggressive | proactive | 6 | 15 | 2 | 30 min | 2 | 2 |

Routing, retries, and reviewer counts are advisory planning hints. Submitted task timeouts and the tracked concurrency, depth, and per-tree descendant-task caps are enforced. Host limits can be lower. There are no provider billing or dollar limits. A worker credential binds a submission to its live parent, so worker callers cannot omit lineage or start an untracked root. Child tasks can be followed through their parent, root task, and session grouping.

Settings layer global, workspace, session, then task. Workspace scope is the absolute, canonical workspace path, including the selected subdirectory. Session and task settings expire 24 hours after they are written. Explicit global numeric values cap narrower scopes. Applying a profile resets its numeric and mode values. Set routing separately.

## Task notification modes

On the native relay, a delegator may pass `notify` with `delegate` or `POST /v1/tasks` to choose when that task alerts its delegator: `automatic`, `silent`, `completion`, `failure`, `attention`, or `all`. The owner may set the same values as the `notificationMode` preference at any scope. The task stores the intersection of the two as its effective `notify`: the owner setting can only narrow the delegator's choice, and disjoint choices (for example `completion` against a `failure` policy) resolve to `silent`.

| Mode | Completed | Failed, timed out or interrupted | Cancelled |
| --- | --- | --- | --- |
| `automatic` | alerts unless the owner policy narrows it | alerts unless the owner policy narrows it | alerts unless the owner policy narrows it |
| `silent` | — | — | — |
| `completion` | alerts | — | — |
| `failure` | — | alerts | — |
| `attention` | — | alerts | alerts |
| `all` | alerts | alerts | alerts |

### Storage and rollback compatibility for `notificationMode`

`notificationMode` is native-only, so it is never written to the shared preference file (`delegation.json`, or `$AGENT_RELAY_PREFERENCES_FILE`). Prior Python installations reject unknown preference fields, and they cannot receive a parser change, so a Rust write that left `notificationMode` in the shared file would break rollback to Python. Instead the native relay stores native-only fields in a sibling file: `delegation.native.json` next to the shared file (for a custom shared path `foo.json`, `foo.native.json`; for a path without `.json`, `.native.json` is appended). Its layout is `{"version":1,"policies":{scope:{"changes":{"notificationMode":mode},"expiresAt":...}},"proposals":[full proposals whose changes contain notificationMode]}`. The merged Rust view overlays the native sibling on the shared file. The shared file keeps the only `revision`; scopes, the 24-hour session/task expiry, and precedence (global, workspace, session, task; explicit global numbers cap narrower scopes) are unchanged. A merged policy's expiry is the earlier of the shared and native non-null expiries, so an expired native mode is never resurrected by a later shared-only write. Proposals are deduplicated by ID (native wins) and ordered by their `at` timestamp.

Both files are owner-private: directories are created mode `0700` where the writer creates them, and files are written `0600`. Writers (native and current Python) serialize on the existing shared `<shared>.lock` flock, write each file to a same-directory temporary, `fsync` it, and `rename` it over the target. The native sibling is written first, then the shared file. A crash between the renames leaves the native copy plus a legacy shared file still containing `notificationMode`; merged reads deduplicate that state (native wins, no data lost) and the next writer re-cleans the shared file. A crash during a temporary write leaves the previous files intact. Readers tolerate a legacy shared file: the native relay migrates it under the lock on read (best effort) and on every write, and current Python tolerates a stored valid `notificationMode` while reading, strips it from its effective view, and moves it to the sibling on its next write. An invalid stored mode, a malformed file, or any other unknown field is still rejected by both runtimes; new Python input still cannot set `notificationMode` at all.

Proposals containing `notificationMode` are stored whole in the native sibling. The native relay lists, previews, approves, and dismisses them in the merged view, with the usual staleness rule. Python never sees a proposal already moved to the sibling, so it cannot approve one; a legacy proposal still in the shared file is listed by Python, approving or previewing it is rejected, and dismissing it succeeds and preserves the record (moved to the sibling). History details are not validated by Python and stay in the shared file as before. Residual risk: an old Python runtime can modify or reset shared fields on a scope that also has a native mode — modification preserves the mode, but resetting that scope in old Python removes only the shared fields, so the native mode survives until a native or current-Python reset removes it. Concurrent old-Python and native writers are serialized by the same lock, but neither can make the other's rename order atomic across both files beyond the recovery rule above.

With neither a requested mode nor an owner policy, `automatic` is `all`, preserving the earlier behavior. Queued and running states never alert; they remain pull-only through task reads. Alerts cover the native outcome inbox (`GET /v1/outcomes`, which returns only alerting outcomes with their effective `notify`) and MCP task resource subscription updates. Every outcome is still persisted, and a suppressed task stays retrievable through `get_task`, `list_tasks`, and task history. An invalid `notify` is rejected with `400 invalid_notify` before a task is created, and an invalid stored `notificationMode` rejects submissions. Tasks recorded before modes existed alert as `all`. The Python relay has no `notify` field or outcomes route, so omit `notify` there. A notification is a hint to read the task. It starts no model turn and steers none.

## Team recovery policy (`recovery`)

Native-only, stored in the sibling file like `notificationMode` (never in the shared file Python may reject). Set it with the owner preference `set` path/CLI, e.g. `recovery = {"mode":"fallback","maxRetries":2,"fallbackAgents":["alt","reviewer"]}`. Defaults in the resolved view: `{"mode":"ask","maxRetries":1,"fallbackAgents":[]}`. Limits: `mode` is `ask`, `same_agent_retry`, or `fallback`; `maxRetries` is an integer `0..3`; `fallbackAgents` is at most 10 distinct nonempty agent or participant IDs, in owner-chosen order. Stricterness ranks `ask` > `same_agent_retry` > `fallback`. Agent `propose` calls are denied when they loosen this policy (less strict mode, higher `maxRetries`, or adding/reordering fallbacks); only the owner's `set` may widen it. See `docs/team-recovery.md` for the recovery endpoints and gates.

Recovery consent (#895) sits on top of this policy. A settled attempt records one offer distinguishing `confirmed_failure`, `lost_contact`, and `cancelled`; the lead (when available and active) or otherwise the owner inbox is notified exactly once. The owner may `continue_once` (one attempt, no rule), `remember_fallback` (echo the exact `{workspace, sourceAgent, failureReason, replacementAgent}` scope; the rule is saved only on an exact match and only after the target validates), or `pause` an offer. A remembered rule reapplies automatically on restart only on an exact workspace/source/failure match after full revalidation; any failed check pauses the offer instead of substituting another agent. Editing successors stay in the same worktree and require verified local process evidence that the prior writer stopped; an owner-asserted stop alone never suffices for editing work.

## Alert urgency and batches

On the native relay, `delegate` and `POST /v1/tasks` also accept `urgency`: `routine` (default) or `urgent`. Urgency never widens `notify`: it only skips the batching wait, and only for outcomes the effective mode selects, so a silent effective mode stays silent. `GET /v1/alerts` returns immediate urgent outcomes plus ready routine summaries for the authenticated delegator. Routine outcomes batch per recipient in 60-second windows anchored at the earliest pending outcome's `finishedAt`; the response reports `pendingRoutine` until a window closes, and urgent outcomes never appear in a later batch. Reading alerts is a hint to read the task through `get_task` or `/v1/outcomes`; it starts no model turn and steers none. Omit `urgency` on the Python relay.

## Owner control

Agents may read settings and propose a change, but cannot approve or apply it. Propose only for a concrete recurring problem and explain the tradeoff. The owner reviews proposals with `agent-relay preferences proposals`, then approves or dismisses them in an interactive terminal. Any policy change makes pending proposals stale. Direct CLI changes also require an interactive terminal and typing `yes`.

The CLI supports `agent-relay preferences show`, `wizard`, `set FIELD VALUE`, `reset`, `proposals`, `approve ID`, `dismiss ID`, and `history`. `show`, `set`, and `reset` accept `--workspace`, `--session`, or `--task`. Values for `set` use JSON for numbers and objects, such as `agent-relay preferences set concurrency 2` or `agent-relay preferences set routing '{"review":"codex"}'`. The private store defaults to `~/.config/agent-relay/delegation.json` and can be moved with `AGENT_RELAY_PREFERENCES_FILE`.

The HTTP API exposes `GET /v1/delegation/policy`, `GET /v1/delegation/usage`, `POST /v1/delegation/proposals`, and `GET /v1/delegation/history`. Policy and usage accept one `workspace`, `sessionId`, or `taskId` scope. History is global. Every `/v1/` request needs the relay bearer token. A proposal records a suggestion and does not apply it.

## Worker delegation access

For ordinary local `command` and `stdio` workers, Relay injects a short lived `AGENT_RELAY_WORKER_TOKEN` and the local `AGENT_RELAY_URL`. The token is bound to that running task. Its MCP surface is limited to `list_agents`, `delegate`, `get_task`, `list_tasks`, `wait_task`, `cancel_task`, `get_usage`, and `get_delegation_policy`. Task reads and cancellation are limited to direct children. A new submission is automatically attached to the live parent task, and a caller cannot substitute another parent. Policy and usage are resolved for the worker's own task scope. A finished or cancelled parent loses its credential authority.

The existing `delegateTo`, cycle, depth, concurrency, and descendant task budget checks still apply. The worker cannot escape these limits by omitting lineage because the relay derives the parent from its credential. Host limits may reduce configured budgets. `http` adapters receive the task prompt at their configured endpoint and do not receive this local credential or MCP channel.

This scopes access through Relay's API. It does not create an OS security boundary: local workers run as the relay owner's OS user and can access files and credentials available to that user, including the owner token file if permissions permit. A malicious worker with the same OS identity could bypass the worker API by reading that file. Use trusted workers, a separate OS account or a container when workers need isolation. Delegation preferences and budgets constrain authorized Relay requests, not arbitrary local processes.
