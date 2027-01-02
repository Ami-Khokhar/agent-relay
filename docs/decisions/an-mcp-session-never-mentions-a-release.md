# An MCP session never mentions a release

- Status: accepted
- Code: `rust/relay/src/mcp/mod.rs`
- Number until January 2027: D110

**Context:** "Scheduled checks only offer release metadata" (D023) let MCP initialization tell a client once about a new version. #721 asks for the opposite: an update notice must never reach a coding agent, because an agent that learns of a release may act on it or spend a turn on it.

**Decision:** MCP initialization reads no release cache and says nothing about releases, in Python and in Rust. The owner learns of a release from a terminal, the owner console or an explicit `check_updates` call. This supersedes that part of D023; the scheduled check still only stores metadata and never installs. It also supersedes D028, because starting an MCP server no longer reads the notice cache.

**Consequence:** The offer that `--cache-offer` stores has no reader. The option stays while installed timers call it, and goes with the timer (#698).
