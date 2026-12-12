# Scoped MCP doorway for Tailscale Funnel (#505)

Funnel points only at the dedicated loopback doorway listener. A connector sends a
fixed profile request through MCP and gets a random job ID. The owner approves
the exact request from a local terminal. A separate local process reads Relay
task status and writes the status enum to the doorway database. The listener
never receives or makes use of a Relay owner credential. No hosted inbox,
Relay owner endpoints, user-supplied prompts or paths, or output export.

## Local verification with a throwaway worker

Start a dedicated, loopback-only Relay instance with its own state, owner
credential and throwaway registry. Use a provider-free toy reader with only
synthetic files. A Relay read-only profile is required; it is not itself proof
of OS isolation. Do not use your ordinary Relay daemon, real repositories,
credentials, or a hot-reloaded registry for this pilot.

1. Make an owner-only state directory and `profiles.json` (mode 0600).
   Map a public alias to a fixed `agentId`, absolute `cwd` and `input`.
   Keep these values local and use non-sensitive aliases. The examples use
   `~/.agent-relay/funnel-doorway` as the default state directory.
2. Run `python3 -m src.funnel_doorway key-add test-client toy`. Give only the
   newly printed connector key to the MCP client. `key-revoke test-client`
   ends that key's access. A new installation generates new independent keys.
3. Run `python3 -m src.funnel_doorway serve` without Relay owner credentials.
   The loopback address is `http://127.0.0.1:43125/mcp`. MCP uses
   `Authorization: Bearer …`, JSON POST, and version 2025-06-18.
   Tools: `list_profiles`, `submit_job(profile, requestId)`, `job_status(jobId)`.
4. On the Mac, run `pending` then `inspect JOB_ID` with the same CLI. Confirm
   the entire displayed task. In the operator environment only, set
   `AGENT_RELAY_TOKEN` to the dedicated Relay instance's credential, then run
   `python3 -m src.funnel_doorway --relay-port PORT approve JOB_ID DIGEST`.
   A valid claim is single-use. Revocation or a profile change before the
   claim prevents approval; revocation after the claim does not cancel work.
5. For automatic status updates run `python3 -m src.funnel_doorway --relay-port
   PORT watch` in the operator environment, or use `refresh JOB_ID` once.
   A dropped/ambiguous dispatch stays claimed. Do not submit it again; use
   local Relay evidence to reconcile it before `resolve-unknown JOB_ID`.
   If Relay no longer has a known task, clients see `status_unavailable`, not
   a guessed outcome or an automatically replayed job.

## Credential and history operations

Connector keys expire after 90 days by default. Set a bounded lifetime with
`key-add NAME PROFILE... --ttl SECONDS`; `key-list` reports scopes, expiry,
active state and last use without displaying secret material. Rotate with
`key-rotate NAME PROFILE... --ttl SECONDS`; rotation revokes the old key and
creates its replacement as one database transaction. Revoke immediately with
`key-revoke NAME`. Keep the new printed value in the client secret store.

`pending` includes requests whose approval window elapsed, labeled `expired`.
`jobs` lists up to 1,000 recent jobs, including unresolved or stale states.
Use `refresh JOB_ID` or supervised `watch` from the local operator environment
to check an accepted task. `history` shows bounded, sanitized credential,
approval, outcome and archival events. It never records credentials or task
payloads. A missing Relay task is `status_unavailable`; inspect Relay locally
and do not retry dispatch. `resolve-unknown` records reconciliation without
replaying the request.

Archive terminal jobs or expired pending requests with `archive JOB_ID`.
Archiving hides details from the connector but retains a request tombstone, so
the same request ID cannot dispatch again. Archived rows still count toward a
separate hard storage limit.

## Limits and statuses

- A connector may have three outstanding jobs and make 30 calls per minute.
  An unapproved request expires in 15 minutes. There are 4,096 active job
  records and 8,192 total (including tombstones) per connector, plus 256
  connector records per installation. Requests or key issuance are refused at
  the corresponding history cap.
- `pending` waits for local approval; `deny JOB_ID` ends it as `denied`.
  `expired` means the approval window closed. `refused` means Relay rejected
  the job before enqueueing.
- `claimed` means approval was consumed and dispatch may have happened.
  Do not replay. Reconcile locally before using `resolve-unknown JOB_ID`,
  which records `dispatch_unknown` without dispatching again.
