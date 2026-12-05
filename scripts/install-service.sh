#!/usr/bin/env bash
# Install agent-relay's HTTP services as per-user services.
#
# The relay and (when the checkout has one) the artifact service are installed
# and supervised together.
#
# macOS: ~/Library/LaunchAgents/com.agent-relay.plist,
#        ~/Library/LaunchAgents/com.agent-relay.artifacts.plist (launchd)
# Linux: ~/.config/systemd/user/agent-relay.service,
#        ~/.config/systemd/user/agent-relay-artifacts.service (systemd --user)
#
# Usage:
#   scripts/install-service.sh            install and start the services, and a
#                                   scheduled metadata-only release check every
#                                   6 hours; it never installs or restarts
#   scripts/install-service.sh --no-update-timer
#                                   install the services only and remove a
#                                   release-check timer left by an earlier
#                                   install; update the checkout yourself with
#                                   scripts/update.sh
#   scripts/install-service.sh --with-update-timer
#                                   accepted for old callers; the timer is now
#                                   the default
#   scripts/install-service.sh --doctor
#                                   report whether the artifact ports answer;
#                                   read-only, changes nothing
#   scripts/install-service.sh --uninstall   (removes the services and the
#                                   release-check timer if one is installed)
#
# Env:
#   AGENT_RELAY_DIR      source checkout (default ~/.local/share/agent-relay)
#   AGENT_RELAY_PYTHON   python interpreter (default: the python3 on PATH)
#   A2A_AGENTS_FILE      registry path (default: the checkout's config/agents.json)
#   A2A_RELAY_PORT       listen port (default 43124)
#   AGENT_ARTIFACTS_PORT artifact API port (default 43126)
#   AGENT_ARTIFACTS_CONTENT_PORT
#                        artifact content port (default: the API port + 1)
#   AGENT_RELAY_PATH     extra PATH entries for the service (colon separated)
#   AGENT_RELAY_UPDATE_INTERVAL_SECS  release-check timer period (default 21600 = 6 h)
set -euo pipefail

TARGET_DIR="${AGENT_RELAY_DIR:-$HOME/.local/share/agent-relay}"
UPDATE_LABEL="com.agent-relay.update"
ARTIFACTS_LABEL="com.agent-relay.artifacts"
UPDATE_INTERVAL="${AGENT_RELAY_UPDATE_INTERVAL_SECS:-21600}"
PYTHON="${AGENT_RELAY_PYTHON:-$(command -v python3 || true)}"
PORT="${A2A_RELAY_PORT:-${AGENT_RELAY_PORT:-43124}}"
ARTIFACT_PORT="${AGENT_ARTIFACTS_PORT:-43126}"
ARTIFACT_CONTENT_PORT="${AGENT_ARTIFACTS_CONTENT_PORT:-$((ARTIFACT_PORT + 1))}"
LABEL="com.agent-relay"
LOG_DIR="$HOME/.local/state/agent-relay"
BIN_DIR="$HOME/.local/bin"
COMMAND="$BIN_DIR/agent-relay"

WITH_UPDATE_TIMER=1
UNINSTALL=0
DOCTOR=0
for arg in "$@"; do
  case "$arg" in
    --with-update-timer) ;;
    --no-update-timer) WITH_UPDATE_TIMER=0 ;;
    --uninstall) UNINSTALL=1 ;;
    --doctor) DOCTOR=1 ;;
    *) echo "warning: unknown argument: $arg" >&2 ;;
  esac
done

# One loopback TCP probe, bounded so a doctor run never hangs. Exit 0 only
# when something accepts the connection.
probe_tcp() {
  "$PYTHON" - "$1" <<'PY_PROBE'
import socket
import sys
try:
    socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=0.5).close()
except OSError:
    raise SystemExit(1)
PY_PROBE
}

report_artifact_port() {
  if probe_tcp "$2"; then
    echo "$1: http://127.0.0.1:$2 answers"
  else
    echo "$1: http://127.0.0.1:$2 does not answer"
  fi
}

