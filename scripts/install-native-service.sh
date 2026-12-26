#!/usr/bin/env bash
# Opt-in per-user native service. Does not modify Python services or state.
set -euo pipefail
usage() { printf 'Usage: %s install --token-file PATH --agents-file PATH [--port PORT] | uninstall\n' "${0##*/}"; }
for key in AGENT_RELAY_WORKER_TOKEN AGENT_RELAY_TEAM_TOKEN AGENT_RELAY_PARENT_TASK_ID; do
  if [ "${!key+x}" ]; then printf 'Owner context required\n' >&2; exit 1; fi
done
[ "$(id -u)" -ne 0 ] || { printf 'A non-root user is required\n' >&2; exit 1; }
[ "${HOME:-}" ] && [[ "$HOME" = /* ]] || { printf 'HOME must be an absolute path\n' >&2; exit 1; }
case "$(uname -s)" in
  Linux) platform=linux; unit="$HOME/.config/systemd/user/agent-relay-native.service" ;;
  Darwin) platform=macos; unit="$HOME/Library/LaunchAgents/com.agent-relay.native.plist" ;;
  *) printf 'Unsupported operating system\n' >&2; exit 1 ;;
esac
marker='installed by agent-relay native service installer v1'
uid=$(id -u)
operation=${1:-}; [ "$#" -gt 0 ] && shift || true
if [ "$operation" = --help ] || [ "$operation" = -h ]; then usage; exit 0; fi
case "$operation" in install|uninstall) ;; *) usage >&2; exit 2 ;; esac
if [ "$operation" = uninstall ]; then
  [ "$#" -eq 0 ] || { usage >&2; exit 2; }
  [ ! -L "$unit" ] || { printf 'Refusing symlink service definition\n' >&2; exit 1; }
  if [ ! -e "$unit" ]; then printf 'Native service definition is absent\n'; exit 0; fi
  [ -f "$unit" ] && grep -Fqx "# $marker" "$unit" || { printf 'Refusing unrelated service definition\n' >&2; exit 1; }
  if [ "$platform" = linux ]; then
    systemctl --user disable --now agent-relay-native.service
    rm -- "$unit"
    systemctl --user daemon-reload
  else
    launchctl print "gui/$uid" >/dev/null
    if launchctl print "gui/$uid/com.agent-relay.native" >/dev/null 2>&1; then
      launchctl bootout "gui/$uid/com.agent-relay.native"
    fi
    rm -- "$unit"
  fi
  printf 'Native service removed; state and credentials were retained.\n'
  exit 0
fi
token_file= agents_file= port=43125
while [ "$#" -gt 0 ]; do
  case "$1" in
    --token-file) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; token_file=$2; shift 2 ;;
    --agents-file) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; agents_file=$2; shift 2 ;;
    --port) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; port=$2; shift 2 ;;
    *) usage >&2; exit 2 ;;
  esac
done
case "$port" in ''|*[!0-9]*) printf 'Invalid port\n' >&2; exit 1 ;; esac
[ "${#port}" -le 5 ] && [ "$((10#$port))" -ge 1 ] && [ "$((10#$port))" -le 65535 ] || { printf 'Invalid port\n' >&2; exit 1; }
port=$((10#$port))
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
binary="$script_dir/agent-relay"
state="$HOME/.local/state/agent-relay-native-service"
if [ "$platform" = linux ] && [[ "$binary" = *'$'* ]]; then
  printf 'Package binary path cannot contain $ on Linux\n' >&2
  exit 1
fi
for path in "$HOME" "$token_file" "$agents_file" "$binary" "$state"; do
  [[ "$path" = /* ]] && [[ "$path" != *$'\n'* ]] && [[ "$path" != *$'\r'* ]] || { printf 'Paths must be absolute and single-line\n' >&2; exit 1; }
done
[ -f "$binary" ] && [ ! -L "$binary" ] && [ -x "$binary" ] || { printf 'Package binary unavailable\n' >&2; exit 1; }
[ -f "$agents_file" ] && [ ! -L "$agents_file" ] || { printf 'Registry file unavailable\n' >&2; exit 1; }
[ -f "$token_file" ] && [ ! -L "$token_file" ] || { printf 'Private token file required\n' >&2; exit 1; }
if [ "$platform" = linux ]; then
  owner=$(stat -c '%u' "$token_file"); mode=$(stat -c '%a' "$token_file"); size=$(stat -c '%s' "$token_file")
else
  owner=$(stat -f '%u' "$token_file"); mode=$(stat -f '%Lp' "$token_file"); size=$(stat -f '%z' "$token_file")
fi
[ "$owner" = "$uid" ] && [ "$((8#$mode & 8#077))" -eq 0 ] && [ "$size" -gt 0 ] && [ "$size" -le 8192 ] || { printf 'Token file must be private and user-owned\n' >&2; exit 1; }
[ ! -e "$unit" ] && [ ! -L "$unit" ] || { printf 'Service definition already exists; refusing overwrite\n' >&2; exit 1; }
if [ "$platform" = linux ]; then
  # Refuse even a manager-loaded unit with no matching file in our directory.
  load=$(systemctl --user show agent-relay-native.service --property=LoadState --value)
  [ "$load" = not-found ] || { printf 'Native service identity already loaded\n' >&2; exit 1; }
else
  launchctl print "gui/$uid" >/dev/null
  if launchctl print "gui/$uid/com.agent-relay.native" >/dev/null 2>&1; then printf 'Native service identity already loaded\n' >&2; exit 1; fi
fi
umask 077
mkdir -p "$(dirname "$unit")"
# Restrict substitutions to one-line paths and escape each manager's syntax.
systemd_quote() { printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' -e 's/%/%%/g'; }
xml_quote() { printf '%s' "$1" | sed -e 's/\&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' -e 's/"/\&quot;/g' -e "s/'/\&apos;/g"; }
tmp=$(mktemp "$(dirname "$unit")/.agent-relay-native.XXXXXXXX")
trap 'rm -f "$tmp"' EXIT
if [ "$platform" = linux ]; then
  cat > "$tmp" <<EOF
# $marker
[Unit]
Description=Agent Relay native service
[Service]
ExecStart="$(systemd_quote "$binary")" serve
Environment="AGENT_RELAY_HOST=127.0.0.1"
Environment="AGENT_RELAY_PORT=$port"
Environment="AGENT_RELAY_STATE_DIR=$(systemd_quote "$state")"
Environment="XDG_STATE_HOME=$(systemd_quote "$state/xdg")"
Environment="AGENT_RELAY_AGENTS_FILE=$(systemd_quote "$agents_file")"
Environment="AGENT_RELAY_TOKEN_FILE=$(systemd_quote "$token_file")"
UnsetEnvironment=AGENT_RELAY_TOKEN A2A_RELAY_TOKEN A2A_RELAY_TOKEN_FILE AGENT_RELAY_WORKER_TOKEN AGENT_RELAY_TEAM_TOKEN AGENT_RELAY_PARENT_TASK_ID
Restart=on-failure
[Install]
WantedBy=default.target
EOF
else
  # A comment is kept on its own line for ownership checks.
  cat > "$tmp" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!--
# $marker
-->
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>com.agent-relay.native</string>
<key>ProgramArguments</key><array><string>$(xml_quote "$binary")</string><string>serve</string></array>
<key>EnvironmentVariables</key><dict>
<key>AGENT_RELAY_HOST</key><string>127.0.0.1</string>
<key>AGENT_RELAY_PORT</key><string>$port</string>
<key>AGENT_RELAY_STATE_DIR</key><string>$(xml_quote "$state")</string>
<key>XDG_STATE_HOME</key><string>$(xml_quote "$state/xdg")</string>
<key>AGENT_RELAY_AGENTS_FILE</key><string>$(xml_quote "$agents_file")</string>
<key>AGENT_RELAY_TOKEN_FILE</key><string>$(xml_quote "$token_file")</string>
<key>AGENT_RELAY_TOKEN</key><string></string><key>A2A_RELAY_TOKEN</key><string></string>
<key>A2A_RELAY_TOKEN_FILE</key><string></string>
</dict><key>RunAtLoad</key><true/><key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict></plist>
EOF
fi
ln "$tmp" "$unit" || { printf 'Service definition appeared; refusing overwrite\n' >&2; exit 1; }
if [ "$platform" = linux ]; then
  if ! systemctl --user daemon-reload; then
    rm -- "$unit"
    printf 'Service manager reload failed; installation was not started.\n' >&2
    exit 1
  fi
  if ! systemctl --user enable --now agent-relay-native.service; then
    if systemctl --user disable --now agent-relay-native.service; then
      rm -- "$unit"
      systemctl --user daemon-reload || true
    else
      printf 'Cleanup failed; definition retained for a later uninstall.\n' >&2
    fi
    printf 'Service manager did not confirm installation.\n' >&2
    exit 1
  fi
else
  if ! launchctl bootstrap "gui/$uid" "$unit"; then
    if ! launchctl print "gui/$uid" >/dev/null 2>&1; then
      printf 'Manager state unavailable; definition retained for a later uninstall.\n' >&2
    elif ! launchctl print "gui/$uid/com.agent-relay.native" >/dev/null 2>&1 || launchctl bootout "gui/$uid/com.agent-relay.native"; then
      rm -- "$unit"
    else
      printf 'Cleanup failed; definition retained for a later uninstall.\n' >&2
    fi
    printf 'Service manager did not confirm installation.\n' >&2
    exit 1
  fi
fi
printf 'Service manager accepted the request; keep the package binary at %s\n' "$binary"
printf 'Authenticated startup was not verified; check the user service status.\n'
