# Scoped Relay MCP tools for ACP sessions (#990)

`rust/relay/src/acp_mcp.rs` builds the ACP `mcpServers` payload for one
`session/new` request from only the credential Relay gives that local worker.
Configuration stays in memory for the request; no global, per-user or state MCP
file is read or written.

## Credential source
A Relay-dispatched local worker gets one scoped credential:

- Team participant: `AGENT_RELAY_URL`, `AGENT_RELAY_TEAM_TOKEN`,
  `AGENT_RELAY_TEAM_ID`, `AGENT_RELAY_TEAM_PARTICIPANT_ID`.
- Non-team worker: `AGENT_RELAY_URL`, `AGENT_RELAY_WORKER_TOKEN`.

`ScopedRelayCredentials` takes those fields directly or via `from_vars` with
exactly those names. Missing, blank, partial team, conflicting team plus worker,
unknown and owner inputs fail closed. Owner names (`AGENT_RELAY_TOKEN`,
`A2A_RELAY_TOKEN`, `AGENT_RELAY_TOKEN_FILE`, `A2A_RELAY_TOKEN_FILE`) are refused
without reading values. The builder reads no process environment, token file or
arbitrary parent variable and never falls back to owner credentials. `Debug`,
`summary()` and errors redact every token.

## `session/new` shape
The canonical absolute current executable runs with `args: ["mcp"]` and only
scoped `{name, value}` env pairs (no `type` field for stdio, matching schema
1.26.1 `McpServerStdio`):

```json
{
  "name": "agent-relay",
  "command": "/absolute/path/to/agent-relay",
  "args": ["mcp"],
  "env": [
    {"name": "AGENT_RELAY_URL", "value": "http://127.0.0.1:43124"},
    {"name": "AGENT_RELAY_TEAM_TOKEN", "value": "..."},
    {"name": "AGENT_RELAY_TEAM_ID", "value": "..."},
    {"name": "AGENT_RELAY_TEAM_PARTICIPANT_ID", "value": "..."}
  ]
}
```

A non-team worker entry carries only `AGENT_RELAY_URL` and
`AGENT_RELAY_WORKER_TOKEN`.

## Capability gate and unsupported result
`session_mcp(&NegotiatedCapabilities, &ScopedRelayCredentials)` requires an
explicitly advertised MCP capability (`mcpCapabilities.http` or
`mcpCapabilities.sse`). ACP treats stdio as baseline, but unknown, `null` or
`false` capabilities stay untrusted and return `SessionMcp::Unsupported
{ reason }`; callers must not silently omit MCP or use owner credentials. Keep
the #982 `agent-relay team status|inbox|send|reply` CLI as the documented
fallback when MCP tools are unavailable.

`acp_client::create_session(command, cwd, credentials, timeout)` initializes
one child, applies the gate, sends `session/new` with `{cwd, mcpServers}` only
when supported, returns `sessionId` and `configOptions`, and reaps the child on
every path. It returns `McpUnsupported { reason }` without `session/new` when
MCP is not advertised. It sends no prompt or cancellation; `#991` can compose
this request with turns.

## Verification and non-goals
Tests use disposable temp dirs, synthetic tokens and the local
`rust/relay/tests/fixtures/acp_fixture.sh`. They cover exact two-session shape
and isolation, owner/missing/empty/conflict refusal, token redaction and no
files under disposable HOME/state/config dirs, revoked/re-minted team tokens
through `TeamAuth` and real Relay HTTP authorization
(`rust/relay/tests/acp_scoped_mcp.rs`), absent/false capability results with no
`session/new`, exact advertised payload, and timeout cleanup.

Non-goals: global or per-user MCP config edits, owner-token fallback, new
subscription handling, HTTP/SSE Relay MCP transport, prompt streaming or
cancellation, real harness/provider calls, and changes to Python MCP or #982.
