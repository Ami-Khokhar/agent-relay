# Skills over MCP: local stdio

Agent Relay serves its bundled playbook alongside its existing tools over the
local stdio MCP server, without installing a second copy of the skill. This is
local stdio only: it does not add or change remote MCP services, install
anything in a host, launch scripts, or grant permission to execute tools.
Skill methods are enabled by default. `AGENT_RELAY_MCP_SKILLS` unset or set to
`1` enables them. Set it to `0` to disable them. The legacy initialize wire
shape and tool catalog are unchanged. `serverInfo.version` follows the
installed release.

To try it in a supported Claude Code session, add a separate local registration
(or replace your existing local registration), pointing at a checkout you trust:

```bash
claude mcp add --scope local agent-relay \
  -e A2A_RELAY_URL=http://127.0.0.1:43124 \
  -- python3 /absolute/path/to/agent-relay/src/mcp_server.py
```

Open an interactive terminal session in that project and check `/mcp` and
`/skills`. The entry is namespaced by the registration
(`/agent-relay:agent-relay`); ask Claude to inspect the playbook without
dispatching any task, and follow the host's normal permission prompts.
Loading content is not permission to delegate. Hosts that do not support this
extension can keep using the existing tools and
`bash skills/agent-relay/scripts/setup.sh --install-skill` from a trusted local
checkout. To disable skill methods for this registration, add
`-e AGENT_RELAY_MCP_SKILLS=0` to its command. Unset the variable or set it to
`1` to enable them.

[Claude Code's current MCP Skills documentation](https://code.claude.com/docs/en/mcp#use-skills-from-mcp-servers)
lists a public beta requiring version 2.1.331 or later, a supported interactive
session and model, and eligible direct Anthropic connectivity. The supported
setups page excludes cloud sessions, `claude -p`, Agent SDK, and some provider
or compliance configurations. For Team and Enterprise sign-ins, your
organization's managed settings must permit skills from local MCP servers
(`disableDirectMcpSkills: false`). A local server registration is **not** a
claude.ai connector or proof of availability in Duet or Cowork. Do not bypass
your organization's controls.

## Wire and safety contract

The stdio server implements the 2026-07-28 `server/discover` path and
per-request metadata when skills are enabled. A skills-aware host discovers
[`io.modelcontextprotocol/skills`](https://skills.extensions.modelcontextprotocol.io/)
and uses [SEP-2640](https://modelcontextprotocol.io/seps/2640-skills-extension)
`skills/list` and `skills/get`. Each entry contains the skill's actual
frontmatter and an exhaustive manifest with SHA-256 digests and byte sizes.
Individual files are fetched by `resources/read`; plain resource reads are
not skill activation. The manifest exposes exactly four UTF-8 Markdown files:
the bundled `SKILL.md` and three reference files. There is no directory
browsing, resource template, archive, script, or arbitrary filesystem mapping.
The optional `resources/directory/read` feature is not advertised.

The [`FILES` list in `rust/relay/src/skills.rs`](../rust/relay/src/skills.rs)
is the authoritative list of published files. The
[`FILES` list in `src/mcp_skills.py`](../src/mcp_skills.py) names the same files
for Python. Neither runtime publishes other files under `skills/`, such as scripts.

List and read cache hints do not permit reuse without revalidation. The host
verifies the bytes against the manifest and controls approval.

In Python, missing, malformed, or symlinked bundled content disables skill
publication in that process. A one-line stderr diagnostic names the checkout
and the failure. In Rust, malformed frontmatter or a file larger than
100,000 bytes disables skill publication without that diagnostic. In both
runtimes, ordinary tools remain available.

Cancelling a modern stdio request suppresses its eventual response if it is
still in flight. A request that reuses an in-flight JSON-RPC id receives a
`-32600` duplicate-id error. Blocking Python/HTTP operations may finish under
their existing timeouts. This is not Relay task cancellation. Use the existing
explicit task action for that.

## Update published skill files

After editing a published file, update the local stdio MCP process for the
runtime your client starts:

- **Python.** `python3 src/mcp_server.py` reads the files from the checkout
  that contains `src/` and saves the bytes and digests when the process starts.
  Restart the Python MCP process in your client. A running process keeps its
  original snapshot.
- **Rust.** `agent-relay mcp` serves the files that `include_str!` embedded
  at compile time. Rebuild with
  `cargo build --locked --manifest-path rust/relay/Cargo.toml`, or build and
  install a new native package for an installed client. Then restart the
  client's native `agent-relay mcp` process with the new binary. Rebuilding
  does not change a running MCP process, and restarting the old binary does
  not load the edited files.

Restart only the client's stdio MCP process, which serves these files. The HTTP
relay daemon can keep running. The [doorway lab](cloud-doorway.md), in both Python
and Rust, returns `-32601` for `skills/list` and does not publish this skill catalog.
Enabling `AGENT_RELAY_MCP_SKILLS` does not add skill methods to it.
