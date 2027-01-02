# One list holds every question to the owner, and the first answer counts

- Status: accepted
- Code: `rust/relay/src/decisions/mod.rs`
- Number until January 2027: D156

**Context:** Only the lead of a team could ask the owner. A worker without a team had nobody to ask, an answer could not be found later, and the owner needed an agent to give it (#1071).

**Decision:** `user_questions` and its events in `teams.sqlite3` stay the one store, also for a question without a team, whose event has an empty run ID. `rust/relay/src/decisions/mod.rs` is its only writer, and the status, the console and the list read through it. The added columns can be empty, so an older Relay keeps working on the same file and its questions are in the list again after an update. A worker asks and reads only in the project of its task, and has at most five open questions. Who else asks, and who records an answer, is in [an agent of the project passes the owner's words on, with or without a lead](an-agent-of-the-project-passes-the-owners-words-on-with-or-without-a-lead.md). An answer is stored in its exact words, which need not be one of the choices. The first answer counts, and a second one is refused and shows the first. The same words from the same recorder are a repeat. Two questions with different request IDs stay two questions, also with the same words. The command marks an answer as the owner's own only when it runs in a terminal, and the page always does (D160). Over MCP, `request_decision` asks and reads one question, and `settle_decision` records what the owner said in a chat. A worker has only the first. It needs it because the sandbox of some harnesses keeps a shell from reaching Relay. Relay believes the `by` of a caller with the owner's credential, so both tools send the name of the MCP client, never `owner`, and take no argument for it. Every answer that is not marked as the owner's is shown as reported, and none approves something protected (D116). Relay starts nobody because of an answer (D001).

What happens around an open question:

- Closing a team keeps it open, and the answer still goes to the inbox of the one who asked and of the lead.
- The end or the cancellation of a task keeps it open in the project of the task.
- Moving a folder keeps it in the project in which it was asked, like other work (D150).
- A restart keeps it, and a wait of the owner goes on, while the credential of a worker ends with its task.

**Consequence:** Agents run as the owner's user, so one that reads the owner's token or opens a terminal of its own can still pass for the owner. So does a worker in Codex without the `env_vars` line of the printed registration, because Codex then hides from Relay that it is one. An update does not add that line to `~/.codex/config.toml`. A wrong answer is corrected with a new question. The same words from the same task are a repeat, also after the answer, so a worker that was cut off gets the answer and the owner is asked once. From anybody else, and from a later task, they are a new question, because an old answer never counts for a new question.
