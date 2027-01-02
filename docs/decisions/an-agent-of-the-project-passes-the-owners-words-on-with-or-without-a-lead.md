# An agent of the project passes the owner's words on, with or without a lead

- Status: accepted
- Code: `rust/relay/src/decisions/mod.rs`

**Context:** #1004, #1008 and #1011 say that an agent can ask the owner without a lead, and that any authorized agent of a project can record what the owner answered. The first version in Rust (#1093) was stricter than that. Only the owner's credential recorded an answer, and in a team only the lead asked. The reason was a test in which a worker in Codex answered a question in the owner's name.

**Decision:** Who may do what follows from the credential, never from a place in a team:

| Who | Asks | Records an answer |
|---|---|---|
| The owner, and an agent with the owner's credential | everywhere | every question |
| An agent that the owner added to a project | in its project | the questions of its project, also those of a team or a worker |
| A member of a team | for its team, without the lead | no |
| A worker that Relay started for one task | in the project of its task | no |

An agent of a project has the credential from `POST /v1/projects/{id}/participants`, in `AGENT_RELAY_PROJECT_TOKEN`. Relay takes its name from the credential and refuses a name in the request, so its record always reads as reported by it. Such a record approves nothing protected (D116). When the owner removes the agent, also a read that already waits for an answer ends without it. An answer to a member of a team goes to its inbox and to the lead's inbox, so the lead knows what was decided. `client::role` is the one place that reads from the environment who the caller is, and `client::owner_only` guards the commands of the owner. The credential of a project next to one of a team or a task is refused. Relay removes it from the environment of each agent that it starts.

**Consequence:** An agent that Relay started never records an answer, also when the owner added an agent with the same name to the project. It seldom talks to the owner, so what it would record is mostly its own view. An agent of a project can still write words that the owner never said. They are shown under its name, and a new question corrects them. The name in a record is only as good as the credential behind it: a client with the owner's credential names itself, and it can choose the name of an agent of the project.

These points of #1004 and #1008 are not built, and the issues stay open for them: references to the context of a question, a revision, a reference to the place where the owner said the words, the agent's reading of an answer apart from the exact words, and the request ID in the tools.
