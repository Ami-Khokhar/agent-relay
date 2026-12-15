# Native Rust relay client

Opt-in Rust CLI for the local Agent Relay service (issue [#564](https://github.com/Ami-Khokhar/agent-relay/issues/564)). It complements the existing Python client; it does not replace or install it. The executable is named `agent-relay`. Supported platforms are Unix systems; token file ownership checks use Unix facilities.

## Build and check

From this directory:

```sh
cargo build --locked
cargo test --locked
python3 tests/parity.py
```

The parity test expects the relay test helpers in the repository (`test/relay_helpers.py`), Python, and a working Cargo build at `target/debug/agent-relay`. It exercises selected live API calls, offline inspection, worker-context refusal, and MCP tool listing.

## Configuration

Set `AGENT_RELAY_URL` to an HTTP origin using a numeric loopback IP address (`127.0.0.1` or an address in `127.0.0.0/8`, or `::1`) and provide `AGENT_RELAY_TOKEN`, or configure `AGENT_RELAY_TOKEN_FILE`. The default URL is `http://127.0.0.1:43124`. The token file defaults to `~/.config/agent-relay/token`; it must be a regular file owned by the current user with no group or world permissions. The legacy `A2A_RELAY_*` names are also accepted. The client rejects hostnames such as `localhost` and non-loopback URLs, and does not follow redirects.

Owner API commands are unavailable when `AGENT_RELAY_WORKER_TOKEN`, `AGENT_RELAY_TEAM_TOKEN`, or `AGENT_RELAY_PARENT_TASK_ID` is set.

## Examples

```sh
cargo run --locked -- status
cargo run --locked -- history tasks --json
cargo run --locked -- usage --json
cargo run --locked -- sessions list
cargo run --locked -- inbox peek --as my-agent --json
cargo run --locked -- inspect tasks --limit 50 --json
cargo run --locked -- inspect usage --json
cargo run --locked -- mcp
```

`inspect tasks` and `inspect usage` query the local execution ledger without contacting the relay. The ledger defaults to `~/.local/state/agent-relay/executions.sqlite3`; set `AGENT_RELAY_STATE_DIR` (or `A2A_RELAY_STATE_DIR`) to select its directory. These queries open SQLite read-only and reject symlinks in the path.

`mcp` runs the owner-scoped line-oriented JSON-RPC stdio server. Send one JSON-RPC request per line; its tools use the relay API and require normal owner configuration. MCP is unavailable in worker or team context.

## Scope and limitations

This is an opt-in CLI with a subset of relay operations, not a drop-in replacement for every Python client feature. Live requests require the relay to be running and credentials to be configured. Local inspection depends on the compatible local SQLite execution ledger and its schema. Offline inspection currently supports tasks and usage; it does not provide a local snapshot of inbox, sessions, or conversation history. The parity script covers selected behavior rather than exhaustive API equivalence.