# A doctor run is read-only: report the artifact ports before the ownership
# rule or the checkout layout can refuse the run.
if [ "$DOCTOR" = "1" ]; then
  if [ -z "$PYTHON" ] || [ ! -x "$PYTHON" ]; then
    echo "error: python3 not found; set AGENT_RELAY_PYTHON to an absolute path" >&2
    exit 1
  fi
  echo "checkout: $TARGET_DIR"
  if [ -f "$TARGET_DIR/src/artifact_server.py" ]; then
    report_artifact_port "artifact API" "$ARTIFACT_PORT"
    report_artifact_port "artifact content" "$ARTIFACT_CONTENT_PORT"
  else
    echo "artifact service: not present in $TARGET_DIR; refresh the checkout"
  fi
  echo "artifact state: ${XDG_STATE_HOME:-$HOME/.local/state}/agent-relay/artifacts"
  exit 0
fi

# Install and uninstall apply one ownership rule: a file this installer did
# not write is never replaced or removed. Refuse before touching the service,
# so a foreign agent-relay program is neither destroyed nor reported installed.
if [ "$UNINSTALL" = "0" ]; then
  if [ -L "$COMMAND" ]; then
    echo "error: $COMMAND is a symlink, not the installer's wrapper; refusing to replace it" >&2
    exit 1
  elif [ -e "$COMMAND" ]; then
    FIRST_LINE="$(sed -n '1p' "$COMMAND" 2>/dev/null || true)"
    SECOND_LINE="$(sed -n '2p' "$COMMAND" 2>/dev/null || true)"
    case "$SECOND_LINE" in
      "# installed by agent-relay scripts/install-service.sh"|exec\ *src/cli.py*)
        if [ "$FIRST_LINE" != "#!/bin/sh" ]; then
          echo "error: $COMMAND exists and was not written by this installer; refusing to replace it" >&2
          exit 1
        fi
        ;;
      *)
        echo "error: $COMMAND exists and was not written by this installer; refusing to replace it" >&2
        exit 1
        ;;
    esac
  fi
fi

