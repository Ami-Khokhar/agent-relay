# Remote MCP access for cloud agents

Status: design agreed, nothing built. Supersedes the option list in issue #447. The
communication question in #446 stays open and is out of scope here.

## Goal

A cloud agent, whose harness runs in a vendor cloud, can use the agents on this machine:

- see the roster,
- submit work to one allowlisted agent,
- read the status and the answer,
- and take a follow-up when a local agent asks a question.

The relay stays the hub on this machine. Local harnesses keep the stdio path they use today.

## Non-goals

- A conversation channel. Submissions are request and response, not chat. See #446.
- A resident agent process. Continuity comes from resuming a harness session.
- An OAuth authorization server. v1 authenticates with a per-client bearer token, which both
  vendors document as an accepted sign-in method.
- Writing into a session the owner is typing into. The relay starts processes, it never
  attaches to one.
- Multi-tenant hosting. One operator, one machine, one principal per client.

## Shape

```
cloud agent (vendor cloud)
   |  HTTPS 443, POST /mcp, Authorization: Bearer <principal token>
   v
relay edge (Tailscale Funnel, or cloudflared named tunnel)
   |  outbound connection opened by this Mac, no inbound port
   v
agent-relay 127.0.0.1:43124
   |- /mcp                  principal-scoped MCP over Streamable HTTP  <- new
   |- /v1/*                 owner token, loopback only                  (unchanged)
   |- /board/               approval surface, loopback only             (extended)
   +- stdio MCP server      local harnesses                             (unchanged)
```

Only `/mcp` is published by the edge. `/v1/`, `/board/` and the artifact service stay on
loopback.

## Components

| Piece | Where | Status |
| --- | --- | --- |
| MCP tool table and dispatch | `src/mcp_server.py` | exists, stdio only |
| Streamable HTTP transport at `/mcp` | `src/server.py` handler, reusing the tool table | new |
| Request auth | `_authorized` at `src/server.py:2742` | extend with principals |
| Task store | `TASKS` dict and `LOCK`, `src/server.py:222-226` | extend with 4 fields |
| Status set | `STATUSES`, `src/server.py:66` | extend with 3 statuses |
| Agent invocation | `_run_task` and the adapter paths | unchanged |
| Session resume | registry `resume` field, new | new |
| Approval journal | `STATE_DIR/remote/approvals.jsonl` | new |
| Approval UI | `src/server.py` `/board/` assets | extend |
| Client setup docs | `skills/agent-relay/scripts/setup.sh`, `README.md` | extend |

## Wire contract

The tool list a principal sees is the intersection of its allowlist and the tools that are
safe without owner authority:

| Tool | Principal behaviour |
| --- | --- |
| `list_agents` | filtered to the principal's `agents` |
| `delegate` | agent must be allowlisted, task lands in `pending_approval` |
| `get_task` | only a task this principal submitted, else `task_not_visible` |
| `wait_task` | same visibility rule, bounded wait as today |
| `cancel_task` | only this principal's own tasks |

Not exposed to principals: `run_workflow`, `cancel_workflow`, `resume_workflow`,
`prepare_feedback`, `check_updates`, `get_pressure`, and every team tool.

`delegate` accepts two new optional fields:

- `replyTo`: the id of a task that ended in `needs_input`. The new task inherits that task's
  `sessionId` and `agentId` unless given.
- `sessionId`: still accepted, still passed to the agent as `A2A_SESSION_ID`.

Error codes, so a refusal is never a generic 401:

| Code | When |
| --- | --- |
| `unknown_principal` | token matches no entry |
| `agent_not_allowed` | agent missing from the principal's list |
| `tool_not_allowed` | tool outside the principal's list |
| `approval_denied` | owner denied the submission |
| `task_not_visible` | taskId belongs to another principal, or to the owner |
| `principal_budget` | per-hour task budget or concurrency share reached |

## State

Principal record, at `~/.config/agent-relay/principals.json`, mode 0600, hashed tokens only:

```json
{"principals": [
  {"id": "claude-cowork", "tokenSha256": "…", "agents": ["pi", "codex-review"],
   "tools": ["list_agents", "delegate", "get_task", "wait_task"],
   "maxConcurrent": 1, "maxTasksPerHour": 20, "createdAt": "…"}
]}
```

It follows `TEAM_CREDENTIALS` (`src/server.py:2174`), which already stores tokens hashed and
never in clear text.

Task fields added: `principal`, `approval` (`pending` or `approved` or `denied`), `question`,
`replyTo`. Statuses added: `pending_approval`, `needs_input`, `denied`. The task store is
memory only, so the approval journal is the durable record. `src/mcp_server.py` keeps its own
`STATUSES` tuple for reply validation and must gain the same three, or a status filter will
quietly drop them. It is append-only JSONL, replayed
at startup, and a `pending_approval` entry replayed after a restart stays pending rather than
starting work.

