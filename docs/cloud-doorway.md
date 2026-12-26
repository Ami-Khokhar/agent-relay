# Scoped Relay doorway: loopback pilot

> **Synthetic loopback lab only.** Use fresh private directories and toy workspaces.
> The lab uses `lab.sqlite3` and local `lab-profiles.json`. It refuses previous
> pilot and broker state. Do not copy or rename existing databases or credentials.
> This experiment has no Jev screening or native worker isolation. For the current
> broker and its security controls see [Funnel Doorway](funnel-doorway.md).

Agent Relay remains a local runtime. This separate, opt-in listener is a narrow
MCP tool provider. It is not a team participant, inbound message channel,
public tunnel, or permission to expose the owner listener.

![System diagram: scoped client key to separate loopback MCP listener, private
queue, then single-use owner approval and configured local Relay worker](cloud-doorway.png)

## Try with a toy checkout

The doorway, runner and owner console require a POSIX host with file ownership
and advisory locks (such as macOS or Linux); native Windows is not supported.
This platform requirement is not a worker sandbox or a claim of isolation.

Run a **separate toy Relay instance**, not the personal Relay that has real
agent credentials. Use an isolated home and an owner-generated, file-backed
Relay token (mode 0600); do not start this Relay with either
`AGENT_RELAY_TOKEN` or `A2A_RELAY_TOKEN` in its environment. Use a dedicated
synthetic read-only agent without providers, tool credentials, or network
requirements. Its registry entry must explicitly have `"inheritEnv": []`
and `"env": {}`, a fixed local command and arguments, and only the toy path
in `allowedRoots`. It must also configure a valid `readOnly` object, for
example `"readOnly": {"args": ["--read-only"]}` when the chosen **toy**
command interprets that flag as an enforced no-write mode. Do not use this
example unchanged with a command that does not enforce the flag. Boolean `inheritEnv: false` is not a valid Relay
configuration. The registry and fixed command are trusted owner inputs; do
not reuse a registry containing providers or personal harnesses.

The doorway does not enforce those constraints on the Relay instance;
configuring a dedicated instance is a pilot requirement. File-backed
credentials are not a same-UID confidentiality boundary. Until worker reads
and egress are confined and credential inheritance is enforced/tested at
dispatch, do not use the doorway for real assets. Provision the state directory
separately:

```sh
umask 077
mkdir -p ~/.agent-relay/doorway
cat > ~/.agent-relay/doorway/lab-profiles.json <<'JSON'
{
  "toy-check": {
    "agentId": "reader",
    "cwd": "/absolute/path/to/your/toy-repo",
    "input": "Read the fictional README and report its heading at the local Relay."
  }
}
JSON
python3 -m src.cloud_doorway key-add toy-connector toy-check
env -u AGENT_RELAY_TOKEN -u A2A_RELAY_TOKEN python3 -m src.cloud_doorway serve
```

The key command prints the connector key once. Store it privately; do not put
the key in a URL, shell argument, documentation, screenshot, or log. The
connector supplies it as an `Authorization: Bearer …` header at
`http://127.0.0.1:43128/mcp`. Use an MCP client that supports a stateless
Streamable HTTP endpoint with JSON responses. No SSE, resumable session,
OAuth, or vendor-specific behavior is claimed. The host header must name this
loopback authority; browser Origin headers are refused by design. The pilot
requires one Content-Length, accepts no Transfer-Encoding, and refuses an
unsupported explicit MCP-Protocol-Version with HTTP 400.

Every method, including `initialize` and `tools/list`, requires a scoped key.
There are three tools:

- `list_profiles`: only opaque owner-defined IDs in this connector's scope.
- `submit_job(profile, requestId)`: creates a pending job. The caller cannot
  supply a prompt, path, command, options, session, or write grant.
- `job_status(jobId)`: only the requesting connector's job and enumerated
  status. Doesn't return task IDs from Relay, input/output, logs or artifacts.

