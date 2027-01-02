# The ID of a question names its exact words

- Status: accepted
- Code: `rust/relay/src/decisions/mod.rs`

**Context:** #1004 and #1008 ask for a revision of a question, so that an answer never counts for other words than the owner saw. #1037 had a revision number that the answer had to name. Then the command, the page, the chat and the agent between them all have to pass the number on.

**Decision:** New words, choices or references get a new ID. `revises` puts them in the place of an open question, and only the one who asked can do that. An answer to an earlier ID is refused, records nothing and shows the changed question. The same holds for the one who asked, because an agent must not take a yes to the changed question for its earlier one: reading or waiting with an earlier ID is refused in the same way, a wait ends at once, and an agent that asks the earlier words again asks a new question, or hears with the same `requestId` which question took their place. The refusal comes from Relay and not from each client, so a command of an earlier version cannot get it wrong either. A question stays one row in `user_questions`, whose `earlier` holds each earlier wording with its ID, choices and references. So every reader, also an earlier version of Relay, finds one open question with the newest words. It keeps the time of the first words, so it does not lose its place under Needs you.

What belongs to a question or an answer and is not its exact words has its own field:

- `references` show the background of a question.
- `source` says where the owner gave the answer, and `interpretation` what the agent takes it to mean. Both belong to the agent that reports the answer, so an answer that is marked as the owner's own takes neither.

Relay keeps these texts as they are and does not look whether a link works. The page makes a link only of an `http` or `https` address and always shows the whole address. Each of these fields is in a reply only when it has a value, because agents pay for what they read. For the same reason `request_decision` leaves the earlier wordings out (#1011).

**Consequence:** An agent must give all words, choices and references again when it revises. New references alone also make a new ID. An agent that asked with the tool is recorded by another name than in a shell, so it changes the question in the way in which it asked. Two agents with the owner's credential and the same name in the same project count as the same asker, as for a repeated question. An earlier version of Relay shows neither the new fields nor that the words changed, and its view of a team also lists the earlier words.
