---
name: verify-work
description: Judge whether work on Agent Relay is genuinely good, and not only correct. Use when you design, build or review a Relay change, before you settle on an approach and again before you say done.
---

# Judge Agent Relay work

Architecture enforces correctness. Tests prove behavior: `python3 scripts/verify.py` runs every
check. This skill is for what neither can see: whether the change should exist in this form.

## What the owner values

- **An environment, not a harness.** Relay gives agents a place to work together. It does not
  decide how people organize their agents.
- **Less before more.** Remove complexity before you accommodate it. Put what remains behind one
  good abstraction, and show its detail on demand. Stay flexible without handing out settings.
- **Foundations before code.** Code is memory, and the next agent builds on what it finds. Code is
  cheap and architectural debt is expensive, so discard working code that is a poor foundation.
- **The user stays in charge.** Keep their authority, privacy, exact words and a way back. Never
  assume a permission, and never repeat work that may already have run.
- **Quiet and light.** No inference, interruption, polling or load without a need.
- **Evidence before invention.** Solve problems that happened. When unsure, look at real data and at
  how established systems do it.

## Challenge your own decision

1. What evidence, user need or credible failure scenario justifies this change?
2. How would Relay's own way solve it: who should know, and who decides? Name the problem without a
   solution first.
3. What could you remove so that the problem disappears?
4. Which choice do you pass to the user because you did not make it?
5. Would you want the next ten changes to copy this?
6. What do you assume about permission, intent or work that may have run? What happens if it is wrong?
7. What would prove you wrong? Look for that first.

"The tests pass", "it is already written" and "someone may need it" answer none of these.

## Correct, but was it good?

| Problem | Correct, but not good | Good |
|---|---|---|
| A finished task leaves processes running (#1040). | List all that may belong to it, with a warning. In two prototypes the next program stopped processes of others. | Name only what provably came from the task. |
| An agent leaves a server running (#1040). | Follow every process, and stop what is left. | Tell the one in charge, and remind them until someone claims it or stops it. |
| Relay fails behind a symlinked folder (#1048). | Teach every module that reads the folder about symlinks. | Resolve the folder once, where it enters. |
| A new release is out (D110). | Tell each agent when it connects. It may act on the news or spend a turn on it. | Tell the owner, where the owner looks. |
| Cloud agents need access (#447). | Publish the full set of tools. | Open one narrow door, with its own key for each client. |
| A killed test run leaves servers behind (#1041). | Let the next run clean up, and rewrite the goal so that this passes. | A helper sleeps until the run dies, and then stops them. The goal stays. |

## When values collide

**A tradeoff that breaks what the owner asked for is not yours to accept.** Never rewrite the goal to
fit your solution. Name what forces the tradeoff, try to remove that, and look for a third option.
If none holds, ask, and lead with what the owner loses.

- **Live group chat or control?** Relay keeps each task a process, because cancel, time limits and
  load limits depend on it. So agents cannot interrupt each other. Messages wait in an inbox (D007).
- **Quiet or honest?** Be silent about what is normal. Say once what the user must know, also "I do
  not know whether this ran".
- **Small change or right foundation?** Repair a poor foundation first, as its own small change.

## Your verdict

Say what gets better and for whom, what you removed, which tradeoff you chose, the best argument
against it, and what you do not know. "Correct, but not good enough to keep" is a useful result.
Make reversible engineering decisions yourself within the agreed scope. Ask the owner one focused
question when a consequential product choice remains unresolved. Keep existing approval rules intact.
