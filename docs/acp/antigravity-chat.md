# Antigravity chat for new sessions (#996)

This slice registers the verified Google Antigravity ACP launch mode behind the
shared client (`rust/relay/src/acp_client.rs`) and the new explicit profile
module (`rust/relay/src/acp_harness.rs`). It follows the compatibility
evidence in [antigravity.md](antigravity.md) (#988) and the shared turn,
permission and MCP contracts in [scoped-mcp.md](scoped-mcp.md) and
[rust-sdk.md](rust-sdk.md). OpenCode and the PTY backend are unchanged. The combined ACP/PTY evidence and gaps are in the
[compatibility matrix](compatibility-matrix.md) (#994).

## Registered profile

| Field | Value |
| --- | --- |
| Profile id / harness | `antigravity` |
| Executable | `agy`, resolved from the launch `PATH` only |
| Arguments | `acp --process-per-session` (fixed, never request-supplied) |
| Transport | ACP v1 newline JSON-RPC over stdio |
| Login owner | Antigravity / Google (`agy acp --login` when the harness asks) |
| Required capability | `mcpCapabilities.http` advertised in `initialize` |

The profile table is code, not a request field. Callers select a registered id;
they never supply a command, arguments, shell or environment. `LaunchEnv`
starts from the process environment or explicit internal per-session pairs and
always strips `AGENT_RELAY_*` and `A2A_RELAY_*`, so an owner token or worker
token cannot pass to the harness.

`--process-per-session` is the tested process mode: #988 observed that both
`agy acp` and `agy acp --process-per-session` complete `initialize`, and the
official ACP integration guidance says the ACP Registry passes
`--process-per-session`. Its help says it serves each session from an isolated
worker process, so each new relay session launches its own child instead of
sharing one long-lived process or session-specific credentials. #988 also
observed the front log name `acp-front-*.log` in this mode; worker-process
isolation itself still needs an authenticated session to prove.

## New-session flow and capability gate

`start_session("antigravity", cwd, env, timeout)`:

1. Resolves `agy` from the configured `PATH` by metadata only. A missing or
   non-executable file returns `missing_executable` with zero spawns, no shell
   and no PTY fallback.
2. Spawns exactly one `agy acp --process-per-session` child and calls the
   shared `AcpSession::start` (one `initialize`, protocol version 1).
   Spawn/write/reply/version errors return `initialize_failed` after cleanup.
3. Requires the profile capability to be explicitly advertised
   (`mcpCapabilities.http: true`). Missing, `false` or unknown never counts as
   support: the initialized child is terminated and the result is
   `capability_unsupported`. No second launch or fallback process is started.
4. Returns `ChatSession`, which reuses the shared `start_turn`, cancellation,
   permission-decision and placement-binding interfaces. Streaming events and
   outcomes are the shared `AcpTurnEvent` / bounded `AcpTurnOutcome` values;
   no Antigravity-specific protocol code is added.

## Authentication stays with Antigravity

Relay implements no login, `authenticate` call, credential copy, token storage,
global config write or keychain read. If the harness rejects `session/new` or
`session/prompt` with JSON-RPC `-32000` `Authentication required` (or
`auth_required`), the shared client returns `AuthenticationRequired` and the
profile surfaces `authentication_required` with guidance to sign in through
Antigravity, for example `agy acp --login`. The session child remains the same
single process for explicit cleanup; no login command, PTY fallback or automatic
second process is launched.

Result codes: `missing_executable`, `initialize_failed`,
`authentication_required`, `capability_unsupported`, `unknown_profile`, plus
the shared turn refusals (`duplicate_submit`, `session_already_used`,
`protocol_error`, and timeouts).

## One launch per new session and isolation

Each `start_session` call launches one child and performs one `initialize`. The
shared session refuses a second turn (`DuplicateSubmit` / `SessionAlreadyUsed`)
without writing another prompt, never replays `initialize`, and never respawns
a dead or exited child. Two sessions launch separate children with separate
pidfiles, environment pairs and session state; no session credentials are
shared between them. Closing/reaping a session leaves no child running.

## Fixture tests

Tests in `rust/relay/src/acp_harness.rs` use disposable temp directories and a
temp `PATH` shim for `agy` that records its exact argv and environment before
execing `rust/relay/tests/fixtures/acp_fixture.sh`. No credentials, login or
provider prompt are used. They cover:

- exact launch argv `acp --process-per-session`, one initialize, advertised
  capability gate and one running child;
- ordered text/tool streaming and final `end_turn`, duplicate/second-turn
  refusal with one `session/new` and one `session/prompt`;
- cancellation returning `Cancelled` with one `session/cancel` and the same
  child;
- missing `agy` (including a non-executable file) returning
  `missing_executable` with no spawn or state under a disposable HOME and no
  PTY path;
- `auth_required` on `session/new` and `auth_required_on_prompt` returning
  explicit `authentication_required` guidance, with zero `authenticate` calls,
  no login and no second process;
- `minimal` (capability unknown) and `falsecaps` capability results returning
  `capability_unsupported`, reaping the only child and sending no
  `session/new`;
- two sessions with distinct pids, markers and disposable config roots, no
  relay credential in either child environment, and a killed child never
  replaced.

## Real local handshake (no credentials)

Run 2026-12-31 23:06 IST on macOS arm64 with disposable `HOME`, `XDG_*` and
`TMPDIR` under `/private/tmp`, using installed `/Users/amteshwar/.local/bin/agy`
(`agy --version` -> `1.5.30`). Only `initialize` was sent to
`agy acp --process-per-session` with `protocolVersion: 1` and empty
`clientCapabilities`; no sign-in, credential read, `session/new`, prompt or
model call was made. The process was closed via stdin and exited 0; the temp
directory was removed.

Observed reply (summarized; matches #988):

- `protocolVersion`: `1`
- `agentInfo`: `{"name":"Antigravity ACP Server","version":"1.5.30"}`
- `agentCapabilities`: `loadSession: true`,
  `promptCapabilities: {image: true, audio: true, embeddedContext: true}`,
  `mcpCapabilities: {http: true}`, `auth: {logout: {}}`,
  session capabilities `additionalDirectories, close, fork, list, load, resume`
- `authMethods` ids: `oauth-personal`, `gemini-api-key`, `agent-platform`

## Gaps not verified

- No real login, `authenticate`, credential copy or `session/new` with the
  installed Antigravity; #988 already recorded `session/new` -> `-32000
  Authentication required` without credentials.
- No real prompt/model call, real tool permission flow, or session-scoped MCP
  server isolation; per-session worker-process isolation remains unverified.
- Only macOS arm64 with `agy 1.5.30` was observed; other versions/platforms
  are unknown. This slice does not add a console/service route, installation
  flow or provider routing.
