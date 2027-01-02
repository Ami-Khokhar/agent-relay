# Diagnostics separate caller, daemon and worker, and never act

- Status: accepted
- Code: `rust/relay/src/diagnostics.rs`
- Number until January 2027: D119

**Context:** A failed delegate can mean the caller never reached the relay, the daemon is unhealthy, the MCP server is stale, or the worker cannot run — and each needs a different fix by a different party. Client helpers that autostart a relay on a missing token also blur "cannot connect" with "will not connect".

**Decision:** One report, shared by `agent-relay diagnose` and MCP `get_relay_status` with diagnostic arguments (no new tool; `{}` keeps the plain status), layers caller connectivity (authenticated `/v1/agents`, which waits for no store), daemon health (unauthenticated `/healthz`, plus the #852 version evidence), one worker's readiness, effective capabilities and identity, and the installed service with its state folder, log and the version that a rollback brings back. The diagnosis carries a stable `reason`, a safe `nextAction`, `ownerInputRequired` and `retrySafe`, with worker problems overriding `mcp_stale`. Probes are direct bounded loopback requests: diagnostics never starts or restarts a relay, creates a task, retries a submission, stores credentials, or echoes a token, command, args, env or URL. An unreachable caller claims no daemon health; `--check` is the existing explicit non-inference Pi auth check.

**Consequence:** A calling agent can name the failing layer and the safe next step, ask the owner only for owner-owned fixes (token, executable, cwd, sign-in in the harness), and reconnect a stale MCP itself instead of restarting anything.
