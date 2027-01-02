# The Rust relay runs on macOS and Linux, and retiring Python ends native Windows support

- Status: accepted
- Number until January 2027: D109

**Context:** #471 asked whether the Rust rewrite should be Unix-only and how many programs it should ship. The packager and the native service installer accept only macOS and Linux, the Rust artifact service does not compile elsewhere, and file ownership checks, service control and the update path all rely on Unix facilities. The Python relay still has Windows branches for finding git.

**Decision:** The Rust relay supports macOS and Linux only. It stays two programs: `rust/relay` for the relay, CLI and MCP server, and `rust` for the artifact service. The Windows branches stay in the Python relay until it is retired, and are not ported.

**Consequence:** Windows users need WSL once Python is retired, and the release notes for that version must say so. #698 tracks the remaining cut-over in place of #471.
