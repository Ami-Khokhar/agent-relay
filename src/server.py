import os
import sys
import time

MAC = sys.platform == "darwin"
RESTART = "launchctl kickstart -k gui/$(id -u)/com.agent-relay" if MAC else "systemctl --user restart agent-relay"

sys.stderr.write("""Agent Relay no longer runs on Python. This file started nothing and changed no data.

Move your relay to the current program once. You need Rust, from https://rustup.rs. In this checkout, run:
  git fetch origin
  git checkout 3947264c
  %s
  scripts/package-native.sh --output-dir /tmp/agent-relay-switch
  (cd /tmp/agent-relay-switch && tar -xzf agent-relay-native-*.tar.gz && agent-relay-native-*/install-native-service.sh switch)
  git checkout main && git pull
  bash scripts/install-service.sh
  ~/.local/bin/agent-relay setup

The first five start the earlier relay again and hand its tasks, teams and settings over.
The next two install the current program. The last one shows how to connect your agents to it.
""" % RESTART)
sys.stderr.flush()
if MAC and os.getppid() == 1:
    time.sleep(3600)
