#!/usr/bin/env bash
set -euo pipefail
action=$1 checkout=$2 port=$3
for key in AGENT_RELAY_WORKER_TOKEN AGENT_RELAY_TEAM_TOKEN AGENT_RELAY_PARENT_TASK_ID; do
  [ -z "${!key+x}" ] || { echo 'Owner context required' >&2; exit 1; }
done
package="$HOME/.local/share/agent-relay-native"
command="$HOME/.local/bin/agent-relay"
marker='# installed by agent-relay native default installer v1'
installer="$package/install-native-service.sh"
if [ "$action" = doctor ]; then
  echo "runtime: native"
  for service_port in "$port" 43126 43127; do
    if curl --noproxy '*' --silent --fail --output /dev/null --max-time 1 "http://127.0.0.1:$service_port/healthz"; then
      echo "port $service_port: answers"
    else echo "port $service_port: does not answer"; fi
  done
  exit 0
fi
if [ "$action" = uninstall ]; then
  [ -x "$installer" ] || { echo "error: native package missing at $package; cannot safely uninstall" >&2; exit 1; }
  "$installer" uninstall
  if [ ! -L "$command" ] && [ -f "$command" ] && [ "$(sed -n '2p' "$command")" = "$marker" ]; then rm "$command"; fi
  echo "Release timer left unchanged; inspect it before removing it."
  echo "Native package and configuration retained at $package"
  exit 0
fi
if [ -L "$command" ] || { [ -e "$command" ] && [ "$(sed -n '2p' "$command")" != "$marker" ]; }; then
  echo "error: $command belongs to another installation; refusing to replace it" >&2; exit 1
fi
if [ -e "$package" ] || [ -L "$package" ]; then
  [ -d "$package" ] && [ ! -L "$package" ] && [ -f "$package/.default-install" ] && [ -x "$installer" ] || { echo "error: $package already exists; refusing to replace it" >&2; exit 1; }
else
  scratch=$(mktemp -d "${TMPDIR:-/tmp}/agent-relay-build.XXXXXXXX")
  trap 'rm -rf "$scratch"' EXIT
  "$checkout/scripts/package-native.sh" --output-dir "$scratch"
  archives=("$scratch"/*.tar.gz)
  [ "${#archives[@]}" = 1 ] && [ -f "${archives[0]}" ] || { echo 'error: native package not produced' >&2; exit 1; }
  tar -xzf "${archives[0]}" -C "$scratch"
  dirs=("$scratch"/agent-relay-native-*/)
  [ "${#dirs[@]}" = 1 ] || { echo 'error: invalid native package' >&2; exit 1; }
  mkdir -p "$(dirname "$package")"
  touch "${dirs[0]}/.default-install"
  mv "${dirs[0]%/}" "$package"
fi
config="$HOME/.config/agent-relay"
if [ -f "$checkout/config/agents.json" ] && [ ! -e "$config/agents.json" ]; then
  default_registry="$checkout/config/agents.json"
else
  default_registry="$config/agents.json"
fi
registry="${AGENT_RELAY_AGENTS_FILE:-${A2A_AGENTS_FILE:-$default_registry}}"
token="${AGENT_RELAY_TOKEN_FILE:-$config/token}"
umask 077
mkdir -p "$config"
if [ ! -e "$registry" ] && [ ! -L "$registry" ]; then
  [ "$registry" = "$config/agents.json" ] || { echo "error: registry does not exist: $registry" >&2; exit 1; }
  [ -f "$checkout/config/agents.example.json" ] || { echo "error: example registry missing in $checkout/config" >&2; exit 1; }
  cp -n "$checkout/config/agents.example.json" "$registry"
fi
if [ ! -e "$token" ] && [ ! -L "$token" ]; then
  [ "$token" = "$config/token" ] || { echo "error: token does not exist: $token" >&2; exit 1; }
  python3 - "$token" <<'PY'
import os, secrets, sys
fd = os.open(sys.argv[1], os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
with os.fdopen(fd, 'w') as f:
    f.write(secrets.token_hex(32) + '\n')
PY
fi
case "$(uname -s)" in
  Linux) unit="$HOME/.config/systemd/user/agent-relay-native.service" ;;
  Darwin) unit="$HOME/Library/LaunchAgents/com.agent-relay.native.plist" ;;
esac
if [ -e "$unit" ] || [ -L "$unit" ]; then
  if [ -L "$unit" ] || ! grep -q "installed by agent-relay native service installer v1" "$unit"; then
    echo "error: $unit is not an owned native service; refusing to change it" >&2; exit 1
  fi
  echo "native service already exists; leaving it unchanged"
else
  status=0
  "$installer" install --token-file "$token" --agents-file "$registry" --port "$port" --artifacts || status=$?
  [ "$status" = 0 ] || [ "$status" = 3 ] || exit "$status"
fi
mkdir -p "$(dirname "$command")"
if [ ! -e "$command" ]; then
  python3 - "$command" "$marker" "$package/agent-relay" "$port" "$token" "$registry" <<'PY_WRAPPER'
import os, shlex, sys
path, marker, binary, port, token, registry = sys.argv[1:]
words = ['env', 'AGENT_RELAY_PORT=' + port, 'AGENT_RELAY_TOKEN_FILE=' + token,
         'AGENT_RELAY_AGENTS_FILE=' + registry,
         'AGENT_RELAY_STATE_DIR=' + os.path.join(os.environ['HOME'], '.local/state/agent-relay-native-service'),
         'XDG_STATE_HOME=' + os.path.join(os.environ['HOME'], '.local/state/agent-relay-native-service/xdg'), binary]
fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o755)
with os.fdopen(fd, 'w') as f:
    f.write('#!/bin/sh\n' + marker + '\nexec ' + ' '.join(map(shlex.quote, words)) + ' "$@"\n')
PY_WRAPPER
  chmod 755 "$command"
fi
echo "command installed: $command (MCP: agent-relay mcp)"
[ "${status:-0}" = 0 ] || exit "$status"
