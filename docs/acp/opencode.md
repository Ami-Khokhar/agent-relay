# OpenCode ACP compatibility note

Evidence for issue #987 under epic #984. Observed on 2026-12-31 20:30–20:33 IST
on macOS from revision `36ea8e63` against installed `opencode v2.5.1`. This note
records compatibility facts only. Production registration of the verified
`opencode acp` launch is documented in [opencode-chat](opencode-chat.md) (#993).

## CLI and launch

| Check | Result |
|---|---|
| `opencode --version` | `opencode v2.5.1` (exit 0) |
| `opencode --help` | Lists `acp  Start an Agent Client Protocol server` (exit 0) |
| `opencode acp --help` | Documents flags `--login  Run auth login instead of starting the server` plus global flags (exit 0) |
| Launch command | `opencode acp` starts an ACP server on stdio |
| Auth command | `opencode acp --login` runs the login flow and exits; not run in this probe |

The [official OpenCode ACP documentation](https://opencode.ai/docs/acp/) was
fetched on the same day with `curl -L` (HTTP 200). It documents newline-delimited
JSON-RPC over stdin/stdout using ACP protocol version 1, one private OpenCode
server per `opencode acp` process, no ACP network port, and exit when the client
closes stdin. The observed probe matched protocol version 1 and exited with
status 0 when stdin closed.

All probes ran `opencode acp` with a disposable temporary `HOME`, `XDG_CONFIG_HOME`,
`XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME` and working directory. No real
OpenCode account configuration or credential file was read or changed.

## Authentication ownership

OpenCode owns provider credentials. The documentation says the owner signs in
from a terminal with `opencode auth login`, that the single ACP auth method is
`opencode-login`, and that `authenticate` accepts only that method and collects
no credentials. A prompt that needs a provider credential returns ACP's
`auth_required` error. None of that was exercised: `authenticate` was not called,
no login was run, and no credential file was read.

Observed `initialize` responses differed only by advertised client capability:

- Plain client capabilities:
  `authMethods: [{"id":"opencode-login","name":"Login with opencode","description":"Run `opencode auth login` in the terminal"}]`
- `clientCapabilities.auth.terminal: true`: adds
  `"type":"terminal","args":["--login"]`.
- `clientCapabilities._meta["terminal-auth"]: true`: adds
  `_meta.terminal-auth = {"command":"opencode","args":["auth","login"],"label":"OpenCode Login"}`.

## Observed initialization

Request sent (newline-delimited JSON-RPC over stdin):

```json
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false}}}
```

Response received from `opencode v2.5.1` (one line on stdout, pretty-printed
here; no credentials or account data present):

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "result": {
    "protocolVersion": 1,
    "agentInfo": {"name": "OpenCode", "version": "2.5.1"},
    "agentCapabilities": {
      "loadSession": true,
      "mcpCapabilities": {"http": true, "sse": false},
      "promptCapabilities": {"embeddedContext": true, "image": true},
      "sessionCapabilities": {
        "additionalDirectories": {},
        "close": {},
        "delete": {},
        "fork": {},
        "list": {},
        "resume": {}
      },
      "_meta": {"opencode/child-session-updates": true}
    },
    "authMethods": [
      {
        "id": "opencode-login",
        "name": "Login with opencode",
        "description": "Run `opencode auth login` in the terminal"
      }
    ],
    "_meta": {"steering": {"supported": true}}
  }
}
```

## Capability evidence

Status values: **observed** means the probe received a result or protocol error
from the installed CLI; **documented only** means the official page describes it
but the probe did not exercise it; **unknown** means neither was established.

| Capability | Documented | Observed on v2.5.1 | Status |
|---|---|---|---|
| `initialize` and capability advertisement | Protocol version 1 and the capability set above | Exact response above | observed |
| `session/new` | Absolute `cwd`, `mcpServers`, optional `additionalDirectories`, config options | Created a disposable session, returned `sessionId` and `configOptions`; relative `cwd` failed with `-32602` `Invalid params: cwd must be an absolute path`, `data.field: "cwd"` | observed |
| `session/list` | Up to 100 per page, `cwd` filter, cursor, child-session metadata | Returned the created session with `sessionId`, `cwd`, `title`, `updatedAt` and a `nextCursor` | observed basic listing; pagination and child metadata not observed |
| `session/load` | Replays saved messages; requires same project `cwd` | Accepted an empty disposable session and returned `configOptions` | recognized; message replay documented only |
| `session/resume` | Resumes without replaying messages; same `cwd` rule | Accepted an empty disposable session and returned `configOptions` | observed on empty session |
| `session/fork` | Forks a session; same `cwd` rule | Advertised; attempt on an empty session failed with `-32602` `Cannot fork empty session: <id>` | advertised; successful fork unknown |
| `session/close` | Interrupts active work and detaches while keeping saved session | Returned `{}` for a disposable session | observed on idle session; active interruption unknown |
| `session/delete` | Ends an active prompt like cancel, then removes session; missing session succeeds | Returned `{}` for the disposable session and again for the same missing ID | observed removal/refusal-free delete on idle session |
| `additionalDirectories` | Passed on new/load/resume/fork; replaces stored list | Advertised in capabilities; not passed | documented only |
| `session/prompt` | Runs one prompt at a time and reports prompt errors | Not sent, to avoid every model call | documented only |
| Cancellation (`session/cancel`, `$/cancel_request`) | Ends active prompt with `stopReason: "cancelled"` and rejects pending permission requests | No active prompt was started | documented only, not observed |
| Permission requests | Offers `allow_once`, `allow_always`, `reject_once`; may include diff content | No tool call or prompt was run | documented only, not observed |
| Session-scoped MCP configuration (`mcpServers`) | Accepts stdio and HTTP on new/load/resume/fork; scoped to the session directory for the process lifetime; same name replaces configured server; HTTP headers passed through without OAuth; no SSE or MCP over ACP | Capabilities advertise `http: true`, `sse: false`; `session/new` accepted `mcpServers: [{"type":"http","name":"localprobe","url":"http://127.0.0.1:9/mcp","headers":[]}]` | request acceptance observed; connection, tool exposure and scoping documented only |

## History loading is not terminal attach

`session/load` replaying saved messages is history transfer to an ACP client.
`session/resume` continues a persisted session without replay. Neither is
attaching to an already-running interactive `opencode` terminal session. The
official documentation states `opencode acp` starts a private server and does
not connect to the shared background service. The probe only loaded and resumed
an empty session inside one disposable ACP child process. No running terminal
session was attached to or driven, so live terminal attach was not proven and
remains unknown.

## Skipped checks and gaps

- No `session/prompt`, model inference, tool execution, or paid provider call.
- No `authenticate` call, login, or credential-file read; only auth advertisement was observed.
- No cancellation, permission request, question form, compaction, child-session update, or usage event.
- No history replay from a non-empty saved session; `session/load` was only checked on an empty session.
- No successful `session/fork`, `additionalDirectories`, or `session/set_config_option`/`session/set_mode` call.
- No actual MCP server connection or tool call from a session-scoped `mcpServers` entry.
- No interactive terminal session and no live attach attempt.
