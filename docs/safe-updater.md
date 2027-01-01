# The safe updater

This page documents the `src/safe_update.py` CLI: how a published release is
inspected, approved on one device, staged in isolation, and — only after a
prepared, durably journaled transaction — activated through the restricted
per-user service boundary, with automatic rollback and explicit recovery.

**What is verified and what is not.** The flow is verified end to end by
`python3 -m unittest discover -s test -p 'test_safe_update_acceptance.py'`,
which drives the real public CLI commands, the real relay HTTP server
(`src/server.py`) and the real workflow engine inside temporary HOME, state and
install trees. The only fakes are the canonical GitHub HTTPS transport
(release metadata answered in-process), the git process boundary (a forwarding
script translates the canonical clone URL to a local fixture origin), the
interactive TTY, and the per-user service manager (the real `inspect_service`
validates the unit; the restart is simulated by stopping and re-spawning the
real relay process on the same port). That is implementation verification on
isolated synthetic boundaries: **no release is published, no live install is
performed, and no host service is changed or authorized by it.** Running these
tests is not deployment evidence; an owner deploys by running the commands
below on their own device. A stable release and matching manifest must exist on
GitHub before these commands can resolve it.

## The command sequence

```console
$ python3 src/safe_update.py inspect 1.2.3          # metadata only, writes nothing
$ python3 src/safe_update.py approve 1.2.3          # interactive, 15-minute device-local consent
$ python3 src/safe_update.py stage 1.2.3 --install-dir ~/.local/share/agent-relay
$ python3 src/safe_update.py drain 1.2.3 --install-dir ~/.local/share/agent-relay \
      --base-url http://127.0.0.1:43124             # rehearsal: hold and release, installs nothing
$ python3 src/safe_update.py prepare-activation 1.2.3 --install-dir ~/.local/share/agent-relay \
      --base-url http://127.0.0.1:43124             # holds the drain, writes the journal
$ python3 src/safe_update.py activate <transaction-id> --install-dir ~/.local/share/agent-relay \
      --base-url http://127.0.0.1:43124
$ python3 src/safe_update.py status
$ python3 src/safe_update.py recover-abort <transaction-id> --base-url http://127.0.0.1:43124
$ python3 src/safe_update.py recover <transaction-id> --base-url http://127.0.0.1:43124
```

`consume 1.2.3` validates and burns a consent record on demand; `stage` consumes
it as its first durable effect. Every command prints what it did and what it
did not do; nothing installs, activates or restarts before `activate`.

## Release identity, manifest and maintainer trust

`inspect` resolves one exact stable release from the canonical GitHub HTTPS
API: the tagged release, the immutable 40-hex commit peeled from `refs/tags/`
(`target_commitish` is never proof), the `agent-relay-manifest.json` asset and
its sha256 digest, and the release/asset timestamps. The manifest
(`agent-relay.update/v1`) binds the repository, version, tag, commit and a
path/mode/SHA256 inventory of every tracked file. Metadata endpoints use the
GitHub JSON Accept header and follow no redirect; the manifest asset uses
`Accept: application/octet-stream` and may follow exactly one redirect, only to
a canonical GitHub download host. Anything noncanonical — another repository,
a draft or prerelease, a redirect elsewhere, a missing or mutated manifest, no
matching release — is refused with a named reason and changes nothing.

The manifest digest authenticates content only because the project's canonical
GitHub maintainers publish it over HTTPS. **No independent signature scheme is
claimed or checked.** The `manifestB64` copy inside a stage receipt is
re-verified against the identity digest, never trusted on its own.

## Supported checkout and service layout

`stage`, `prepare-activation`, `activate` and `recover` accept one install
layout only:

- the `--install-dir` is an ordinary, user-owned, clean git checkout whose
  `origin` is exactly `https://github.com/Ami-Khokhar/agent-relay` (or
  `...git`), not a symlink, not group- or world-writable, not under a system
  prefix or an installed package location, not a linked worktree, and tracking
  no symlinks or submodules;
- the per-user service definition is a macOS launchd job
  `~/Library/LaunchAgents/com.agent-relay.plist` or a systemd `--user` unit
  `~/.config/systemd/user/agent-relay.service` (an absolute `XDG_CONFIG_HOME`
  location is also honored), plain, user-owned, non-symlinked, whose
  `ExecStart`/program arguments are exactly this install's `src/server.py`
  under its Python interpreter, with the working directory at the install dir
  and no configuration, wrapper, shell, sudo or hook inside or around it;
