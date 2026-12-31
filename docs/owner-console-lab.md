# Local owner console lab

> **Synthetic loopback lab only.** Use fresh private directories and toy workspaces.
> The lab uses `lab.sqlite3` and local `lab-profiles.json`. It refuses previous
> pilot and broker state. Do not copy or rename existing databases or credentials.
> This experiment has no Jev screening or native worker isolation. For the current
> broker and its security controls see [Funnel Doorway](funnel-doorway.md).

This is a separately started, loopback-only review lab, not a shipped service.
Do not run it against office data or personal data during the review. It
does not start Relay, the inbox, polling, a tunnel, agents, or any hosted
services. See [the loopback inbox lab](cloud-doorway.md) for disposable
inbox and runner setup. Use its current branch binaries (older inbox code
will not enforce console key expiry). Initialize both state databases before
starting the console, and keep the profiles/workers fictional and isolated.

In a private terminal:

```sh
python3 -m src.owner_console \
  --inbox-state /path/to/disposable-inbox \
  --local-state /path/to/disposable-runner \
  --team-db /path/to/disposable-team-state/teams.sqlite3
```

Open the printed numeric loopback URL, enter its one-use code and end the
session when finished. Default launch has no key or job write controls.
Restart with only the flags explicitly needed:

- `--allow-key-management`: create keys for named inbox profiles with a
  5–60 minute expiry; replace a specific revision without changing scopes;
  revoke a specific revision. Replacement revokes the old key and inserts its
  successor in one transaction. Keep only the one-time reveal; no plaintext
  recovery. A dropped successful response requires an explicit new replacement.
  Use an inbox that enforces expiry before using any generated key.
- `--allow-job-denial`: locally deny a pending unexpired job. No browser
  dispatch, approval, polling, refresh, or automatic retries. Approval is
  deliberately the separate owner CLI and checks the exact job/digest.
- `--show-conversation-text`: show bounded plain text on selection for the
  explicitly selected existing team DB. Without it, the UI gets metadata
  only. Run Trace shows bounded assignment identifiers, participants, dependency IDs, latest attempt status, assignment update time, and read-only event metadata (supporting optional `?after_seq=<N>` incremental catchup); assignment text, message bodies, and worker output are not included. The DB is opened read-only; the console does not call Relay HTTP,
  initialize teams, refresh runs, trigger notifications or wake workers.

The browser receives a short-lived HttpOnly session cookie limited to the
console API and an in-memory CSRF token; the console never imports a Relay
owner credential. Host/Origin checks and no-store/no-cross-origin responses
protect normal browser isolation. The same OS account, browser profile,
extensions and other local processes/services are trusted in this toy lab:
cookies are not isolated by port. Do not expose it through an external bind,
proxy or tunnel, or run it on a shared/untrusted workstation.

New pending jobs cannot outlive the issuing key’s original expiry.
A revoke or replacement committed before the fresh inbox authorization
blocks an already imported job. A revoke after that authorization commits
does not retract its short grant or cancel a running worker. Imported
approvals require the explicit `--inbox-port` flag in the owner CLI; the
browser never turns cached cloud authority into a local approval.
Hosted authentication, stable runner pairing/fencing, hosted revocation semantics, isolation and vendor acceptance are release decisions,
not lab claims. Client-side single-run JSON export covers only the already-loaded read-only trace metadata (excluding secrets, drafts, message bodies, and other runs); no sending, rerunning, team mutations, or provider
credit use is implemented by the console.

The authenticated summary and Team Board show IDs for unanswered questions explicitly routed to the user by a team lead. With `--show-conversation-text`, they also show up to 2,000 characters of each question. Ask the lead about a question and answer through the existing team workflow; the console does not answer or approve it.

`GET /api/console/v1/trace/{runId}` returns one run's assignment metadata and up to 200 team events in sequence order. Each event keeps `id`, `seq`, `kind`, `actor`, `recipient`, `threadId`, `assignmentId`, `createdAt` and `source: team`. Assignment text, message bodies and worker output stay out of this read. Runtime journal events (`task.*` on `/v1/events`) are a separate contract and are not projected here. Run Trace loads that read, searches tasks and events, lists Activity, and opens the selected event's timestamp, actor, source and linked IDs. Arrow keys step through events. Latest returns to the newest event. Inspecting an earlier event hides later events. Live reconnect, decision resolution and message export remain later work.

## Opt-in decision resolution

Starting the console with `--allow-team-writes` (alongside `--team-db`) enables `POST /api/console/v1/decisions/resolve`. Requests require the same loopback origin, `relay_console` session cookie, and `X-Console-CSRF` header as other console mutations. Resolving a pending `user_question` records a `user_answer` event in `teams.sqlite3` visible in Run Trace, treats an identical retry as idempotent, and rejects conflicting duplicate resolutions or closed runs with `409`.

## Opt-in message composer

With `--allow-team-writes`, Run Trace enables `POST /api/console/v1/messages` to send a message as the run's stored lead to a recorded participant, creating both the `message` event and its `deliveries` row in `teams.sqlite3`. Unsent drafts are kept in memory per run and are excluded from single-run JSON exports.

The composer shows the selected project path, individual or team destination, effective audience and whether a conversation continues a shared thread or starts fresh from already authorized summary and trace reads. Selecting a project is display context only and never forwards the message. If a saved destination, recipient, thread or project becomes unavailable, the draft stays in place, sending is disabled and the user must choose explicitly; no fallback recipient is substituted.
