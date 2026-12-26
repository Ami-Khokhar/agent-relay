#!/usr/bin/env bash
# Opt-in per-user native service. Does not modify Python services or state.
set -euo pipefail
usage() { printf 'Usage: %s install --token-file PATH --agents-file PATH [--port PORT] [--artifacts] | uninstall\nExit 3: installed, but a service does not answer /healthz.\n' "${0##*/}"; }
for key in AGENT_RELAY_WORKER_TOKEN AGENT_RELAY_TEAM_TOKEN AGENT_RELAY_PARENT_TASK_ID; do
  if [ "${!key+x}" ]; then printf 'Owner context required\n' >&2; exit 1; fi
done
[ "$(id -u)" -ne 0 ] || { printf 'A non-root user is required\n' >&2; exit 1; }
[ "${HOME:-}" ] && [[ "$HOME" = /* ]] || { printf 'HOME must be an absolute path\n' >&2; exit 1; }
case "$(uname -s)" in
  Linux)
    platform=linux
    unit="$HOME/.config/systemd/user/agent-relay-native.service"
    artifacts_unit="$HOME/.config/systemd/user/agent-relay-native-artifacts.service" ;;
  Darwin)
    platform=macos
    unit="$HOME/Library/LaunchAgents/com.agent-relay.native.plist"
    artifacts_unit="$HOME/Library/LaunchAgents/com.agent-relay.native.artifacts.plist" ;;
  *) printf 'Unsupported operating system\n' >&2; exit 1 ;;
esac
marker='installed by agent-relay native service installer v1'
uid=$(id -u)
operation=${1:-}; [ "$#" -gt 0 ] && shift || true
if [ "$operation" = --help ] || [ "$operation" = -h ]; then usage; exit 0; fi
case "$operation" in install|uninstall) ;; *) usage >&2; exit 2 ;; esac
# The manager's name for a definition: its file name, without .plist for launchd.
service_id() { local name=${1##*/}; printf '%s' "${name%.plist}"; }
check_owned() {
  [ ! -L "$1" ] || { printf 'Refusing symlink service definition\n' >&2; exit 1; }
  [ ! -e "$1" ] || { [ -f "$1" ] && grep -Fqx "# $marker" "$1"; } || { printf 'Refusing unrelated service definition\n' >&2; exit 1; }
}
# Each step returns by itself: a caller that tests the result turns off "set -e".
remove_service() {
  local id
  id=$(service_id "$1")
  if [ "$platform" = linux ]; then
    systemctl --user disable --now "$id" || return 1
    rm -- "$1" || return 1
    systemctl --user daemon-reload
  else
    launchctl print "gui/$uid" >/dev/null || return 1
    if launchctl print "gui/$uid/$id" >/dev/null 2>&1; then
      launchctl bootout "gui/$uid/$id" || return 1
    fi
    rm -- "$1"
  fi
}
if [ "$operation" = uninstall ]; then
  [ "$#" -eq 0 ] || { usage >&2; exit 2; }
  check_owned "$unit"
  check_owned "$artifacts_unit"
  if [ ! -e "$unit" ] && [ ! -e "$artifacts_unit" ]; then printf 'Native service definition is absent\n'; exit 0; fi
  if [ -e "$artifacts_unit" ]; then remove_service "$artifacts_unit"; fi
  if [ -e "$unit" ]; then remove_service "$unit"; fi
  printf 'Native service removed; state and credentials were retained.\n'
  exit 0
fi
token_file= agents_file= artifacts= port=43131
while [ "$#" -gt 0 ]; do
  case "$1" in
    --token-file) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; token_file=$2; shift 2 ;;
    --agents-file) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; agents_file=$2; shift 2 ;;
    --port) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; port=$2; shift 2 ;;
    --artifacts) artifacts=1; shift ;;
    *) usage >&2; exit 2 ;;
  esac
