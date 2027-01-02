# Rust development

The relay and the artifact daemon are separate Cargo packages. Each has its own
manifest and lockfile. Run these commands from the repository root.

| Package | Manifest | Entry point | Closest tests |
|---|---|---|---|
| `agent-relay-native` | `rust/relay/Cargo.toml` | `rust/relay/src/main.rs` builds `agent-relay`. `agent-relay serve` starts `rust/relay/src/service.rs`, and `agent-relay mcp` starts `rust/relay/src/mcp/mod.rs`. | Unit tests in the same `rust/relay/src/` module. Integration tests are in `rust/relay/tests/`, including Python tests that start the built program. |
| `artifactd` | `rust/Cargo.toml` | `rust/src/main.rs` builds `artifactd`, the artifact service and its CLI. | Unit tests in `rust/src/`, and integration tests in `rust/tests/cli.rs`. |

To list the unit tests for one relay module, change `mcp::` to that module's name:

```sh
cargo build --locked --manifest-path rust/relay/Cargo.toml
cargo test --locked --manifest-path rust/relay/Cargo.toml --bin agent-relay mcp:: -- --list
cargo test --locked --manifest-path rust/relay/Cargo.toml --test connectivity_e2e -- --list
```

To run those tests, remove `-- --list`. Cargo test filters match substrings.
`python3 scripts/ci_tests.py service -k modern_mcp_skills_embedded_bytes` builds the
relay and runs one Python test in `rust/relay/tests`. Without arguments it runs them all.

For `artifactd`, list unit tests or integration tests separately:

```sh
cargo build --locked --manifest-path rust/Cargo.toml
cargo test --locked --manifest-path rust/Cargo.toml --bin artifactd cli:: -- --list
cargo test --locked --manifest-path rust/Cargo.toml --test cli -- --list
```

Cargo writes the relay to `rust/relay/target/debug/agent-relay` and the artifact
daemon to `rust/target/debug/artifactd`. If you set an absolute
`CARGO_TARGET_DIR`, Cargo writes both binaries to that directory's `debug/`
subdirectory.

See the [development guide](../docs/development.md) to try a change on a separate relay,
and the root [agent instructions](../AGENTS.md) for the code of each part, the invariants
and the one command that runs every check.