The loopback integration test exercises these calls over `/mcp`: two keys see
only their own profile scopes, one key submits a pending job and receives the
same job on an idempotent replay, and the other key cannot read its status.
After an operator approves the exact displayed request, the test records one
synthetic local dispatch and checks that `job_status` reports the refreshed
terminal state without exposing the synthetic Relay task ID. It uses no
external service or tunnel.

A key gets 30 authenticated calls/minute (fixed windows), three active jobs,
and 4096 total retained request IDs. Pending approvals expire after 15 minutes.
A replay returns the same job for the same connector/request ID/profile
snapshot and rejects mismatches. Quotas are scoped and persisted. There is no
automatic submission, approval, retry or retention cleanup. Revoke with
`python3 -m src.cloud_doorway key-revoke toy-connector`; issuing the same
name again creates a new identity with no access to the prior key's jobs.

## Local operator review

```sh
python3 -m src.cloud_doorway pending
python3 -m src.cloud_doorway inspect JOB
python3 -m src.cloud_doorway approve JOB DIGEST_FROM_INSPECT
# or: python3 -m src.cloud_doorway deny JOB
python3 -m src.cloud_doorway refresh JOB
```

Load the toy instance’s file-backed key into `AGENT_RELAY_TOKEN` only for the
operator command (do not print it or pass its value in arguments);
the doorway listener never needs it. `inspect` displays the exact task inputs,
connector ID, expiry and the digest to compare. An approval must match the
particular job, connector, profile, request ID and effective payload. Changing
the saved profile or revoking the key invalidates a pending approval.
`approve` claims the record durably **before** the one Relay submission.
It forces `readOnly: true`. `refresh` is an explicit local update of the
public status. Out-of-order polls cannot undo a terminal status such as `timed_out`.
An explicit pre-enqueue refusal from the configured local owner API is terminal:
the connector reads only `refused`, while the local operator sees the known
diagnostic code. Correct the toy setup and submit a new request ID if needed;
the refused approval can never be replayed.

An ambiguous dispatch, including a crash after claiming, is
never replayed: reconcile against local Relay first, then use
`resolve-unknown JOB` to record an unresolved outcome. The owner CLI refuses
to resolve an unknown claim while an approval dispatch is still active. Liveness is sacrificed
rather than assuming a lost response means nothing started.

## Boundaries before any deployment

Keep the listener local. This does not configure or authorize a public TLS
proxy, an outbound runner, or a real vendor connector; those need their own
review and fixed-value checks (chat and scheduled runs separately). This pilot
does not propose exposing the existing Relay owner listener. It does not offer
generic remote prompts, process launch parameters, writable grants, task
resume, cancellation, or output release.

Read-only in Relay is not a confidentiality sandbox. This is same-user local
cooperation, not protection from processes already running under the owner
account. Approval binds the fixed invocation, not an attestation over the
entire Relay registry, checkout, or provider configuration. Use toy inputs only;
no production or proprietary work until filesystem reads and outbound access
are independently confined and verified. A client with access to the underlying
machine is outside the connector threat model. Slower unauthenticated
connections and vendor/proxy deployment must be evaluated before public use.

## Outbound runner simulation

This is an opt-in, **two-state-directory loopback simulation**, not a hosted
inbox or a supported Claude Duet connector. `src.doorway_poll` binds only to
`127.0.0.1` and speaks only numeric IPv4 loopback without redirects or
proxies. Do not tunnel it, attach a company repo, or reuse either role's key.

1. Under `umask 077`, create two separate owner-only state directories
   (e.g. `/tmp/example-inbox` and `/tmp/example-local`). In the first, write
   `inbox-profiles.json` containing a JSON array such as `["toy"]`. This is
   the inbox's entire profile configuration; do not copy any local profile
   definitions to it. In the second directory, write the existing doorway
   `lab-profiles.json` mapping the exact `toy` alias to the isolated
   credential-free read-only toy worker documented above.
