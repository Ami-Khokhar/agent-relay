# Scoped Relay doorway: loopback pilot

Agent Relay remains a local runtime. This separate, opt-in listener is a narrow
MCP tool provider. It is not a team participant, inbound message channel,
public tunnel, or permission to expose the owner listener.

![System diagram: scoped client key to separate loopback MCP listener, private
queue, then single-use owner approval and configured local Relay worker](cloud-doorway.png)

## Try with a toy checkout

Run the normal Relay with an owner-configured **read-only** agent and a toy
working directory approved for that agent (include the toy root in the agent's
`allowedRoots` registry entry). Provision this directory separately:

```sh
umask 077
mkdir -p ~/.agent-relay/doorway
cat > ~/.agent-relay/doorway/profiles.json <<'JSON'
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
`http://127.0.0.1:43125/mcp`. Use an MCP client that supports a stateless
Streamable HTTP endpoint with JSON responses. No SSE, resumable session,
OAuth, or vendor-specific behavior is claimed. The host header must name this
loopback authority; browser Origin headers are refused by design.

Every method, including `initialize` and `tools/list`, requires a scoped key.
There are three tools:

- `list_profiles`: only opaque owner-defined IDs in this connector's scope.
- `submit_job(profile, requestId)`: creates a pending job. The caller cannot
  supply a prompt, path, command, options, session, or write grant.
- `job_status(jobId)`: only the requesting connector's job and enumerated
  status. Doesn't return task IDs from Relay, input/output, logs or artifacts.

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

Supply the existing `AGENT_RELAY_TOKEN` only in the operator environment;
the doorway listener never needs it. `inspect` displays the exact task inputs,
connector ID, expiry and the digest to compare. An approval must match the
particular job, connector, profile, request ID and effective payload. Changing
the saved profile or revoking the key invalidates a pending approval.
`approve` claims the record durably **before** the one Relay submission.
It forces `readOnly: true`. `refresh` is an explicit local update of the
public status. An ambiguous dispatch, including a crash after claiming, is
never replayed: reconcile against local Relay first, then use
`resolve-unknown JOB` to record an unresolved outcome. Liveness is sacrificed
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
