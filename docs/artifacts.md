# Artifacts

An agent publishes an HTML file and gets a stable review URL. This slice covers
publishing, versions, listing and reading; comments and sessions come later.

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

## HTTP API

The CLI is a thin client; agents with no shell can use HTTP directly. State
changes need `x-artifacts-client: 1`; a cross-origin page cannot set that header
without a preflight the server never grants.

| Method and path | Purpose |
|---|---|
| `POST /v1/publish` | `{html, title?, slug?, note?, as?, session?, cwd?}` |
| `GET /v1/artifacts` | List artifact summaries |
| `GET /v1/artifacts/<slug>` | One artifact and its version history |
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

Layout: `<state>/<slug>/versions/<n>.html`, plus `artifact.json` holding the
title, origin and version history.

The service is local-only. It binds to loopback and refuses any other host unless
`AGENT_ARTIFACTS_ALLOW_REMOTE=1` is set; it has no authentication, so do not
expose it through a tunnel or port forward. Publishing copies the file into the
state directory, so do not publish anything with a secret in it.
