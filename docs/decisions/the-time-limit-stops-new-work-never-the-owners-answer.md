# The time limit stops new work, never the owner's answer

- Status: accepted
- Code: `rust/relay/src/teams/wake.rs`
- Number until January 2027: D135

**Context:** A team run has one hour by default. The owner closes everything and answers the next day (#1060). Relay refused that answer, and an answer within the hour was stored without telling anybody.

**Decision:** After the limit, only the owner's answer to an open question passes. That is an answer to a recorded user question, or a reply with the owner credential to an open request. The owner and the lead share that credential, so Relay cannot tell them apart. An answer to a user question goes in its exact words to the lead's inbox, because only the lead can ask one, and it starts nobody. A reply goes to the worker that asked. It would change nothing if it started nobody, so a reply given after the limit may start that worker when it is idle. The request ID of that start is derived from the reply, so one reply starts at most one run, also after a restart. New assignments, dispatches, questions and other messages stay refused, also when they are attached to a reply. A closed run takes the answer too (D156).

**Consequence:** A reply acknowledges the request for the participant it was addressed to, also when the lead answers in its place, and `agent-relay team ack` does so without a reply. So a handled message starts no further run. A reply given before the limit to a worker that runs past it waits in the inbox and starts nobody after the limit, so an upgrade does not start old teams again. The run that a late reply starts can read, acknowledge and return its result, but it cannot send messages after the limit. The message limit still applies to replies.