- the relay's state lives in `AGENT_RELAY_STATE_DIR` (the same private state
  directory the updater writes its consent, stages and transaction journal
  into), and the drain and barrier endpoints are reached over loopback with
  the relay's API token (`AGENT_RELAY_TOKEN`).

Everything else is refused with a named reason: package-managed or system
installs, dirty or foreign checkouts, ambiguous or weakened service
definitions, non-loopback relays, missing tokens.

## Consent, staging and the activation transaction

`approve` requires a real interactive terminal and the exact typed version and
full commit, then records a private 0600 device-local consent bound to the
installation realpath, a locally generated device id, the full identity digest
and a fresh nonce. **The consent is exactly local and expires after 15
minutes**: a later stage must still find it valid — an expired, future,
replayed, mutated, wrong-device or changed-path record is refused with a
remedy (`approve the release again`), and a refused consumption leaves the
record exactly as it was.

`stage` consumes the consent once, clones the approved commit into a brand-new
private repository under `<state dir>/staging/` (hooks and checkout filters
disabled, verified against the manifest inventory, detached at the exact
commit), writes a 0600 stage receipt binding the identity, manifest bytes,
source root and commit, and never writes to the active checkout.

`prepare-activation` re-proves the published identity, the manifest bytes, the
verifying stage and the consumed consent one last time, requires the active
checkout to be unchanged since staging (still clean, canonical, at the exact
commit the stage recorded), then acquires the drain and writes
`<state dir>/update/transaction.json` plus `admission-barrier.json`: the old
exact relay commit, the target identity, the stage, hashed references to the
external state, and the drain capability. The acquired drain's revision must be
that same recorded commit; a checkout already fast-forwarded past the running
relay (the state `scripts/update.sh` leaves while its restart is deferred) is
refused by name, with the hold released and nothing journaled, because
`activate` can only return to the revision the drain started from. The drain
stays held after the command returns; while it is held the relay refuses every
new external admission (tasks, workflow submissions, resumes) and already
accepted work finishes normally.

`activate` walks the journal through `draining` → `quiescent` → `activating` →
`restarted`, swaps the checkout with trusted, hook- and filter-disabled git by
fetching the staged object locally, restarts only the positively validated
per-user service, and accepts the result only when the restarted relay reports
the exact full target commit through an authenticated endpoint and still names
this transaction's admission barrier. Only then is the barrier removed and the
record finalized to `activated`, in that order: a crash before the unlink
leaves the finished record beside its barrier (repaired by `recover`), and a
crash between the unlink and the terminal write leaves a live `restarted`
record without its barrier, which still refuses admission on the journal alone
and is finished by `recover` — it rebuilds the barrier from the record, records
`recovery_required` and rolls back. Neither direction needs a hand-deleted
file. The rollback's own finalize is the mirror case: `recovery_required` is
held closed only by its barrier, so its `rolled_back` record is written
*before* the barrier is unlinked, and a crash between the two leaves the
finished record beside its barrier, which `recover` removes before expunging.
Admission is then reopened on the live relay.

## Refusals and recovery

- **A failed activation** (any step after the drain is held, up to the journal's
  durable `activated` finalize) writes a durable
  `recovery_required` end and then rolls back automatically to the exact prior
  revision the journal names — the checkout is restored only while it still
  inspects clean (an intervening user edit is refused, never overwritten), the
  service is restarted only when the running relay does not already report the
  restored revision, and the barrier holds until the authenticated endpoint
  reports that exact prior revision. `status` prints the record; `recover`
  finishes or retries it, idempotently, without repeating a service action. A
  barrier refresh that fails after that finalize is not rolled back: the
  activation stands and `recover` retries the refresh and expunges the record.
- **A prepared or draining transaction you change your mind about** is ended by
  `recover-abort`, which re-proves the unchanged external state, the exact
  starting revision, the owned drain and quiescence before releasing and
  expunging; any failed proof leaves admission closed for manual recovery. A
  relay that already read the barrier at startup keeps refusing admission
  until it is restarted or the barrier is refreshed through the authenticated
  update-state endpoint, even after the abort's record is expunged.
- **A crash mid-activation** leaves the journal and barrier on disk: a
  restarted relay boots inside the barrier and refuses admission naming the
  transaction, and `recover` finishes the rollback to the journaled prior
  revision. A crash that leaves a live record with no barrier — between the
  journal write and its barrier write, or between the barrier unlink and the
  terminal write of a live predecessor — keeps admission closed on the record
  alone, and the command that owns the phase repairs it: `recover` rebuilds the
  barrier from the record, records `recovery_required` and rolls an interrupted
  activation back, while a `prepared` or `draining` record is rebuilt and then
  ended by `recover-abort`. Both say they rebuilt it.
