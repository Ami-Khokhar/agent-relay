# Skills over MCP: local pilot

Agent Relay can serve its bundled playbook alongside its existing tools, without
installing a second copy of the skill. This pilot uses local stdio only. It does
not add a public connector, install anything in a host, launch scripts, or grant
permission to execute tools.

To try it in a supported Claude Code session, add a separate local registration
(or replace your existing local registration), pointing at a checkout you trust:

```bash
claude mcp add --scope local relay-pilot \
  -e AGENT_RELAY_MCP_SKILLS=1 -e A2A_RELAY_URL=http://127.0.0.1:43124 \
  -- python3 /absolute/path/to/agent-relay/src/mcp_server.py
```

Open an interactive terminal session in that project and check `/mcp` and
`/skills`. The entry is namespaced by the registration
(`/relay-pilot:agent-relay`); ask Claude to inspect the playbook without
dispatching any task, and follow the host's normal permission prompts.
Loading content is not permission to delegate. Hosts that do not support this
extension can keep using the existing tools and
`bash skills/agent-relay/scripts/setup.sh --install-skill` from a trusted local
checkout. Unset `AGENT_RELAY_MCP_SKILLS` or set it to `0` to turn off the pilot.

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

The opt-in stdio wrapper implements the 2026-07-28 `server/discover` path
and per-request metadata without changing legacy `initialize` or the tool
catalog. A skills-aware host discovers
[`io.modelcontextprotocol/skills`](https://skills.extensions.modelcontextprotocol.io/)
and uses [SEP-2640](https://modelcontextprotocol.io/seps/2640-skills-extension)
`skills/list` and `skills/get`. Each entry contains the skill's actual
frontmatter and an exhaustive manifest with SHA-256 digests and byte sizes.
Individual files are fetched by `resources/read`; plain resource reads are
not skill activation. The manifest exposes exactly four UTF-8 Markdown files:
the bundled `SKILL.md` and three reference files. There is no directory
browsing, resource template, archive, script, or arbitrary filesystem mapping.
The optional `resources/directory/read` feature is not advertised.

Files and digests are snapshotted together when the opt-in process starts.
List/read cache hints do not permit reuse without revalidation; the host
verifies bytes against the manifest and controls approval. Reconnect or restart
after updating the checkout to pick up new bytes and digests. Missing,
malformed, or symlinked bundled content disables skill publication in that
process; ordinary tools remain available. This pilot was verified with a real
local stdio subprocess exchanging wire messages, not with a live Claude Code
account or Team workspace.

Cancelling a modern stdio request suppresses its eventual response if it is
still in flight. Blocking Python/HTTP operations may finish under their
existing timeouts. This is not Relay task cancellation; use the existing
explicit task action for that.