## Flows

**Submit.** `delegate` from a principal: check principal, tool, agent, budget and `requestId`
scope, create the task in `pending_approval`, append the journal record, notify, return
`{taskId, status: "pending_approval"}`. No process starts.

**Approve.** `relay approve <taskId>` from the owner, or the button on `/board/`. The task
moves to `queued` and the normal dispatch path runs. `relay deny <taskId> [reason]` moves it
to `denied` with the reason in `error`.

**Poll.** `get_task` returns the state and, when terminal, `output` and `error`. `wait_task`
holds up to `maxWaitMs`, clamped as today, and returns `waitExpired` when the work is still
running.

**Needs input.** A local agent ends with `needs_input` and a `question` field. The cloud agent
submits again with `replyTo` and the same agent, and the new task resumes the harness session.
The task does not resume. The session does.

**Restart.** The journal replays. Pending approvals stay pending. Running tasks are marked
interrupted exactly as they are today.

## Session resume

Continuity needs the harness to accept a session id. The registry gains one optional field:

```json
{"id": "codex-review", "command": "codex", "resume": {"args": ["exec", "resume", "{sessionId}"]}}
```

When a task carries a `sessionId` and the agent declares `resume`, the relay runs the resume
args, with `{sessionId}` substituted, and otherwise the normal command. An agent without
`resume` gets `A2A_SESSION_ID` in its environment only, which is the current behaviour.

## Security

- The principal token travels in an `Authorization: Bearer` header, never in a URL.
- The edge publishes `/mcp` and nothing else, by path rule.
- Anthropic publishes connector IP ranges, so the edge can allowlist them as a second gate.
- Default deny: no agent, no tool, no submission without a grant.
- Every submission starts no process until the owner approves it. This is the control the
  token cannot replace.
- Per-principal concurrency share and hourly budget, separate from `MAX_TASKS`.
- `cwd` is visible to the principal that submitted the task. Say so in the docs; a hidden
  working directory is not a security boundary.
- Revocation is a principals file edit. State it in the docs, and test it without a restart.

## Failure modes

| Failure | Behaviour |
| --- | --- |
| Mac asleep or tunnel down | edge returns a connection error, the vendor client sees a failed tool call |
| relay restarted | approvals replay, running tasks interrupted |
| token leaked | limited to one principal's agents and tools, and every submission still needs approval |
| cloud agent polls hard | `wait_task` costs one call per bound, the hourly budget caps the rest |
| vendor changes its requirements | the contract is MCP over HTTP, so a new client is a config change, not code |

## Build order

| Phase | Work | Estimate |
| --- | --- | --- |
| 0 | Gate: Cowork local MCP test, then a throwaway `/mcp` reached by one Claude connector and Codex CLI | 1 hour |
| 1 | Streamable HTTP transport at `/mcp`, stdio untouched, request bounds shared with the API | 1.5 days |
| 2 | Principals: file, hashed tokens, allowlists, `requestId` and visibility scoping, budgets | 2 days |
| 3 | Approval: `pending_approval`, journal, `relay approve` and `relay deny`, board button | 1.5 days |
| 4 | `needs_input`, `replyTo`, registry `resume` | 2 days |
| 5 | Docs and installer: tunnel steps, `A2A_RELAY_AUTOSTART=0`, setup entries, README correction | 1 day |
| 6 | Tests | 1 day |

## Tests

- A principal reaches `list_agents` and sees only its agents.
- A principal submitting an agent outside its list gets `agent_not_allowed` and no task.
- A pending task starts no process, and approving it does.
- A denied task never starts and reports the reason.
- A second principal gets `task_not_visible` for the first principal's taskId.
- Reusing a `requestId` across principals creates two tasks, not one.
- A task ending in `needs_input` takes a `replyTo` submission with the same `sessionId`.
- A restart with a pending approval leaves it pending.
- Rotating a principal token takes effect without a restart.
- The stdio path still passes its existing tests.

## Open decisions

1. Approval surface. Proposed: `/board/` plus `relay approve`. Alternative: a macOS
   notification only.
2. Retention for cloud submissions. Proposed: 7 days, output kept, input dropped, on top of
   `AGENT_RELAY_TASK_RETENTION_MS` which defaults to 0 (keep forever).
3. Who owns the endpoint. Proposed: a Tailscale Funnel first, then a cloudflared named tunnel
   with a domain when the `ts.net` name becomes inconvenient.

Each of the three lands in `docs/decisions.md` when it is settled, together with the choice
against OAuth and against a resident process.
