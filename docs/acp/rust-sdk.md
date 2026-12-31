# Rust ACP SDK evaluation and initialization proof
Issue #986 proves ACP v1 initialization over local stdio before later slices
launch real agents or add session flows.

## Official SDK evaluated
`agent-client-protocol` `5.10.0` from
[agentclientprotocol/rust-sdk](https://github.com/agentclientprotocol/rust-sdk)
with its pinned `agent-client-protocol-schema` `1.26.1`. The crate has no
default features; `process` (`AcpAgent` stdio spawning) was evaluated. `stdio`,
`schemars`, unstable features and draft protocol v2 were not. The SDK declares
`rust-version = "1.88.0"` and edition 2024; it compiled with this repository's
Rust `1.98.1`.

### Concrete blocker
`agent-client-protocol` unconditionally requires `serde_json` with
`features = ["preserve_order", "raw_value"]`. Cargo unifies features across the
package graph, so adding it to `rust/relay/Cargo.toml` changes this crate's
`serde_json::Map` from sorted keys to insertion order. The relay relies on that
canonical key order for digests and shared JSON contracts.

While the SDK was temporarily added, existing tests failed, including
`release_consent::tests::python_consumes_record_once` (`consent record digest
does not match its stored identity`) and
`release_operations::tests::activation_cli_fixture` (`release identity digest
differs`). Removing the SDK restored the consent test and removed the digest
mismatch. The SDK is therefore not added and no substitute dependency is added.
Revisit it only if its `serde_json` feature becomes optional or the client is
isolated in another package or process without feature unification. This proof
uses a minimal hand-written stdio JSON-RPC client over the existing
`serde_json`.

## What the client exercises
`rust/relay/src/acp_client.rs` spawns the given command with piped stdin and
stdout, sends JSON-RPC 2.0 `initialize` (`id: 1`, protocol version `1`, empty
client capabilities), and reads one JSON line under a deadline. It checks the
reply object, id, JSON-RPC error, result object and `protocolVersion`, and
accepts only version `1`.

`agentCapabilities` normalization only trusts advertised support:

- `loadSession`, prompt (`image`, `audio`, `embeddedContext`), MCP (`http`,
  `sse`) and auth (`status`, `logout`) flags are `Advertised` only when `true`.
- Session option objects (`list`, `delete`, `additionalDirectories`,
  `systemPrompt`, `options`, `title`, `resume`, `close`) are `Advertised` only
  when objects. Missing, `null`, explicit `false` and wrong-typed optional
  fields stay `Unknown`.

`rust/relay/tests/fixtures/acp_fixture.sh` is the deterministic child. It runs
under `/bin/sh`, records its PID and request, answers from a scripted mode and
waits for stdin EOF. It uses no harness, network or provider. On every exit
path the client closes the child's stdin, gives it a 500 ms grace period, then
kills and reaps it. On timeout it kills and reaps before returning and joins the
reply reader.

## Persistent initialized session
`AcpSession::start(&mut Command, Duration)` in `rust/relay/src/acp_client.rs` is
the companion used by the session service (`docs/session-service.md`). It sends
the same ACP v1 `initialize` request, validates the reply with the same parser
and capability normalization, then keeps the child and its stdin open instead
of tearing it down. `pid()`, `initialization()`, `poll_exit()` and
`is_alive()` expose the bound child without sending further requests.
`terminate_and_reap()` closes stdin, terminates a live child with SIGTERM then
SIGKILL after a bounded wait, reaps it and joins the stdout drain thread. The
parent keeps draining stdout so a live child cannot block on a full pipe; the
session never replays `initialize` or respawns a dead child. The original
one-shot `initialize` keeps its existing close-on-return behaviour.

## Single prompt turn
`AcpSession::start_turn(cwd, text, idempotency_key, timeout)` is the single-turn
interface over one initialized session. It requires an absolute `cwd`, sends
`session/new` with `cwd`, empty `mcpServers` and no client filesystem or
terminal capabilities (initialize keeps `clientCapabilities: {}`), then sends
exactly one `session/prompt` with `[{"type":"text","text":...}]`. The session
gate rejects a duplicate submit with the same idempotency key
(`DuplicateSubmit`) or any second submit (`SessionAlreadyUsed`) before writing
anything, including after the turn finishes or disconnects.

`AcpPromptTurn::next(timeout)` exposes streamed events in arrival order:
`agent_message_chunk` text and `tool_call`/`tool_call_update` tool status
(`toolCallId`, bounded `title` and `status`). `AcpTurnPoll::Finished` is only
returned after the prompt response arrives, or as an explicit failed outcome
when stdout closes mid-turn. The client never reconnects, replays
`session/prompt`, relaunches the child, or implements client `fs/*` or
`terminal/*` methods.

Retained output is bounded per turn: at most `MAX_RETAINED_EVENTS` (128)
events and `MAX_RETAINED_TEXT_BYTES` (16 KiB) of response text. Tool fields are
capped at 256 bytes. Oversize chunks are truncated on a UTF-8 boundary and
later chunks are dropped with explicit `dropped_events`, `dropped_text_bytes`,
`retained_events`, `retained_text_bytes` and `truncated` accounting while the
reader keeps draining the pipe and the prompt response still completes.

`AcpPromptTurn::cancel()` sends at most one `session/cancel` notification for
the active session and returns whether it wrote one. After a response, EOF or a
prior cancel it is a safe `false` no-op. A turn whose stop reason is `cancelled`
(or that was cancelled) reports `AcpTurnOutcome::Cancelled`; a JSON-RPC prompt
error or mid-turn disconnect reports `Failed` (disconnect is explicitly
uncertain). `AcpSession::start_turn` remains single-use, so no second prompt is
sent after a completed or cancelled turn.

Any other server request is answered with JSON-RPC error `-32601`; unknown
notifications are ignored. A malformed `session/request_permission`, a request
for the wrong session or one with no active turn is still answered fail-closed
with JSON-RPC error `-32001` and counted in `permission_requests_denied`; no
option is approved and no client tool runs.

## Owner-scoped permission decisions
No pre-existing console decision store existed in this tree, so #992 introduces
the smallest scoped permission decision registry in `AcpSession` for #995 to
link to the console decision surface. When the child sends
`session/request_permission` during a turn, the reader records a pending
decision and writes nothing to the child. Each record carries an opaque unique
`decisionId`, the bound owner digest, canonical workspace, agent, ACP
`sessionId`, `turnId`, the harness JSON-RPC request id preserved verbatim, safe
tool metadata (`toolCallId` and bounded `title`), the offered options
preserved verbatim (`optionId`, `name`, `kind`), status (`pending`, `answered`,
`cancelled` or `stale`) and the selected option id when answered. Records never
contain the owner credential or its digest.

Owner authorization uses the existing owner credential and binding: the
authenticated owner path supplies the owner credential to `start_turn` and the
turn retains only a SHA-256 digest for comparison. `permission_decisions` and
`answer_permission` require that same non-empty credential; a wrong or missing
credential is refused as `Unauthorized`, writes nothing to the child and leaves
the decision pending. In the session service, peer uid plus owner token remain
the only authority check; turns are not yet exposed over its socket, so the
registry is exercised through `AcpSession`. No second auth path, token fallback
or token storage is added. There is no chat or free-text approval path: only an
explicit structured `answer_permission(decisionId, optionId)` can decide.

Answer validation accepts only an `optionId` actually offered for that request;
unknown option ids are refused (`UnknownOption`) and leave the decision pending.
A valid answer writes exactly one JSON-RPC result to the same harness request:
`{"jsonrpc":"2.0","id":<requestId>,"result":{"outcome":{"outcome":"selected","optionId":"<id>"}}}`.
A repeated answer (same or different option) is refused as `AlreadyAnswered`
and never writes a second response. Selecting an offered `allow_always` option
is a one-time selection returned for that request only: the client stores no
grant and never auto-approves a later request, which stays pending until the
owner answers again. The fixture tests both a second request in the same turn
and a later fresh session.

Cancelling a turn with a pending permission marks the decision `cancelled`,
writes the ACP-specified `{"outcome":{"outcome":"cancelled"}}` result so the
child is not left blocked, and refuses every late answer as `Cancelled`; no
option is approved and no tool runs. A child disconnect/EOF or a turn ending
with a pending decision marks it `stale`; a late answer is refused as `Stale`
with no write, replay or relaunch. Decision ids are unique per session, and an
answer cannot cross sessions, owners, turns or request ids
(`UnknownDecision`/`Unauthorized`).

## Proven and not exercised
Tests in `rust/relay/src/acp_client.rs` use disposable temp folders and cover:
valid handshake with advertised capabilities; minimal and explicit-false
responses leaving every optional capability `Unknown`; unsupported version
`2`; malformed shape and invalid JSON replies; timeout; and child exit or
absence after each path. Persistent-session tests cover a live child after
initialize, explicit close/reap, a child that exits after initialize with no
replay, and failed initialization cleanup. Turn tests cover ordered text/tool
events and final stop reason; session/new absolute cwd and no client
filesystem/terminal capability; isolated concurrent sessions; duplicate submit
writes one prompt; one `session/cancel`, cancelled outcome, live child and
reap; bounded large output with exact dropped accounting; fail-closed
permission error reply; and uncertain disconnect with one prompt and no
replay. `rust/relay/tests/session_service_acp.rs` covers the service's explicit
`--acp-agent` gate, detach/reattach, owner and workspace refusal, dead-child
reporting, close/stop reap and clean shutdown. Permission tests cover allow,
deny, repeated answer, wrong owner/missing credential, unknown option and
verbatim choices, cancel with late answer, stale answer after disconnect,
one-time `allow_always` with a later request still pending, and cross-session
isolation, all through the deterministic fixture with no real harness. Scoped Relay MCP payloads and the capability-gated `session/new` helper are in
[scoped-mcp](scoped-mcp.md). Not
exercised: authentication beyond owner credential comparison, MCP, real harness
or agent launch, relay runtime integration, console/UI, session-service socket
turn or permission ops, official SDK connection and process-group cleanup,
client filesystem/terminal capabilities, unstable features, draft protocol v2,
GUI/provider-specific logic and Windows cleanup. The fixture is a POSIX shell
script; the proof runs on Unix.

## Commands
```sh
cargo build --locked --manifest-path rust/relay/Cargo.toml
cargo test --locked --manifest-path rust/relay/Cargo.toml --bin agent-relay acp_client
```
