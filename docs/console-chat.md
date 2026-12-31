# Console structured chat (#995)

The local owner console now offers a compact structured chat view for an
explicitly configured ACP harness. It talks to the existing owner-only session
service and the shared `acp_client` session interface. Chat text and tool status
come only from structured ACP events (`agent_message_chunk`,
`tool_call`/`tool_call_update`); terminal output is never parsed for chat.

## Who can use it

- Only the owner console session: same one-time launch code, `relay_console`
  HttpOnly cookie, same-origin/Host/Origin checks and `X-Console-CSRF` on every
  mutation. There is no new auth path and no additional listener.
- The session service still checks peer uid and the owner token. The console
  captures `AGENT_RELAY_TOKEN` at startup and removes it from its own
  environment before serving; it forwards the token to the local Unix socket.
- Launch is only an explicitly registered agent that the service was started
  for with `agent-relay sessions service --acp-agent <agentId>`. Requests cannot
  supply a command, arguments, environment, model or config; console chat
  routes accept only the fields listed below and reject extra keys.
- Registered OpenCode profile sessions (#993) and the explicit `--acp-agent`
  opt-in plug into the same ACP handshake; the Antigravity profile module
  (#996) is not yet routed through the service socket. Chat is verified only
  when that handshake succeeds; tests use the deterministic
  `rust/relay/tests/fixtures/acp_fixture.sh` child with disposable state and no
  provider credentials or paid inference. Combined ACP/PTY evidence and the
  explicit unsupported live-switch status are in
  [acp/compatibility-matrix.md](acp/compatibility-matrix.md) (#994).

## Routes (`/api/console/v1`)

All routes below require the console cookie. `POST` routes also require
`X-Console-CSRF`, a same-origin `Origin` and the matching `Host`.

| Route | Purpose |
|---|---|
| `GET /chat/agents` | Safe list of configured local agents (`agentId`, `chatConfigured`, `chatCapability`, `terminal`, `storedView`, `availableViews`, resolved `decision`, optional `liveSessionId`). Never launches a process. |
| `POST /chat/sessions` | Start a chat session. Body `{agentId, cwd}` only. Runs the ACP handshake to prove chat, resolves the view with #985, and returns `view`, `reason`, `why`, `session{..., availableViews:["chat"]}`. A terminal-only or unverified result is `409` with `fallback: true` and no session/process. |
| `GET /chat/sessions` | List live/closed ACP sessions with `availableViews:["chat"]`. |
| `GET /chat/sessions/{sid}/events?cursor=N` | Poll retained ordered turn state: `turn`, `events` (`seq`, `kind: text|tool`, bounded text/tool fields), `cursor`, `status`, `outcome`, `stats`. |
| `POST /chat/sessions/{sid}/turn` | Submit the single prompt turn. Body `{text, idempotencyKey?}` only. Duplicate idempotency key returns `409 duplicate_submit`; another or missing key on the same session returns `409 session_already_used`. Neither reaches the child twice. |
| `POST /chat/sessions/{sid}/cancel` | Request cancellation of the active turn (`{}` only). Writes at most one `session/cancel`; pending permission decisions become `cancelled`. |
| `POST /chat/sessions/{sid}/close` | Close the session and reap its child (`{}` only). |
| `GET /chat/sessions/{sid}/permissions` | List the owner-scoped permission decisions from #992 with offered options and status. |
| `POST /chat/sessions/{sid}/permissions/answer` | Answer one pending decision. Body `{decisionId, optionId}` only. Only an offered option id is accepted; repeated/stale/cancelled/unknown answers are refused. |
| `POST /chat/preference` | Persist an explicit view choice. Body `{agentId, view}` where `view` is `chat` or `terminal`; stored per configured agent ID through #985. |

The existing `GET /terminal/sessions` list still reports `views` and each
session's `availableViews`; ACP sessions show `["chat"]` and PTY sessions keep
`["terminal"]`. The top-level list gains `chat` only when an ACP session with a
verified chat capability is present.

## Streaming, reconnect and single-turn rules

- A chat session is a persistent ACP stdio child owned by the session service.
  `chat-start` performs `initialize` once; a turn performs `session/new` then
  exactly one `session/prompt`. The service exposes `chat-events` as a cursor
  poll over ordered retained events; the console polls it while the turn runs.
- Reconnect is a `GET` of the same session's retained events from any cursor.
  It never resends the prompt. The browser stores only the session ID in
  `sessionStorage` to offer opening the existing session; the live session list
  also offers Resume. Duplicate submit is refused by the session gate before
  any write to the child.
- Only one prompt turn is accepted per ACP session. To send another turn, close
  or start a new chat session.
- Events and text are bounded by the shared ACP client (128 events, 16 KiB
  text, 256-byte tool fields). The UI also bounds tool title/status lengths.

## Permission decisions

This tree has no generic decision inbox, so the scoped permission decision
record from #992 is the decision surface: the console renders each record as
an owner permission card with the offered option buttons (for example Allow
once / Allow always / Reject once), bound to the console owner's credential.
Answering goes through the owner-scoped `AcpSession::answer_permission` API on
the same session and request id. Wrong or absent owner, unknown option,
already-answered, cancelled or stale decisions are refused with no write.
There is no auto-approve and no permanent grant (`allow_always` is one-time for
that request only). A chat reply never implies approval.

## View preference and terminal-only fallback

`POST /chat/sessions` reads `<state>/session_view_preferences.json` through
#985 `load_preferences`/`decide`/`resolve_for`. An explicit `POST
/chat/preference` choice is remembered per configured agent ID across reloads
and console restarts (mode 0600, view name only). Resolution order and reasons
follow #985:

- A live ACP session reports `live_session` and `availableViews:["chat"]`; no
  live chat/terminal switch is rendered because no same-session binding is
  verified for a PTY view.
- A stored `terminal` preference returns `terminal_view_preferred` with the
  terminal fallback notice and launches nothing.
- Chat is `verified` only after the configured ACP handshake succeeds. Default
  with no stored preference is `default_verified_chat` when verified. When
  chat is not configured, unknown or the handshake fails, the result is a
  `chat_not_verified` terminal-only fallback with the #985 reason/why
  (`default_terminal_chat_unknown`, `default_terminal_chat_unsupported` or
  `preference_unavailable_fallback`), no session and no fake chat switch. The
  UI explains the fallback and offers the existing Terminal view.
- Corrupt preference state fails closed as `preference_unavailable` and is not
  reset or overwritten.

## UI and accessibility

`src/console/console.js` adds a Chat page alongside Terminal. Messages, tool
details and permission cards are built with DOM `textContent`/`createElement`
only; unsafe model or tool HTML, script and quotes are rendered as literal
text. Tool calls are collapsed native `<details>` elements with bounded
title/status; Escape closes open details and returns focus to the summary.
Controls are native buttons/forms (Tab, Enter and Space activate; no custom
key handlers for activation). The message list and status lines use
`role="status"`/`aria-live="polite"`. The CSS adds a compact chat panel and a
`max-width:670px` stack for narrow layouts. Cancel is enabled only for an
active turn; Close reaps the child.

## Screenshot

![Compact structured chat view with fixture messages, bounded tool details and a pending owner permission decision](console-chat.png)

Generated from fixture-only markup using the shipped `console.css`; no provider
content, account data or credentials are present.

## Commands and gaps

```sh
cargo build --locked --manifest-path rust/relay/Cargo.toml
env -u AGENT_RELAY_WORKER_TOKEN -u AGENT_RELAY_PARENT_TASK_ID -u AGENT_RELAY_TEAM_TOKEN \
  -u A2A_RELAY_WORKER_TOKEN -u A2A_RELAY_PARENT_TASK_ID \
  cargo test --locked --manifest-path rust/relay/Cargo.toml --test console_chat
node --check src/console/console.js
node test/console-chat.test.cjs
```

Gaps: the OpenCode profile and explicit `--acp-agent` opt-in are routed here,
while the Antigravity profile module is not yet wired through the service
socket; chat is single-turn per session; streaming is cursor polling (no push);
live chat/terminal switching on a running session is unsupported; permission
decisions are in-memory for the live session only. No live provider call,
login or deployment check was performed. See
[acp/compatibility-matrix.md](acp/compatibility-matrix.md) for per-harness
observed vs documented vs unknown evidence.
