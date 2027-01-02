#!/usr/bin/env bash
set -euo pipefail
[ "$#" -eq 0 ] || { printf 'Usage: %s\nBuilds this checkout and runs "agent-relay install" from that build.\n' "${0##*/}" >&2; exit 2; }
command -v cargo >/dev/null 2>&1 || { printf 'Agent Relay is built with Rust. Install it from https://rustup.rs, then run this again.\n' >&2; exit 1; }
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
build=$(mktemp -d "${TMPDIR:-/tmp}/agent-relay-build.XXXXXXXX")
trap 'rm -rf "$build"' EXIT
"$repo/scripts/package-native.sh" --output-dir "$build"
tar -xzf "$build"/agent-relay-native-*.tar.gz -C "$build"
"$build"/agent-relay-native-*/agent-relay install
