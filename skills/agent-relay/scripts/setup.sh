#!/usr/bin/env bash
# Idempotent setup for agent-relay.
#
# Locates or clones the source, verifies Python 3.9+ when using the legacy Python
# runtime, scaffolds the agent registry
# from the example if missing, runs the self-test, and prints copy-paste MCP
# registration for each client.
#
# Env overrides:
#   AGENT_RELAY_SOURCE   use this existing checkout instead of cloning
#   AGENT_RELAY_DIR      install directory (default: ~/.local/share/agent-relay)
#   AGENT_RELAY_REPO     git URL (default: the project repo)
#   AGENT_RELAY_INSTALL_SKILL=1  link skills/agent-relay into agent skill dirs
#   AGENT_RELAY_SKIP_SELF_TEST=1  skip the full-suite self-test; set by tests that
#                                 only read the printed registration
#
# Flags:
#   --install-skill      same as AGENT_RELAY_INSTALL_SKILL=1
#   --python             print instructions for the legacy Python runtime
set -euo pipefail

REPO_URL="${AGENT_RELAY_REPO:-https://github.com/Ami-Khokhar/agent-relay.git}"
TARGET_DIR="${AGENT_RELAY_DIR:-$HOME/.local/share/agent-relay}"
INSTALL_SKILL="${AGENT_RELAY_INSTALL_SKILL:-0}"
RUNTIME="${AGENT_RELAY_RUNTIME:-}"
for arg in "$@"; do
  case "$arg" in
    --install-skill) INSTALL_SKILL=1 ;;
    --python) RUNTIME=python ;;
    *) echo "warning: unknown argument: $arg" >&2 ;;
  esac
done

case "$RUNTIME" in
  ""|auto|native|python) ;;
  *) echo "error: AGENT_RELAY_RUNTIME must be auto, native, or python" >&2; exit 1 ;;
esac
# Match the service installer's runtime selection, including existing wrappers.
case "$(uname -s)" in
  Linux)
    legacy_unit="$HOME/.config/systemd/user/agent-relay.service"
    native_unit="$HOME/.config/systemd/user/agent-relay-native.service"
    switched_unit="$HOME/.config/systemd/user/agent-relay-native-switched.service" ;;
  Darwin)
    legacy_unit="$HOME/Library/LaunchAgents/com.agent-relay.plist"
    native_unit="$HOME/Library/LaunchAgents/com.agent-relay.native.plist"
    switched_unit="$HOME/Library/LaunchAgents/com.agent-relay.native.switched.plist" ;;
  *) legacy_unit=; native_unit=; switched_unit= ;;
esac
switch_record="$HOME/.local/state/agent-relay-switch/record.json"
if [ -n "$native_unit" ] && { [ -e "$native_unit" ] || [ -L "$native_unit" ]; }; then
  RUNTIME=native
elif [ -n "$switched_unit" ] && { [ -e "$switched_unit" ] || [ -L "$switched_unit" ] || [ -e "$switch_record" ] || [ -L "$switch_record" ]; }; then
  RUNTIME=native
elif [ -z "$RUNTIME" ] || [ "$RUNTIME" = auto ]; then
  if { [ -n "$legacy_unit" ] && { [ -e "$legacy_unit" ] || [ -L "$legacy_unit" ]; }; } || [ -e "$HOME/.local/bin/agent-relay" ] || [ -L "$HOME/.local/bin/agent-relay" ]; then
    RUNTIME=python
  elif [ -n "$native_unit" ]; then
    RUNTIME=native
  else
    RUNTIME=python
  fi
fi

# 1. Python 3.9+ (required only for the legacy Python runtime)
PYTHON=""
if command -v python3 >/dev/null 2>&1; then
  if PY_VERSION="$(python3 -c 'import sys; print("%d.%d" % sys.version_info[:2])' 2>/dev/null)"; then
    PY_MAJOR="${PY_VERSION%%.*}"
    PY_MINOR="${PY_VERSION##*.}"
    if [ "$PY_MAJOR" -gt 3 ] || { [ "$PY_MAJOR" -eq 3 ] && [ "$PY_MINOR" -ge 9 ]; }; then
      PYTHON="$(command -v python3)"
      echo "python $PY_VERSION ok ($PYTHON)"
    elif [ "$RUNTIME" = python ]; then
      echo "error: Python 3.9 or newer is required; found $(python3 --version 2>&1)." >&2
      exit 1
    fi
  elif [ "$RUNTIME" = python ]; then
    echo "error: Python 3.9 or newer is required; python3 failed to run." >&2
    exit 1
  fi
elif [ "$RUNTIME" = python ]; then
  echo "error: Python 3.9 or newer is required but 'python3' was not found." >&2
  exit 1
