# The release-check timer's units carry no relay environment

- Status: superseded
- Number until January 2027: D029

`A2A_RELAY_PORT` and `AGENT_RELAY_DIR` used to be set in the update timer's launchd and systemd units alongside the checker's own `ExecStart`. The check is metadata-only: `release_discovery.py --cache-offer` locates the checkout from itself, reads its state from the private device cache, and never talks to the relay, so those variables described a coupling that did not exist; a future reader could also mistake the timer for one that manages the service. The checker units now set only `PATH`, while the relay service's units keep the port and the working directory as before, and the installer's messages and README quickstart describe the timer as a release check. Consequence: the timer keeps its historical unit names (`agent-relay-update.*`, `com.agent-relay.update`) and flags, the relay's configuration is untouched, and tests parse the generated plist with `plistlib` and the systemd sections rather than matching strings, so the environment split is asserted structurally on both service managers.
