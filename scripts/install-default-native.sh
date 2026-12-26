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
  [ -d "$package" ] && [ ! -L "$package" ] && [ -f "$package/.default-install" ] && [ ! -L "$package/.default-install" ] && [ -f "$installer" ] && [ ! -L "$installer" ] && [ -x "$installer" ] || { echo "error: owned native package missing at $package; cannot safely uninstall" >&2; exit 1; }
  "$installer" uninstall
  if [ ! -L "$command" ] && [ -f "$command" ] && [ "$(sed -n '2p' "$command")" = "$marker" ]; then rm "$command"; fi
  timer_marker='installed by agent-relay native default timer v1'
  case "$(uname -s)" in
    Linux)
      timer_dir="$HOME/.config/systemd/user"
      timer="$timer_dir/agent-relay-update.timer"
      job="$timer_dir/agent-relay-update.service"
      if [ -f "$timer" ] && [ ! -L "$timer" ] && [ -f "$job" ] && [ ! -L "$job" ] &&
         grep -q "$timer_marker" "$timer" && grep -q "$timer_marker" "$job"; then
        safe=1
        for name in agent-relay-update.timer agent-relay-update.service; do
          load=$(systemctl --user show -p LoadState --value "$name") || safe=0
          fragment=$(systemctl --user show -p FragmentPath --value "$name") || safe=0
          dropins=$(systemctl --user show -p DropInPaths --value "$name") || safe=0
          [ "$load" = loaded ] && [ "$fragment" = "$timer_dir/$name" ] && [ -z "$dropins" ] || safe=0
        done
        state=$(systemctl --user show -p ActiveState --value agent-relay-update.service) || safe=0
        case "$state" in inactive|failed) ;; *) safe=0 ;; esac
        if [ "$safe" = 1 ]; then
          systemctl --user disable --now agent-relay-update.timer
          rm -f "$timer" "$job"
          systemctl --user daemon-reload
          echo "removed native release timer"
        else echo "release timer left unchanged: could not verify its manager state"; fi
      elif [ -e "$timer" ] || [ -L "$timer" ] || [ -e "$job" ] || [ -L "$job" ]; then
        echo "release timer left unchanged: definitions are not owned by this installer"
      fi ;;
    Darwin)
      timer="$HOME/Library/LaunchAgents/com.agent-relay.update.plist"
      if [ -f "$timer" ] && [ ! -L "$timer" ] && grep -q "$timer_marker" "$timer"; then
        domain="gui/$(id -u)"
        timer_id="$domain/com.agent-relay.update"
        if details=$(launchctl print "$timer_id" 2>/dev/null); then
          if printf '%s\n' "$details" | awk -F= '
            /^[[:space:]]*active count[[:space:]]*=/ && $2 ~ /^[[:space:]]*[0-9]+[[:space:]]*$/ { count = $2 + 0; seen = 1 }
            /^[[:space:]]*pid[[:space:]]*=/ { pid = $2 + 0 }
            /^[[:space:]]*state[[:space:]]*=/ && $2 ~ /running/ && $2 !~ /not running/ { running = 1 }
            END { exit !(seen && count == 0 && !pid && !running) }
          ' && printf '%s\n' "$details" | grep -Fq "$timer" && launchctl bootout "$timer_id"; then
            rm -f "$timer"
            echo "removed native release timer"
          else echo "release timer left unchanged: could not verify its manager state"; fi
        elif launchctl print "$domain" >/dev/null 2>&1; then
          rm -f "$timer"
          echo "removed native release timer"
        else echo "release timer left unchanged: could not access launchd"; fi
      elif [ -e "$timer" ] || [ -L "$timer" ]; then
        echo "release timer left unchanged: definition is not owned by this installer"
      fi ;;
  esac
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
