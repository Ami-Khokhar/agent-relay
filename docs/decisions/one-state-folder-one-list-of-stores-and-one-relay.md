# One state folder, one list of stores and one relay

- Status: accepted
- Code: `rust/relay/src/stores.rs`, `rust/relay/src/autostart.rs`
- Number until January 2027: D147

**Context:** A relay started by hand, an installed one and a switched one each had their own state folder, and `agent-relay mcp` started a relay of its own when the installed one did not answer. Work could end up in two histories. The snapshot of an update held two of the databases (#1066).

**Decision:** The default state folder is `~/.local/state/agent-relay` for every relay. An installed service keeps the folder in its definition. Without a service, the folder of an earlier default that was started last is used when it exists, and `serve` names its folder when it starts. While a relay service is defined, `agent-relay mcp` waits for it and starts nothing. `stores.rs` names every file and folder that Relay writes its work to. Tests fail for a name that is used elsewhere, for a table that is missing from the recorded shape and for a changed table without a new number.

**Consequence:** When the installed relay is broken, agents get an error that names `agent-relay diagnose` instead of an empty relay. Two folders with history are not merged: the one that was used last wins.