fi

# 2. Locate or clone the source. The default target is a stable per-user path so running
#    the skill from an unrelated project does not clone into that project.
if [ -n "${AGENT_RELAY_SOURCE:-}" ]; then
  SRC="$AGENT_RELAY_SOURCE"
elif [ -f pyproject.toml ] && grep -q 'name = "agent-relay"' pyproject.toml; then
  SRC="$PWD"
elif [ -d "$TARGET_DIR/.git" ]; then
  SRC="$TARGET_DIR"
  echo "updating existing checkout at $SRC"
  git -C "$SRC" pull --ff-only || echo "warning: could not fast-forward; continuing"
else
  echo "cloning $REPO_URL into $TARGET_DIR"
  mkdir -p "$(dirname "$TARGET_DIR")"
  git clone --depth 1 "$REPO_URL" "$TARGET_DIR"
  SRC="$TARGET_DIR"
fi
SRC="$(cd "$SRC" && pwd)"
echo "source: $SRC"

if [ "$RUNTIME" = python ]; then
  if [ ! -f "$SRC/src/server.py" ] || [ ! -f "$SRC/src/mcp_server.py" ]; then
    echo "error: $SRC does not look like an agent-relay checkout." >&2
    exit 1
  fi
elif [ ! -f "$SRC/config/agents.example.json" ]; then
  echo "error: $SRC does not look like an agent-relay checkout." >&2
  exit 1
fi

# 3. Scaffold the registry in the per-user config directory when the checkout has none.
USER_CONFIG_DIR="$HOME/.config/agent-relay"
USER_CONFIG="$USER_CONFIG_DIR/agents.json"
FIRST_INSTALL=0
if [ ! -f "$SRC/config/agents.json" ] && [ ! -f "$USER_CONFIG" ] && [ -z "${AGENT_RELAY_AGENTS_FILE:-${A2A_AGENTS_FILE:-}}" ]; then
  FIRST_INSTALL=1
  mkdir -p "$USER_CONFIG_DIR"
  cp "$SRC/config/agents.example.json" "$USER_CONFIG"
  echo "created $USER_CONFIG from the example (edit it before starting)"
elif [ -n "${AGENT_RELAY_AGENTS_FILE:-${A2A_AGENTS_FILE:-}}" ]; then
  echo "registry configured by environment"
elif [ -f "$USER_CONFIG" ]; then
  echo "registry present: $USER_CONFIG"
else
  echo "registry present: $SRC/config/agents.json"
fi

# Offer the one-step default only on a fresh install. Existing installations
# retain their prior behavior until the owner chooses to configure preferences.
if [ "$FIRST_INSTALL" = "1" ] && [ -z "${AGENT_RELAY_PARENT_TASK_ID:-}" ]; then
  if [ -n "$PYTHON" ] && [ -f "$SRC/src/preferences_cli.py" ]; then
    if ! "$PYTHON" -I -c 'import sys; sys.path.insert(0, sys.argv[1]); import preferences_cli; preferences_cli.wizard(initial=True)' "$SRC/src"; then
      echo "warning: preferences setup was skipped; run agent-relay preferences configure later" >&2
    fi
  else
    echo "preferences: run agent-relay preferences configure after installing the service"
  fi
fi

# 4. Self-test (non-fatal). This is the whole suite: about six minutes on a cold CI
#    runner, which is longer than any caller that only reads the output below should
#    wait. Such a caller sets AGENT_RELAY_SKIP_SELF_TEST=1.
if [ "${AGENT_RELAY_SKIP_SELF_TEST:-0}" = "1" ]; then
  echo "self-test skipped (AGENT_RELAY_SKIP_SELF_TEST=1)"
elif [ -n "$PYTHON" ]; then
  if ( cd "$SRC" && "$PYTHON" -W ignore::ResourceWarning -m unittest discover -s test -p 'test_*.py' >/dev/null 2>&1 ); then
    echo "self-test passed"
  else
    echo "warning: self-test did not pass; inspect with: cd \"$SRC\" && python3 -m unittest discover -s test -p 'test_*.py'"
  fi
else
  echo "self-test skipped (python3 not found; native runtime)"
fi

# 5. Optionally link the skill into each client's skill directory.
if [ "$INSTALL_SKILL" = "1" ]; then
  for SKILL_ROOT in "$HOME/.claude/skills" "$HOME/.codex/skills" "$HOME/.agents/skills"; do
    mkdir -p "$SKILL_ROOT"
    LINK="$SKILL_ROOT/agent-relay"
    if [ -e "$LINK" ] && [ ! -L "$LINK" ]; then
      echo "warning: $LINK exists and is not a symlink; skipping"
      continue
    fi
    ln -sfn "$SRC/skills/agent-relay" "$LINK"
    echo "linked skill: $LINK -> $SRC/skills/agent-relay"
  done
