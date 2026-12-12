# Editing Relay

Trace a request from its public handler to the state change and back to the
response. Check every producer and consumer before changing a field.

- Keep HTTP and MCP validation, error codes and redaction consistent. Never
  include an owner token or private worker output in public responses.
- Preserve admission, queue and cancellation invariants under the existing
  lock. Do not hold a database transaction across a provider or Relay call.
- Keep single-use claims durable before dispatch. A lost reply cannot authorize
  a second launch. Recheck native pins at admission and dequeue.
- Extract a small responsibility when it helps the current change. Preserve
  public entry points, Python 3.9 compatibility and the standard-library runtime.
- For state format changes test both a fresh database and an existing one.
  For updater work preserve exact revision, consent and recovery checks.

See the [development map](../docs/development.md) for tests by subsystem.
