# Delegation preferences

Handle small, clear requests directly without extra policy or worker calls unless the user asks for delegation. Otherwise delegate when a specialist, independent review, or parallel work can materially improve the result. Avoid duplicating work already done by the parent. Keep the parent responsible for integrating and checking worker results.

Before planning delegation, read MCP `get_delegation_policy` and `get_usage`. Honor the owner's `guidance`. `explicit` means delegate only when asked, `balanced` means delegate when it adds clear value, and `proactive` means look for useful parallel or specialist work. Check `list_agents` for valid IDs. Use a configured `routing` agent ID for its `light`, `scoped`, or `review` tier when suitable.

## Profiles

| Profile | Mode | Concurrent work | Tasks per tree | Nested depth | Timeout | Retries | Reviewers |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Conservative | explicit | 1 | 2 | 0 | 5 min | 0 | 0 |
| Medium (default) | balanced | 3 | 6 | 1 | 15 min | 1 | 1 |
| Aggressive | proactive | 6 | 15 | 2 | 30 min | 2 | 2 |

Routing, retries, and reviewer counts are advisory planning hints. Submitted task timeouts and the tracked concurrency, depth, and per-tree descendant-task caps are enforced. Host limits can be lower. There are no provider billing or dollar limits. Never evade an exhausted descendant-task budget by omitting `parentTaskId` or starting a new root.

Settings layer global, workspace, session, then task. Workspace scope is the absolute, canonical workspace path, including the selected subdirectory. Session and task settings expire 24 hours after they are written. Explicit global numeric values cap narrower scopes. Applying a profile resets its numeric and mode values. Set routing separately.

## Owner control

Agents may read settings and propose a change, but cannot approve or apply it. Propose only for a concrete recurring problem and explain the tradeoff. The owner reviews proposals with `agent-relay preferences proposals`, then approves or dismisses them in an interactive terminal. Any policy change makes pending proposals stale. Direct CLI changes also require an interactive terminal and typing `yes`.

The CLI supports `agent-relay preferences show`, `wizard`, `set FIELD VALUE`, `reset`, `proposals`, `approve ID`, `dismiss ID`, and `history`. `show`, `set`, and `reset` accept `--workspace`, `--session`, or `--task`. Values for `set` use JSON for numbers and objects, such as `agent-relay preferences set concurrency 2` or `agent-relay preferences set routing '{"review":"codex"}'`. The private store defaults to `~/.config/agent-relay/delegation.json` and can be moved with `AGENT_RELAY_PREFERENCES_FILE`.

The HTTP API exposes `GET /v1/delegation/policy`, `GET /v1/delegation/usage`, `POST /v1/delegation/proposals`, and `GET /v1/delegation/history`. Policy and usage accept one `workspace`, `sessionId`, or `taskId` scope. History is global. Every `/v1/` request needs the relay bearer token. A proposal records a suggestion and does not apply it.

Delegation lineage and usage are cooperative controls, not a security boundary. Workers run as the relay's OS user and can omit or choose `parentTaskId`. Use adapter sandboxing or withhold relay access when a worker must not delegate.
