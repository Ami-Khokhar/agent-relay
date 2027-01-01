---
name: verify-work
description: Judge whether work on Agent Relay is genuinely good, and not only correct. Use when you design, build or review a Relay change, before you settle on an approach and again before you say done.
---

# Judge Agent Relay work

Architecture enforces correctness. Tests prove behavior. This skill is for what neither can see:
whether the change should exist in this form.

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
2. What could you remove so that the problem disappears?
3. Which choice do you pass to the user because you did not make it?
4. Would you want the next ten changes to copy this?
5. What do you assume about permission, intent or work that may have run? What happens if it is wrong?
6. What would prove you wrong? Look for that first.

"The tests pass", "it is already written" and "someone may need it" answer none of these.

## Correct, but was it good?

| Problem | Correct, but not good | Good |
|---|---|---|
| A finished task leaves processes running (#1040). | List all that may belong to it, with a warning. In two prototypes the next program stopped processes of others. | Name only what provably came from the task. |
| Relay fails behind a symlinked folder (#1048). | Teach every module that reads the folder about symlinks. | Resolve the folder once, where it enters. |
| A new release is out (D110). | Tell each agent when it connects. It may act on the news or spend a turn on it. | Tell the owner, where the owner looks. |
| Cloud agents need access (#447). | Publish the full set of tools. | Open one narrow door, with its own key for each client. |
| This skill should keep tests honest (#1052). | List the tests here, and add a check that keeps the list true. | Repair the weak tests. Keep no list. |

## When values collide

- **Live group chat or control?** Agents that stay resident could interrupt each other. Relay keeps
  each task a process, because cancel, time limits and load limits depend on it. Messages wait in an
  inbox instead (D007). Protect what other guarantees stand on, and say what it costs.
- **Quiet or honest?** Be silent about what is normal. Say once what the user must know, also when it
  is "I do not know whether this ran".
- **Small change or right foundation?** A small change on a poor foundation is still debt. Repair the
  foundation first, as its own small change.

## Your verdict

Say what gets better and for whom, what you removed, which tradeoff you chose, the best argument
against it, and what you do not know. "Correct, but not good enough to keep" is a useful result.
Make reversible engineering decisions yourself within the agreed scope. Ask the owner one focused
question when a consequential product choice remains unresolved. Keep existing approval rules intact.
