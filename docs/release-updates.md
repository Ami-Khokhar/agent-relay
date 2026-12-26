# Release updates: discovery, notices and consent (Lane B, #722)

Status: implemented in `rust/relay/src/release_notices.rs` (store and
checker), `rust/relay/src/release_consent.rs` (typed approval), the
`release updates` / `release notice` / `release approve-release` CLI
commands, and the local owner console (`release` summary section plus
`/release/check|approve|switch|keep|snooze|skip|cancel` POSTs).

## Checker

- One metadata checker per installation. Default interval is 24 hours plus
  a persistent random jitter in `[0, 3600]` seconds, chosen once at first
  install. A manual check never moves the jitter.
- `claim_check` is atomic (flock plus SQLite `BEGIN IMMEDIATE`): only one
  process fetches for a window. A concurrent caller sees `in_progress`
  and makes no lookup. A claim older than 60 seconds is reclaimable after
  a crashed checker.
- Failures back off 1h, then 2h, then stop until the next daily window
  (at most 3 failed attempts per window). Offline startup and agent work
  are unaffected: failures are recorded silently, never on a critical path.
- `release updates-disable` / `release updates-enable` persist the switch.
- The checker fetches release metadata only. Package artifact bytes are
  never downloaded before consent (`run_check` accepts metadata candidates
  only; artifact verification happens at staging, Lane C).

## Notice lifecycle

Notices are one SQLite row per installation and exact release identity
digest, shared across restarts, CLI and console.

The store lives at one owner-specific absolute path. When a native
service definition exists under `HOME`, that definition's
`XDG_STATE_HOME/agent-relay` is used even if the shell has another
working directory or `XDG_STATE_HOME`. Otherwise the absolute
`XDG_STATE_HOME/agent-relay` or `HOME/.local/state/agent-relay` root is
used. Relative configured roots are refused. An existing store at the
legacy consent path is copied once into the resolved location so prior
preferences and decisions survive. Different `HOME` values stay isolated.

- Newer release: one `noticed` row. `last_notified_at` is set only on
  first human display (CLI listing, one-line TTY hint, console summary).
- Remind tomorrow: `snooze_until = now + 24h`, state `snoozed`. After
  expiry the notice shows once again. The unit is a fixed 24 hours, not
  local sunup time, so behaviour is deterministic in any timezone.
- Skip this version: records the semver version in `skipped_versions` and
  never prompts for that version again. It stays discoverable via
  `release updates` and in console settings state.
- Ignoring a notice changes nothing.
- A release is listed and approvable only while it is newer than the
  installed version, the one in `pyproject.toml` that Python, MCP and the
  console also report. An approval for a release that was installed some
  other way is marked `superseded` by the next check that finds a newer one.
- Outcome: `release apply-native` and `release recover-native` mark the
  approved release `activated` once the new revision has proved healthy, or
  `failed` after a rollback. Releases held back as `newer_available` become
  `noticed`. Cancelling a prepared update that never activated keeps the
  approval. The console and `release updates` show the last outcome
  (`lastUpdate` in JSON). If the outcome cannot be stored, the command fails
  and keeps the journal; the update itself stays, and `release recover-native`
  records it.
- A `failed` release is not announced or retried. While its metadata is
  unexpired and no newer release is on offer, `release updates` and the
  console say it can be approved again. Approving it takes the same
  confirmation as the first time, also by exact identity with
  `release approve-release --identity-digest`. The failed approval is kept
  in the decision history. `activated`, `skipped` and `superseded` releases
  cannot be approved.

## Human surfaces

- CLI hint: one short line on stderr, only when stdin and stderr are
  TTYs, the command is not MCP, output is not `--json`/piped, and no
  worker/team/parent-task environment is present. Update text is never
  written to MCP, tool results, JSON output, scripts or model context.
  `release updates --json` emits JSON only when explicitly requested.
- Console: the local terminal-launched owner console shows current and
  available versions, notes, severity/category, identity digest, last and
  next check, and snooze/skip state. Mutations require the console
  session cookie and `X-Console-CSRF` header.
- No OS notifications are sent. If added later they stay opt-in and route
  to the local confirmation screen only.

## Consent (one flow)

`release_consent.rs` remains the single consent module. Legacy
`release approve` behaviour is unchanged. Verified-release approval is
added beside it:

