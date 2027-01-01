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
- Capability and listing (#948): `GET /v1/sessions/{id}/capability?agentId=X`
  gains `canAttach`, `interactiveSessionId`, `interactivePid`,
  `actions:{attach,resume,recover:false}` and
  `recovery:{available:false,reference:"#895"}`. `canAttach` is true only when
  a valid non-revoked owner binding exists and a live `list` (queried at read
  time, never inferred from an ID) shows exactly one `alive:true` session for
  that agent in the bound canonical workspace. It is independent of native
  resume support, so a live process can be attachable while `canResume` stays
  false for an unsupported harness, and an exited resumable harness keeps
  `canResume:true` with `canAttach:false`. `actions.resume` mirrors
  `canResume` (explicit native resume only when supported and probe-validated).
  Recovery stays a separate link to #895 and is never conflated with resume.
- `GET /v1/sessions` keeps its `sessions` array unchanged and adds top-level
  `interactive` (live service sessions only, each with
  `actions:{attach:true,resume:false,recover:false}` and the #895 recovery
  link; `resume:false` because an arbitrary service session has no validated
  harness binding) and `recovery:{available:false,reference:"#895"}`.
- Discovery is read-only: capability and listing send only `list` to the
  owner socket (500 ms timeout). A missing/unreachable service, bad token or
  bad reply reads as no live sessions, never an error, and never starts the
  service or a session. Viewer detach and Relay restart do not stop service
  sessions; temporary worker tasks keep their normal exit behavior.
Non-goals: arbitrary commands, persistence/resume, replay, isolation claims,
a renderer, or a recovery engine (#895 owns checkpoint recovery).