if [ "$UNINSTALL" = "1" ]; then
  # Remove only the wrapper this installer writes. A file the user or another
  # tool put here is not ours to delete.
  BIN_DIR="$HOME/.local/bin"
  COMMAND="$BIN_DIR/agent-relay"
  if [ -L "$COMMAND" ]; then
    echo "left $COMMAND: not the installer's wrapper"
  elif [ -e "$COMMAND" ]; then
    FIRST_LINE="$(sed -n '1p' "$COMMAND" 2>/dev/null || true)"
    SECOND_LINE="$(sed -n '2p' "$COMMAND" 2>/dev/null || true)"
    case "$SECOND_LINE" in
      "# installed by agent-relay scripts/install-service.sh"|exec\ *src/cli.py*)
        if [ "$FIRST_LINE" = "#!/bin/sh" ]; then
          rm -f "$COMMAND"
          echo "removed $COMMAND"
        else
          echo "left $COMMAND: not the installer's wrapper"
        fi
        ;;
      *)
        echo "left $COMMAND: not the installer's wrapper"
        ;;
    esac
  fi
  if [ "$(uname -s)" = "Darwin" ]; then
    PLIST="$HOME/Library/LaunchAgents/$LABEL.plist"
    launchctl unload "$PLIST" 2>/dev/null || true
    if [ -f "$PLIST" ]; then
      rm -f "$PLIST"
      echo "removed $PLIST"
    else
      echo "relay service not installed ($PLIST was already absent)"
    fi
    ARTIFACTS_PLIST="$HOME/Library/LaunchAgents/$ARTIFACTS_LABEL.plist"
    launchctl unload "$ARTIFACTS_PLIST" 2>/dev/null || true
    if [ -f "$ARTIFACTS_PLIST" ]; then
      rm -f "$ARTIFACTS_PLIST"
      echo "removed $ARTIFACTS_PLIST"
    else
      echo "artifact service not installed ($ARTIFACTS_PLIST was already absent)"
    fi
    UPDATE_PLIST="$HOME/Library/LaunchAgents/$UPDATE_LABEL.plist"
    REMOVED_UPDATE_TIMER=0
    if launchctl bootout "gui/$(id -u)/$UPDATE_LABEL" 2>/dev/null; then
      REMOVED_UPDATE_TIMER=1
    elif launchctl unload "$UPDATE_PLIST" 2>/dev/null; then
      REMOVED_UPDATE_TIMER=1
    fi
    if [ -f "$UPDATE_PLIST" ]; then
      rm -f "$UPDATE_PLIST"
      REMOVED_UPDATE_TIMER=1
    fi
    if [ "$REMOVED_UPDATE_TIMER" = "1" ]; then
      echo "removed the release-check timer ($UPDATE_LABEL)"
    else
      echo "no release-check timer installed ($UPDATE_PLIST was already absent)"
    fi
  else
    UNIT="$HOME/.config/systemd/user/agent-relay.service"
    systemctl --user disable --now agent-relay.service 2>/dev/null || true
    rm -f "$UNIT"
    systemctl --user daemon-reload 2>/dev/null || true
    echo "removed $UNIT"
    ARTIFACT_UNIT="$HOME/.config/systemd/user/agent-relay-artifacts.service"
    systemctl --user disable --now agent-relay-artifacts.service 2>/dev/null || true
    rm -f "$ARTIFACT_UNIT"
    systemctl --user daemon-reload 2>/dev/null || true
    echo "removed $ARTIFACT_UNIT"
    systemctl --user disable --now agent-relay-update.timer 2>/dev/null || true
    rm -f "$HOME/.config/systemd/user/agent-relay-update.service" \
          "$HOME/.config/systemd/user/agent-relay-update.timer"
    systemctl --user daemon-reload 2>/dev/null || true
    echo "removed agent-relay-update.timer"
  fi
  exit 0
fi

if [ -z "$PYTHON" ] || [ ! -x "$PYTHON" ]; then
  echo "error: python3 not found; set AGENT_RELAY_PYTHON to an absolute path" >&2
  exit 1
fi

if [ ! -f "$TARGET_DIR/src/server.py" ]; then
  echo "error: $TARGET_DIR does not look like an agent-relay checkout" >&2
  echo "       set AGENT_RELAY_DIR to an existing checkout containing src/server.py" >&2
  echo "       then rerun this installer" >&2
  exit 1
fi
# The scheduled release check runs the checkout's checker; validate it before
# anything is created or scheduled so a partial checkout still installs with
# --no-update-timer.
if [ "$WITH_UPDATE_TIMER" = "1" ] && [ ! -f "$TARGET_DIR/src/release_discovery.py" ]; then
  echo "error: $TARGET_DIR/src/release_discovery.py not found; the scheduled" >&2
  echo "       release check runs it" >&2
  REFRESH_DIR="$(cd "$TARGET_DIR" && pwd)"
  if [ -f "$REFRESH_DIR/scripts/update.sh" ] && [ -d "$REFRESH_DIR/.git" ]; then
    echo "       refresh this checkout without restarting its service:" >&2
    printf '       AGENT_RELAY_DIR=%q bash %q --no-restart\n' \
      "$REFRESH_DIR" "$REFRESH_DIR/scripts/update.sh" >&2
  else
    if [ ! -f "$REFRESH_DIR/scripts/update.sh" ]; then
      echo "       $REFRESH_DIR/scripts/update.sh not found" >&2
    fi
    if [ -f "$REFRESH_DIR/.git" ]; then
      echo "       $REFRESH_DIR/.git is a file; this updater requires a .git directory" >&2
    elif [ ! -d "$REFRESH_DIR/.git" ]; then
      echo "       $REFRESH_DIR/.git directory not found" >&2
    fi
    echo "       re-clone or restore a complete Git checkout at $REFRESH_DIR" >&2
  fi
  echo "       then rerun this installer, or pass --no-update-timer for the service only" >&2
  exit 1
