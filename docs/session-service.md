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
  `acp_initialize_failed`, `unsupported_op`, `invalid_cursor`.
- Binding: every session is bound to the owner, canonical workspace `cwd`, configured
  agent ID and session ID. `start` resolves `cwd` through the registry `allowedRoots`.
  Session ops accept optional `agentId`, `cwd` and `workspace`; a mismatch returns
  `agent_mismatch` or `workspace_mismatch` and has no side effects.
- Output: PTY sessions fill a bounded 64 KiB ring buffer with no client attached;
  `read` reports absolute offsets and dropped bytes. Reattach is `list`/`read`/`write`
  on the same `sessionId` (same pid). List/read entries report `transport`, `state`,
  `alive`, `pid`, `cwd`, `agentId` and `sessionId`.
  A `cursor` before the retained history starts at `oldestOffset`. A `cursor` past
  `totalBytes` gets `invalid_cursor` with both offsets and no data: read again from
  one of them.
- Environment: child inherits service env minus all `AGENT_RELAY_*`/`A2A_RELAY_*`.
  `HOME`, `PATH`, registry `env`, harness account config pass through untouched.
  Relay manages no credentials. `TERM=xterm-256color` set when absent for PTY.
- Lifecycle: `stop` = SIGTERM, ~2s wait, SIGKILL, reap. Startup unlinks a stale
  socket; a live socket is refused. SIGTERM, Ctrl-C, Ctrl-\ or a closed terminal
  (SIGHUP) shuts the service down cleanly: it reaps all owned children and unlinks
  the socket. Under `nohup` the service and its sessions outlive the terminal.
- No restart after service death: sessions are memory-only; a new service
  starts empty and respawns nothing.

## Explicit ACP stdio test harness
A session service started with `--acp-agent <agentId>` runs only that configured
registry agent as a persistent ACP v1 stdio session. Without the flag every agent
keeps the existing PTY behaviour; production harnesses are never enabled by
default. Requests still name only `agentId` and `cwd`: the service launches the
registry `command`+`args` with stdin/stdout pipes, no PTY, no shell, and sends
ACP `initialize` once under a 5 second deadline. `start` returns
`sessionId`, `pid`, `transport: "acp-stdio"`, `state: "initialized"` and
`protocolVersion: 1`. The child and its pipes stay alive in the service after
the client connection closes.
- Reattach: a new client uses `list` or `read` on the same `sessionId`; the
  same pid, `transport: "acp-stdio"` and `state: "initialized"` remain and
  `initialize` is not sent again. `write` and `resize` return `unsupported_op`.
- Dead child: if the child exits, `list`/`read` report `alive: false`,
  `state: "dead"` and the exit code without relaunching, respawning or
  replaying `initialize`. Repeated reads leave one child record.
- Close/reap: `stop` or `close` closes stdin, terminates the child if needed and
  reaps it. Descendants in the child's process group are killed on close, when
  `initialize` fails, or when a request first finds the child dead. A descendant
  that left the group keeps running but cannot delay the reply. `reaped: false`
  means the killed child has not ended yet: send `close` again to reap it. Later
  `list`/`read` report `state: "closed"`, `alive: false`; repeated `stop`/`close`
  is idempotent. A dead session can still be closed explicitly.
- Non-goals: prompts, streaming, session setup beyond `initialize`, production
  adapter enablement, persistence/resume, replay, arbitrary commands, public
  listeners and GUI.
