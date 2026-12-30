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
if [ "$action" = retire-timer ]; then
  save_timer_definitions() {
    local backup_root="$HOME/.local/state/agent-relay/retired-timers" backup file
    (umask 077; mkdir -p "$backup_root") || return 1
    [ -d "$backup_root" ] && [ ! -L "$backup_root" ] || return 1
    backup=$(mktemp -d "$backup_root/timer.XXXXXXXX") || return 1
    for file in "$@"; do
      if ! cp -p "$file" "$backup/"; then
        echo "error: could not save timer definitions in $backup" >&2
        return 1
      fi
    done
    echo "saved retired timer definitions in $backup"
  }
  timer_marker='installed by agent-relay native default timer v1'
  case "$(uname -s)" in
    Linux)
      timer_dir="$HOME/.config/systemd/user"
      timer="$timer_dir/agent-relay-update.timer"
      job="$timer_dir/agent-relay-update.service"
      if [ -f "$timer" ] && [ ! -L "$timer" ] && [ -f "$job" ] && [ ! -L "$job" ] &&
         grep -q "$timer_marker" "$timer" && grep -q "$timer_marker" "$job"; then
        # Refuse even marked units if their installer-generated shape changed.
        if ! awk 'NR==1 {ok=($0=="# installed by agent-relay native default timer v1")}
          NR==2 {ok=ok && $0=="[Unit]"} NR==3 {ok=ok && $0=="Description=Run the agent-relay release check periodically"}
          NR==4 || NR==8 {ok=ok && $0==""} NR==5 {ok=ok && $0=="[Timer]"}
          NR==6 {ok=ok && $0=="OnBootSec=10min"} NR==7 {ok=ok && $0 ~ /^OnUnitActiveSec=[1-9][0-9]*$/}
          NR==9 {ok=ok && $0=="[Install]"} NR==10 {ok=ok && $0=="WantedBy=timers.target"}
          END {exit !(ok && NR==10)}' "$timer" ||
           ! awk 'NR==1 {ok=($0=="# installed by agent-relay native default timer v1")}
          NR==2 {ok=ok && $0=="[Unit]"} NR==3 {ok=ok && $0=="Description=agent-relay metadata-only release check"}
          NR==4 {ok=ok && $0==""} NR==5 {ok=ok && $0=="[Service]"} NR==6 {ok=ok && $0=="Type=oneshot"}
          NR==7 {ok=ok && $0 ~ /^Environment="PATH=.*"$/}
          NR==8 {ok=ok && $0 ~ /^ExecStart="[^"[:cntrl:]]+" "[^"[:cntrl:]]*\/src\/release_discovery.py" --cache-offer$/}
          END {exit !(ok && NR==8)}' "$job"; then
          echo "error: marked release timer was modified; review it manually" >&2; exit 1
        fi
        safe=1
        for name in agent-relay-update.timer agent-relay-update.service; do
          load=$(systemctl --user show -p LoadState --value "$name") || safe=0
          fragment=$(systemctl --user show -p FragmentPath --value "$name") || safe=0
          dropins=$(systemctl --user show -p DropInPaths --value "$name") || safe=0
          [ "$load" = loaded ] && [ "$fragment" = "$timer_dir/$name" ] && [ -z "$dropins" ] || safe=0
        done
        if [ "$safe" = 1 ]; then
          save_timer_definitions "$timer" "$job" || exit 1
          systemctl --user stop agent-relay-update.timer || safe=0
        fi
        state=$(systemctl --user show -p ActiveState --value agent-relay-update.service) || safe=0
        case "$state" in inactive|failed) ;; *) safe=0 ;; esac
        if [ "$safe" = 1 ]; then
          systemctl --user disable --now agent-relay-update.timer
          rm -f "$timer" "$job"
          systemctl --user daemon-reload
          echo "removed native release timer"
        else echo "error: release timer needs review; it may be paused for this session" >&2; exit 1; fi
      elif [ -e "$timer" ] || [ -L "$timer" ] || [ -e "$job" ] || [ -L "$job" ]; then
        echo "error: release timer definitions are not owned by this installer; review them manually" >&2; exit 1
      fi ;;
    Darwin)
      timer="$HOME/Library/LaunchAgents/com.agent-relay.update.plist"
      if [ -f "$timer" ] && [ ! -L "$timer" ] && grep -q "$timer_marker" "$timer"; then
        if ! awk '
          NR==1 {ok=($0=="<?xml version=\"1.0\" encoding=\"UTF-8\"?>")}
          NR==2 {ok=ok && $0=="<!-- installed by agent-relay native default timer v1 -->"}
          NR==3 {ok=ok && $0 ~ /^<!DOCTYPE plist PUBLIC /} NR==4 {ok=ok && $0=="<plist version=\"1.0\">"}
          NR==5 {ok=ok && $0=="<dict>"} NR==6 {ok=ok && $0=="  <key>Label</key><string>com.agent-relay.update</string>"}
          NR==7 {ok=ok && $0=="  <key>ProgramArguments</key>"} NR==8 {ok=ok && $0=="  <array>"}
          NR==9 {ok=ok && $0 ~ /^    <string>[^<]+<\/string>$/}
          NR==10 {ok=ok && $0 ~ /^    <string>[^<]+\/src\/release_discovery.py<\/string>$/}
          NR==11 {ok=ok && $0=="    <string>--cache-offer</string>"} NR==12 {ok=ok && $0=="  </array>"}
          NR==13 {ok=ok && $0=="  <key>EnvironmentVariables</key>"} NR==14 {ok=ok && $0=="  <dict>"}
          NR==15 {ok=ok && $0 ~ /^    <key>PATH<\/key><string>[^<]*<\/string>$/} NR==16 {ok=ok && $0=="  </dict>"}
          NR==17 {ok=ok && $0 ~ /^  <key>StartInterval<\/key><integer>[1-9][0-9]*<\/integer>$/}
          NR==18 {ok=ok && $0=="  <key>RunAtLoad</key><true/>"}
          NR==19 {ok=ok && $0 ~ /^  <key>StandardOutPath<\/key><string>[^<]*<\/string>$/}
          NR==20 {ok=ok && $0 ~ /^  <key>StandardErrorPath<\/key><string>[^<]*<\/string>$/}
          NR==21 {ok=ok && $0=="</dict>"} NR==22 {ok=ok && $0=="</plist>"}
          END {exit !(ok && NR==22)}' "$timer"; then
          echo "error: marked release timer was modified; review it manually" >&2; exit 1
        fi
        save_timer_definitions "$timer" || exit 1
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
          else echo "error: release timer needs review; could not verify its manager state" >&2; exit 1; fi
        elif launchctl print "$domain" >/dev/null 2>&1; then
          rm -f "$timer"
          echo "removed native release timer"
        else echo "error: could not access launchd to retire the release timer" >&2; exit 1; fi
      elif [ -e "$timer" ] || [ -L "$timer" ]; then
        echo "error: release timer definition is not owned by this installer; review it manually" >&2; exit 1
      fi ;;
  esac
  exit 0
