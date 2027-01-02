# ACP initialization uses a minimal stdio client over existing serde_json and trusts only advertised capabilities

- Status: accepted
- Code: `rust/relay/src/sessions/acp_client.rs`, `docs/acp/rust-sdk.md`
- Number until January 2027: D121

**Context:** The native relay needs a proven ACP client boundary before any slice launches a real agent, and the protocol's optional capabilities are easy to over-claim from absent fields. Evaluating the official `agent-client-protocol` `5.10.0` showed its unconditional `serde_json/preserve_order` feature changes canonical JSON key ordering across this crate and breaks checked digest contracts.

**Decision:** Do not add `agent-client-protocol` to `rust/relay/Cargo.toml` while it enables `serde_json/preserve_order` for the package. Prove ACP v1 `initialize` over local stdio with a minimal hand-written client in `rust/relay/src/sessions/acp_client.rs` using the existing `serde_json`. It sends protocol version `1`, rejects any other negotiated version, maps every optional agent capability to `Unknown` unless the reply advertises it (`true` for flags, an object for session/options/auth capabilities), and leaves missing, `null` and explicit `false` values `Unknown`.

**Consequence:** Later ACP slices can build on this framing and capability contract without a new dependency. Adopting the official SDK requires isolating it or making its `serde_json` features optional so the relay's canonical JSON ordering stays unchanged. Session setup, prompts, real agent launch, unstable features, draft protocol v2 and UI remain out of scope until their own slices.