- **A relay that will not reopen admission** after a durable terminal record
  is named by the error with the exact remedy (`fix the relay and run
  safe_update recover <transaction-id>`); nothing is ever reopened on a guess.
  When the closure is that record's own leftover barrier — an interrupted
  unlink of a `rolled_back` or `activated` end — `recover` removes that barrier
  and retries the refresh once, saying so; a barrier naming another
  transaction is left in place and refused by name, so hand-deleting
  `admission-barrier.json` is never the remedy.

## Idle-first activation (lane C1)

`prepare-native` now waits for the relay to be idle before taking the drain
hold. The wait polls the owner-only read-only probe
`GET /v1/admin/update/idle` (`{idle, revision, active, queued, workflows,
durableQueued, held}`), which never acquires the hold, so admission stays
open while active work finishes. At idle the updater acquires the existing
drain atomically and rechecks quiescence plus lane-B approval
(`approval_for_activation`, via the adapter in `release_activation.rs` until
lane B lands); a task that wins that race releases the hold at once and the
command returns `deferred: relay stayed busy; no work was interrupted`
without writing a journal or barrier. `apply-native` preflight rechecks
approval and quiescence the same way and likewise defers, leaving the
transaction `prepared`, when the relay is busy. A daemon predating the idle
route is detected by its 404 and falls back to the legacy
acquire-then-wait path. `/healthz` now also reports `schema`, the build's
`CURRENT_DATA_SCHEMA` (`release_schema.rs`, compile-time
`AGENT_RELAY_DATA_SCHEMA` override for two-build tests).

Known deviation from the frozen contract: deferral at prepare time leaves
no transaction yet (rather than a `prepared` one), because the #697 journal
model treats a live `prepared` record as admission-closed by itself.

## Incompatible-schema snapshot (lane C2)

When the candidate's signed metadata does not both read and write the running
build's `CURRENT_DATA_SCHEMA` (`dataSchema == CURRENT_DATA_SCHEMA` and
`readsDataSchemas` contains it), preflight takes a snapshot before any phase
transition or executable swap. Application databases and `app-schema.json`
are read from the installed native service `AGENT_RELAY_STATE_DIR`, not from
the updater journal root. Artifacts are read from the journal root, which is
where the service keeps them. SQLite backup-API copies of
`executions.sqlite3`/`teams.sqlite3` (integrity-checked) plus the service
`agents.json`, `app-schema.json`, and `artifacts/` (modes preserved, symlinks
refused) are stored under the updater journal
`$STATE/update/<transactionId>/snapshot/` with an
`agent-relay.release-snapshot/v1` manifest recording digests, sizes, modes,
transaction, revision, and identity digest. Free space is checked with
`statvfs` first (snapshot bytes x 1.1 plus 16 MiB); on shortage activation is
refused with `insufficient_space_for_snapshot` before anything is written.
Activation is also refused when `executions.sqlite3` is not found. Preflight
records the `snapshotRequired` decision in the transaction journal once the
snapshot exists, so a failed snapshot can still be recovered. A later attempt
takes a new snapshot, because the relay may have written since, and cannot
downgrade a
journaled `true` to `false`. A candidate that reads the old schema but writes
a new `dataSchema` still requires the snapshot because the prior release
cannot read the migrated format. Only a candidate that both reads and writes
the same current schema skips the snapshot.
Excluded from the snapshot and from restore: `intake-queue.sqlite3*`,
`update/`, `release-notices*`, consent and device state, `*.lock`, and `mcp/`
so queued durable work and updater state survive a rollback untouched.

## Activation proof and snapshot rollback (lane C3)

Before the coordinator may write the durable `activated` phase, the
restarted relay must prove all of: `/v1/agents` reports the exact target
commit, `/healthz` reports that same commit and `schema` equal to the
candidate's declared `dataSchema`, and the update-state endpoint still
names this transaction's barrier. A schema or revision mismatch never
proves; activation stays blocked and rolls back. On failure after a schema
migration, rollback restores the prior executable through the existing swap
and restores only this transaction's verified snapshot, re-verifying
digests before copying anything back. A journaled `snapshotRequired=true`
with a missing manifest refuses rollback before either the executable or data
is changed, leaving `recovery_required`; the verified snapshot is checked and
copied back before the swap. Rollback replaces databases only while the
candidate is still installed and it holds the daemon's `executions.lock`. It
skips them when the prior relay is still running or is already back in place, so
work that relay has recorded is kept. Once `activated` is durable, cleanup
failures never reopen or restore a snapshot: committed user work is never
rolled back. If neither version proves healthy, the journal stays
`recovery_required`, admission stays closed, and `status-native` names the
snapshot and the recovery command to run. Snapshot and transaction
artifacts are deleted only after a durable terminal outcome
(`activated`/`rolled_back`), by the existing clear step.

