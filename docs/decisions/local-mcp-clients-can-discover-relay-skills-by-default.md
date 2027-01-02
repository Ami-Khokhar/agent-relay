# Local MCP clients can discover Relay skills by default

- Status: accepted
- Number until January 2027: D077

**Context:** The opt-in pilot established a safe local stdio implementation,
but left compatible clients unable to discover the bundled playbook unless
each registration explicitly enabled it. The default local MCP feature is
changing without changing the legacy initialize wire shape or tool catalog.

**Decision:** Enable the bundled skill methods by default on the local stdio
server. An unset `AGENT_RELAY_MCP_SKILLS` or value `1` enables them, and value
`0` disables them. Preserve the existing bounded Markdown allowlist and
startup snapshot. `serverInfo.version` follows the installed release. Do not
change remote services or transports.

**Consequence:** Compatible local clients can discover and approve the skill
without additional configuration. Older clients retain the established MCP
tools, and users can continue using `--install-skill`.