- CLI: interactive TTY only. The owner reads version, tag, commit,
  platform, severity, artifact and manifest digests and identity digest,
  then types the exact version, the exact 40-hex commit and `approve`.
  No trimming. No approval via `--yes`, environment variables,
  noninteractive stdin, worker/team/MCP/task APIs.
- Console: valid session cookie plus CSRF header plus a POST body with
  exact `identityDigest`, `version` and `confirm: true`. No GET approval.
- The approval record binds canonical installation path, device id, exact
  identity digest, version/tag/commit/platform, artifact, manifest and
  metadata digests, a nonce, `approved_at` and surface. One active
  approval per installation.
- Cancellation before activation sets the notice and approval to
  `cancelled` with a decision audit row. It survives restart, and
  `approval_for_activation` refuses it by name (`cancelled`).

## Download

`agent-relay release download` fetches the package of the release that is
approved for this installation (the directory of the running binary). It is
for the relay owner only and neither pauses nor restarts the relay.

- Before any lookup, a current approval is required. The signed metadata is
  then fetched and verified again and must still contain the approved identity
  digest for this host. A newer routine release does not withdraw the
  approval.
- The package is the release asset named by the signed `artifact.name`,
  requested by its asset id under the same address and redirect rules as the
  signed metadata: HTTPS, no credentials, one redirect to a GitHub asset
  host. Connecting and each read are limited to five seconds, and the whole
  download to ten minutes.
- Files go to `<state>/downloads/<identity digest>/` (folders 0700, files
  0600, executables 0700). Free space of five times the signed size is
  required. Reading stops past the signed size. A wrong size or SHA-256
  deletes the partial file. The approval is checked again before the file is
  renamed to its final name.
- The five package files are unpacked beside the archive with `/usr/bin/tar`.
  `prepare-native` verifies them.
- A run with a verified archive already there downloads nothing. An
  interrupted run can be repeated.

It prints JSON with `version`, `tag`, `identityDigest`, `downloaded`,
`artifact`, `package` and `next`, the `release prepare-native` command to run.
A download removes other releases' download folders unless an update
transaction is recorded.

`agent-relay release install [--wait-seconds N]` runs `download`, then
`prepare-native` and `apply-native` for the approved release, with their waits
for an idle relay (1-600 seconds each, default 120), approval checks and
rollback. Run it with the installed package's `agent-relay` and the same
`AGENT_RELAY_URL` and token settings those two commands need. It stops at the
first refusal and says what was left and which command continues. A new
version that fails its health proof is rolled back and reported. A successful
install removes the downloads.