fi

# Services do not inherit the login shell PATH. Include the usual per-user tool dirs so
# agent CLIs (codex, claude, pi, opencode, dsh) resolve.
SERVICE_PATH="$HOME/.local/bin:$HOME/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
if [ -n "${AGENT_RELAY_PATH:-}" ]; then
  SERVICE_PATH="$AGENT_RELAY_PATH:$SERVICE_PATH"
fi

mkdir -p "$LOG_DIR"

if [ "$(uname -s)" = "Darwin" ]; then
  PLIST="$HOME/Library/LaunchAgents/$LABEL.plist"
  mkdir -p "$(dirname "$PLIST")"
  cat > "$PLIST" <<PLIST_EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$LABEL</string>
  <key>ProgramArguments</key>
  <array>
    <string>$PYTHON</string>
    <string>$TARGET_DIR/src/server.py</string>
  </array>
  <key>WorkingDirectory</key><string>$TARGET_DIR</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key><string>$SERVICE_PATH</string>
    <key>A2A_RELAY_PORT</key><string>$PORT</string>
  </dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>StandardOutPath</key><string>$LOG_DIR/relay.log</string>
  <key>StandardErrorPath</key><string>$LOG_DIR/relay.log</string>
</dict>
</plist>
PLIST_EOF
  launchctl unload "$PLIST" 2>/dev/null || true
  launchctl load "$PLIST"
  echo "installed and started $PLIST"
  echo "log: $LOG_DIR/relay.log"
else
  UNIT="$HOME/.config/systemd/user/agent-relay.service"
  mkdir -p "$(dirname "$UNIT")"
  cat > "$UNIT" <<UNIT_EOF
[Unit]
Description=agent-relay local task service
After=network.target

[Service]
Type=simple
WorkingDirectory=$TARGET_DIR
Environment=PATH=$SERVICE_PATH
Environment=A2A_RELAY_PORT=$PORT
ExecStart=$PYTHON $TARGET_DIR/src/server.py
Restart=on-failure
RestartSec=2

[Install]
WantedBy=default.target
UNIT_EOF
  systemctl --user daemon-reload
  systemctl --user enable --now agent-relay.service
  echo "installed and started $UNIT"
  echo "log: journalctl --user -u agent-relay -f"
fi

# The artifact service is the project's review surface. Install and supervise it
# beside the relay when this checkout has it; when it does not, say where the
# state lives and how to start it instead of silently omitting half the product.
if [ -f "$TARGET_DIR/src/artifact_server.py" ]; then
  if [ "$(uname -s)" = "Darwin" ]; then
    ARTIFACTS_PLIST="$HOME/Library/LaunchAgents/$ARTIFACTS_LABEL.plist"
    mkdir -p "$(dirname "$ARTIFACTS_PLIST")"
    cat > "$ARTIFACTS_PLIST" <<PLIST_EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$ARTIFACTS_LABEL</string>
  <key>ProgramArguments</key>
  <array>
    <string>$PYTHON</string>
    <string>$TARGET_DIR/src/artifact_server.py</string>
  </array>
  <key>WorkingDirectory</key><string>$TARGET_DIR</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key><string>$SERVICE_PATH</string>
    <key>AGENT_ARTIFACTS_PORT</key><string>$ARTIFACT_PORT</string>
    <key>AGENT_ARTIFACTS_CONTENT_PORT</key><string>$ARTIFACT_CONTENT_PORT</string>
  </dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>StandardOutPath</key><string>$LOG_DIR/artifacts.log</string>
  <key>StandardErrorPath</key><string>$LOG_DIR/artifacts.log</string>
