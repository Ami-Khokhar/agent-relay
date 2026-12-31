# Session service (`agent-relay sessions service`)
Runs one registered harness per session behind an owner-only Unix socket.
Foreground only; nothing auto-starts it. No network listener, UI, or sandbox claim.
- Socket: `<state dir>/sessions.sock` (`--socket` overrides), dir 0700, socket 0600.
  Peer uid must equal service euid (`getpeereid` macOS, `SO_PEERCRED` Linux).
  Every request needs the owner token in `"token"`; bad token/peer gets
  `{"ok":false,"error":"unauthorized"}` and changes no state.
- Protocol: one newline-JSON request per connection. Ops: `start` (`agentId`,
  absolute authorized `cwd`), `list`, `read` (`cursor`, `limit` ≤8192),
  `write` (`data`), `resize` (`rows`, `cols`), `stop`, `close` (`stop` alias).
  Only registry `command`+`args` launch; requests never supply command/args/env/prompt/model.
  Errors: `unknown_agent`, `cwd_not_allowed`, `unknown_session`, `unknown_op`,
  `unsupported_agent`, `agent_mismatch`, `workspace_mismatch`,
  `acp_initialize_failed`, `missing_executable`, `capability_unavailable`,
  `unsupported`, `authentication_required`, `unsupported_op`.
- Binding: every session is bound to the owner, canonical workspace `cwd`, configured
  agent ID and session ID. `start` resolves `cwd` through the registry `allowedRoots`.
  Session ops accept optional `agentId`, `cwd` and `workspace`; a mismatch returns
  `agent_mismatch` or `workspace_mismatch` and has no side effects.
- Output: PTY sessions fill a bounded 64 KiB ring buffer with no client attached;
  `read` reports absolute offsets and dropped bytes. Reattach is `list`/`read`/`write`
  on the same `sessionId` (same pid). List/read entries report `transport`, `state`,
  `alive`, `pid`, `cwd`, `agentId` and `sessionId`.
- Environment: child inherits service env minus all `AGENT_RELAY_*`/`A2A_RELAY_*`.
  `HOME`, `PATH`, registry `env`, harness account config pass through untouched.
  Relay manages no credentials. `TERM=xterm-256color` set when absent for PTY.
- Lifecycle: `stop` = SIGTERM, ~2s wait, SIGKILL, reap. Startup unlinks a stale
  socket; a live socket is refused. Clean SIGTERM/SIGINT shutdown reaps all owned
  children and unlinks the socket.
- No restart after service death: sessions are memory-only; a new service
  starts empty and respawns nothing.

## ACP stdio sessions
A configured registry agent whose declared `harness` is `opencode` runs
through the verified registered OpenCode profile (`opencode acp`, see
[acp/opencode-chat.md](acp/opencode-chat.md)) for new sessions. A session
service started with `--acp-agent <agentId>` opts another configured registry
agent into ACP stdio mode using its registry `command`+`args`; remaining agents
keep existing PTY behaviour. Requests still name only `agentId` and `cwd`: the service launches
the resolved profile or registry command with stdin/stdout pipes, no PTY, no
shell, and sends ACP `initialize` once under a 5 second deadline. `start`
returns `sessionId`, `pid`, `transport: "acp-stdio"`, `state: "initialized"`,
`protocolVersion: 1` and a `chat` availability object. For OpenCode, chat is
offered only when initialization succeeds and advertises the required
`loadSession` capability; missing executable returns `missing_executable`,
unsupported/failed initialization or capabilities return `unsupported` or
`capability_unavailable`, and an auth-required harness response maps to
`authentication_required` pointing at `opencode auth login`. None of those
errors starts a PTY fallback, reuses a live PTY conversation or launches a
second child. The child and its pipes stay alive in the service after the
client connection closes.
- Reattach: a new client uses `list` or `read` on the same `sessionId`; the
  same pid, `transport: "acp-stdio"` and `state: "initialized"` remain and
  `initialize` is not sent again. `write` and `resize` return `unsupported_op`.
- Dead child: if the child exits, `list`/`read` report `alive: false`,
  `state: "dead"` and the exit code without relaunching, respawning or
  replaying `initialize`. Repeated reads leave one child record.
- Close/reap: `stop` or `close` closes stdin, terminates the child if needed and
  reaps it. Later `list`/`read` report `state: "closed"`, `alive: false`; repeated
  `stop`/`close` is idempotent. A dead session can still be closed explicitly.
- Non-goals: prompts/streaming over this socket, session setup beyond
  `initialize`, PTY reuse, persistence/resume, replay, arbitrary commands,
  public listeners and GUI.
