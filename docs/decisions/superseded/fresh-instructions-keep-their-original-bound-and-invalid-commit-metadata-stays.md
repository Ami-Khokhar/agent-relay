# Fresh instructions keep their original bound and invalid commit metadata stays unknown

- Status: superseded
- Number until January 2027: D044

This supersedes the instruction-bound, commit-validity and sentence-count portions of "A running MCP server says when the install changed under it, and never restarts itself". Fresh initialization keeps the original 1024-character test bound; only a stale notice uses the separate 1536-character bound. A commit read from detached HEAD, a loose ref or packed refs must contain 7–40 lowercase hexadecimal characters before its first seven characters can appear in the notice; empty, short or malformed metadata reports unknown. Consequence: local metadata remains the only source, git is never executed by the MCP server, and an invalid identifier cannot masquerade as a checkout commit in a restart notice. The notice is short bounded text, not a fixed sentence count.
