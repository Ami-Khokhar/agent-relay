# A page session reads the status and the teams, answers questions, and does nothing else

- Status: accepted
- Code: `rust/relay/src/page.rs`
- Number until January 2027: D160

**Context:** A person who works alone with agents saw nothing in a browser. The team board asked for the owner token, which then lived in the browser, and an answer needed a copied ID in a terminal (#1086).

**Decision:** The running Relay serves one page at `/`, and the team board opens from it. `agent-relay open` asks for a code with the owner token and opens the page with the code after the `#`, which a browser sends to no server. The code works once, for one minute. The page removes it from the address and trades it for a session that lives in the memory of Relay and in the storage of that tab, for twelve hours or until Relay restarts. Relay treats the session as the owner on the routes that `session_may` in `page.rs` lists, and answers `403` on every other one. The session travels as a bearer token, so there is no cookie and another site has nothing to send along. A request may name Relay's own address as its origin, because only these built-in pages run there. Every other origin still needs `AGENT_RELAY_ALLOWED_ORIGINS`. The page shows what `GET /v1/status` says and computes nothing of its own.

**Consequence:** A new view for the page means one more entry in that list. No entry may start work, change agents, approve an update or make keys. While the browser starts, the code is in the arguments of that program, so another program on the computer could read it and be first. Then the page says that the code was used.
