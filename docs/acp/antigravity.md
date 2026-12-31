# Google Antigravity ACP (`agy acp`)

Evidence gathered 2026-12-31 20:32–20:34 IST on macOS arm64 (`/Users/amteshwar/.local/bin/agy`,
version `1.5.30`) with disposable `HOME`, `XDG_*` and `TMPDIR`. No sign-in was attempted, no
credential file or keychain was read, and no model prompt or paid inference was sent. All
spawned processes were terminated and temporary directories removed.

Scope: verify the `agy acp` launch path, authentication ownership, session capabilities and
session-scoped MCP isolation. This document adds no registration or production ACP client.

## Current relay state

At `origin/main` `36ea8e63`, the repository has no `agy` or Antigravity registration, no ACP
client, and no `process-per-session` registry field (`rg -i 'antigravity|\bagy\b'` returned no
matches; the registry schema has `command`, `stdio` and `http` adapters only).
`--process-per-session` is an `agy acp` flag whose help says "Serve each session from an
isolated worker process". Official docs say ACP Registry installs pass it automatically and
manual clients may add it to `agy acp`.

## Launch path and version

Observed from the installed binary:

- `agy --version` → `1.5.30`.
- `agy acp --help` → `Start the Agent Client Protocol (ACP) stdio server`.
- Relevant flags: `--stdio` (default transport), `--process-per-session`, `--worker`
  (internal, single-session worker for an ACP front process), `--login`, `--sandbox`,
  `--dangerously-skip-permissions`, `--app-data-dir`, `--gemini-dir`, `--disable-telemetry`,
  `--ide-mcp-port`, `--log-file`.
- Both `agy acp` and `agy acp --process-per-session` completed `initialize` with the same
  response shape. With `--process-per-session`, the log file was named `acp-front-*.log`
  instead of `acp-server-*.log`; no session was created, so worker-process isolation itself
  is unverified.

Official docs (fetched 2026-12-31 20:33 IST from `https://antigravity.google/docs/acp.md`,
`/docs/cli/reference.md`, `/docs/cli/headless.md`):

- `agy acp` speaks ACP protocol version 1 over JSON-RPC on stdin/stdout and identifies as
  `Antigravity ACP Server`.
- ACP Registry installs run `agy acp --process-per-session`; manual setups use `agy acp`
  and may add `--process-per-session`.
- The ACP server owns authentication and reuses cached `agy` CLI credentials. `agy acp
  --login` signs in interactively. Headless CLI mode requires cached credentials in a
  non-interactive environment.
- Session options documented: model, `thought_level`, mode (`default`, `accept-edits`,
  `auto`, `plan`), permissions, slash commands, steering while a turn runs, and cancel.
- Documented session methods: `session/new`, `session/load`, `session/resume`,
  `session/list`, `session/fork`, `session/close`, `session/prompt`, `session/set_mode`,
  `session/set_model`, `session/set_config_option`.

## Observed `initialize` (no credentials, no model call)

Request sent to `agy acp` and `agy acp --process-per-session` (identical result):

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "initialize",
  "params": {
    "protocolVersion": 1,
    "clientCapabilities": {
      "fs": {"readTextFile": false, "writeTextFile": false},
      "terminal": false
    },
    "clientInfo": {"name": "agent-relay-acp-probe", "version": "0.0.0"}
  }
}
```

Sanitized response (`authMethods` descriptions omitted):

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "result": {
    "protocolVersion": 1,
    "agentInfo": {"name": "Antigravity ACP Server", "version": "1.5.30"},
    "agentCapabilities": {
      "loadSession": true,
      "load_session": true,
      "promptCapabilities": {
        "image": true,
        "audio": true,
        "embeddedContext": true
      },
      "sessionCapabilities": {
        "resume": {},
        "close": {},
        "load": {},
        "list": {},
        "additionalDirectories": {},
        "fork": {}
      },
      "session_capabilities": {
        "resume": {},
        "close": {},
        "load": {},
        "list": {},
        "additionalDirectories": {},
        "fork": {}
      },
      "mcpCapabilities": {"http": true},
      "mcp_capabilities": {"http": true},
      "auth": {"logout": {}},
      "_meta": {
        "antigravity": {
          "tier": true,
          "systemPrompt": {"append": true},
          "autoReview": true,
          "turnUsage": true
        }
      }
    },
    "authMethods": [
      {"id": "oauth-personal", "name": "Continue with Google"},
      {"id": "gemini-api-key", "name": "Gemini API key"},
      {"id": "agent-platform", "name": "Gemini Enterprise Agent Platform"}
    ]
  }
}
```

