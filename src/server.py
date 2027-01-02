import sys

RESTART = "launchctl kickstart -k gui/$(id -u)/com.agent-relay" if sys.platform == "darwin" else "systemctl --user restart agent-relay"

sys.exit("""Agent Relay no longer runs on Python. This file started nothing and changed no data.

Move your relay to the current program once. You need Rust, from https://rustup.rs. In this checkout, run:
  git checkout 3947264c
  %s
  scripts/package-native.sh --output-dir /tmp/agent-relay-switch
  (cd /tmp/agent-relay-switch && tar -xzf agent-relay-native-*.tar.gz && agent-relay-native-*/install-native-service.sh switch)
  git checkout main
  bash scripts/install-service.sh
  ~/.local/bin/agent-relay setup

The first four start the earlier relay again and hand its tasks, teams and settings over.
The next two install the current program. The last one shows how to connect your agents to it.""" % RESTART)