`apply-native` and `install` replace only `agent-relay`, not `artifactd`
(#824). When the installed package has `artifactd`, the old one stays and
keeps running. `install` then says so in an `artifactd` field of its result
and keeps the downloads. Update it by hand: stop the artifact service
(`com.agent-relay.native.artifacts` on macOS,
`agent-relay-native-artifacts.service` on Linux), copy `artifactd` from the new
package over the one in the installed package folder, and start the service
again.

No step installs a release that is not newer than the installed version, even
with an earlier approval (`not_newer`). The installation is the resolved folder
of the binary, so a symlink to it is the same installation. An approval that an
older build recorded under a symlink's folder is not found any more: run
`release updates --check` and approve again.

## Severity rules (exact)

1. Critical security: candidate `severity=critical`, `category=security`,
   and the installed version or an approved pending target version is in
   `affectedVersions` (exact match). The unsafe pending approval is held
   (`hold_reason=critical_security_affected`); `approval_for_activation`
   refuses with `hold_critical_security`. The critical release surfaces
   immediately. It is never silently substituted. A new explicit approval
   of the safe candidate supersedes the held approval with reason
   `superseded_by_critical_security`. Cancel or keep never unlocks the hold.
2. Prompt surfacing: any `severity=important|critical` surfaces at the
   next human interaction. A severe bug fix (`category=bugfix` with
   `important|critical`) is therefore prompt by the same rule, and a
   routine snooze never hides an important or critical candidate.
3. Newer routine candidate while an older approval is pending: the
   original approval stays intact, the candidate is `newer_available`
   with its automatic reminder deferred 24 hours, and the surfaces offer
   switch / keep / cancel. Silence keeps the original approval. Switch
   needs a new explicit approval of the newer identity and cancels the
   old approval with reason `switched`. Keep records `kept_current`.
   Cancel cancels the old approval.
4. Major version: `majorChange=true` when the candidate major exceeds the
   installed major. It requires explicit approval of the exact identity
   and is never mapped to a severity or auto-approved.
5. No silent substitution: metadata whose fields no longer match the
   stored identity of an approval fails with `identity_changed` and
   needs re-approval. Activation uses only the approved identity digest.

`approval_for_activation(state_dir, installation, identity_digest, now)`
re-reads the store under lock and returns named errors: `not_approved`,
`cancelled`, `superseded`, `hold_critical_security`, `identity_changed`,
`expired`, `foreign_installation`. Lane C calls it before closing
admission and again immediately before activation.

## Deviations and integration notes

- Store timestamps are epoch seconds (UTC), chosen for deterministic
  injected-clock tests.
- Notice rows are keyed by `identity_digest`; digests come from Lane A's
  `VerifiedRelease`. E adapts with
  `Candidate::from_payload_with_digests(&verified.payload_json,
  &verified.identity_digest, &verified.metadata_digest)`
  (`Candidate::from_verified`).
- Integrated (E): `release updates --check` and the console check share
  `run_signed_check`. It claims one check, downloads only the signed
  metadata envelope asset (`agent-relay-release-metadata.json`) from
  published releases, verifies each envelope with Lane A against the
  compiled trust store (or the fixture override file) and persisted
  freshness, and stores host-platform candidates. Unsigned listings
  store nothing and produce no `unsignedOffer`; a present-but-invalid
  envelope fails the check closed. No package bytes are fetched before
  consent.
- Integrated (E): Lane C activation authorization joins the native
  binding to this store by manifest digest + target commit and requires
  `approval_for_activation`. The binding's legacy `identityDigest` is a
  different namespace and is never the approval key. Approval is always
  required: with no notice store or no matching approval,
  `prepare-native` and `apply-native` refuse with `not_approved` before
  anything is looked up, staged, paused or restarted. `status-native` and
  `recover-native` need no approval, so a transaction an older version
  prepared without one can be cancelled, not activated.

## Controlled feed and clock (test/acceptance only)

Real CLI and console processes can be driven end-to-end in tests with a
local controlled feed. It changes nothing in production:

- `AGENT_RELAY_RELEASE_FEED_DIR`: a private (0700, owner-only,
  non-symlink, canonical) directory holding `releases.json`, the signed
  metadata asset `agent-relay-release-metadata.json`, and fixture
  artifact bytes. The checker reads only those local files through the
  same Lane A verification path. Every lookup/read appends one line to
  `<feed>/access.log` (`lookup releases.json`, `metadata <name>`,
  `artifact <name>`), so tests can prove a single lookup and zero
  artifact reads before consent.
- `AGENT_RELAY_RELEASE_NOW`: epoch seconds or RFC3339, used as the
  release clock by owner CLI and console processes.
- `AGENT_RELAY_RELEASE_FEED_DELAY_MS`: optional fetch delay so
  concurrent-launch tests can overlap claims. It also delays an artifact
  read, so a test can change the approval during a download.

Debug builds also answer the release lookups of `prepare-native` from the
feed's `release.json`, `ref.json` and `agent-relay-manifest.json`, under the
same checks as GitHub's answers.

Both hooks are honored only with an explicit fixture trust file
(`AGENT_RELAY_RELEASE_TRUST_FILE`) and no worker/team/parent-task
environment. Without that context the feed hook refuses and the clock
falls back to the system clock. Production behavior is unchanged:
canonical GitHub HTTPS, no redirects, compiled trust. The committed
acceptance test is `rust/relay/tests/release_updates.py`.

## Signed staging verification

On `prepare-native`, the staged manifest and
artifact bytes are verified against the approved signed candidate
before any transaction is created: manifest sha256 must equal the
signed manifest digest (and pass manifest validation), and the artifact
file must match the signed sha256 and size. Artifact bytes are read
from the controlled feed when one is configured, otherwise from
`<package-parent>/<artifact_name>` beside the unpacked package
directory. Missing bytes refuse staging.
