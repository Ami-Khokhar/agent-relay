#!/bin/sh
# Deterministic ACP child fixture for rust/relay/src/acp_client.rs tests.
# Usage: /bin/sh acp_fixture.sh <pid-file> <mode>
# Writes its PID, initialize request and every request line to files, then
# answers according to <mode>. Every mode waits for stdin EOF or the parent's kill.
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
printf '%s\n' "$request" >> "$pidfile.requests"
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
  valid|concurrent|cancel_wait|large|permission|disconnect)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id"
    ;;
esac
prompt_id=1
emit() { printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-%s","update":%s}}\n' "$$" "$1"; }
chunk() { emit "{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"$1\"}}"; }
reply_prompt() { printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"%s"}}\n' "$1" "$2"; }
while IFS= read -r line || exit 0; do
  printf '%s\n' "$line" >> "$pidfile.requests"
  reqid=$(printf '%s\n' "$line" | sed -n 's/.*"id"[[:space:]]*:[[:space:]]*\([^,}]*\).*/\1/p')
  case "$line" in
    *'"method":"session/new"'*)
      case "$mode" in
        valid|concurrent|cancel_wait|large|permission|disconnect)
          printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"sess-%s"}}\n' "$reqid" "$$" ;;
      esac
      ;;
    *'"method":"session/cancel"'*)
      case "$mode" in cancel_wait) reply_prompt "$prompt_id" cancelled ;; esac
      ;;
    *'"method":"session/prompt"'*)
      case "$mode" in
        valid|concurrent)
          chunk "chunk-$$-a "
          emit "{\"sessionUpdate\":\"tool_call\",\"toolCallId\":\"tool-$$\",\"title\":\"read_file\",\"status\":\"pending\"}"
          chunk "chunk-$$-b"
          emit "{\"sessionUpdate\":\"tool_call_update\",\"toolCallId\":\"tool-$$\",\"title\":\"read_file\",\"status\":\"completed\"}"
          reply_prompt "$reqid" end_turn ;;
        cancel_wait) prompt_id=$reqid; chunk partial ;;
        large)
          xs=$(printf '%0129d' 0 | tr '0' 'x')
          i=0
          while [ "$i" -lt 200 ]; do chunk "$xs"; i=$((i + 1)); done
          reply_prompt "$reqid" end_turn ;;
        permission)
          printf '{"jsonrpc":"2.0","id":"perm-1","method":"session/request_permission","params":{"sessionId":"sess-%s","toolCall":{"toolCallId":"tool-perm","title":"write_file"},"options":[{"optionId":"allow","name":"Allow","kind":"allow_once"}]}}\n' "$$"
          IFS= read -r reply || exit 0
          printf '%s\n' "$reply" > "$pidfile.permission"
          chunk denied
          reply_prompt "$reqid" end_turn ;;
        disconnect) chunk partial; exit 3 ;;
      esac
      ;;
  esac
done
