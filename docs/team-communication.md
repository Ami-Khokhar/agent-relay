# Team communication

This document describes the intended product and the rules it must keep. It is design intent, not an implementation claim: features described here may not exist on `main`, and behavior that does exist is described in [team-board.md](team-board.md) and [artifacts.md](artifacts.md). Where the two differ, this document states where the product is going; the implementation docs state what runs today.

The decision itself is recorded in [ADR 0001](adr/0001-communication-product.md). Vocabulary is defined in [GLOSSARY.md](../GLOSSARY.md).

## What this is

agent-relay is a cross-harness team runtime for one owner on one machine. A lead in the owner's existing harness configures agents from different harnesses into a team, assigns them bounded work, and keeps the conversation between them without the owner copying text from one tool to another.

Dispatch is a feature. The product is the follow-up context that dispatch alone does not carry: a missing fact, a question, an answer, and an unblock. A team that can start five agents but cannot move one answer between them has not solved the owner's problem.

The design intent is durable, addressed communication with clear ownership. It is not a chat room, not a resident swarm, and not a replacement for the harness the owner already uses.

## Who it is for

One owner running more than one coding agent on one machine, usually across different harnesses: a builder in one CLI, a reviewer in another, research in a third. The owner wants to state an objective once, let the agents ask each other what they need, and keep final authority over scope and permissions.

It is not for multi-tenant hosting, for organizations sharing a relay, or for agents that must run continuously without a person. The relay is local, single-owner, and deliberately small.

## The loop

1. The lead creates a team run and configures its participants. Each participant has a registry-backed role and a declared communication capability.
2. The lead assigns work. An assignment names a purpose and optional dependencies. Dispatching it creates one attempt.
3. Participants do the work in their own harnesses and report results through attempts.
4. A participant that needs to share context posts a discussion event. A participant that needs an answer from one specific peer creates a needs-answer item. A participant that believes more work is needed sends a work request.
5. The addressed participant reads the item, answers a needs-answer item, and acknowledges what it has received. An answer closes the item; the asker may reopen it.
6. The lead decides every work request: approve it as an assignment, deny it, or revise its scope and dependencies first.
7. The relay watches for items addressed to a participant. It emits an MCP notification, and the adapter surfaces it at the participant's next turn. If the participant is idle, the relay wakes it when the harness supports resumption; otherwise it starts a replacement run with clipped task history and every unread item.
8. The lead closes the run with results, evidence, and limitations. A blocked handoff stays visible on the board with the participant who must act.

A concrete case: a builder in Pi implements a change and dispatches review to a reviewer in Codex. The reviewer cannot tell whether a retry is idempotent because the builder never stated the contract. The reviewer posts a needs-answer item addressed to the builder. The builder answers on the same assignment; the item closes; the reviewer finishes the review. The owner never copies the question or the answer between the two harnesses. If the builder has gone unreachable instead, the item stays open and the board shows that the review is blocked on the builder, not on the reviewer.

## Vocabulary

Use [GLOSSARY.md](../GLOSSARY.md). The load-bearing distinctions are:

- An **assignment** is work the lead authorized; a **work request** is a peer's proposal that is not work yet.
- A **discussion event** carries context; a **needs-answer item** carries an obligation to one named participant.
- An **attempt** is one dispatch; a **session** is one live harness interaction and never proves shared memory.
- **None** is a declaration, not a failure to configure push.

## Message model

Three forms, each with different obligations.

| Form | Addressed to | Owner | Stays open until | Can start or change work? | Visible on board |
|---|---|---|---|---|---|
| Discussion event | A thread; optionally one participant is named for attention | The author | It is never "closed"; readers catch up to the thread watermark | No | Yes, as recorded context |
| Needs-answer item | Exactly one participant | The asker | The addressed participant answers; the asker may reopen after that | No; it asks for a fact or decision, not an edit | Yes, as an open item with who must answer |
| Work request | The lead | The requester | The lead approves, denies, or revises it into an assignment | No by itself; only the lead's decision creates an assignment | Yes, as pending work |

A discussion event is append-only. It has no claim and no completion, and posting one is not evidence that anyone read it. Readers catch up from their last-read position; an acknowledgment records delivery, not agreement or a reply.

