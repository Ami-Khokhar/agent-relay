#!/usr/bin/env bash
# Generate signed release metadata from final packaged bytes, then verify
# independently before anything is published. Private keys stay in a 0600
# file outside this repository. This script never uploads a release.
set -euo pipefail

usage() {
  printf 'Usage: %s --archive PATH --manifest PATH --version VERSION --commit HEX --platform NAME --sequence N --key-file PATH --key-id ID --output-dir DIR [--trust-file PATH] [--data-schema N] [--reads LIST] [--severity routine|important|critical] [--category feature|bugfix|security|maintenance] [--affected-versions LIST]\n' "${0##*/}"
}

archive= manifest= version= commit= platform= sequence= key_file= key_id= output_dir=
trust_file=
data_schema=
reads=
severity=routine
category=maintenance
affected_versions=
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
    --trust-file) trust_file=$2; shift 2 ;;
    --data-schema) data_schema=$2; shift 2 ;;
    --reads) reads=$2; shift 2 ;;
    --severity) severity=$2; shift 2 ;;
    --category) category=$2; shift 2 ;;
    --affected-versions) affected_versions=$2; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
  esac
done
[ -n "$archive" ] && [ -n "$manifest" ] && [ -n "$version" ] && [ -n "$commit" ] && [ -n "$platform" ] && [ -n "$sequence" ] && [ -n "$key_file" ] && [ -n "$key_id" ] && [ -n "$output_dir" ] || { usage >&2; exit 2; }

if [ -n "${CARGO_BUILD_TARGET:-}" ]; then
  printf 'Unset CARGO_BUILD_TARGET to build for this host\n' >&2
  exit 1
fi

caller_dir=$(pwd -P)
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
archive=$(realpath "$archive")
manifest=$(realpath "$manifest")
data_schema=${data_schema:-$(sed -n 's/^pub(crate) const DATA_SCHEMA: u32 = \([0-9]*\);$/\1/p' "$repo/rust/relay/src/releases/schema.rs")}
reads=${reads:-$data_schema}
if [ -n "$trust_file" ]; then trust_file=$(realpath "$trust_file"); fi
key_real=$(realpath "$key_file")
case "$key_real" in
  "$repo"|"$repo"/*) printf 'Refusing a signing key inside the repository\n' >&2; exit 1 ;;
esac
[ -f "$key_file" ] && [ ! -L "$key_file" ] || { printf 'Signing key must be a regular file\n' >&2; exit 1; }
key_file=$key_real
if command -v stat >/dev/null 2>&1; then
  if stat -c '%a' "$key_file" >/dev/null 2>&1; then
    mode=$(stat -c '%a' "$key_file")
  else
    mode=$(stat -f '%Lp' "$key_file")
  fi
  [ $((8#$mode & 8#077)) -eq 0 ] || { printf 'Signing key must be owner-only\n' >&2; exit 1; }
fi

[ -d "$output_dir" ] && [ ! -L "$output_dir" ] || { printf 'Output directory must already exist and be a directory\n' >&2; exit 1; }
output_dir=$(cd "$output_dir" && pwd -P)
if [ -n "$(find "$output_dir" -mindepth 1 -maxdepth 1 -print -quit)" ]; then
  printf 'Output directory must be empty\n' >&2
  exit 1
fi
crate="$repo/rust/relay"
target_dir=${CARGO_TARGET_DIR:-"$crate/target"}
case "$target_dir" in
  /*) ;;
  *) target_dir="$caller_dir/$target_dir" ;;
esac
(
  cd "$crate"
  cargo build --locked --example release_metadata_publish --example release_metadata_verify --target-dir "$target_dir"
)
publish="$target_dir/debug/examples/release_metadata_publish"
verify="$target_dir/debug/examples/release_metadata_verify"
envelope_name=agent-relay-release-metadata.json
trust_name=agent-relay-release-trust.json
stage=$(mktemp -d "$(dirname "$output_dir")/.release-metadata.XXXXXXXX")
published_envelope=0
published_trust=0
cleanup() {
  if [ "$published_envelope" -eq 1 ]; then rm -f -- "$output_dir/$envelope_name"; fi
  if [ "$published_trust" -eq 1 ]; then rm -f -- "$output_dir/$trust_name"; fi
  rm -rf -- "$stage"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
envelope="$stage/$envelope_name"
trust="$stage/$trust_name"
"$publish" --archive "$archive" --manifest "$manifest" --version "$version" --commit "$commit" \
  --platform "$platform" --sequence "$sequence" --key-file "$key_file" --key-id "$key_id" \
  --data-schema "$data_schema" --reads "$reads" --severity "$severity" --category "$category" \
  --affected-versions "$affected_versions" --out "$envelope" --trust-out "$trust"
# Independent verification uses only the public trust file and packaged bytes.
verification_trust=$trust
if [ -n "$trust_file" ]; then verification_trust=$trust_file; fi
"$verify" --envelope "$envelope" --trust "$verification_trust" --archive "$archive" --manifest "$manifest"
# Hard-link publication is atomic per file and fails if either destination
# already exists, including a dangling symlink. Never replace a collision.
ln -- "$envelope" "$output_dir/$envelope_name"
published_envelope=1
ln -- "$trust" "$output_dir/$trust_name"
published_trust=1
trap - EXIT HUP INT TERM
rm -rf -- "$stage"
if [ -z "$trust_file" ]; then
  printf 'SELF-CHECK ONLY: output was verified against its generated trust file; independently verify it with approved public trust before publishing.\n' >&2
fi
printf '%s\n%s\n' "$output_dir/$envelope_name" "$output_dir/$trust_name"
