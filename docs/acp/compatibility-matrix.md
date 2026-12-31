# ACP and PTY compatibility matrix (#994, epic #984)

Evidence for enabling defaults after #993/#995/#996. This matrix separates
**observed** local evidence from **documented** behavior and **unknown/gaps**.
Fixture tests use only disposable temp state and deterministic local fixtures;
they require no provider credentials, login and no paid inference.

Status values: **observed** = seen from the installed binary or a deterministic
fixture through the shipped code; **documented** = described by the harness's
official docs or its own help text but not exercised here; **unknown/gap** = not
proven. Fixture observations prove Relay's protocol/client/UI path, not a real
harness model turn.

## Compact matrix

| Surface | Version | Launch command | Initialize handshake | `session/new` | Prompt / model inference | Auth ownership | Session-scoped MCP | Streaming / cancel / permissions | History/load vs live PTY attach | Live chat/terminal switch |
|---|---|---|---|---|---|---|---|---|---|---|
| OpenCode | `opencode v2.5.1` (observed) | `opencode acp` (observed, #987/#993) | Observed locally (#987): protocol `1`, `loadSession:true`, `mcpCapabilities.http:true`, `authMethods: [opencode-login]`; profile gate verified with fixture (#993, #994) | Observed locally on a disposable session (#987): returned `sessionId` + `configOptions`; real provider prompt not sent | **Not exercised** on real harness (no model call); fixture streaming/completion verified (#993, #994) | OpenCode owns it: `opencode-login` / `opencode auth login`; Relay copies no credentials and never runs login; sign-in-required maps from ACP `-32000`/`auth_required` (fixture verified) | Documented stdio/HTTP session-scoped; `session/new` accepted an `mcpServers` http entry (#987); actual MCP connection/scoping unverified; Relay scoped-MCP gate fixture-tested (#990) | Fixture verified through shared client/service/console (#991/#992/#995/#994); real model path **unverified** | `session/load` accepted empty disposable session and `session/resume` observed on empty session (#987); message replay documented only; **not** a live PTY attach | **UNSUPPORTED** — only new ACP sessions verified |
| Google Antigravity | `agy 1.5.30` (observed) | `agy acp --process-per-session` (profile #996; `agy acp` also initializes) | Observed locally (#988, #996): protocol `1`, `agentInfo Antigravity ACP Server 1.5.30`, `loadSession:true`, `mcpCapabilities.http:true`, `authMethods` oauth-personal/gemini-api-key/agent-platform; no credentials needed for initialize | Observed auth refusal without credentials: `-32000 Authentication required` (#988); success **unverified** (requires sign-in) | **Not exercised** (no login, no model/paid call); fixture streaming/completion/cancel verified (#996) | Antigravity/Google OAuth via `agy acp` / `agy acp --login`; Relay never authenticates, stores or copies credentials; `-32000 Authentication required` mapped to explicit `authentication_required` (#996, fixture verified) | `mcpCapabilities.http:true` advertised; `session/new` with test MCP server still returned `-32000` unauthenticated so connection/session isolation **unverified**; documented session-scoped by official docs | Fixture verified for the profile module (#996); real model path **unverified** | `loadSession`/`sessionCapabilities` advertised; no created session unauthenticated, so load/resume/list/fork/close **unverified**; **not** a live PTY attach | **UNSUPPORTED** — only new ACP sessions verified |
| PTY path | `/bin/sh` fixture (deterministic local) | Registry `command`+`args` through `forkpty` (observed #944/#995/#994) | Not ACP; no handshake | Not ACP | N/A (raw PTY bytes only) | Harness/account owns it; Relay passes sanitized env (strips relay credentials) | N/A | N/A; raw bytes stay in PTY ring and console Terminal view only | Terminal history is bounded live ring buffer, not ACP `session/load`; attach/read/write/resize/takeover verified (#944, #994) | **UNSUPPORTED** — PTY sessions expose only `terminal` view |

## Observed evidence vs documented vs unknown/gap

### OpenCode (`opencode v2.5.1`)
- **Version / launch / initialize — observed.** `opencode --version` ->
  `opencode v2.5.1`; `opencode acp` completes ACP v1 `initialize` with
  `agentInfo` OpenCode `2.5.1`, `loadSession: true`,
  `promptCapabilities: {image, embeddedContext}`,
  `mcpCapabilities: {http: true, sse: false}` and auth method
  `opencode-login` (#987; re-observed locally 2026-12-31 22:55–23:05 IST,
  cited in #993). Fixture shims also verify the exact `acp` argv, one
  `initialize`, capability gate and clean child reaping (#993, #994).
- **`session/new` — observed on disposable session; real prompt unverified.**
  #987 created an empty disposable session and got `sessionId` +
  `configOptions`; `session/new` accepted an HTTP `mcpServers` entry. Relay's
  service/console fixture path sends one `session/new` and one
  `session/prompt` per new session (#994).
- **Prompt / model inference — not exercised.** No prompt, model call or paid
  inference was sent to the installed OpenCode. Streaming text/tool events,
  completion, duplicate-submit refusal and cancellation are fixture-verified
  (#991/#993/#994) through the shared client.
- **Auth ownership — observed advertisement; flow not run.** OpenCode owns
  provider credentials through `opencode-login` / `opencode auth login`. Relay
  does not call `authenticate`, copy credentials or run login. ACP
  `-32000`/`auth_required` maps to explicit `authentication_required` (#993,
  fixture verified). Sign-in-required status is thus observed at the protocol
  mapping level; a real login was not performed.
- **Session-scoped MCP — partially observed.** Capabilities advertise
  `http: true`; `session/new` accepted a session `mcpServers` payload (#987).
  Actual MCP connection, tool exposure and cross-session isolation were not
  observed. Relay's scoped credential payload/gate is fixture-tested (#990).
- **Streaming / cancel / permissions — fixture verified only.** Shared
  `AcpSession` turns, one cancel, owner-scoped pending permission decisions and
  console rendering are fixture-verified (#991/#992/#995/#994). Real OpenCode
  model/tool/permission behavior remains **unverified**.
- **History/load vs live PTY attach — separate things.** `session/load` and
  `session/resume` were only checked on empty disposable sessions (#987);
  message replay is documented only. Neither attaches to or drives an existing
  interactive PTY session; no live PTY attach was attempted.

### Google Antigravity (`agy 1.5.30`)
- **Version / launch / initialize — observed.** `agy --version` -> `1.5.30`;
  `agy acp --process-per-session` (the ACP Registry mode, also the #996
  profile args) initializes with protocol `1`, `agentInfo` Antigravity ACP
  Server `1.5.30`, `loadSession: true`, `mcpCapabilities.http: true` and
  `authMethods` `oauth-personal`, `gemini-api-key`, `agent-platform` (#988;
  local initialize re-observed 2026-12-31 23:06 IST, cited in #996).
  `--process-per-session` worker-process isolation remains **unverified**
  because no authenticated session was created.
- **`session/new` — auth refusal observed; success unknown.** Without
  credentials, `session/new` returns JSON-RPC `-32000 Authentication required`
  (observed with and without a test MCP server, default and
  `--process-per-session` modes, #988). A successful created session is
  **unverified**.
- **Prompt / model inference — not exercised.** No login, prompt, model call
  or paid inference was run. Profile fixture tests verify launch args,
  capability gate, streaming, cancellation and one-child behavior (#996).
- **Auth ownership — observed methods; no sign-in run.** Google/Antigravity
  owns auth (`agy acp` / `agy acp --login`; observed `oauth-personal` method).
  Relay never calls `authenticate`, stores/copies credentials or starts login.
  Sign-in-required mapping is observed via `-32000 Authentication required`
  (#988/#996, fixture verified).
- **Session-scoped MCP — advertised/documented, unverified.** `mcpCapabilities.http`
  advertises true and official docs describe session-scoped behavior, but the
  test MCP server never started because `session/new` failed auth (#988).
- **Streaming / cancel / permissions — fixture verified only.** The #996
  profile module passes fixture turns through shared interfaces; real
  Antigravity model/tool/permission paths are **unverified**. The profile is
  not yet routed through the session-service/console socket.
- **History/load vs live PTY attach — unknown.** `loadSession` and session
  capabilities are advertised, but no authenticated session was created to
  exercise `load`/`resume`/`list`/`fork`/`close`. No live PTY attach was
  attempted.

### PTY path
- **Observed.** The session service launches registry `command`+`args` in a
  PTY, buffers bounded output, and supports attach/read/write/resize/takeover
  and explicit exit (#944, #994). A PTY-only agent is not chat-verified and
  exposes only the `terminal` view; console chat routes return `unsupported_op`
  for PTY sessions and never parse PTY output as chat (#995, #994). Terminal
  users can still attach when another agent's ACP launch fails (#994).

## Live switching is unsupported

**Live switching between chat and terminal on the same live session is
UNSUPPORTED.** Only new ACP sessions are verified. A live session exposes its
own view (`live_session`, #985) and is never switched in place: process
continuity and conversation continuity are not both proven for any real
harness. `session/load`/`session/resume` history transfer is not attaching to a
live PTY conversation. A stored `terminal` preference or a terminal-only
fallback starts/keeps the terminal path and refuses chat start; it is not a
live switch.

## Focused end-to-end proof (#994)

`rust/relay/tests/acp_e2e.rs` runs the real relay console and session-service
binaries over loopback with disposable `/tmp` state, a temporary `PATH` shim
named `opencode`, the deterministic `tests/fixtures/acp_fixture.sh` and a PTY
shell fixture. No credentials or paid inference are used. It proves:

1. A new verified chat-capable fixture resolves to `chat` with
   `default_verified_chat` when no preference exists, honors a stored
   per-agent `terminal` preference by refusing chat start with the terminal
   fallback (`terminal_view_preferred`) and zero new child, and gives a live
   session precedence over a stored preference (`live_session`).
2. One turn streams ordered events; GET-only reconnect returns the same
   session ID and child PID; the fixture received exactly one `session/new`
   and one `session/prompt`; duplicate submit is refused with no extra prompt.
3. Cancellation returns a `cancelled` outcome on the same child with one
   `session/cancel` and no second child or prompt.
4. A PTY-only agent still starts, attaches, accepts input and returns output
   through the console terminal endpoints, remains terminal-only, and is not
   listed or parsed as chat.
5. A missing executable and an initialize failure return explicit unavailable
   statuses (`missing_executable`, `capability_unavailable`) with no stored
   session, no surviving ACP child, no duplicate launch and no PTY fallback
   process, while the separate PTY session keeps working.

## Gaps

- No real signed-in prompt/model call, tool execution, real permission
  request or cancellation against either installed harness.
- No real OpenCode or Antigravity `authenticate`/login flow, credential read
  or credential copy; auth handling is protocol mapping + fixture evidence.
- Antigravity `session/new` success, session load/resume/fork/close and
  per-session worker/MCP isolation are unverified without sign-in.
- OpenCode successful history replay from a non-empty saved session and
  actual session-scoped MCP connection/tool exposure are unverified.
- Antigravity profile is not yet wired into the session-service/console
  routes; only OpenCode and the explicit `--acp-agent` opt-in are routed.
- Only macOS arm64 with `opencode v2.5.1` and `agy 1.5.30` was observed; other
  versions/platforms are unknown.
- Live chat/terminal switching on a running session remains unsupported.
