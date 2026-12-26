# Artifacts

An agent publishes an HTML file and gets a stable review URL. This slice covers
publishing, versions, listing, reading, the sessions that attach agents to an
artifact, and the comments a person leaves on its elements. Delivery is pull
based: an agent claims a comment from its inbox with a lease, and a comment
addressed to an absent agent waits instead of being lost.

There is no skill file and nothing to register. An agent only needs the commands
on this page.

## Run it

```bash
python3 src/artifact_server.py            # API on 127.0.0.1:43126, HTML on the next port
python3 src/artifact_cli.py publish report.html --title "Q4 review"
```

The CLI starts the server on demand when the URL is loopback, so the `publish`
line above is usually enough. Without `AGENT_ARTIFACTS_URL` it talks to
`AGENT_ARTIFACTS_HOST`:`AGENT_ARTIFACTS_PORT` (loopback `43126` by default), so
setting only the port keeps the client and the server pointed at each other;
a URL without a port is filled in with the same default. The server prints both origins at startup:

- **API origin** — index page, JSON API, and review URLs.
- **Content origin** — artifact HTML only, on a second loopback port.

The split is deliberate: artifact HTML is untrusted and gets a different origin,
so it cannot read the index DOM or call the API. Keep the split when you change
ports.

## Publish and read

```bash
python3 src/artifact_cli.py publish report.html --title "Q4 review"
python3 src/artifact_cli.py publish report.html --slug q4-review --note "wording pass"
python3 src/artifact_cli.py list
python3 src/artifact_cli.py map
python3 src/artifact_cli.py show q4-review
```

`publish` returns the slug, version, review URL and raw URL. Publishing the same
`--slug` again becomes `v2` at the same URL; `show` lists every version with its
size and SHA-256. A new artifact whose slug collides gets a `-2`, `-3` suffix.

`list`, `map` and `show` take `--json` before or after the subcommand. `map`
includes each artifact's origin handle and review URL.

## Handles and sessions

A **handle** names an agent, like `@codex` or `@pi-deepseek`. It must start and
end with a letter or digit, so the same text is reachable as an `@mention`; a
handle ending in `.` or `-` is rejected. A **session** is one running instance of
it. Publishing attaches the publishing session to the artifact
as its origin. Other sessions can attach later, from any agent:

```bash
python3 src/artifact_cli.py attach q4-review --as @codex
python3 src/artifact_cli.py sessions q4-review      # who is attached, who is active
python3 src/artifact_cli.py detach q4-review        # this session leaves
```

`attach` takes `--session` to name a session explicitly and `--new` to ignore the
one the CLI remembers for this artifact and handle; without either it reuses that
remembered session, so repeat calls do not pile up. `attach --lease N` also marks
the session active for `N` seconds.

An artifact outlives every session attached to it. Closing a terminal, restarting
an agent, or working from a different agent later makes no difference: the
artifact and its versions stay, and a new session attaches with one command.
Detaching removes the session record and its presence; a session id already
attached under another handle is rejected.

### Presence

`heartbeat` renews a session's presence lease (30 seconds by default, `--lease`
or the `lease` field to change it, 2 to 300 seconds). A lease is what makes a
session **active** on `sessions`: the view reports `live`, `leaseUntil` and
`leaseLeft`. Activity lives in the `presence` map, keyed by handle and pointing at
one session id; when the lease passes, that session is idle again while the record
stays attached. Detaching a session clears that session's presence, not another
session of the same handle.

## Comments

A person opens the review page, clicks an element, and leaves a comment. The
comment is stored with its element anchor: a CSS `selector`, the selected text
(`quote`), and normalized `x`/`y` page coordinates.

```bash
python3 src/artifact_cli.py comments q4-review            # all comments, oldest first
python3 src/artifact_cli.py comments q4-review --open     # only unresolved
python3 src/artifact_cli.py comments q4-review --since 4  # sequence numbers above 4
python3 src/artifact_cli.py reply c1a2b3 "Fixed in v2" --as @codex
python3 src/artifact_cli.py resolve c1a2b3
python3 src/artifact_cli.py reopen c1a2b3
python3 src/artifact_cli.py open q4-review
python3 src/artifact_cli.py rm q4-review
```

Each comment has an `id`, a monotonically increasing `seq`, the artifact
`version` it was left on, an `author`, its `anchor`, a `status` (`open` or
`resolved`), and any `replies`. Bodies and replies are plain text: line breaks are
preserved, and markdown markers are shown literally rather than rendered. `reply`
appends an answer from an agent;
`resolve` closes the thread and records `resolvedBy`/`resolvedAt`; `reopen`
clears both and requeues delivery for every addressed handle.

`open` launches the review URL (`--raw` opens just the artifact), and `rm`
deletes the artifact and its comments.

### Element picking

The review view loads the artifact with `?review=1`; that response has a small
overlay script injected before `</body>`. The script is served from the content
origin at `/_artifacts/overlay.js` and is dependency-free. Click **Comment**,
hover to see the outline, and click the element to comment on.