2. Run `python3 -m src.doorway_poll --state /tmp/example-inbox init-runner-key`.
   Copy only its owner-only `runner.key` file **locally** to
   `/tmp/example-local/runner.key`, preserving mode 0600. This key permits
   pull/status-report operations for this single simulated inbox. Obtain a
   different, profile-scoped MCP key via
   `python3 -m src.doorway_poll --state /tmp/example-inbox key-add demo toy`.
3. Start `python3 -m src.doorway_poll --state /tmp/example-inbox serve-inbox`.
   Send a `submit_job` MCP tool call to `http://127.0.0.1:43129/mcp` with the
   MCP key, only the profile alias, and an idempotency request ID.
4. Run `python3 -m src.doorway_poll --state /tmp/example-local sync-once` on
   the runner side. The authenticated pull sends only configured profile alias
   names, never their definitions; use nonsensitive names even for aliases the
   inbox does not advertise. The inbox only batches requests for aliases
   configured on both sides; stale requests for removed local aliases remain
   pending until expiry, without occupying the runner's pull batch. An empty
   local profile map imports no new jobs. Pulling only imports a pending
   request. To run it,
   inspect its job ID with the existing `python3 -m src.cloud_doorway
   --state /tmp/example-local inspect JOB`, check the exact read-only local
   payload, then explicitly approve it as local owner (or use `deny`):
   `python3 -m src.cloud_doorway --state /tmp/example-local --relay-port 43124
   --inbox-port 43129 approve JOB DIGEST_FROM_INSPECT`. Use the same inbox
   port and private runner key as `sync-once`. Direct jobs from the earlier
   local doorway still do not require an inbox.
   Once known, update job status with the local `refresh` command and run
   `sync-once` again to send only `jobId` and fixed status. The connector
   cannot see the local task ID, checkout, work input, output, or approvals.

Use exactly one runner and its original local state directory per inbox.
Do not share a runner key between runners, clone runner state, or start
parallel runners against the same inbox: this pilot has no pairing or
fencing across identities. The connector and runner routes reject each
other's credentials. Pulling
while the owner or runner is offline does not dispatch anything; the inbox
holds an unexpired pending request. Duplicate pulls and lost status ACKs
retry only import/report, never Relay dispatch. The bounded toy runner has
no timers, autostart, network ingress, telemetry, or vendor/account setup.
An imported job cannot dispatch on yesterday's pull alone. The owner
first reserves the exact local approval, then requests fresh authority
from the configured loopback inbox. The inbox atomically authorizes
at most once for the same job, original connector and request ID,
allowed profile, and expiry. An approval committed after a revocation,
rotation, or expiration is refused, even if the job was already pulled.
The actual local approval digest, configuration, checkout and work input
never leave the local process; the inbox echoes a one-time randomized
binding. The CLI checks that grant again before starting Relay. The grant
is usable for at most five seconds and never outlives the job.

A recognized, explicit inbox refusal is terminal `refused` and means that
no Relay task was submitted. Timeout, malformed or mismatched response,
or lost authorization acknowledgement means no dispatch was attempted in
that execution, but the one-time claim is retained and never retried.
Resolve it locally rather than reusing a job. This is not cancellation:
revocations after inbox authorization commits cannot retract that short
grant or stop running work. Upgrade both sides together and use fresh
disposable state rather than approving jobs imported by the older lab. The runner never writes or sends projected expiry as an outcome. Status is eventually consistent. An inbox's
`expired` display while it has not received a local status is not proof
that no already-approved local work ran.

Beyond loopback, require authenticated TLS endpoint pinning/runner pairing,
per-tenant credentials, hosted authorization review, runner
fencing across replacements, signed or
otherwise authenticated inbox/job identity across restarts, orphaned
status and retention policy, independent isolation/egress review, and a
real authorized vendor connector check. Never expose the owner API.
