# Test a cloud MCP connector without exposing Relay

This temporary probe answers one tool, `reachability_probe`, with a fixed
string. It never contacts Relay, reads job state, or starts a worker. A
successful call proves reachability and authentication, not authorization for
jobs, scheduled wake-ups, or macOS worker isolation.

![A hosted connector reaches only the constant probe through Funnel; Relay stays disconnected](funnel-mcp-probe.png)

## Run locally

Use a new random URL-safe value of 24–128 characters (letters, digits, `-`,
`_`); do not reuse a Relay key. Enter it at a hidden terminal prompt. The probe
accepts only a Bearer credential and does not log requests. On macOS (zsh):

```sh
read -rs 'RELAY_PROBE_KEY?Temporary probe key: '
RELAY_PROBE_KEY="$RELAY_PROBE_KEY" python3 scripts/funnel_mcp_probe.py
unset RELAY_PROBE_KEY
```

It listens only on `127.0.0.1:8765` and answers MCP 2025-06-18, the revision
Relay uses, so a pass measures the production handshake. The checked-in HTTP
tests exercise the initialize, tools/list and tools/call requests through that
same CLI. The probe uses stateless Streamable HTTP and does not offer an SSE
stream.

## Temporary Funnel test (manual)

1. Check the exact machine hostname in Tailscale, then restart the probe
   with `--public-host <machine>.<tailnet>.ts.net`. Accept only that Host
   and the loopback listener. Use a disposable test device or an unused
   Funnel configuration. Do not overwrite an existing 443 mapping.
2. Following the [Funnel examples](https://tailscale.com/docs/reference/examples/funnel),
   point a temporary foreground HTTPS Funnel on port 443 at the **probe's**
   loopback port, never at Relay. Funnel is internet-facing even though the
   origin is loopback. Verify that the exact hostname Funnel displays matches
   the configured public hostname. If it doesn't, stop and correct the origin
   configuration before sending a key.
3. Register the exact `https://<machine>.<tailnet>.ts.net/mcp` URL with the
   client. Configure it to send the probe-only key as an Authorization Bearer
   header. If that client/account cannot send that header, record that as a
   blocker rather than dropping auth. Check a live call and a scheduled call
   separately; log only the client, mode and outcome. Expect
   `relay-funnel-probe: ok`, and check that a wrong key is refused.
4. Stop the foreground Funnel, stop the probe, verify the public URL no longer
   serves it from outside the tailnet, and remove the test connector and key.
   Do not reset other Serve or Funnel routes.

Do not leave this probe exposed. It is not a production listener or a
background service. No live vendor result is claimed by the local tests.