The overlay never writes state. It posts `{type: "pick", version, anchor}` to
`window.parent` (the review page, on the API origin), which performs the comment
`POST`. Other messages are `ready`, `mode` and `open`. The content origin is
read-only: only `GET` is answered, so no script inside an artifact can write to
the store even if it knows the API shape.

Every comment carries an `anchor`:

```json
{"selector": "#headline", "quote": "Quarterly review", "x": 0.25, "y": 0.8}
```

- `selector` is the nearest unique element `id` (`#headline`), or a path of
  `tag:nth-of-type(n)` steps down from `body` when no unique id exists.
- `quote` is the selected text, or up to 200 characters of the element's own
  text, whitespace collapsed.
- `x` and `y` are the click position normalized to the element's box (`0` to
  `1`), so the marker scales with the layout.

A selector can drift after the page re-renders, so replay checks the quote still
occurs inside the element; anything else is treated as a lost anchor rather than
pinned to the wrong place. The CSP keeps `script-src 'self'` and
`connect-src 'none'`, so the artifact cannot reach the network or the API origin
at all.

### Addressing

A comment is addressed to one or more agents. The `to` field names them
explicitly; any `@handle` in the body is also added, and `@owner` is never a
target. With neither, the comment goes to the artifact's publishing agent, or to
every attached handle when the artifact has no origin.

Each comment reports `delivery`: for every addressed handle, `waiting` when that
agent is absent, `queued` when it is active, `claimed` once it takes the comment,
and `resolved` once the thread is closed. The state is derived from the handle's
presence lease, so an agent that goes away leaves its comments waiting rather
than losing them.

### Inbox and wait

Delivery is pull based: an agent claims its comments by reading its inbox, and
nothing is pushed into a terminal that is not reading.

```bash
python3 src/artifact_cli.py inbox q4-review --as @codex
python3 src/artifact_cli.py inbox q4-review --as @codex --wait 30
python3 src/artifact_cli.py wait q4-review --as @codex --timeout 900
python3 src/artifact_cli.py release c1a2b3 --as @codex
```

`inbox` claims the open comments addressed to `--as`, long-polling for `--wait`
seconds while there are none. `wait` repeats those long polls until a comment
arrives or `--timeout` passes, so it is the command an agent leaves running; a
zero timeout still performs one immediate poll. `--since <seq>` skips comments
already seen. Negative waits are clamped to zero.

A claim is an acknowledgement of delivery: the comment reports `claimed` with the
claiming session until `release` hands it back or `resolve` closes it. Claims are
leased like presence: `--lease N` sets the hold time (2 to 300 seconds), and an
expired claim is delivered again on the next read, so a crashed session cannot
swallow a comment. `release` is retry-safe (an already-expired claim is a
no-op; no handle is a `400`), and `--all` only takes other agents' *unclaimed*
comments, never one a live agent holds. Resolved threads are never delivered.

A reply is new activity on its parent thread. It keeps the parent's comment ID
and sequence number; it does not create a separate inbox item or advance the
artifact sequence. When a reply is added, claims for every handle except the
reply author are cleared, so other addressed agents can claim that same thread
again immediately. The reply author's existing claim is kept, which prevents
their own reply from being echoed to them. The next claim starts a fresh lease;
after that, more replies clear that handle's claim again. Multiple replies that
arrive before an agent reads are coalesced into one delivery of the parent
comment, with all replies present in its `replies` array. A reply is therefore
identified by both its parent `comment.id` and its own `replies[].id`; use the
parent comment ID with `reply` or `resolve`.

`--since <seq>` filters by the parent's original comment sequence. Replies do
not get their own sequence, so a client that has already advanced past that
parent's sequence must read without that `--since` cutoff to see later replies.

On the HTTP side, `GET .../inbox` only reads — a subresource GET can never claim
a comment — while `POST .../wait` is the call that claims and blocks. Both bound
`wait` to 600 seconds (`AGENT_ARTIFACTS_MAX_WAIT_SECONDS`); a waiting `GET` also
needs `x-artifacts-client: 1` so an artifact `<img>` cannot pin handler threads,
while a plain read needs none. A timed-out wait reports the presence it just
renewed. On the read route `all=1` also removes the open-only and addressing
filters; on `wait`, `all` only widens addressing because a resolved comment is
not deliverable.

## The review page

`publish` prints a review URL such as `http://127.0.0.1:43126/a/q4-review`. That
URL is on the API origin and is the page a person opens; it is a shell, not the
artifact bytes.

- The **stage** frames the artifact from the content origin at
  `/a/<slug>?review=1`, which is the only request served with the overlay.
  Version history is a picker; a newer version announces itself instead of
  reloading the frame and losing the reader's scroll. **Artifact only** hides
  the review panel; Escape brings it back.
- The **sessions** strip lists attached handles, marks the live ones, and names
  the publishing session. **Comment mode** turns element picking on.