`initialize` works without credentials and writes only disposable-state artifacts under
`$HOME/.gemini/antigravity-cli` (including logs and builtin customization files). The same
auth method list was returned with `clientCapabilities.terminal` set to `true`; the
documented `terminal-login` method was not advertised in this probe.

## Authentication ownership

- The relay does not own Antigravity credentials. In this model `agy acp` owns auth and
  returns ACP auth method IDs; the client may prompt the user, and the user signs in through
  Antigravity.
- Observed without credentials: `session/new` returns JSON-RPC error
  `{"code": -32000, "message": "Authentication required"}`. This happened for:
  - `session/new` with `mcpServers: []`,
  - `session/new` with a test stdio MCP server,
  - the second `session/new` in both default and `--process-per-session` modes.
- `authenticate`, sign-in, `logout`, credential-file reads and keychain access were not
  exercised. Auth method descriptions came from the advertised `initialize` response only.

## Capabilities status

| Capability | Status | Evidence |
| --- | --- | --- |
| `agy acp` stdio launch | observed | `initialize` response with protocolVersion 1 and agentInfo 1.5.30 |
| `initialize` without credentials | observed | succeeded in disposable HOME/XDG, no stderr |
| Auth methods advertised | observed | 3 IDs/names in `initialize` (OAuth Google, Gemini API key, Agent Platform) |
| `terminal-login` auth method | documented only | official docs list it; not advertised in our probe with `terminal: true` |
| `--process-per-session` accepted | observed for initialize | help flag, same initialize response, front log name; worker isolation unverified |
| Per-session worker process isolation | unknown | requires a created session; `session/new` refused unauthenticated |
| Session capability advertisement | observed | `loadSession: true`, sessionCapabilities resume/close/load/list/additionalDirectories/fork |
| `session/new` | observed auth refusal | `-32000 Authentication required` with and without session MCP server |
| `session/load`, `session/resume`, `session/list`, `session/fork`, `session/close` | documented only / advertised | advertised in initialize; not called successfully without auth |
| `session/prompt` and model/model-option methods | unknown | not called; model call/prompt deliberately skipped |
| Prompt capabilities image/audio/embeddedContext | observed in advertisement | `promptCapabilities`; runtime behavior unverified |
| `mcpCapabilities.http` | observed in advertisement | `{"http": true}` |
| Session-scoped stdio/HTTP MCP servers | documented only | official docs: editor-configured servers are session-scoped and do not modify `mcp_config.json` or affect other sessions; not verified because `session/new` failed auth |
| PTY / terminal interoperability | unknown | not tested or inferred from stdio behavior |

## Per-session MCP isolation probe

A deterministic stdio MCP fixture (logging startup, `initialize`, `tools/list`, `tools/call`
and EOF to a temp file) was offered in `session/new` as:

```json
{
  "cwd": "<temp-work>",
  "mcpServers": [{
    "name": "isolation-probe",
    "command": "<python3>",
    "args": ["<temp>/fixture_mcp.py", "<temp>/mcp-events.jsonl"],
    "env": []
  }]
}
```

Result: `session/new` returned `-32000 Authentication required` in both modes. The fixture
never started (no event log), no session ID was returned, and a second `session/new` could
not be used to test cross-session visibility. Disposable-state `~/.gemini/config/mcp_config.json`
and other generated config files did not contain the fixture name or path, but this is not
proof of session isolation because no session existed. Official docs claim session-scoped
editor MCP servers load lazily, keep `Authorization` headers out of the shared OAuth store,
do not modify `mcp_config.json`, do not affect other sessions, and are not saved into history
or forks. Those claims remain unverified here. Testing them needs an authenticated, disposable
Antigravity account or an approved isolated credential path.

## Skipped checks and gaps

- No sign-in, browser login, `authenticate` call, logout or credential inspection.
- No `session/prompt`, model listing or any model/paid inference call.
- No created session, therefore no process-per-session worker-isolation proof and no
  cross-session MCP visibility proof.
- No PTY behavior test; this document does not claim PTY compatibility.
- Relay registry/ACP integration was not implemented or registered.
- Only macOS arm64 with `agy 1.5.30` was tested; other versions/platforms unknown.
