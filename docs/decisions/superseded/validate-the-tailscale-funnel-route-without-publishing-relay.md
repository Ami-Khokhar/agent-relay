# Validate the Tailscale Funnel route without publishing Relay

- Status: superseded by "Relay has no public entrance yet"

The cloud client's ability to call a private machine cannot be inferred from a
loopback integration test, and production job execution and connector
compatibility have different acceptance checks. Test Funnel with a standalone,
constant-only MCP endpoint and a disposable credential before making a scoped
Relay endpoint reachable. Consequence: probe success confirms connector
reachability and authentication only; it grants no local job, filesystem, or
owner API access and does not authorize deployment.