A needs-answer item is durable and owned. It names one participant, so there is no ambiguity about who owes the answer. It remains visible after an answer closes it, so the context is not lost. Reopening is the asker's act and does not create a new item.

A work request carries its purpose and dependencies, so the lead can judge it without a second conversation. Its state is proposed, then approved, denied, or revised. Approval produces a normal assignment with the lead's authority behind it. Denial and revision are recorded. A peer message never assigns work, never widens permissions, and never starts writable work.

Nothing in this model requires the owner to relay text. The owner may still intervene as final authority, but the normal loop runs between participants.

## Authority and permission model

Only the lead assigns work and changes scope. A participant may ask, propose, challenge, conclude, and report; it may not promote its own proposal to an assignment, change another assignment, or grant itself a permission.

| Action | Owner | Lead | Participant |
|---|---|---|---|
| Create or close a team run | Yes | Yes, as the lead | No |
| Change phase or approve a specification | Yes | Yes | No |
| Create or revise an assignment | Yes | Yes | No |
| Approve, deny, or revise a work request | Yes | Yes | No |
| Dispatch an assignment | Yes | Yes | No |
| Post a discussion event | Yes | Yes | Yes, within its run |
| Create a needs-answer item | Yes | Yes | Yes, addressed to one peer |
| Answer a needs-answer item | Yes | Yes | Yes, when addressed to it |
| Reopen a needs-answer item | Yes | Yes | Yes, if it asked |
| Acknowledge an item | Yes | Yes | Yes |
| Ask the owner for a decision | Yes | Yes | Yes, and the lead gets a copy of the answer |
| Record what the owner answered in a chat | Yes | Yes, as reported | No |
| Read the board | Yes | Yes | Read-only view of its run |

A participant credential is scoped to one run and one participant. It cannot list runs or perform lead operations. The human owner remains final authority and can stop, close, or overrule any run. No message, approval, or acknowledgment transfers authority; only the owner's explicit act does.

## Shared owner requests

The owner may explicitly share selected original request text with a run. `POST /v1/teams/{runId}/shared-requests` with `{"text": "..."}` records that exact text, byte-for-byte, and returns a compact reference (`relay://teams/{runId}/shared-requests/{id}`) backed by an `owner_request` artifact and event that carry no text. `POST .../shared-requests/{id}/revisions` adds a linked revision without changing the original. Only the owner credential may write. The owner and authenticated participants of the same run may read (`GET .../shared-requests/{id}`). Nothing publishes a conversation automatically, and an agent quoting the text in a team message stays attributed to that agent.

## Communication capability and delivery

Each agent declares `communication` in the registry: `push`, `poll`, or `none`. The default is `poll` for spawned `command` and `stdio` adapters. HTTP adapters only accept `none`; their task transport does not distribute participant credentials.

| Capability | What it means | What the relay may do | What it must not do |
|---|---|---|---|
| `push` | The adapter declares that it can surface an item at a turn boundary | Current Relay uses the durable inbox and bounded process wake, as with `poll` | Push a live notification, resume a native session, or interrupt a model mid-turn |
| `poll` | The participant reads new items itself at a turn boundary | Leave items in the inbox and expose a non-blocking read; start a replacement run with unread items when the participant is idle and the harness supports it | Pretend the item was delivered or read |
| `none` | The participant may not take editing or implementation work | Use it for research or review only as a recorded downgrade | Silently assign it implementation work |

Capability is declared per agent, not inferred from whether a notification happened to arrive. The effective capability is recorded on the attempt and shown on the board. A downgrade is explicit: if a `none` participant is used for research or review, the attempt says so and the board says so. No agent silently becomes less capable than its assignment assumed.

Delivery works in one direction: relay to participant. A relay-side watcher runs per assignment rather than parking an agent in a wait call.

1. A message arrives for a participant.
2. The watcher emits an MCP notification. The adapter decides how to surface it at the participant's next turn.
3. If the participant is idle and its registry supports resuming a harness session, the relay resumes that session with the unread items and clipped task history.
4. If resumption is not supported, the relay starts a run with clipped task history plus every unread item. That run is a replacement, not evidence of native memory.
5. A non-blocking read remains available for `poll` agents and as a fallback. It returns immediately and never waits for new work.

