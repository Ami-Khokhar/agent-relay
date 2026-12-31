# Session views (#953, #985, #995)

Decision: terminal remains the fallback and no live chat/terminal switch is
verified for a running PTY session (see the
[ACP/PTY compatibility matrix](acp/compatibility-matrix.md), #994, for
per-harness evidence). Since #995 the console offers a verified
structured **chat** view for an explicitly configured ACP harness
(`--acp-agent`); its handshake proves chat capability and its events come only
from ACP, never from terminal scraping. The console Terminal view remains for
PTY sessions and is the fallback when chat is unknown, unsupported or a stored
chat preference is unavailable. A live session still exposes only its own view
(`live_session`) and is never switched live.

## Harness investigation (this host, `--help`/`--version < /dev/null`)

Registry agents (`agents.json` in relay state): `ember-builder`,
`ember-reviewer` — both plain `pi` commands, no `sessionResume`.

| Harness | Version | Closest API | Why it is not a proven binding |
|---|---|---|---|
| pi | 1.11.0 | `--mode rpc`, `--session`/`--continue`/`--resume` | RPC is a separate process mode. Reopening the session file starts a second writer, not the live TUI process. |
| codex | 0.177.3 | `app-server` daemon, `--remote unix://`, `codex queue --thread <uuid>` | App-server requires the TUI to start against it. `queue` needs the harness thread UUID, which Relay does not have without scraping output or reading rollout files, and `--resume` starts a new process. |
| claude | 2.1.355 | `--bg`, `claude attach`, `--remote-control` | Attach targets only sessions started with `--bg`/`--remote-control`. A plain interactive PTY session has no background-session handle. |
| opencode | 2.5.1 | background-service server, `opencode api`, `opencode session list` | Closest candidate, still unproven: Relay has no opencode session ID (getting one needs scraping or ambiguous project-wide listing), launch mode (`--standalone` vs service) is registry-controlled, and proving same-process delivery needs a live server and a model conversation. |

No probe was run against a live harness session and no model call was made.

## Contract

`GET /api/console/v1/terminal/sessions` returns a top-level `"views": ["terminal"]`
and `"availableViews": ["terminal"]` for PTY sessions. When a verified ACP chat
session is listed, it carries `"availableViews": ["chat"]` and the top-level
views include `chat`; all pre-existing fields are unchanged. The GUI lists each
session's views honestly and keeps "Structured chat unavailable" for PTY
sessions instead of showing an unverified live switch. Listing is discovery
only: it never launches a process. Verified chat start, streaming, preferences
and terminal-only fallback for the console are documented in
`docs/console-chat.md`.

## Preference and access

The view decision and local preference layer lives in
`rust/relay/src/session_view_preferences.rs`. The console chat routes consume
`load_preferences`/`decide`/`resolve_for` per configured agent ID and persist
explicit choices with `remember_view` (`docs/console-chat.md`). The decision
and storage API itself never starts a session, service or process.

A new session defaults to `chat` only when the agent's chat capability is
**verified**. Unknown or unsupported chat falls back to supported `terminal`.
When neither view is available the result is explicitly no view with reason
`no_view_available`, never a silent launch. An explicit owner choice is
remembered per stable configured agent ID, so two configured agents on the
same harness command keep independent choices and a different agent ID never
inherits another's. Only the view name (`chat` or `terminal`) is stored, in
`session_view_preferences.json` under the relay state directory (mode 0600,
atomic write), never transcripts, conversation IDs or secrets. A missing
file is an empty store; corrupt or invalid state fails closed with a reported
error and is not reset or overwritten. If the remembered view is unavailable
now, resolution returns the supported fallback with reason
`preference_unavailable_fallback` and why the previous choice is
unavailable. An existing live session binding takes precedence over any
stored preference, returns its own view with reason `live_session`, and is
neither overridden nor migrated.

Access removal already works and is tested: detach, takeover, or an invalid
console cookie/attachId makes input, resize, and output refuse (401/403)
while the child keeps running; listing never spawns.

## Gaps / what a future binding must prove

Switching views twice preserves the session ID, one sent message arrives exactly once, the original account/tools/permissions/model are unchanged, and no duplicate process starts. OpenCode's server API is the first
candidate to re-test then, launched with a known session ID through its
documented server path rather than the PTY TUI.
