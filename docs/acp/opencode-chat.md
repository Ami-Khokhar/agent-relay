# Verified OpenCode ACP chat for new sessions (#993)

Issue #993 wires the verified local OpenCode ACP launch from
[opencode](opencode.md) (#987) into the registered harness path in the
owner-only session service. The combined ACP/PTY evidence and gaps are in the
[compatibility matrix](compatibility-matrix.md) (#994). Requests still name only `agentId` and an
authorized `cwd`; requests never supply command, args, env, prompt, model or
permissions.

## Harness registration and launch

`rust/relay/src/harness_profile.rs` holds one explicit profile table.
A registry agent whose declared `harness` is `opencode` (trimmed,
case-insensitive) selects it:

| Field | Value |
|---|---|
| Harness | `opencode` |
| Launch command | `opencode` |
| Args | `["acp"]` |
| Transport | stdio through the shared `acp_client` (`AcpSession`) |
| Working directory | the canonical authorized project `cwd` resolved from the registry |
| Environment | service env minus `AGENT_RELAY_*`/`A2A_RELAY_*`, plus existing registry `env`; inherits `HOME`, `XDG_*`, `PATH` and OpenCode account config unchanged |

The profile's fixed `opencode acp` command is resolved on the child's own
sanitized `PATH`. The registry agent's PTY command/args are not used for this
ACP launch and no request field can change either. No shell, PTY, fallback
launch or duplicate child is started.

The existing explicit `--acp-agent <agentId>` test opt-in still launches that
registry agent's own `command`+`args` through the same shared client. A new
registered OpenCode session needs no flag.

## Capability gate and explicit results

A new OpenCode session is launched once, runs ACP v1 `initialize` under the
5-second deadline, and is offered for chat only when the negotiated capabilities
advertise the required `loadSession` capability (OpenCode v2.5.1 advertises
`loadSession: true`). `CapabilityState::Unknown` (missing, `null`, or
non-advertised) and explicit `false` never count as true.

`start` and `list` include a `chat` object. Successful registered OpenCode
launch returns `transport: "acp-stdio"`, `state: "initialized"`,
`protocolVersion: 1`, `harness: "opencode"` and
`chat: {"available": true, "harness": "opencode"}`. PTY sessions report
`chat: {"available": false, "reason": "not_acp"}`.

| Case | `ok` | `error` | `chat.available` / reason | Child behavior |
|---|---|---|---|---|
| Executable missing or not executable on `PATH` | false | `missing_executable` | false / `missing_executable` | Zero processes spawned; no session stored |
| Initialize timeout or malformed/error reply | false | `capability_unavailable` | false / `initialize_timeout` or `initialize_failed` | Child reaped before return |
| Unsupported protocol version | false | `unsupported` | false / `unsupported_protocol_version` | Child reaped before return |
| Required capability missing/unknown/false | false | `unsupported` | false / `missing_capability`, `capability: "loadSession"` | Child reaped before return; no session stored |
| Harness reports authentication required | false | `authentication_required` | false / `authentication_required` | Explicit status points to `opencode auth login`; no Relay login, credential copy or child relaunch |

An ACP JSON-RPC error code `-32000` (auth required) or `auth_required` stop
reason/error on `session/new` or `session/prompt` is classified generically in
`acp_client` as `AuthenticationRequired`. The profile maps it to the
`authentication_required` status with the next action to run
`opencode auth login` in a terminal. Relay never starts that login, runs
`authenticate`, reads credential files or copies credentials.

## Preserved account, project, model and permissions

- OpenCode owns provider authentication and its own config. Relay passes no
  owner/worker/team Relay credential into the child environment and adds no
  model, permission or login flags.
- The child runs in the authorized canonical project `cwd` and inherits normal
  `HOME`/`XDG_*`/`PATH` and registry env, so existing OpenCode account and
  project config stay in charge.
- No global or per-user OpenCode config is read or written, and no installation
  or provider routing is performed.
- ACP chat is always a new session. `opencode acp` starts its own private
  server per child; the service never attaches to, reuses or drives an existing
  PTY conversation and claims no PTY interoperability.
- Streaming, cancellation, owner-scoped permission decisions and scoped MCP
  use the shared `start_turn`, `cancel`, permission and MCP interfaces; there is
  no OpenCode-specific protocol code. Fixture tests use a temporary `PATH`
  shim named `opencode` (test configuration only) that forwards to the
  deterministic `rust/relay/tests/fixtures/acp_fixture.sh` child.

## Fixture tests

`rust/relay/src/harness_profile.rs` unit tests cover profile selection and
arguments, missing executable resolution, capability gate (unknown/false),
streaming text/tool order, cancellation, one live child, and auth-required
mapping on `session/new`, prompt error and `auth_required` stop reason with no
login request. `rust/relay/tests/session_service_opencode.rs` covers the real
service socket: registered profile launch uses `opencode acp`, one initialize
and one child per new session, two isolated live sessions, preserved workspace
and sanitized account env, missing executable with zero spawns and no session,
and capability/version refusal with child reaping and no PTY fallback. The
fixture returns protocol/capability/error responses only; it never contacts a
provider.

## Real local handshake evidence

Observed on 2026-12-31 22:55–23:05 IST on this macOS arm64 machine against the
installed `opencode v2.5.1`, using a temporary disposable `HOME`, `XDG_CONFIG_HOME`,
`XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME` and working directory. Only
`initialize` (protocol version `1`, empty `clientCapabilities`) was sent; no
login, authenticate, prompt, model call or credential file was used. The child
was started by this check, closed stdin and exited `0` after the reply.

- `opencode --version`: `opencode v2.5.1` (exit 0)
- Initialize reply in 0.177s: protocol version `1`, `agentInfo` OpenCode
  `2.5.1`, `loadSession: true`, `promptCapabilities: {"embeddedContext":true,"image":true}`,
  `mcpCapabilities: {"http":true,"sse":false}`,
  `sessionCapabilities: {additionalDirectories, close, delete, fork, list, resume}`,
  `authMethods: [{"id":"opencode-login","name":"Login with opencode",...}]`.
- The advertised `loadSession` passes the profile capability gate, so chat is
  offered for a new session. This matches the #987 evidence.

## Skipped checks and gaps

- No real OpenCode `session/new` or prompt was sent, so real provider/model
  streaming, tool execution, permission requests and cancellation were not
  exercised against OpenCode; those paths are covered with the deterministic
  fixture through the shared client.
- No `authenticate`, `opencode auth login`, credential read or paid inference.
  Auth-required handling was proven with fixture responses only.
- No live PTY conversation was attached to or reused; PTY interoperability
  remains unsupported by design.
- Session-service turns/streaming over the socket were added later by #995 and
  the combined fixture flow is covered by #994; real OpenCode prompt/model and
  tool paths remain unverified (see [compatibility-matrix.md](compatibility-matrix.md)).
  Windows is not verified.