</dict>
</plist>
PLIST_EOF
    launchctl unload "$ARTIFACTS_PLIST" 2>/dev/null || true
    launchctl load "$ARTIFACTS_PLIST"
    echo "installed and started $ARTIFACTS_PLIST"
    echo "artifact log: $LOG_DIR/artifacts.log"
  else
    ARTIFACT_UNIT="$HOME/.config/systemd/user/agent-relay-artifacts.service"
    mkdir -p "$(dirname "$ARTIFACT_UNIT")"
    cat > "$ARTIFACT_UNIT" <<UNIT_EOF
[Unit]
Description=agent-relay local artifact service
After=network.target

[Service]
Type=simple
WorkingDirectory=$TARGET_DIR
Environment=PATH=$SERVICE_PATH
Environment=AGENT_ARTIFACTS_PORT=$ARTIFACT_PORT
Environment=AGENT_ARTIFACTS_CONTENT_PORT=$ARTIFACT_CONTENT_PORT
ExecStart=$PYTHON $TARGET_DIR/src/artifact_server.py
Restart=on-failure
RestartSec=2

[Install]
WantedBy=default.target
UNIT_EOF
    systemctl --user daemon-reload
    systemctl --user enable --now agent-relay-artifacts.service
    echo "installed and started $ARTIFACT_UNIT"
    echo "artifact log: journalctl --user -u agent-relay-artifacts -f"
  fi
  echo "artifacts: http://127.0.0.1:$ARTIFACT_PORT (content: http://127.0.0.1:$ARTIFACT_CONTENT_PORT)"
  echo "artifact state: ${XDG_STATE_HOME:-$HOME/.local/state}/agent-relay/artifacts"
else
  echo "artifacts: not installed; this checkout has no src/artifact_server.py"
  echo "  artifacts live in ${XDG_STATE_HOME:-$HOME/.local/state}/agent-relay/artifacts"
  echo "  refresh $TARGET_DIR to add the service, or start it yourself:"
  echo "  $PYTHON $TARGET_DIR/src/artifact_server.py"
fi

# The agent-relay command goes in the per-user bin directory. That directory is
# not on the default macOS login PATH, so say how to add it instead of assuming
# it is there.
BIN_DIR="$HOME/.local/bin"
mkdir -p "$BIN_DIR"
if [ -f "$TARGET_DIR/src/cli.py" ]; then
  {
    echo '#!/bin/sh'
    echo '# installed by agent-relay scripts/install-service.sh'
    # The canonical port name wins over any A2A_RELAY_PORT the caller exported,
    # so `agent-relay info` names the port the service was installed with.
    printf 'exec env AGENT_RELAY_PORT=%q %q %q "$@"\n' \
      "$PORT" "$PYTHON" "$TARGET_DIR/src/cli.py"
  } > "$BIN_DIR/agent-relay"
  chmod +x "$BIN_DIR/agent-relay"
  echo "command installed: $BIN_DIR/agent-relay (run 'agent-relay info' for the"
  echo "relay URL, artifact page, token path and checkout in use)"
  # PATH is optional in the installer's environment: read it with a default
  # under `set -u`, and keep the directory literal so glob characters in HOME
  # cannot change the match.
  case ":${PATH:-}:" in
    *":${BIN_DIR}:"*) ;;
    *)
      echo "warning: $BIN_DIR is not on your PATH; add it with:"
      printf '  export PATH="%s:$PATH"\n' "$BIN_DIR"
      ;;
  esac
else
  echo "warning: $TARGET_DIR/src/cli.py not found; no agent-relay command installed" >&2
fi

echo "verify: curl -sS http://127.0.0.1:$PORT/healthz"
if [ -f "$TARGET_DIR/src/artifact_server.py" ]; then
  echo "verify artifacts: curl -sS http://127.0.0.1:$ARTIFACT_PORT/healthz"
fi

