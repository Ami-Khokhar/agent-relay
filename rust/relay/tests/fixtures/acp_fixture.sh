#!/bin/sh
# Deterministic ACP child fixture for rust/relay/src/acp_client.rs tests.
# Usage: /bin/sh acp_fixture.sh <pid-file> <mode>
# Writes its PID and the initialize request to files, then answers according
# to <mode>. Every mode waits for stdin EOF or the parent's kill.
# The hold_stdout modes first start two descendants that keep stdout open: one in
# this process group (<pid-file>.holder) and one outside it (<pid-file>.detached).
# The leave_group mode ignores SIGTERM and moves itself to the client's process group.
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
  hold_stdout*)
    sleep 60 &
    printf '%s\n' "$!" > "$pidfile.holder"
    perl -MPOSIX -e 'POSIX::setsid(); open(F, ">", $ARGV[0]); print F "$$\n"; close F; sleep 60' "$pidfile.detached" &
    while [ ! -s "$pidfile.detached" ]; do sleep 0.01; done
    ;;
esac
case "$mode" in
  advertised)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true,"promptCapabilities":{"image":true},"mcpCapabilities":{"http":true},"sessionCapabilities":{"list":{}},"auth":{"logout":{}}},"agentInfo":{"name":"acp-fixture","version":"1.0.0"}}}\n' "$id"
    ;;
  minimal|hold_stdout)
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
  timeout|hold_stdout_timeout)
    ;;
  leave_group)
    trap '' TERM
    exec perl -e 'setpgrp(0, getpgrp(getppid())) or die; $| = 1; print "{\"jsonrpc\":\"2.0\",\"id\":$ARGV[0],\"result\":{\"protocolVersion\":1}}\n"; sleep 60' "$id"
    ;;
  exit_after_init|hold_stdout_exit)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id"
    exit 0
    ;;
esac
while IFS= read -r _ || exit 0; do :; done