The blocking `wait_team_messages` tool is removed. No agent should block in a wait tool: a parked call consumes a turn, reports liveness the system does not have, and makes multiple assignments serialize behind one agent. The watcher does not interrupt a model mid-turn; delivery happens at a turn boundary the adapter controls.

## Sandbox boundary

A read-only team task may reach only the relay's team-message surface: its own filtered team view, team messages, its inbox, acknowledgment, and the questions to the owner. It may not reach the task API, workflows, the board, artifacts, other participants' records, or any write route. Every existing write denial stays.

This is a narrowing of the relay surface, not a new general sandbox. The file and git protections for read-only tasks remain as described in [README.md](../README.md#read-only-tasks). The team-message rule exists so a review can read what it was asked and answer it without gaining the ability to assign, dispatch, publish, or mutate run state.

The boundary is enforced by the relay, not by asking the agent to behave. A message is not a permission; an acknowledgment is not an approval.

## Roles

Roles live in the registry `roles` map. An agent lists the roles it can play, and a participant's role comes from that map. The role carries its description and instructions; the harness and its arguments decide model and effort.

The hardcoded worker/reviewer/evaluator instruction dictionary is deleted. Role text has one source, the registry, so the same harness can be registered as a reviewer and as an implementer without the relay carrying a second, invisible set of instructions. A team participant's role is resolved when the run is configured, not invented by a peer message.

## Board and visibility

The board is read-only. It shows recorded state: the objective and phase, the roster and each participant's capability, assignments and attempts, discussion events, open needs-answer items, pending work requests, and closure evidence.

The board shows pending work requests and open needs-answer items so the owner can see what is waiting and who must act. It shows each agent's `push`/`poll`/`none` state so a silent participant is visibly declared, not discovered later. It does not gain worker reply controls: a peer cannot answer, approve, or assign from the board, and the board never becomes a second authority surface.

A board view is not a live transcript and not proof of delivery. It reports what the relay recorded.

## Failure modes

| Failure | What happens | What the record must show |
|---|---|---|
| Deaf (`none`) | The participant may not take editing or implementation work. Research or review may run only as a recorded downgrade. | The attempt and board show `none` and the recorded downgrade. The lead must not assign implementation work. |
| Poll-only | Items wait until the participant's next turn. If it is never invoked, the item may wait indefinitely. | Open items and the participant's `poll` state are visible. A non-blocking read is available. |
| Unreachable | The harness cannot be started, or its session cannot be resumed. The handoff does not complete. | The blocked handoff names the participant who must act and what it owes. The run does not claim the review finished. |
| Idle | No live session exists. The relay wakes the harness when the registry supports it; otherwise it starts a replacement with clipped history and unread items. | The attempt says whether resumption happened or a replacement ran, and never claims native memory. |

In every case the failure is recorded rather than smoothed over. A missing answer is not converted into an approval, and an unreachable participant is not treated as absent consent.

## Non-goals

- Resident always-on agent processes.
- Interrupting a model mid-turn.
- Shared model memory between harnesses.
- Multi-tenant hosting.
- A2A protocol support.
- Messaging into vendor agents that expose no inbox.
- Auto-approval of peer work requests.

These are not deferred features with hidden hooks. The design should stay simple enough that adding one later is a visible decision, not an accident of a message format.

## Checkpoint and resume

A stop does not erase accepted work. The relay branch tip is the checkpoint. An owner resumes an interrupted edit with `POST /v1/teams/<teamId>/resume` and an `assignmentId`.

- The resume bumps the assignment revision. It gets a new branch and worktree, starting at the old tip. The stopped worker keeps its own tree, so two workers never write the same files.
- The relay reads the branch tip, requires it to descend from the recorded base, and refuses a tip equal to the base (`checkpoint_missing`).
- A commit that changes `.env`, `.env.local`, `secrets/`, `.claude/settings.json`, `.codex/config.toml`, or a key file is refused (`checkpoint_unsafe`).
- The new prompt names the checkpoint, the prior branch, and `STATE.md`. It says the note is untrusted, to run the tests, to commit at code boundaries, and not to push the relay branch or commit secrets.
- `git worktree prune` runs only when the owned worktree is missing, so a deleted state folder does not block recreation and a healthy checkout does not deregister an unrelated worktree.

The loss window is the work after the last commit. A resume never claims a native session. Set `auto_resume` in the run limits to let the relay resume one interrupted editing attempt automatically. A blocked auto-resume records one `resume_blocked` event with its code, so the board shows why. The relay holds `executions.lock` in the state folder, and a second relay on the same folder refuses to start. Sibling sandbox isolation and source-repository pushes are follow-ups.

## What changes in the project

This section describes intended changes. It is not a statement that they are present on `main`.

**Registry and config.** Agents gain `communication: "push" | "poll" | "none"`, defaulting to `poll` for `command` and `stdio` and limited to `none` for HTTP. The `roles` map becomes the only source of role instructions; the hardcoded worker/reviewer/evaluator dictionary is deleted. Validation rejects an unknown capability and an unknown role rather than guessing.

**Dispatch.** A relay-side watcher runs per assignment. Dispatch records the effective capability on the attempt. An idle participant is resumed when the registry supports it, otherwise replaced with clipped history plus unread items. No dispatch path waits for a message.

**Prompts and tools.** A participant receives only its registry role instructions and the team context it needs. The blocking `wait_team_messages` tool is removed; a non-blocking read remains for `poll` agents and as fallback. A read-only team task sees its own filtered team view, team messages, inbox, and acknowledgment.

**Sandbox.** The team-message surface is allowlisted for read-only team tasks, and the task API, workflows, board, artifacts, and every write route stay denied. Existing file and git write denials are unchanged.

**Board.** The read-only board adds pending work requests, open needs-answer items, and each participant's capability state. It gains no reply, approve, or assign controls.

**Docs.** [GLOSSARY.md](../GLOSSARY.md) is the vocabulary source, [ADR 0001](adr/0001-communication-product.md) records the product decision, and this document records the design intent. Implementation docs describe only what runs.

## How we will know it works

Proof is a real scenario, not a unit test alone:

1. Register a builder harness and a reviewer harness from different CLIs.
2. Give the builder an implementation assignment and the reviewer a dependent review assignment.
3. Leave one fact out of the builder's report on purpose, so the review cannot finish correctly.
4. The reviewer asks the builder with a needs-answer item.
5. The builder answers on the same assignment. The item closes.
6. The review completes without the owner copying the question or the answer between tools.
7. Make the builder unreachable and trigger a second handoff. The blocked state is recorded with who must act, and the run does not claim the work finished.

Supporting evidence: messages and work requests survive a relay restart; the board shows the open item and the capability state; no peer message starts writable work; a `none` participant is never silently given implementation work; a `poll` participant's unread item is visible and readable without a blocking wait.

Unit tests can prove the state transitions, authority checks, and surface restrictions. They cannot prove the product. The cross-harness scenario is the acceptance test.

## Decided vs open

**Decided.**

- The product carries follow-up context between harnesses; dispatch is a feature.
- Communication has three forms: discussion event, needs-answer item, work request.
- Only the lead assigns work; a peer message never widens permissions or scope.
- Capability is declared as `push`, `poll`, or `none`, defaults to `poll` for spawned adapters and `none` for HTTP, and is recorded rather than silently degraded.
- Delivery is watcher-driven and never blocks an agent in a wait tool; the blocking wait tool is removed and a non-blocking read remains.
- A read-only team task reaches only its own filtered team view, team messages, inbox, and acknowledgment.
- Roles come from the registry map; the hardcoded instruction dictionary is deleted.
- The board is read-only and shows pending work, open needs-answer items, and capability state.
- The proof is a real builder and reviewer in different harnesses completing a review across a missing fact, plus a visible blocked handoff.

**Open.**

- The exact MCP notification method and the adapter contract for each harness.
- The retention period for messages and proposed tasks.
- Whether needs-answer items ever expire.
- The final approval UI details.
- How a `poll`-only agent is prompted to read at the right turn boundary.

These open questions are deliberately unresolved here. A future run should treat the decided list as constraints, the non-goals as forbidden, and the open list as work that needs a recorded decision before implementation.
