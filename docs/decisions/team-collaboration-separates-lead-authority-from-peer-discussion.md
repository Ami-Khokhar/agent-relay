# Team collaboration separates lead authority from peer discussion

- Status: accepted
- Number until January 2027: D057

The team-board specification expands task delegation into ongoing collaboration.
The user's existing harness remains the lead conversation. Workers can propose,
question, challenge, and conclude within addressed discussions, but only the lead
changes assignments and scope. Participant capabilities are bound to a stored run
and identity; a client-provided actor or role cannot grant authority, and minting
again for a participant replaces the earlier capability, so rotation revokes a
leaked token. Only the lead reopens a closed run, and reopening names the working
phase rather than restoring an implied one. The board's worker conversation panel
is read-only. A member asks its lead about the work, and can ask the owner itself what
only the owner can decide
([why](an-agent-of-the-project-passes-the-owners-words-on-with-or-without-a-lead.md)). Consequence: peer
disagreement is useful evidence rather than a second chain of command, and a
worker credential cannot use legacy owner APIs.