## Signed publishing, key rotation, and the first trusted build

Signed metadata uses the existing `agent-relay.release-metadata/v1`
envelope. `scripts/publish-signed-release.sh` hashes the final packaged
archive and manifest, writes version, platform, schema compatibility and
those digests into the payload, signs with a private key read from a
0600 file outside this repository, then stages and verifies both output
files privately before placing them in the required empty output directory.
The archive name must be the release file from `scripts/package-native.sh`
(`agent-relay-native-{linux,macos}-{x86_64,arm64}.tar.gz`). Pass
`--severity`, `--category`, and `--affected-versions` when the release is
not routine maintenance. A critical security release uses
`--severity critical --category security` and lists the vulnerable
versions in `--affected-versions`. Unset `CARGO_BUILD_TARGET` first.
Pass `--trust-file PATH` to verify against an independently approved public
trust store. Without it, verification uses the generated trust file and the
script prints `SELF-CHECK ONLY`; that output must be independently verified
with approved public trust before publishing. The generated public trust
file is still included in the output in either case. The signing key is
never passed on argv, written into the envelope, or stored in the repository.

A protected release job is the only place that job may run. Pull-request
jobs must not receive the private key. Production verification keys are
compiled into `PRODUCTION_PUBLIC_KEYS`. That list stays empty until a
maintainer provisions an approved public key; empty trust rejects every
envelope and leaves automatic updates disabled.

Rotation: ship a binary that trusts the old and new `keyId`s, then sign
later releases with the new key. Revocation: ship a binary whose
compiled store drops the compromised `keyId`. There is no remote
revocation list.

An existing installation cannot discover a signed release while compiled
trust is empty. The first trusted build is installed by the owner through
the existing manual native package install. That package is the first
binary that may carry a provisioned public key. Production key
provisioning and the first live publish remain a separate maintainer
action. `rust/relay/tests/release_rehearsal.py` exercises publishing and
discovery with isolated test keys and a controlled feed, then stages that
publisher output for busy deferral, recovery, and upgrade. It does not
install those keys into `PRODUCTION_PUBLIC_KEYS`.

## Relation to the legacy updater and to automatic checks

`scripts/update.sh` is the legacy manual flow: it fast-forwards the source
checkout to `main` and restarts the service. It has no release identity, no
consent, no staging and no rollback, and it is **not** part of the safe-update
flow: the safe updater never calls it, and staging never executes it. The
metadata-only release check (`src/release_discovery.py`, the 6-hour timer, and
MCP startup notice) never installs anything either — it offers bounded release
metadata to the operator, who runs the safe-update commands above by hand.

## Two-build incompatible-schema acceptance (commands and remaining gap)

Unit coverage `forced_migration_failure_restores_ids_settings_relationships_and_deliveries`
and `queued_intake_survives_snapshot_and_restore` in
`release_snapshot.rs` simulate two builds: snapshot at schema 1, a
schema-2 build rewrites both databases, restore returns the exact prior
IDs/settings/relationships/artifacts/pending deliveries, and a queued
intake entry survives untouched.

The full real-process variant needs two distinct binaries and a signed
candidate declaring `dataSchema=2, readsDataSchemas=[2]` against an
installed schema 1:

```
AGENT_RELAY_DATA_SCHEMA=1 cargo build --locked --manifest-path rust/relay/Cargo.toml
cp rust/relay/target/debug/agent-relay /tmp/agent-relay-schema1
AGENT_RELAY_DATA_SCHEMA=2 cargo build --locked --manifest-path rust/relay/Cargo.toml
cp rust/relay/target/debug/agent-relay /tmp/agent-relay-schema2
RELAY_PREVIOUS_NATIVE_BINARY=/tmp/agent-relay-schema1 \
AGENT_RELAY_NATIVE_BIN=/tmp/agent-relay-schema2 \
python3 rust/relay/tests/native_update.py
```

`native_update.py` now includes
`test_schema_rollback_restores_runtime_data_and_admits_queued_work_once`.
That case uses two debug builds (`AGENT_RELAY_DATA_SCHEMA=1` and `=2`),
approves a signed candidate that writes schema 2, snapshots the live
runtime database root, lets the schema 2 build start, then forces the
health proof to fail. Rollback restores the prior executable, schema 1
marker and seeded task row. Work queued during the hold is admitted once.
A missing required snapshot refuses activation and rollback.
