#!/usr/bin/env bash
# Build an opt-in host archive; this never installs or starts a service.
set -euo pipefail

usage() {
  printf 'Usage: %s [--debug] [--output-dir DIRECTORY]\n' "${0##*/}"
}
profile=release
output_dir="$PWD/dist"
while [ "$#" -gt 0 ]; do
  case "$1" in
    --debug) profile=debug; shift ;;
    --output-dir) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; output_dir=$2; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
  esac
done
case "$(uname -s)" in
  Linux) platform=linux ;;
  Darwin) platform=macos ;;
  *) printf 'Unsupported host operating system\n' >&2; exit 1 ;;
esac
case "$(uname -m)" in
  x86_64|amd64) arch=x86_64 ;;
  arm64|aarch64) arch=arm64 ;;
  *) printf 'Unsupported host architecture\n' >&2; exit 1 ;;
esac
if [ -n "${CARGO_BUILD_TARGET:-}" ]; then
  printf 'Unset CARGO_BUILD_TARGET to build for this host\n' >&2
  exit 1
fi
if command -v shasum >/dev/null 2>&1; then
  checksum() { shasum -a 256 "$@"; }
elif command -v sha256sum >/dev/null 2>&1; then
  checksum() { sha256sum "$@"; }
else
  printf 'A SHA-256 checksum utility is required\n' >&2
  exit 1
fi
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
crate="$repo/rust/relay"
mkdir -p "$output_dir"
output_dir=$(cd "$output_dir" && pwd -P)
name="agent-relay-native-${platform}-${arch}"
if [ "$profile" = debug ]; then name="${name}-debug"; fi
archive="$output_dir/$name.tar.gz"
if [ -e "$archive" ] || [ -L "$archive" ] || [ -e "$archive.sha256" ] || [ -L "$archive.sha256" ]; then
  printf 'Package output already exists\n' >&2
  exit 1
fi
target_dir=${CARGO_TARGET_DIR:-"$crate/target"}
case "$target_dir" in /*) ;; *) target_dir="$crate/$target_dir" ;; esac
host=$(rustc -vV | sed -n 's/^host: //p')
case "$host" in
  ''|*[!A-Za-z0-9_.-]*) printf 'Cannot determine the Rust host target\n' >&2; exit 1 ;;
esac
# Explicit flags override Cargo configuration and determine the exact artifact path.
if [ "$profile" = release ]; then
  (cd "$crate" && cargo build --locked --target "$host" --target-dir "$target_dir" --release)
else
  (cd "$crate" && cargo build --locked --target "$host" --target-dir "$target_dir")
fi
binary="$target_dir/$host/$profile/agent-relay"
[ -f "$binary" ] && [ -x "$binary" ] || { printf 'Host binary was not produced\n' >&2; exit 1; }
# Fail closed when Cargo configuration selected a binary that cannot run here.
"$binary" --help >/dev/null
scratch=$(mktemp -d "$output_dir/.native-package.XXXXXXXX")
trap 'rm -rf "$scratch"' EXIT
mkdir -m 700 "$scratch/$name"
chmod 700 "$scratch/$name"
cp "$binary" "$scratch/$name/agent-relay"
chmod 755 "$scratch/$name/agent-relay"
cp "$repo/LICENSE" "$scratch/$name/LICENSE"
cp "$repo/scripts/install-native-service.sh" "$scratch/$name/install-native-service.sh"
chmod 755 "$scratch/$name/install-native-service.sh"
cat > "$scratch/$name/README.txt" <<'EOF'
Agent Relay native package

Run ./agent-relay --help for available commands. This archive does not install
or start a service. The native executable does not require Python at runtime.
Use ./install-native-service.sh --help for opt-in per-user service setup.

This host-built package requires a compatible operating system, architecture,
and system libraries. Configure owner credentials and any external agents
separately. See https://github.com/Ami-Khokhar/agent-relay for documentation.
EOF
(cd "$scratch/$name" && checksum agent-relay LICENSE README.txt install-native-service.sh > SHA256SUMS)
(cd "$scratch" && COPYFILE_DISABLE=1 tar -czf "$name.tar.gz" "$name")
(cd "$scratch" && checksum "$name.tar.gz" > "$name.tar.gz.sha256")
# Link into place without overwriting an existing package.
ln "$scratch/$name.tar.gz" "$archive"
if ! ln "$scratch/$name.tar.gz.sha256" "$archive.sha256"; then
  rm -f "$archive"
  exit 1
fi
printf '%s\n%s\n' "$archive" "$archive.sha256"
