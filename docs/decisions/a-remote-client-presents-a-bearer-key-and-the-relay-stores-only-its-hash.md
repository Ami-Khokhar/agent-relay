# A remote client presents a bearer key, and the relay stores only its hash

- Status: accepted
- Number until January 2027: D061

A cloud agent reaches the relay over Streamable HTTP at `/mcp`, and it authenticates with a
bearer key in a header. Anthropic's connector article offers OAuth with client ID metadata
documents, OAuth with dynamic registration, an API key, and no sign-in; Codex documents bearer
tokens for Streamable HTTP servers. Both vendors therefore accept one header, so v1 implements
no authorization server. The relay keeps the owner token for itself and adds a principals file
at `~/.config/agent-relay/principals.json`, mode 0600, holding a SHA-256 of each key and never
the key, following `TEAM_CREDENTIALS`. Consequence: OAuth can arrive later as another way to
create a principal rather than as a change to the request path, and a key that leaks is
bounded by its own allowlists and cannot reach the owner's token or another principal's tasks.
