# Console terminal viewer (#951)
The local console Terminal view attaches to an already-live #944 session. It never starts the service or a process and has no command/launch input.
- **Renderer:** vendored `@xterm/xterm 5.5.0` (`src/console/vendor/`, MIT),
  same-origin under the existing CSP. `scrollback: 1000`,
  `convertEol: false`, `allowProposedApi: false`. PTY bytes reach the screen
  only via `term.write(data)`; no clipboard API, no OSC 52, no HTML injection.
- **Views:** PTY sessions carry `"availableViews": ["terminal"]` and a
  PTY-only list reports `"views": ["terminal"]`. Verified ACP chat sessions list
  `"availableViews": ["chat"]` and add `chat` to the top-level views; the
  console now offers the verified structured chat view (see
  `docs/console-chat.md`, `docs/session-views.md`) and keeps terminal as the
  fallback. No live chat/terminal switch is shown for a running session.
- **Attach:** `GET /api/console/v1/terminal/sessions` lists live sessions.
  `POST .../attach {takeover?}` keeps one in-memory `attachId` per session.
  A second writer gets `409 writer_conflict` unless it explicitly takes
  over, which invalidates the old `attachId`. Wrong/stale ids get `403`.
- **I/O:** `POST .../input` (≤8192 bytes), `POST .../resize` (1–1000),
  `GET .../output?attachId=&cursor=&limit=` (≤8192) require the active
  `attachId` plus console session cookie, CSRF header, and Origin/Host
  checks. The console forwards one JSON request per connection to the
  session-service socket with the owner token (captured at console start,
  then removed from the environment).
- **Detach/exit:** detach drops only the attachment; the child keeps
  running and reattach reaches the same pid with retained ring output.
  Exit is the only viewer action that stops a child (service `stop`).
- **No persistence:** service ring and attachment ids are memory-only.
## Demo
```sh
cargo build --locked --manifest-path rust/relay/Cargo.toml
export AGENT_RELAY_TOKEN=<owner-token> AGENT_RELAY_STATE_DIR=/tmp/relay-state
agent-relay sessions service &   # start a registry session via its socket
agent-relay console --inbox-state <inbox> --local-state <local> --port 43130
# open http://127.0.0.1:43130/console/ , enter the one-time code, open Terminal
```
Attach, type, resize, detach (child keeps running), reattach, then exit. Gaps: polling output (no push), one writer per session, no GUI terminal session creation; structured chat for a configured ACP harness is covered in `docs/console-chat.md`.