- The **comment list** shows open threads, their anchor quote, replies, and the
  delivery state of each addressed agent. **Show resolved** includes closed
  threads; **Resolve**/**Reopen** toggles one.
- The **composer** opens when an element is picked. It accepts `@handle`
  mentions, suggests handles as you type, and can address one agent or everyone
  attached. **Add comment** posts to this origin's API. Switching versions keeps
  the draft and its recipients but drops the anchor, which belongs to the old
  page; a pick whose version does not match the selected one is ignored.

The page is dependency-free inline HTML/CSS/JS and only calls the API origin it
was served from. Its CSP is `default-src 'none'` with inline style and script
allowed, `connect-src 'self'`, and `frame-src` limited to the content origin, so
it has no external sources. The framed artifact stays sandboxed and read-only;
it cannot write state from the content origin.

## HTTP API

The CLI is a thin client; agents with no shell can use HTTP directly. State
changes need `x-artifacts-client: 1`; a cross-origin page cannot set that header
without a preflight the server never grants.

| Method and path | Purpose |
|---|---|
| `POST /v1/publish` | `{html, title?, slug?, note?, as?, session?, cwd?}` |
| `GET /v1/artifacts` | List artifact summaries |
| `GET /v1/artifacts/<slug>` | One artifact and its version history |
| `GET /v1/artifacts/<slug>/sessions` | Attached sessions, handles, origin, live state |
| `POST /v1/artifacts/<slug>/attach` | `{as?, session?, cwd?}`; idempotent per session; role is server-assigned |
| `POST /v1/artifacts/<slug>/detach` | `{session?, as?}`; removes records and presence |
| `POST /v1/artifacts/<slug>/heartbeat` | `{as?, session?, lease?}`; renews presence |
| `GET /v1/artifacts/<slug>/inbox` | `?as=&wait=&since=&all=1`; reads without claiming |
| `POST /v1/artifacts/<slug>/wait` | `{as, session?, wait?, lease?, since?, all?}`; claims with a lease |
| `GET /v1/artifacts/<slug>/comments` | `?open=1&since=<seq>`; comments with delivery |
| `POST /v1/artifacts/<slug>/comments` | `{body, author?, version?, anchor?, to?}` |
| `POST /v1/comments/<id>/reply` | `{body, author}` |
| `POST /v1/comments/<id>/status` | `{status: open\|resolved, author?}` |
| `POST /v1/comments/<id>/release` | `{author}`; drops that agent's claim, retry-safe |
| `DELETE /v1/artifacts/<slug>` | Deletes the artifact and its comments |
| `GET /a/<slug>` | Review page, served on the API origin |
| `GET /a/<slug>/raw?v=<n>` | Redirects to one version on the content origin |
| `GET /a/<slug>?review=1` | On the content origin, the page with the overlay |
| `GET /_artifacts/overlay.js` | Element-picking script, on the content origin |
| `GET /healthz` | Liveness |

The index page at `/` links every artifact. Artifact responses carry
`cache-control: no-store` and a CSP with `style-src 'self' 'unsafe-inline'` so
self-contained pages keep their own styling, while `script-src 'self'`,
`default-src` without remote schemes, `connect-src 'none'` and
`form-action 'none'` block inline/remote scripts, remote images or stylesheets,
and every network call or form post.
Only `?review=1` adds the overlay; the bare page and `/raw` are the stored
bytes. The content origin answers `GET` only and rejects writes with `405`.

## State and configuration

| Setting | Default |
|---|---|
| State directory | `~/.local/state/agent-relay/artifacts/` (`AGENT_ARTIFACTS_DIR`) |
| Server URL | `http://127.0.0.1:43126` (`AGENT_ARTIFACTS_URL` for clients) |
| Port / host | `AGENT_ARTIFACTS_PORT`, `AGENT_ARTIFACTS_HOST` |
| Artifact origin | `AGENT_ARTIFACTS_CONTENT_PORT`, default the next port up |
| Artifact size | 8 MB (`AGENT_ARTIFACTS_MAX_BYTES`) |
| Artifact count | 500 (`AGENT_ARTIFACTS_MAX_COUNT`) |
| Presence lease | 30 s (`AGENT_ARTIFACTS_LEASE_SECONDS`) |
| Claim lease | the same lease; `--lease`/`lease` overrides it |
| Long-poll bound | 600 s (`AGENT_ARTIFACTS_MAX_WAIT_SECONDS`) |

Layout: `<state>/<slug>/versions/<n>.html`, plus `artifact.json` holding the
title, origin, version history, `sessions`, `presence`, and `comments` with their
anchors, targets, claims (including the claim's `until`), and replies. The CLI
keeps the session it remembers per handle in `<state>/<slug>/cli-sessions.json`.

The service is local-only. It binds to loopback, refuses a non-loopback `Host`
header (DNS rebinding), and refuses any other bind host unless
`AGENT_ARTIFACTS_ALLOW_REMOTE=1` is set; it has no authentication, so do not
expose it through a tunnel or port forward. Publishing copies the file into the
state directory, so do not publish anything with a secret in it.
