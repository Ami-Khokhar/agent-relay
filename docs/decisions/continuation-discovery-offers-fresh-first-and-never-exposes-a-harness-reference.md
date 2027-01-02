# Continuation discovery offers fresh first and never exposes a harness reference

- Status: accepted
- Code: `rust/relay/src/sessions/continuation.rs`
- Number until January 2027: D117

**Context:** D088 identifies a bound harness session by a live probe, D094 resumes a consented idle session once per finished outcome, and D095 steers a busy session only by explicit opt-in. A caller choosing between a fresh task and a resume had no workspace-scoped way to discover which relay sessions could resume, and any listing that echoed the stored harness reference would hand callers an identifier they must never hold.

**Decision:** Owner-only `GET /v1/sessions/continuations` lists, for one agent and one canonical workspace, the fresh choice first and as the default, then relay sessions with an owner binding for that agent and workspace computed through the existing supported, ambiguous, relay-busy, consent and probe checks. `POST /v1/sessions/{id}/continuations/resolve` accepts only `new` or the opaque `resume:<sessionId>:<agentId>:<bindingRevision>` target for the current binding and reports the same state as a failure reason. Neither route returns a harness reference, starts a turn, creates a task or mutates state, and neither resumes or steers: acting stays with the existing `resume-once` and `steer` routes. `canSteer` is reported separately from `canResume`.

**Consequence:** Callers distinguish starting fresh from resuming by an explicit target tied to a binding revision, bindings outside the requested agent or workspace are invisible rather than merely marked unavailable, and the existing capability, binding, consent and steering contracts keep their meanings.
