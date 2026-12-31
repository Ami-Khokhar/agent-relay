#!/bin/sh
# Deterministic ACP child fixture for rust/relay/src/acp_client.rs tests.
# Usage: /bin/sh acp_fixture.sh <pid-file> <mode>
# Writes its PID and the initialize request to files, then answers according
# to <mode>. Every mode waits for stdin EOF or the parent's kill.
set -eu
pidfile=$1
mode=$2
printf '%s\n' "$$" > "$pidfile"
case "$mode" in
  exit_immediately)
    exit 0
    ;;
esac
IFS= read -r request || exit 0
printf '%s\n' "$request" > "$pidfile.request"
printf '1\n' >> "$pidfile.initializes"
id=$(printf '%s\n' "$request" | sed -n 's/.*"id"[[:space:]]*:[[:space:]]*\([^,}]*\).*/\1/p')
[ -n "$id" ] || id=1
case "$mode" in
  advertised)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true,"promptCapabilities":{"image":true},"mcpCapabilities":{"http":true},"sessionCapabilities":{"list":{}},"auth":{"logout":{}}},"agentInfo":{"name":"acp-fixture","version":"1.0.0"}}}\n' "$id"
    ;;
  minimal)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id"
    ;;
  falsecaps)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":false,"promptCapabilities":{"image":false,"audio":false},"mcpCapabilities":{"http":false,"sse":false},"sessionCapabilities":{"list":null,"delete":null}}}}\n' "$id"
    ;;
  unsupported)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":2}}\n' "$id"
    ;;
  malformed)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"one"}}\n' "$id"
    ;;
  badjson)
    printf 'not json\n'
    ;;
  timeout)
    ;;
  exit_after_init)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id"
    exit 0
    ;;
esac
while IFS= read -r next || exit 0; do
  case "$next" in
    *'"method":"session/new"'*)
      printf '%s\n' "$next" > "$pidfile.session_new"
      nid=$(printf '%s\n' "$next" | sed -n 's/.*"id"[[:space:]]*:[[:space:]]*\([^,}]*\).*/\1/p')
      [ -n "$nid" ] || nid=2
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"acp-session-fixture","configOptions":[{"id":"model","type":"select","currentValue":"fixture","options":[]}]}}\n' "$nid"
      ;;
  esac
done
