# One Rust effective view describes an agent

- Status: accepted

**Context:** Agent identity and adapter facts were assembled where each reader needed them, so later connectivity work risked drifting from the listing semantics clients already see.

**Decision:** `agents::listing::effective` in the native relay is the single effective view of an agent: declared `harness`/`provider`/`model` identity (never inferred from command, args or env), adapter, cancellation, limits, policy, sessions, roles and launchability. The legacy `GET /v1/agents` listing is unchanged for legacy agents and adds `harness`/`provider` only when declared. Capabilities describe what an adapter can do and never grant permission.

**Consequence:** Later work consumes this view and the owner-only `GET /v1/agents/{id}` detail route instead of re-deriving identity or limits, and a semantics change lands in one place.
