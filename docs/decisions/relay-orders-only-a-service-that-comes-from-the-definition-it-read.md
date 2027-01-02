# Relay orders only a service that comes from the definition it read

- Status: accepted
- Code: `rust/relay/src/install/service_manager.rs`
- Number until January 2027: D145

**Context:** launchd labels and systemd units belong to the user account, not to `HOME`. A program or a test with another `HOME` could stop the owner's real relay by its label (#1066).

**Decision:** One function gives orders to launchd and systemd. Before it stops, starts or restarts a loaded service, it asks the service manager which file that service comes from. When that is not the file Relay read, it refuses and changes nothing. A debug build reaches no real service manager.

**Consequence:** No caller can forget the proof. A service that was loaded from another path has to be removed by hand.
