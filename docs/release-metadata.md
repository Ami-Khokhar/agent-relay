# Signed release metadata

Status: lane A1/A2 of #722 (parent #721). Schema `agent-relay.release-metadata/v1`.

## Shape

A signed envelope JSON (UTF-8, at most 64 KiB, duplicate keys rejected at any
depth) with `schema`, `payload`, and 1-8 `signatures`
(`keyId`/`algorithm`/`signature`, signature is 128 lowercase hex chars).
The payload (`agent-relay.release-payload/v1`) carries repository
(`Ami-Khokhar/agent-relay`), monotonic `sequence`, `issuedAt`/`expiresAt`
(RFC3339 UTC, expiry at most 30 days after issue), plain semver `version`
(no leading `v`), `tag` (`v`+version or version), 40-hex `commit`, `platform`
(one of linux/macos x86_64/aarch64), artifact and manifest names with SHA-256
(artifact also `size`). The artifact name is the release archive from
`scripts/package-native.sh`: `agent-relay-native-{linux,macos}-{x86_64,arm64}.tar.gz`.
Platform `aarch64` maps to packager architecture `arm64`. `severity` (routine/important/critical), `category`
(feature/bugfix/security/maintenance), exact `affectedVersions`,
`notes` (2000 chars), `dataSchema`, and sorted unique `readsDataSchemas`
containing `dataSchema`.

Canonical signed bytes are compact JSON of the payload with object keys
sorted recursively, arrays in order, non-ASCII as raw UTF-8. The Ed25519
signature covers exactly those bytes.

## Trust

Production keys are compiled into the binary (`TrustStore::production`),
keyed by `keyId`. They are never read from GitHub, the artifact, the metadata
envelope, or the installation. Multiple keys may overlap during rotation.
No production public key is provisioned yet: the compiled store is empty and
fails closed (every envelope rejected) until keys are provisioned. The first build
that trusts a key reaches a computer through `scripts/install-service.sh`, because
an installed relay with an empty store finds no signed release. That is
deliberate. Do not ship a release until provisioned keys are in `PRODUCTION_PUBLIC_KEYS`.

The envelope is published as the release asset
`agent-relay-release-metadata.json`. The checker downloads only that
asset before consent (never a package artifact), verifies it as above,
and keeps host-platform candidates only.
A signed, unexpired release that is not newer than the installed version means
the install is up to date, and the check succeeds. A signed release that has
expired, or is behind the freshness sequence or highest known version, is
skipped and listed with its reason under `skipped`. If every release is skipped,
the check fails with the first reason, so a frozen feed is noticed. Any other
rejection, including a bad signature or unknown key on any release, fails the
whole check.

For tests and fixtures only, `AGENT_RELAY_RELEASE_TRUST_FILE` points at a
private 0600 owner-only file
(`agent-relay.release-trust/v1`: `keys[]` with `keyId`, `algorithm: "ed25519"`,
64-hex `publicKey`, opened `O_NOFOLLOW`). Unknown `keyId`, wrong algorithm,
non-hex or bad lengths, and duplicate `keyId`s are rejected.

## Key ownership, rotation, recovery

- The release signing private key lives offline, owned by the project owner,
  never in this repo, the download feed, CI secrets used at runtime, or test
  fixtures used in production. Fixture keys in tests/examples are test-only.
- Rotation: publish a new keyId, ship a binary trusting both old and new,
  then sign new releases with the new key. Overlap is supported because the
  store is keyed by `keyId` and an envelope may carry up to 8 signatures.
- Revocation/recovery: if a key is compromised, include a fresh binary whose
  compiled store drops that keyId. Metadata signed only by the dropped key
  then fails verification. There is no remote revocation list.
- Recovery from a lost key: provision a new keyId as above. Freshness
  sequence state in the notice store prevents replay of older metadata.

## Severity is not version distance

`severity` is asserted by the publisher about urgency (see docs/release-updates.md
in lane B). A major version change is reported separately, in the
`majorChange` field of a stored notice, and is never mapped to severity.

## Fixture generation

Publisher-side, test keys only:

```
$ cargo run --manifest-path rust/relay/Cargo.toml --example release_metadata_fixture -- payload.json <64-hex-seed> [keyId]
```

Prints the signed envelope, then `---TRUST---`, then the trust JSON.
Save each part to a file for tests. Never use fixture keys in production.

Release publishing hashes the final archive and manifest with
`scripts/publish-signed-release.sh`. That script reads the signing seed
from a private file outside the repository, then verifies staged output
with `release_metadata_verify` before exposing files in the required empty
output directory. The archive must be the release file written by
`scripts/package-native.sh`. Pass `--severity`, `--category`, and
`--affected-versions` for a non-routine release; the defaults are
`routine`, `maintenance`, and an empty list. Unset `CARGO_BUILD_TARGET`
before running the script. Supply `--trust-file PATH` to verify with an
independently approved public trust store. Without it, the script reports
`SELF-CHECK ONLY`: it verifies against its generated trust file, and the
result needs independent verification with approved public trust before
publishing. The generated public trust output is retained either way. The
script never takes the signing key as an argument and never writes it into its output.

For the protected manual job that checks archive contents against the native
manifest inventory before signing, see [protected signing](protected-signing.md).