fi

if [ "$RUNTIME" = python ]; then
  MCP_PROGRAM="$PYTHON"
  MCP_ARG="$SRC/src/mcp_server.py"
  START_CMD="python3 $SRC/src/server.py"
  PREFERENCES_CMD="python3 $SRC/src/cli.py preferences configure"
  INSTALL_CMD="AGENT_RELAY_DIR=$(printf %q "$SRC") bash $(printf %q "$SRC/scripts/install-service.sh") --python"
else
  MCP_PROGRAM="$HOME/.local/bin/agent-relay"
  MCP_ARG="mcp"
  START_CMD="$MCP_PROGRAM serve"
  PREFERENCES_CMD="$MCP_PROGRAM preferences configure"
  INSTALL_CMD="AGENT_RELAY_RUNTIME=native AGENT_RELAY_DIR=$(printf %q "$SRC") bash $(printf %q "$SRC/scripts/install-service.sh")"
fi
MCP_CMD="\"$MCP_PROGRAM\" \"$MCP_ARG\""

# Artifacts are an HTTP surface, not an MCP server, so they get a URL block
# beside the MCP registration instead of a client entry. A checkout without the
# service still says where its state lives instead of omitting the feature.
if [ "$RUNTIME" = native ]; then
  ARTIFACTS_BLOCK="Artifacts (HTML review pages; no MCP registration):
  URL: http://127.0.0.1:43126   content: http://127.0.0.1:43127
  state: ${XDG_STATE_HOME:-$HOME/.local/state}/agent-relay/artifacts
  start now: $HOME/.local/share/agent-relay-native/artifactd serve
  keep it running: bash $SRC/scripts/install-service.sh"
elif [ -f "$SRC/src/artifact_server.py" ]; then
  ARTIFACTS_BLOCK="Artifacts (HTML review pages; no MCP registration):
  URL: http://127.0.0.1:43126   content: http://127.0.0.1:43127
  state: ${XDG_STATE_HOME:-$HOME/.local/state}/agent-relay/artifacts
  start now: $PYTHON $SRC/src/artifact_server.py
  keep it running: bash $SRC/scripts/install-service.sh --python"
else
  ARTIFACTS_BLOCK="Artifacts (HTML review pages; no MCP registration):
  not in this checkout ($SRC/src/artifact_server.py is missing); refresh it to add them.
  state: ${XDG_STATE_HOME:-$HOME/.local/state}/agent-relay/artifacts"
fi

cat <<EOF

Next steps:
  # 1. edit the registry to register your target harnesses:
  #      $USER_CONFIG
  #    (or $SRC/config/agents.json)
  #    or run agent-relay setup --configure to discover local pi/opencode harnesses
  # 2. install and start the service:
  $INSTALL_CMD
  # 3. configure delegation preferences:
  $PREFERENCES_CMD

Register the MCP server after installing the service (HTTP starts on demand):
  Claude Code:
    claude mcp add --scope user agent-relay -e A2A_RELAY_URL=http://127.0.0.1:43124 -- $MCP_CMD
  Codex (~/.codex/config.toml):
    [mcp_servers.agent-relay]
    command = "$MCP_PROGRAM"
    args = ["$MCP_ARG"]
    env = { A2A_RELAY_URL = "http://127.0.0.1:43124" }
  OpenCode (opencode.json):
    { "mcp": { "agent-relay": { "type": "local", "command": ["$MCP_PROGRAM", "$MCP_ARG"],
      "environment": { "A2A_RELAY_URL": "http://127.0.0.1:43124" }, "enabled": true } } }
  Pi / generic JSON:
    { "mcpServers": { "agent-relay": { "command": "$MCP_PROGRAM",
      "args": ["$MCP_ARG"], "env": { "A2A_RELAY_URL": "http://127.0.0.1:43124" } } } }
  omp (~/.omp/agent/mcp.json):
    { "mcpServers": { "agent-relay": { "command": "$MCP_PROGRAM",
      "args": ["$MCP_ARG"], "env": { "A2A_RELAY_URL": "http://127.0.0.1:43124" } } } }

$ARTIFACTS_BLOCK

Verify:
  curl -sS http://127.0.0.1:43124/healthz
  curl -sS -H "authorization: Bearer \$(cat ~/.config/agent-relay/token)" http://127.0.0.1:43124/v1/agents
  bash $SRC/scripts/smoke.sh <agentId>
EOF