# Scheduled release metadata check (on unless --no-update-timer). The check can
# run from a source checkout or packaged install and never changes installed files.
if [ "$WITH_UPDATE_TIMER" = "0" ]; then
  # --no-update-timer also removes a timer that an earlier install left behind. Only the
  # release-check timer goes: the relay service installed above stays as it is.
  REMOVED_TIMER=0
  if [ "$(uname -s)" = "Darwin" ]; then
    UPDATE_PLIST="$HOME/Library/LaunchAgents/$UPDATE_LABEL.plist"
    if launchctl bootout "gui/$(id -u)/$UPDATE_LABEL" 2>/dev/null; then
      REMOVED_TIMER=1
    elif launchctl unload "$UPDATE_PLIST" 2>/dev/null; then
      REMOVED_TIMER=1
    fi
    if [ -f "$UPDATE_PLIST" ]; then
      rm -f "$UPDATE_PLIST"
      REMOVED_TIMER=1
    fi
  else
    UNIT_DIR="$HOME/.config/systemd/user"
    if [ -f "$UNIT_DIR/agent-relay-update.timer" ] || [ -f "$UNIT_DIR/agent-relay-update.service" ]; then
      systemctl --user disable --now agent-relay-update.timer 2>/dev/null || true
      rm -f "$UNIT_DIR/agent-relay-update.service" "$UNIT_DIR/agent-relay-update.timer"
      systemctl --user daemon-reload 2>/dev/null || true
      REMOVED_TIMER=1
    fi
  fi
  if [ "$REMOVED_TIMER" = "1" ]; then
    echo "removed the existing release-check timer (--no-update-timer): this checkout changes only when you run scripts/update.sh"
  else
    echo "no release-check timer installed (--no-update-timer): this checkout changes only when you run scripts/update.sh"
  fi
fi
if [ "$WITH_UPDATE_TIMER" = "1" ]; then
  if [ "$(uname -s)" = "Darwin" ]; then
    UPDATE_PLIST="$HOME/Library/LaunchAgents/$UPDATE_LABEL.plist"
    mkdir -p "$(dirname "$UPDATE_PLIST")" "$HOME/Library/Logs/agent-relay"
    cat > "$UPDATE_PLIST" <<PLIST_EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$UPDATE_LABEL</string>
  <key>ProgramArguments</key>
  <array>
    <string>$PYTHON</string>
    <string>$TARGET_DIR/src/release_discovery.py</string>
    <string>--cache-offer</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key><string>$SERVICE_PATH</string>
  </dict>
  <key>StartInterval</key><integer>$UPDATE_INTERVAL</integer>
  <key>RunAtLoad</key><true/>
  <key>StandardOutPath</key><string>$HOME/Library/Logs/agent-relay/update.log</string>
  <key>StandardErrorPath</key><string>$HOME/Library/Logs/agent-relay/update.log</string>
</dict>
</plist>
PLIST_EOF
    launchctl unload "$UPDATE_PLIST" 2>/dev/null || true
    launchctl load "$UPDATE_PLIST"
    echo "release-check timer installed: $UPDATE_PLIST (every ${UPDATE_INTERVAL}s)"
    echo "release-check log: $HOME/Library/Logs/agent-relay/update.log"
  else
    UPDATE_SERVICE="$HOME/.config/systemd/user/agent-relay-update.service"
    UPDATE_TIMER="$HOME/.config/systemd/user/agent-relay-update.timer"
    mkdir -p "$(dirname "$UPDATE_SERVICE")"
    cat > "$UPDATE_SERVICE" <<UNIT_EOF
[Unit]
Description=agent-relay metadata-only release check

[Service]
Type=oneshot
Environment=PATH=$SERVICE_PATH
ExecStart=$PYTHON $TARGET_DIR/src/release_discovery.py --cache-offer
UNIT_EOF
    cat > "$UPDATE_TIMER" <<UNIT_EOF
[Unit]
Description=Run the agent-relay release check periodically

[Timer]
OnBootSec=10min
OnUnitActiveSec=$UPDATE_INTERVAL

[Install]
WantedBy=timers.target
UNIT_EOF
    systemctl --user daemon-reload
    systemctl --user enable --now agent-relay-update.timer
    echo "release-check timer installed: $UPDATE_TIMER (every ${UPDATE_INTERVAL}s)"
  fi
fi
