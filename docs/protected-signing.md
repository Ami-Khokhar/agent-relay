# Protected release signing job

This is a manual, offline packaging job. It does not upload or publish and is
not wired to pull requests. Run it only on a protected, isolated runner from a
reviewed checkout at the approved release commit. The maintainer must protect
runner access, separately approve the public trust file and release identity,
and deliver the signing key through a private channel. This entrypoint cannot
establish who approved those inputs. No production signing environment or key
is provisioned by this repository.

Build the native package for the intended host with `scripts/package-native.sh`.
Prepare `agent-relay-manifest.json` with the approved tag, commit and the final
native file inventory under `native/<os>-<arch>/` (using `arm64` for the
manifest and archive on ARM; the metadata platform uses `aarch64`). The
inventory must include both binaries, LICENSE, README.txt,
install-native-service.sh and SHA256SUMS, with their actual modes and SHA-256
hashes. Package files must be owner-readable and executables owner-executable;
private modes such as 0600 and 0700 are accepted. Ensure the build and source revision were independently reviewed: file
hashes do not prove build provenance or the architecture of a binary.

Provide the owner-only signing seed file outside the repository and an
independently approved `agent-relay.release-trust/v1` public trust file. The
public key and key ID must already be trusted by the intended client build;
empty production trust remains disabled. Put neither key material nor its
contents in arguments, logs, the checkout, artifacts or PR jobs. Set a private,
empty output directory and run on the protected runner:

```sh
scripts/protected-sign-release.py \
  --archive /private/input/agent-relay-native-linux-x86_64.tar.gz \
  --manifest /private/input/agent-relay-manifest.json \
  --version 1.2.3 --commit FULL_40_CHARACTER_COMMIT --platform linux-x86_64 \
  --sequence 42 --key-file /private/signing.seed --key-id APPROVED_KEY_ID \
  --trust-file /private/approved-trust.json --output-dir /private/output \
  --data-schema 1 --reads 1
```

Select the approved version, commit, platform, sequence, schema compatibility,
severity and category for each release; optional `--affected-versions` takes a
comma-separated list. The entrypoint snapshots the inputs in a private staging
directory, checks the release identity, exact archive inventory, modes,
manifest digests and internal checksums without executing the package, and
calls `publish-signed-release.sh` with the required independent trust. Only
the staged archive, manifest and verified signed envelope are exposed. It
refuses collisions and removes partial output on a failed exposure. Do not
modify those files after verification. An authorized maintainer must separately
verify the final bytes and identity with the approved trust immediately before
any publication; this job itself performs no publication. For example, on the
same protected host, using the independently approved trust (replace paths):

```sh
cargo run --locked --manifest-path rust/relay/Cargo.toml --example release_metadata_verify -- \
  --envelope /private/output/agent-relay-release-metadata.json \
  --trust /private/approved-trust.json \
  --archive /private/output/agent-relay-native-linux-x86_64.tar.gz \
  --manifest /private/output/agent-relay-manifest.json
```

Compare the signed version, commit, platform and sequence with the independent
approval as well. Verification checks integrity and signature; approval remains
a human responsibility.

For key rotation, revocation, and first trusted installation, follow
[release metadata](release-metadata.md) and the safe updater runbook. The
first provisioned public key and first live publication require separate
maintainer action; a generated trust file is not approval.
