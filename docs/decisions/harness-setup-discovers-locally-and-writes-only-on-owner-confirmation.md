# Harness setup discovers locally and writes only on owner confirmation

- Status: accepted
- Code: `rust/relay/src/agents/harness_setup.rs`
- Number until January 2027: D118

**Context:** Provider-backed Pi and OpenCode profiles declare `harness`/`provider`/`model` identity (see "One Rust effective view describes an agent"), but creating them by hand invites invented providers, stored credentials and accidental edits to an existing registry.

**Decision:** `agent-relay setup --configure` in the native relay finds only regular executable `pi` and `opencode` files on `PATH` by metadata, shows agents already declaring a harness first, and runs nothing during discovery. A harness catalog runs only after the owner agrees to configure that harness, uses only its documented list command with a bounded timeout and output cap, never sends a prompt or reads credential files, and falls back to manual provider/model/command entry on failure or absence. Declining any harness, declining or reaching EOF at `Save these profiles? [y/N]`, or re-selecting an already-declared harness/provider/model/workspace writes nothing. A yes writes atomically at mode `0600`, preserving existing JSON keys, registrations and roles and never modifying an existing agent; generated profiles carry no roles. It resolves the same registry as `serve` (named, existing user, existing checkout, else new user), so saving never creates a higher-priority user file that hides checkout-registered agents, and catalog timeout bounds both the child and draining its stdout, killing the harness process group when a descendant keeps the pipe open.

**Consequence:** Onboarding can discover what is installed without trusting PATH beyond the two named executables at the moment of the catalog call, and a mistaken or aborted run leaves the registry byte-for-byte alone.
