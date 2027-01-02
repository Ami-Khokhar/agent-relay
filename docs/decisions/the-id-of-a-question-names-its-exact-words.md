# The ID of a question names its exact words

- Status: accepted
- Code: `rust/relay/src/decisions/mod.rs`

**Context:** #1004 and #1008 ask for a revision of a question, so that an answer never counts for other words than the owner saw. #1037 had a revision number that the answer had to name. Then the command, the page, the chat and the agent between them all have to pass the number on.

**Decision:** New words, choices or references get a new ID. `revises` puts them in the place of an open question, and only the one who asked can do that. An answer to an earlier ID is refused, records nothing and shows the changed question. The same holds for the one who asked: only the exact words are a repeat, so an agent that asks the earlier words again asks a new question. Reading and waiting follow an earlier ID, and the reply carries the changed question with its ID. `agent-relay ask --wait` prints nothing but the answer, so it ends with an error instead. A question stays one row in `user_questions`, whose `earlier` holds each earlier wording with its ID, choices and references. So every reader, also an earlier version of Relay, finds one open question with the newest words. It keeps the time of the first words, so it does not lose its place under Needs you.

What belongs to a question or an answer and is not its exact words has its own field:

- `references` show the background of a question.
- `source` says where the owner gave the answer, and `interpretation` what the agent takes it to mean. Both belong to the agent that reports the answer, so an answer that is marked as the owner's own takes neither.

Relay keeps these texts as they are and does not look whether a link works. The page makes a link only of an `http` or `https` address and always shows the whole address. Each of these fields is in a reply only when it has a value, because agents pay for what they read. For the same reason the earlier wordings are only in the HTTP read of one question and not in a tool (#1011).

**Consequence:** An agent must give all words, choices and references again when it revises. New references alone also make a new ID. An agent that asked with the tool is recorded by another name than in a shell, so it changes the question in the way in which it asked. Two agents with the owner's credential and the same name in the same project count as the same asker, as for a repeated question. An earlier version of Relay shows neither the new fields nor that the words changed, and its view of a team also lists the earlier words.
