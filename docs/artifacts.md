# Artifacts

An agent publishes an HTML file and gets a stable review URL. This slice covers
publishing, versions, listing, reading, and the sessions that attach agents to an
artifact; comments come later.

There is no skill file and nothing to register. An agent only needs the commands
on this page.

## Run it

```bash
python3 src/artifact_server.py            # API on 127.0.0.1:43126, HTML on the next port
python3 src/artifact_cli.py publish report.html --title "Q4 review"
```

The CLI starts the server on demand when the URL is loopback, so the `publish`
line above is usually enough. The server prints both origins at startup:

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

A **handle** names an agent, like `@codex` or `@pi-deepseek`. A **session** is one
running instance of it. Publishing attaches the publishing session to the artifact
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
stays attached. Detaching clears the handle's presence.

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
| `POST /v1/artifacts/<slug>/attach` | `{as?, session?, cwd?, role?}`; idempotent per session |
| `POST /v1/artifacts/<slug>/detach` | `{session?, as?}`; removes records and presence |
| `POST /v1/artifacts/<slug>/heartbeat` | `{as?, session?, lease?}`; renews presence |
| `GET /a/<slug>` | Review URL; redirects to the content origin |
| `GET /a/<slug>/raw?v=<n>` | One version of the artifact, on the content origin |
| `GET /healthz` | Liveness |

The index page at `/` links every artifact. Artifact responses carry
`cache-control: no-store` and a CSP with `style-src 'self' 'unsafe-inline'` so
self-contained pages keep their own styling, while `script-src 'self'` and
`connect-src 'none'` still block inline and remote scripts.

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

Layout: `<state>/<slug>/versions/<n>.html`, plus `artifact.json` holding the
title, origin, version history, `sessions` and `presence`. The CLI keeps the
session it remembers per handle in `<state>/<slug>/cli-sessions.json`.

The service is local-only. It binds to loopback and refuses any other host unless
`AGENT_ARTIFACTS_ALLOW_REMOTE=1` is set; it has no authentication, so do not
expose it through a tunnel or port forward. Publishing copies the file into the
state directory, so do not publish anything with a secret in it.
