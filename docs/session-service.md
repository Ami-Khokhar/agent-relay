# Session service (`agent-relay sessions service`)
Runs one registered interactive harness per session in a Unix PTY behind an owner-only Unix socket.
Foreground only; nothing auto-starts it. No network listener, UI, or sandbox claim.
- Socket: `<state dir>/sessions.sock` (`--socket` overrides), dir 0700, socket 0600.
  Peer uid must equal service euid (`getpeereid` macOS, `SO_PEERCRED` Linux).
  Every request needs the owner token in `"token"`; bad token/peer gets
  `{"ok":false,"error":"unauthorized"}` and changes no state.
- Protocol: one newline-JSON request per connection. Ops: `start` (`agentId`,
  absolute authorized `cwd`), `list`, `read` (`cursor`, `limit` ≤8192),
  `write` (`data`), `resize` (`rows`, `cols`), `stop`. Only registry
  `command`+`args` launch; requests never supply command/args/env/prompt/model.
  Errors: `unknown_agent`, `cwd_not_allowed`, `unknown_session`, `unknown_op`,
  `invalid_cursor`.
- Output: reader thread fills a bounded 64 KiB ring buffer with no client
  attached; `read` reports absolute offsets and dropped bytes. Reattach is
  `list`/`read`/`write` on the same `sessionId` (same pid).
  A `cursor` before the retained history starts at `oldestOffset`. A `cursor` past
  `totalBytes` gets `invalid_cursor` with both offsets and no data: read again from
  one of them.
- Environment: child inherits service env minus all `AGENT_RELAY_*`/`A2A_RELAY_*`.
  `HOME`, `PATH`, registry `env`, harness account config pass through untouched.
  Relay manages no credentials. `TERM=xterm-256color` set when absent.
- Lifecycle: `stop` = SIGTERM, ~2s wait, SIGKILL, reap. Startup unlinks a stale
  socket; a live socket is refused. SIGTERM or SIGINT stops every session, then
  unlinks the socket.
- No restart after service death: sessions are memory-only; a new service
  starts empty and respawns nothing.
Non-goals: arbitrary commands, persistence/resume, replay, isolation claims.
