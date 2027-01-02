# Skills over MCP starts as an opt-in local stdio pilot

- Status: accepted
- Number until January 2027: D067

#483 serves the existing bundled Relay playbook rather than keeping another
skill copy. The opt-in stdio process snapshots an explicit Markdown allowlist
and emits the manifest and bytes from the same snapshot. No installer,
executables, arbitrary file mapping, or extra tool authority are published.
Legacy MCP clients still get the existing tools and can use
`--install-skill`; compatible modern clients can discover the extension and
apply their own approvals. Hosted transport remains out of scope: exposing a
local workflow to vendor clients does not establish an authorized public
boundary or prove that their workspaces can activate the skill.
