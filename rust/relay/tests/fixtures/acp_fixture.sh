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
  advertised|chat|chat_cancel|auth_required|auth_required_on_prompt)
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
  valid|concurrent|cancel_wait|large|permission|permission_twice|permission_cancel|permission_disconnect|disconnect|unsafe|auth_required_session_new|auth_required_prompt_error|auth_required_stop)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id"
    ;;
esac
prompt_id=1
emit() { printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-%s","update":%s}}\n' "$$" "$1"; }
chunk() { emit "{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"$1\"}}"; }
reply_prompt() { printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"%s"}}\n' "$1" "$2"; }
perm_options='[{"optionId":"allow-once","name":"Allow once","kind":"allow_once"},{"optionId":"allow-always","name":"Allow always","kind":"allow_always"},{"optionId":"reject-once","name":"Reject once","kind":"reject_once"}]'
send_permission() {
  printf '{"jsonrpc":"2.0","id":"%s","method":"session/request_permission","params":{"sessionId":"sess-%s","toolCall":{"toolCallId":"tool-%s","title":"write_file"},"options":%s}}\n' "$1" "$$" "$1" "$perm_options"
}
await_permission() {
  p_id=$1
  while IFS= read -r pline; do
    printf '%s\n' "$pline" >> "$pidfile.requests"
    case "$pline" in
      *"\"id\":\"$p_id\""*)
        printf '%s\n' "$pline" >> "$pidfile.permission.replies"
        printf '%s\n' "$pline" > "$pidfile.permission"
        case "$pline" in
          *'"outcome":"cancelled"'*) perm_outcome=cancelled ;;
          *'"optionId":"allow-'*) perm_outcome=allow; printf '%s\n' "$p_id" >> "$pidfile.tool_executions" ;;
          *'"optionId":"reject-'*) perm_outcome=reject ;;
          *) perm_outcome=other ;;
        esac
        return 0
        ;;
    esac
  done
  return 1
}
while IFS= read -r line || exit 0; do
  printf '%s\n' "$line" >> "$pidfile.requests"
  reqid=$(printf '%s\n' "$line" | sed -n 's/.*"id"[[:space:]]*:[[:space:]]*\([^,}]*\).*/\1/p')
  case "$line" in
    *'"method":"session/new"'*)
      printf '%s\n' "$line" > "$pidfile.session_new"
      case "$mode" in
        advertised)
          printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"acp-session-fixture","configOptions":[{"id":"model","type":"select","currentValue":"fixture","options":[]}]}}\n' "$reqid" ;;
        auth_required_session_new|auth_required)
          printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"Authentication required"}}\n' "$reqid" ;;
        valid|concurrent|cancel_wait|large|permission|permission_twice|permission_cancel|permission_disconnect|disconnect|unsafe|auth_required_prompt_error|auth_required_stop|chat|chat_cancel|auth_required_on_prompt)
          printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"sess-%s"}}\n' "$reqid" "$$" ;;
      esac
      ;;
    *'"method":"session/cancel"'*)
      case "$mode" in cancel_wait|chat_cancel) reply_prompt "$prompt_id" cancelled ;; esac
      ;;
    *'"method":"session/prompt"'*)
      case "$mode" in
        valid|concurrent|chat)
          chunk "chunk-$$-a "
          emit "{\"sessionUpdate\":\"tool_call\",\"toolCallId\":\"tool-$$\",\"title\":\"read_file\",\"status\":\"pending\"}"
          chunk "chunk-$$-b"
          emit "{\"sessionUpdate\":\"tool_call_update\",\"toolCallId\":\"tool-$$\",\"title\":\"read_file\",\"status\":\"completed\"}"
          reply_prompt "$reqid" end_turn ;;
        cancel_wait|chat_cancel) prompt_id=$reqid; chunk partial ;;
        unsafe)
          esc='<script>alert(\"x\")</script> & \"quoted\"'
          emit "{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"$esc\"}}"
          emit '{"sessionUpdate":"tool_call","toolCallId":"tool-unsafe","title":"<img src=x onerror=alert(1)>","status":"<b>pending</b>"}'
          emit '{"sessionUpdate":"tool_call_update","toolCallId":"tool-unsafe","title":"<img src=x onerror=alert(1)>","status":"<b>done</b>"}'
          reply_prompt "$reqid" end_turn ;;
        auth_required_on_prompt)
          printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"Authentication required"}}\n' "$reqid" ;;
        large)
          xs=$(printf '%0129d' 0 | tr '0' 'x')
          i=0
          while [ "$i" -lt 200 ]; do chunk "$xs"; i=$((i + 1)); done
          reply_prompt "$reqid" end_turn ;;
        permission|permission_cancel)
          send_permission perm-1
          await_permission perm-1 || exit 0
          if [ "$perm_outcome" = cancelled ]; then reply_prompt "$reqid" cancelled
          else
            chunk "$perm_outcome"
            if [ "$mode" = permission ]; then reply_prompt "$reqid" end_turn; fi
          fi ;;
        permission_twice)
          for p in 1 2; do
            send_permission "perm-$p"
            await_permission "perm-$p" || exit 0
            chunk "perm-$p-$perm_outcome"
          done
          reply_prompt "$reqid" end_turn ;;
        permission_disconnect)
          send_permission perm-1
          exit 3 ;;
        disconnect) chunk partial; exit 3 ;;
        auth_required_prompt_error)
          printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"Authentication required"}}\n' "$reqid" ;;
        auth_required_stop)
          printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"auth_required"}}\n' "$reqid" ;;
      esac
      ;;
  esac
done
