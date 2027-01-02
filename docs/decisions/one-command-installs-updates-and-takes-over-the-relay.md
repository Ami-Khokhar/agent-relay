# One command installs, updates and takes over the relay

- Status: accepted
- Code: `rust/relay/src/install/mod.rs`, `rust/relay/src/install/service_definition.rs`
- Number until January 2027: D144

**Context:** Three shell scripts installed the relay, each with its own service text. None of them could replace a running relay, and a relay that was switched from Python had no way forward at all (#1066).

**Decision:** `agent-relay install` decides from what it finds: nothing, an installed Rust relay, a switched one or a Python one. `scripts/install-service.sh` only builds the checkout and calls it. A replacement runs through the transaction of the package updater, which also journals a changed service definition, so a failure restores the program and the definition together. After a crash the next `install` or `uninstall` finishes the update when the new relay already answers, and undoes it otherwise. An update lets no task start, so to undo it the installer stops the service itself. It leaves a relay alone that reports running work. A definition is on disk at every step, and `uninstall` removes it last, so a command that was cut off can run again. A typed `yes` of the owner in a terminal approves a build of the owner's own checkout. This extends "A native update always needs an approval of the exact release": a signed release still needs its own approval, and `apply-native` cannot apply a checkout build. The service text has one writer, for launchd and systemd, for the relay and the artifact service, and the same code recognises what earlier installers wrote. This supersedes "The release-check timer can migrate independently of Relay services" and "The installer writes one command into the per-user bin directory".

**Consequence:** A new Python service cannot be installed any more. After the takeover of a switched relay, `switch-back` is not possible, and the old service files are in a backup folder in the state folder. A build with uncommitted changes names no commit, so it cannot be installed.
