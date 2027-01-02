# A relay that is stopped ends the workers that it started

- Status: accepted
- Code: `rust/relay/src/tasks/engine.rs`, `rust/relay/src/service.rs`
- Number until January 2027: D143

**Context:** On macOS a stopped relay left its workers running. They kept editing files and spending tokens, and the next relay showed their tasks as interrupted.

**Decision:** On `SIGTERM` and `SIGINT` the relay starts no more work, sends `SIGKILL` to the process group of each worker that it started, and exits by the same signal. It waits at most one second for a worker that is just starting. It records nothing: the next start marks those tasks `interrupted`, as after a crash.

**Consequence:** The relay stops only process groups that it started itself and still tracks. After a `SIGKILL` or a crash of the relay, a worker can still run on.