done
case "$port" in ''|*[!0-9]*) printf 'Invalid port\n' >&2; exit 1 ;; esac
[ "${#port}" -le 5 ] && [ "$((10#$port))" -ge 1 ] && [ "$((10#$port))" -le 65535 ] || { printf 'Invalid port\n' >&2; exit 1; }
port=$((10#$port))
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
binary="$script_dir/agent-relay"
artifactd="$script_dir/artifactd"
# artifactd's defaults, which are also the Python artifact service's.
artifact_port=43126 content_port=43127
state="$HOME/.local/state/agent-relay-native-service"
if [ "$platform" = linux ] && [[ "$binary" = *'$'* ]]; then
  printf 'Package binary path cannot contain $ on Linux\n' >&2
  exit 1
fi
for path in "$HOME" "$token_file" "$agents_file" "$binary" "$state"; do
  [[ "$path" = /* ]] && [[ "$path" != *$'\n'* ]] && [[ "$path" != *$'\r'* ]] || { printf 'Paths must be absolute and single-line\n' >&2; exit 1; }
done
[ -f "$binary" ] && [ ! -L "$binary" ] && [ -x "$binary" ] || { printf 'Package binary unavailable\n' >&2; exit 1; }
[ -z "$artifacts" ] || { [ -f "$artifactd" ] && [ ! -L "$artifactd" ] && [ -x "$artifactd" ]; } || { printf 'Package artifactd unavailable\n' >&2; exit 1; }
[ -f "$agents_file" ] && [ ! -L "$agents_file" ] || { printf 'Registry file unavailable\n' >&2; exit 1; }
[ -f "$token_file" ] && [ ! -L "$token_file" ] || { printf 'Private token file required\n' >&2; exit 1; }
if [ "$platform" = linux ]; then
  owner=$(stat -c '%u' "$token_file"); mode=$(stat -c '%a' "$token_file"); size=$(stat -c '%s' "$token_file")
else
  owner=$(stat -f '%u' "$token_file"); mode=$(stat -f '%Lp' "$token_file"); size=$(stat -f '%z' "$token_file")
fi
[ "$owner" = "$uid" ] && [ "$((8#$mode & 8#077))" -eq 0 ] && [ "$size" -gt 0 ] && [ "$size" -le 8192 ] || { printf 'Token file must be private and user-owned\n' >&2; exit 1; }
check_free() {
  local id load
  id=$(service_id "$1")
  [ ! -e "$1" ] && [ ! -L "$1" ] || { printf 'Service definition already exists; refusing overwrite\n' >&2; exit 1; }
  if [ "$platform" = linux ]; then
    # Refuse even a manager-loaded unit with no matching file in our directory.
    load=$(systemctl --user show "$id" --property=LoadState --value)
    [ "$load" = not-found ] || { printf 'Native service identity already loaded\n' >&2; exit 1; }
  else
    launchctl print "gui/$uid" >/dev/null
    if launchctl print "gui/$uid/$id" >/dev/null 2>&1; then printf 'Native service identity already loaded\n' >&2; exit 1; fi
  fi
}
command -v curl >/dev/null 2>&1 || { printf 'curl is required to check the services\n' >&2; exit 1; }
answers() { curl --noproxy '*' --silent --fail --output /dev/null --max-time 1 "http://127.0.0.1:$1/healthz"; }
check_free "$unit"
# Otherwise the health check below could be answered by another process.
! answers "$port" || { printf 'Something already answers on port %s; stop it or choose --port.\n' "$port" >&2; exit 1; }
if [ -n "$artifacts" ]; then
  check_free "$artifacts_unit"
  [ "$port" != "$artifact_port" ] && [ "$port" != "$content_port" ] || { printf 'Port %s belongs to the artifact service\n' "$port" >&2; exit 1; }
  for used in "$artifact_port" "$content_port"; do
    status=0
    curl --noproxy '*' --silent --output /dev/null --max-time 2 "http://127.0.0.1:$used/" || status=$?
    # 7 is "connection refused": anything else means something is there.
    [ "$status" -eq 7 ] || { printf 'Port %s is in use. Stop the Python artifact service first (com.agent-relay.artifacts on macOS, agent-relay-artifacts.service on Linux).\n' "$used" >&2; exit 1; }
  done
fi
umask 077
mkdir -p "$(dirname "$unit")"
# Restrict substitutions to one-line paths and escape each manager's syntax.
systemd_quote() { printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' -e 's/%/%%/g'; }
xml_quote() { printf '%s' "$1" | sed -e 's/\&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' -e 's/"/\&quot;/g' -e "s/'/\&apos;/g"; }
tmp=$(mktemp "$(dirname "$unit")/.agent-relay-native.XXXXXXXX")
artifacts_tmp=
trap 'rm -f "$tmp" ${artifacts_tmp:+"$artifacts_tmp"}' EXIT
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
if [ -n "$artifacts" ]; then
  artifacts_tmp=$(mktemp "$(dirname "$artifacts_unit")/.agent-relay-native.XXXXXXXX")
  # No state folder is set: artifactd's default is the Python service's.
  if [ "$platform" = linux ]; then
    cat > "$artifacts_tmp" <<EOF
# $marker
[Unit]
Description=Agent Relay native artifact service
[Service]
ExecStart="$(systemd_quote "$artifactd")" serve
Environment="AGENT_ARTIFACTS_HOST=127.0.0.1"
Environment="AGENT_ARTIFACTS_PORT=$artifact_port"
Environment="AGENT_ARTIFACTS_CONTENT_PORT=$content_port"
UnsetEnvironment=AGENT_ARTIFACTS_ALLOW_REMOTE
Restart=on-failure
[Install]
WantedBy=default.target
EOF
  else
    cat > "$artifacts_tmp" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!--
# $marker
-->
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>com.agent-relay.native.artifacts</string>
<key>ProgramArguments</key><array><string>$(xml_quote "$artifactd")</string><string>serve</string></array>
<key>EnvironmentVariables</key><dict>
<key>AGENT_ARTIFACTS_HOST</key><string>127.0.0.1</string>
<key>AGENT_ARTIFACTS_PORT</key><string>$artifact_port</string>
<key>AGENT_ARTIFACTS_CONTENT_PORT</key><string>$content_port</string>
<key>AGENT_ARTIFACTS_ALLOW_REMOTE</key><string></string>
</dict><key>RunAtLoad</key><true/><key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict></plist>
EOF
  fi
fi
# Publishes a definition and starts it, removing it again if the manager fails.
activate() {
  local definition=$2 id
  id=$(service_id "$definition")
  ln "$1" "$definition" || { printf 'Service definition appeared; refusing overwrite\n' >&2; return 1; }
  if [ "$platform" = linux ]; then
    if ! systemctl --user daemon-reload; then
      rm -- "$definition"
      printf 'Service manager reload failed; installation was not started.\n' >&2
      return 1
    fi
    if ! systemctl --user enable --now "$id"; then
      if systemctl --user disable --now "$id"; then
        rm -- "$definition"
        systemctl --user daemon-reload || true
      else
        printf 'Cleanup failed; definition retained for a later uninstall.\n' >&2
      fi
      printf 'Service manager did not confirm installation.\n' >&2
      return 1
    fi
  else
    if ! launchctl bootstrap "gui/$uid" "$definition"; then
      if ! launchctl print "gui/$uid" >/dev/null 2>&1; then
        printf 'Manager state unavailable; definition retained for a later uninstall.\n' >&2
      elif ! launchctl print "gui/$uid/$id" >/dev/null 2>&1 || launchctl bootout "gui/$uid/$id"; then
        rm -- "$definition"
      else
        printf 'Cleanup failed; definition retained for a later uninstall.\n' >&2
      fi
      printf 'Service manager did not confirm installation.\n' >&2
      return 1
    fi
  fi
}
activate "$tmp" "$unit" || exit 1
if [ -n "$artifacts" ] && ! activate "$artifacts_tmp" "$artifacts_unit"; then
  remove_service "$unit" || printf 'Cleanup failed; run uninstall.\n' >&2
  exit 1
fi
printf 'Service manager accepted the request; keep the package binary at %s\n' "$binary"
# Waits about ten seconds for a new service. Nothing is removed when it is silent.
check_health() {
  local attempt
  for ((attempt = 0; attempt < 20; attempt++)); do
    if answers "$2"; then printf '%s answers /healthz on port %s.\n' "$1" "$2"; return 0; fi
    sleep 0.5
  done
  printf '%s does not answer /healthz on port %s; it stays installed. Check the user service status.\n' "$1" "$2" >&2
  return 1
}
status=0
check_health 'Relay service' "$port" || status=3
[ -z "$artifacts" ] || check_health 'Artifact service' "$artifact_port" || status=3
printf 'Authenticated startup was not verified; /healthz needs no token.\n'
exit "$status"
