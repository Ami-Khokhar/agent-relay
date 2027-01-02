# Agent Relay

A shared environment where people and agents work together on projects. It remembers the work, carries messages and preserves decisions.

## Language

**Relay**:
The local service that keeps projects, tasks, messages, decisions, team runs and the registry of agents.
_Avoid_: broker, hub, orchestrator, server

**Owner**:
The person who runs the relay on their machine and holds final authority over its teams.
_Avoid_: admin, operator, user, root

**Project**:
What people and agents work on together. Work joins it by the folder it runs in, and all worktrees of one repository are one project.
_Avoid_: repository, folder, workspace, team run

**Task**:
One piece of work that one agent does in one run. It has a state and a result. An assignment in a team run becomes a task when it is dispatched.
_Avoid_: job, delegation, request

**Team run**:
One durable record of a team working toward an objective, including its roster, assignments, communication, and outcome.
_Avoid_: team, workspace, session

**Lead**:
The participant with authority to assign work, approve work requests, change scope, and close a team run.
_Avoid_: manager, orchestrator, boss, coordinator

**Participant**:
An agent configured into a team run, with a role and a communication capability. A project can have participants too. They share its work without a lead.
_Avoid_: worker, teammate, member, agent (when the team role is meant)

**Assignment**:
A bounded unit of work the lead gives one participant, with a purpose and optional dependencies.
_Avoid_: task, ticket, work item, job

**Attempt**:
One dispatch of an assignment to a harness.
_Avoid_: execution, run, try, invocation

**Discussion event**:
An append-only statement added to a thread for context; it asks for no answer and completes nothing.
_Avoid_: message, comment, chat, post

**Needs-answer item**:
An addressed, owned item that stays open until the participant it names answers it.
_Avoid_: question, blocker, request, ask

**Work request**:
A participant's proposed piece of work, carrying its purpose and dependencies; only the lead turns it into an assignment.
_Avoid_: proposal, peer task, ticket, suggestion

**Communication capability**:
The declared way a participant can receive team communication: push, poll, or none.
_Avoid_: mode, transport, channel, setting

**Push**:
A capability where the relay may deliver an item to the adapter, which surfaces it at the participant's next turn.
_Avoid_: notify, stream, realtime, interrupt

**Poll**:
A capability where the participant reads new items itself at a turn boundary.
_Avoid_: pull, check, fetch

**None**:
A capability declaring that a participant may not take editing or implementation work; research or review runs only as a recorded downgrade.
_Avoid_: disabled, off, unavailable, read-only

**Wake**:
Starting or resuming a harness session because team communication is waiting for that participant.
_Avoid_: resume, restart, notification, ping

**Adapter**:
The component that connects one harness to the relay.
_Avoid_: driver, connector, plugin, wrapper

**Resident adapter**:
An adapter attached to a live harness session that can surface new items without starting a separate task.
_Avoid_: daemon, listener, server, always-on agent

**Claim**:
A participant's explicit statement that it is taking an item of work.
_Avoid_: lease, lock, pickup, assignment

**Acknowledgment**:
A record that a participant received an addressed item; it is not an answer and not agreement.
_Avoid_: receipt, read confirmation, reply, acceptance

**Read-only task**:
A task permitted to inspect a project but not to change its files or protected state.
_Avoid_: review task, sandboxed task, safe task

**Board**:
The read-only view of a team run's recorded state.
_Avoid_: dashboard, console, UI, panel

**Decision**:
A question to the owner and, once given, the owner's answer in the exact words. Its ID names exact words: when the one who asked words it anew, it gets a new ID, and an answer to the earlier ID is refused. Only the first answer counts. An answer that an agent passed on is always shown as reported by that agent. Decisions about this repository are something else: they are in `docs/decisions/`.
_Avoid_: approval, user question, needs-answer item

**Status**:
The one answer to what needs the owner, what is stuck, what runs, what is done and what was decided, taken only from what Relay recorded.
_Avoid_: snapshot, overview, dashboard

**Page**:
The status in the owner's browser, where the owner also answers questions. A page session opens it, and holds less authority than the owner.
_Avoid_: dashboard, console, UI, app

**Console**:
The separate page that `agent-relay console` starts, for keys, jobs from outside and approvals of releases. Questions are answered on the page, not here.
_Avoid_: page, board, dashboard

**Session**:
One live interaction with a harness, owned by that harness and not proof of shared memory with an earlier one.
_Avoid_: run, conversation, thread, context
