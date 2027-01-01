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

## Proven and not exercised
Tests in `rust/relay/src/acp_client.rs` use disposable temp folders and cover:
valid handshake with advertised capabilities; minimal and explicit-false
responses leaving every optional capability `Unknown`; unsupported version
`2`; malformed shape and invalid JSON replies; timeout; and child exit or
absence after each path. Not exercised: session setup, prompts, cancellation,
updates, authentication, MCP, real harness or agent launch, relay runtime
integration, console/UI, official SDK connection and process-group cleanup,
client filesystem/terminal capabilities, unstable features, draft protocol v2
and Windows cleanup. The fixture is a POSIX shell script; the proof runs on
Unix.

## Commands
```sh
cargo build --locked --manifest-path rust/relay/Cargo.toml
cargo test --locked --manifest-path rust/relay/Cargo.toml --bin agent-relay acp_client
```
