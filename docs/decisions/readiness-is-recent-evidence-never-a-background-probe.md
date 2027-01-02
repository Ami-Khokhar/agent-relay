# Readiness is recent evidence, never a background probe

- Status: accepted

**Context:** Connectivity work needs to say whether an agent can be used, but a listing that probes executables, networks or providers on every read would be slow, inventing confidence for HTTP agents, and could run model turns or refresh credentials nobody asked for.

**Decision:** The native relay reports readiness only from evidence it already has: a local launchability check, the last finished execution under the same launch-config fingerprint, live engine/HTTP capacity, or the explicit owner `POST /v1/agents/{id}/check`. For Pi that check is the documented `auth check --json --no-refresh` only. Evidence expires after `AGENT_RELAY_READINESS_TTL_MS` and a registry reload discards it.

**Consequence:** `unknown` is a normal answer for HTTP agents and for authentication, an executable alone never claims sign-in, and no readiness read can spend a model turn, refresh a credential, or grant permission. Later connectivity work consumes this evidence instead of probing.
