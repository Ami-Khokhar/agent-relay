# Rust native task wait limits

- Status: accepted
- Code: `rust/relay/`
- Number until January 2027: D080

The opt-in Rust native client does not probe `/healthz`. It returns errors for waits above the relay limit and never retries a task submission. Callers can retry with a shorter wait or consult `/healthz` `limits.maxWaitMs` where available. The Python MCP continues to clamp waits until the port reaches parity.
