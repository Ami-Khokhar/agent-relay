# Rust updates only a native package

- Status: accepted
- Code: `rust/relay/src/releases/package_operations.rs`
- Number until January 2027: D138

**Context:** Rust had two updaters. One could only update a Python checkout: it looked for `src/server.py`, the Python updater and the Python service in the target. The other updates the native package. Every change to releases had to hold for both (#1061).

**Decision:** Only the package updater stays. The 17 `agent-relay release` commands that inspect, approve, stage, drain, activate or recover a checkout are gone. This supersedes "Native release staging consumes shared consent", "Native drain rehearsal requires independent staged proof" and "Native source activation remains an internal primitive". The Python service keeps its own updater until that service is removed.

**Consequence:** Rust cannot update a checkout. The Rust server still stays closed while a transaction of the Python updater is open. `recover-native` refuses such a transaction, changes nothing and, like `status-native`, names the Python command that finishes it.
