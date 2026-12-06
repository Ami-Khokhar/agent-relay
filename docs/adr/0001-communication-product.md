# Team communication, not task dispatch, is the product

**Status**: accepted
**Date**: 2026-12-05

## Context and decision

agent-relay grew as a way to send one task to another agent. That solved starting work but not the failure that costs the owner most: a builder and a reviewer in different harnesses disagree about one missing fact, and the owner copies the question and the answer between two tools to get the review finished. The product is therefore a cross-harness team runtime for one owner on one machine. Dispatch remains a feature; carrying follow-up context between agents is the reason the product exists.

Communication uses three forms rather than one message stream. A discussion event adds thread context and expects nothing back. A needs-answer item is addressed to one participant, stays open until that participant answers, and can be reopened by the asker. A work request is a participant's proposed task that only the lead can approve, deny, or revise into an assignment. Only the lead assigns work; a peer message may ask, but never widens scope or permissions. Each agent declares a communication capability of `push`, `poll`, or `none` in the registry, and the effective capability is recorded on the attempt and shown on the board. Delivery never blocks an agent in a wait tool: a relay-side watcher emits an MCP notification, each adapter surfaces it at the participant's next turn, and an idle participant is woken with clipped history plus unread items when its harness supports resumption.

The hybrid message model was chosen because a single form either loses ownership or interrupts work. A group-chat stream cannot say who owes an answer, and a task-shaped message makes every remark a request for work. Separating context, obligations, and proposed work keeps each one honest. Lead-only assignment was chosen because peers exchanging messages must not become a second chain of command. Push, poll, and none were chosen so a harness that cannot receive a notification is declared rather than silently degraded. Blocking waits were rejected because a parked call consumes a turn and reports liveness the system does not have; a watcher plus a non-blocking read keeps the agent in control of its own turn boundary.

## Consequences

Team runs, messages, and proposed tasks must be durable and survive a restart; an in-memory-only conversation cannot carry a blocked handoff. The blocking `wait_team_messages` tool is removed and a non-blocking read remains for `poll` agents and as fallback. A read-only team task may reach only its own filtered team view, team messages, its inbox, and acknowledgment on the relay; the task API, workflows, board, artifacts, other participants' records, and every write route stay out of reach, and all existing write denials remain. Roles move fully into the registry `roles` map, and the hardcoded worker/reviewer/evaluator instruction dictionary is deleted. The board gains pending work requests, open needs-answer items, and each participant's capability state, but no worker reply controls. The product is proven only by a real builder and reviewer in different harnesses completing a review across a missing fact without the owner copying, and by a blocked handoff that names who must act when one side becomes unreachable.

## Considered options

**Dispatcher-first.** Keep the task API as the headline and treat messages as metadata on a task. Rejected because the owner's actual failure is moving context between tools, not starting another job; a task record does not give a question an owner or a deadline.

**Real-time group chat.** Give every participant one shared stream that everyone reads as it arrives. Rejected because it provides no addressee, no obligation, and no catch-up point, and it encourages interrupting a model mid-turn.

**Governance-first.** Build approvals, policy, and audit before the missing-fact loop works. Rejected because the loop is the product; governance without a working handoff documents a conversation that never happened.
