#!/bin/sh
# Run TLC on the message-delivery model.
#   scripts/tlc.sh                    the current code: must pass
#   scripts/tlc.sh --broken-expiry    no lease expiry: must fail
#   scripts/tlc.sh --broken-delivery  no delivery row: must fail
set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
skill=$(dirname "$here")
model="$skill/model"
cache="${RELAY_FORMAL_CACHE:-$HOME/.cache/relay-formal}"
jar="${TLA2TOOLS_JAR:-$cache/tla2tools.jar}"

java_bin=""
if [ -n "${JAVA_HOME:-}" ] && [ -x "$JAVA_HOME/bin/java" ]; then
    java_bin="$JAVA_HOME/bin/java"
else
    for candidate in "$cache"/jdk-*/Contents/Home/bin/java "$cache"/jdk-*/bin/java; do
        if [ -x "$candidate" ]; then java_bin="$candidate"; break; fi
    done
fi
if [ -z "$java_bin" ]; then
    java_bin=$(command -v java || true)
fi
if [ -z "$java_bin" ] || [ ! -x "$java_bin" ]; then
    echo "No Java runtime found. Run $here/install-tools.sh, or set JAVA_HOME." >&2
    exit 2
fi
if [ ! -f "$jar" ]; then
    echo "No tla2tools.jar at $jar. Run $here/install-tools.sh, or set TLA2TOOLS_JAR." >&2
    exit 2
fi

cfg=MessageDelivery.cfg
case "${1:-}" in
    --broken-expiry)   cfg=MessageDeliveryBrokenExpiry.cfg ;;
    --broken-delivery) cfg=MessageDeliveryBrokenDelivery.cfg ;;
    "") ;;
    *)
        echo "usage: $0 [--broken-expiry|--broken-delivery]" >&2
        exit 2
        ;;
esac

meta=$(mktemp -d "${TMPDIR:-/tmp}/tlc-meta.XXXXXX")
trap 'rm -rf "$meta"' EXIT INT TERM

cd "$model"
set +e
"$java_bin" -XX:+UseParallelGC -cp "$jar" \
    tlc2.TLC -metadir "$meta" -config "$cfg" -workers 1 MessageDelivery.tla
status=$?
set -e
exit "$status"