- Relay can report `submitted`, `queued`, `running`, `completed`, `failed`,
  `cancelled`, or `timed_out`. `submitted` means accepted but the current
  Relay state is not yet known. `status_unavailable` means the local Relay
  no longer has the task record, not that the job failed or completed.

## Before public Funnel activation

The code does not start or configure Funnel. The toy listener runs locally. Use the split processes below for public ingress. Verify the actual proxy preserves the expected Host
and request framing; do not rely on forwarded headers or expose the owner port.

## Native profiles

A public profile adds a local `doorwayPin` (64 lowercase hex digits) to the
agent ID, absolute working directory and fixed input. Use a dedicated workspace,
never the filesystem root. Generate the pin from the trusted Relay registry
and refresh it deliberately after a worker change. Pinned jobs use the owner
endpoint POST /v1/doorway-tasks and never fall back to an older Relay.

The native worker runs with the existing account. A read-only adapter flag
alone does not isolate credentials, network or unrelated files. Verify the
actual worker permissions on the target host before enabling public use.
Resolve #510 and verify the vendor handshake separately.

Run `agent-relay doorway-pin AGENT_ID /absolute/workspace` under the same
trusted configuration and PATH as Relay. Pinning covers the resolved registry,
role, executable bytes and canonical workspace at admission and dequeue. Keep
the executable, scripts and dependencies owner-controlled. Changes after the
check, interpreter dependencies and the contents of a live checkout are outside
the pin. Verify the checkout independently.

Automatic admission additionally requires a native command or stdio worker,
a working macOS sandbox-exec readOnly sandbox, and an explicit absolute
`AGENT_RELAY_DOORWAY_STATE` on the Relay daemon pointing to the private
doorway directory. The extra sandbox rules protect that state, ~/.ssh and
~/.aws. Other reads, writes outside protected paths and provider network
traffic remain possible. Use only trusted workers with verified native
permissions. Workers that cannot nest sandbox-exec must stay manual.

## Split ingress and broker

Keep Funnel disabled during setup. Run the broker under the dedicated state
owner, without a Relay token. Run ingress under a different unprivileged account
with no login secrets, profile access, owner credentials or other privileged groups.
Install the code read-only for ingress. Use a dedicated shared group containing
only these two accounts. Provision a stable absolute socket path under a
broker-owned 0750 directory with that group, with no untrusted writable ancestor.
The socket must inherit that group (set the broker's primary group accordingly).
Keep the 0700 private state directory elsewhere. Verify both accounts' actual
permissions on the target OS before use.

Run each foreground process under its own supervisor in a clean environment.
Use the real assigned hostname in place of the example.

```sh
# State owner
python3 -m src.doorway_edge --socket /var/run/relay-edge/jobs.sock broker
# Restricted ingress account
python3 -m src.doorway_edge --socket /var/run/relay-edge/jobs.sock serve --public-host relay.example.ts.net
```

The socket carries a bearer credential and at most one scoped call per connection.
The broker checks credentials, scopes and profile isolation. It has no approval,
dispatch or owner API operation. Stop the local toy listener before using this
port. Never map Funnel to the toy or owner port.

Both services cap active exchanges at eight with eight queued connections.
The HTTP deadline is three seconds and broker sessions have a four second cap
on socket I/O. Monitor process exits and a local authenticated MCP ping using a
dedicated monitoring key kept out of command lines and logs. Poll at most once
per minute. Alert on repeated non-200 responses or unexpected exits. Configure
restart backoff and OS memory and file descriptor limits. After an unclean broker
exit confirm the old process has stopped before removing its stale socket.

For emergency shutdown disable the Funnel mapping and stop the ingress supervisor.
Stop the broker to sever its socket access too. Review pending and claimed jobs
locally, revoke affected keys and handle active tasks separately. Local Relay
continues independently.

Existing keys receive a 90-day deadline at database migration. Their recorded
creation time is the migration time. A rotation gives the connector a new
identity and no access to the old identity's jobs. For a planned overlap, add
a second named key, confirm access, then revoke the first. For suspected
exposure revoke immediately, review history and pending work, and reconcile
already claimed tasks locally before provisioning a fresh connector.

Run one watch process under the operator account with restart backoff and a
protected token source. Monitor process exits and compare aging submitted,
queued or running jobs against local Relay. Refresh individual jobs after an
outage. The watcher never submits a task.
