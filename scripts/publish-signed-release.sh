#!/usr/bin/env bash
# Generate signed release metadata from final packaged bytes, then verify
# independently before anything is published. Private keys stay in a 0600
# file outside this repository. This script never uploads a release.
set -euo pipefail

usage() {
  printf 'Usage: %s --archive PATH --manifest PATH --version VERSION --commit HEX --platform NAME --sequence N --key-file PATH --key-id ID --output-dir DIR [--data-schema N] [--reads LIST]\n' "${0##*/}"
}

archive= manifest= version= commit= platform= sequence= key_file= key_id= output_dir=
data_schema=1
reads=1
while [ "$#" -gt 0 ]; do
  case "$1" in
    --archive) archive=$2; shift 2 ;;
    --manifest) manifest=$2; shift 2 ;;
    --version) version=$2; shift 2 ;;
    --commit) commit=$2; shift 2 ;;
    --platform) platform=$2; shift 2 ;;
    --sequence) sequence=$2; shift 2 ;;
    --key-file) key_file=$2; shift 2 ;;
    --key-id) key_id=$2; shift 2 ;;
    --output-dir) output_dir=$2; shift 2 ;;
    --data-schema) data_schema=$2; shift 2 ;;
    --reads) reads=$2; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
  esac
done
[ -n "$archive" ] && [ -n "$manifest" ] && [ -n "$version" ] && [ -n "$commit" ] && [ -n "$platform" ] && [ -n "$sequence" ] && [ -n "$key_file" ] && [ -n "$key_id" ] && [ -n "$output_dir" ] || { usage >&2; exit 2; }

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
key_real=$(realpath "$key_file")
case "$key_real" in
  "$repo"|"$repo"/*) printf 'Refusing a signing key inside the repository\n' >&2; exit 1 ;;
esac
[ -f "$key_file" ] && [ ! -L "$key_file" ] || { printf 'Signing key must be a regular file\n' >&2; exit 1; }
if command -v stat >/dev/null 2>&1; then
  if stat -c '%a' "$key_file" >/dev/null 2>&1; then
    mode=$(stat -c '%a' "$key_file")
  else
    mode=$(stat -f '%Lp' "$key_file")
  fi
  [ $((8#$mode & 8#077)) -eq 0 ] || { printf 'Signing key must be owner-only\n' >&2; exit 1; }
fi

mkdir -p "$output_dir"
output_dir=$(cd "$output_dir" && pwd -P)
crate="$repo/rust/relay"
target_dir=${CARGO_TARGET_DIR:-"$crate/target"}
(
  cd "$crate"
  cargo build --locked --example release_metadata_publish --example release_metadata_verify --target-dir "$target_dir"
)
publish="$target_dir/debug/examples/release_metadata_publish"
verify="$target_dir/debug/examples/release_metadata_verify"
envelope="$output_dir/agent-relay-release-metadata.json"
trust="$output_dir/agent-relay-release-trust.json"
"$publish" --archive "$archive" --manifest "$manifest" --version "$version" --commit "$commit" \
  --platform "$platform" --sequence "$sequence" --key-file "$key_file" --key-id "$key_id" \
  --data-schema "$data_schema" --reads "$reads" --out "$envelope" --trust-out "$trust"
# Independent verification uses only the public trust file and packaged bytes.
"$verify" --envelope "$envelope" --trust "$trust" --archive "$archive" --manifest "$manifest"
printf '%s\n%s\n' "$envelope" "$trust"