fi
if [ "$action" = uninstall ]; then
  [ -d "$package" ] && [ ! -L "$package" ] && [ -f "$package/.default-install" ] && [ ! -L "$package/.default-install" ] && [ -f "$installer" ] && [ ! -L "$installer" ] && [ -x "$installer" ] || { echo "error: owned native package missing at $package; cannot safely uninstall" >&2; exit 1; }
  "$installer" uninstall
  if [ ! -L "$command" ] && [ -f "$command" ] && [ "$(sed -n '2p' "$command")" = "$marker" ]; then rm "$command"; fi
  "$0" retire-timer "$checkout" "$port" || echo "release timer left unchanged; review it manually" >&2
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
  command -v openssl >/dev/null || { echo 'error: openssl is required to create a token' >&2; exit 1; }
  token_tmp=$(mktemp "$config/.token.XXXXXXXX")
  if ! openssl rand -hex 32 > "$token_tmp" || ! ln "$token_tmp" "$token"; then
    rm -f "$token_tmp"
    echo "error: could not create token at $token" >&2; exit 1
  fi
  rm -f "$token_tmp"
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
  # Bash's %q keeps configured paths literal in the generated wrapper.
  wrapper_tmp=$(mktemp "$(dirname "$command")/.agent-relay.XXXXXXXX")
  if ! {
    printf '#!/bin/bash\n%s\nexec env' "$marker"
    printf ' %q' "AGENT_RELAY_PORT=$port" "AGENT_RELAY_TOKEN_FILE=$token" \
      "AGENT_RELAY_AGENTS_FILE=$registry" \
      "AGENT_RELAY_STATE_DIR=$HOME/.local/state/agent-relay-native-service" \
      "XDG_STATE_HOME=$HOME/.local/state/agent-relay-native-service/xdg" "$package/agent-relay"
    printf ' "$@"\n'
  } > "$wrapper_tmp" || ! chmod 755 "$wrapper_tmp" || ! ln "$wrapper_tmp" "$command"; then
    rm -f "$wrapper_tmp"
    echo "error: could not create command at $command" >&2; exit 1
  fi
  rm -f "$wrapper_tmp"
fi
echo "command installed: $command (MCP: agent-relay mcp)"
[ "${status:-0}" = 0 ] || exit "$status"
