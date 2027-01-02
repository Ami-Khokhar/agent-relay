# The standard for Agent Relay

This file says what the owner wants from Agent Relay. Read it before you work. Use it to
decide, and check your work against it before you say done. [AGENTS.md](AGENTS.md) says how
to work in the repo. [GLOSSARY.md](GLOSSARY.md) defines the terms.

## What it is for

Relay is a shared environment where people and agents work together on projects. It remembers the
work, carries messages and preserves decisions. Agents think, their tools execute, and people
stay in control.

Nobody should have to carry messages, babysit agents or learn workarounds. Close everything, come
back tomorrow, and see what's done, what's stuck and what needs you.

It is a local service. Claude, Codex, pi, OpenCode and others use it from their own tools.

It serves its owner's daily use first. Other solo developers can install it too. When the two
conflict, the owner's daily use wins.

## What matters most

**Agents work together.** When two goals conflict, choose the one that helps agents from
different tools work together. Never trade away the owner's authority or privacy for it.

- **A lead is optional.** The owner can appoint a lead for a big job. Then the lead assigns the
  work. Without a lead, agents share a project as equals and split the work themselves.
- **Agents act freely inside a project.** They talk, split work, review and retry without
  asking.
- **Some choices belong to the owner.** Agents ask before they change the scope, add cost,
  merge, delete or make anything public. Relay enforces this. It does not rely on an agent
  following instructions.
- **Relay enforces what was decided, and tells the rest.** It applies limits, permissions and a
  cancel by itself. For anything else it tells the one in charge what it knows, and they decide.
- **Human attention and agent context are scarce.** Show only what is relevant, make further
  detail discoverable, and avoid unnecessary interruptions.
- **The right path is the easy path.** The normal command is the safe one, and nobody needs to
  know a trick. Make a mistake impossible. If you cannot, make the safe way the default, or stop
  at once and name the next step. A rule in a guide is the last resort.
- **The experience of agents comes right after the experience of the owner.** One bad habit in this
  repository is copied by ten agents. So when the owner or an agent makes a mistake here, the
  structure changes. If that is not possible, a check catches it. A written rule comes last.
- **Work outlives the chat.** The owner can close every chat and come back the next day. Relay
  shows what finished, what is blocked and what needs a decision.
- **Goal, not built yet:** a cloud client, such as ChatGPT, can work with Relay without opening
  the owner's access to the internet (#544).

## Good work

- Agents from two different tools finish a shared job, and the owner passes no messages
  between them.
- A question reaches the right agent or the owner once. The answer arrives even if the agent
  that asked was offline.
- A failure says what failed, what was kept and what to do next.
- An agent or a person new to Relay can tell what to do next without reading the source.
- A change is small, finishes something already started, and can merge by itself.

## Bad work

These are bad even when the code is correct.

- **Unfinished pile-up.** New features start while older pull requests wait. Finish, fix or
  close the open work first.
- **Hidden failures.** A task stalls, an update fails or a message is lost, and nobody is told.
  Work is called finished when it was only reported finished.
- **Too hard to use.** There are more tools, settings, screens or terms than the job needs.
  Extend what exists before you add another.

## Limits

- Relay runs locally. It works without a cloud service, and its own features need no model key
  or model calls.
- It has one owner. Accounts and administration for several people are out of scope.
- Work on the relay goes into Rust only. The Python service is gone.

## How to verify

Passing tests are needed, but they are not enough. Before you say done:

1. Show a test that fails without the change and passes with it.
2. Run the checks that [AGENTS.md](AGENTS.md) lists for the files you changed.
3. Run the real flow on a separate test relay, with its own port and its own state folder. Use
   at least two agents when the change affects how agents work together. Never test on the
   owner's installed relay.
4. Break it once: stop an agent, restart the relay or send the same request twice. Show that
   nothing is lost, repeated or hidden.
5. Report what you ran and what you saw. Say what you did not check.

Steps 1, 3 and 4 do not apply to a change that only touches documents. Check its claims
against the code instead.
