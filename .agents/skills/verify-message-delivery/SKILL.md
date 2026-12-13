---
name: verify-message-delivery
description: Check that an addressed relay message cannot be silently lost when changing artifact_store.py comment claims and leases, or teams.py deliveries and acknowledgements. Use when editing inbox, claim, lease, redelivery, delivery or acknowledge code.
---

# Verify addressed messages are never lost

**Property.** For every open message addressed to a participant, that participant's
copy is acknowledged, or pending and therefore returned by the next inbox read, or
held under a claim whose lease has not expired.

**Harm prevented.** Directed work or a question vanishes: no inbox ever returns it,
no lease ever expires to redeliver it, and the sender believes it was delivered. The
recipient waits forever and nobody sees an error.

## Run it

From the repository root:

```sh
.agents/skills/verify-message-delivery/scripts/tlc.sh
```

Pass says `Model checking completed. No error has been found.` and
`0 states left on queue.` (328 distinct states at the recorded commit, under one
second).

A failure says `Error: Invariant NoLost is violated.` followed by the shortest
behavior; TLC exits 12 and `scripts/tlc.sh` passes that code through. Read every TLC result with the pstack `/statechart` skill: it names the
start state and the shortest path to the broken rule in plain words, and draws a
chart when the model passes. Use `/statechart` by name; its commands, options and
paths change between releases, so do not copy them here. If it cannot install its
own toolchain on this Mac (there is no `mise` here), use the paths printed by
`scripts/install-tools.sh` and follow `/statechart`'s own instructions for pointing
it at a local TLC and Java.

Why TLA+: the question is about order and timing (a claim taken, the holder going
away, the lease expiring, a read racing an ack), so a model checker over every
interleaving in a small model answers it at the lowest cost.

Tool: TLC 2.19 (tla2tools v1.7.4) on Temurin JDK 17.0.21.1+2. The versions and
SHA-256 checksums are pinned in `scripts/install-tools.sh`, which downloads them to
`~/.cache/relay-formal` without sudo. On another host set `JAVA_HOME` and
`TLA2TOOLS_JAR` and run `scripts/tlc.sh` directly.

## What the model is

`model/MessageDelivery.tla` has one record per addressed copy: the pair
`<<message, handle>>` is one `to` entry in `artifact_store.py` and one
`deliveries(event_id, recipient)` row in `teams.py`.

| Model | Code it stands for |
|---|---|
| `Init` with `RecordDelivery` | `TeamStore._event` inserts the `deliveries` row with the event (`src/teams.py:162-169`). Without the row the event exists but no inbox join returns it: `missing`. |
| `Read(h)` | `artifact_store.inbox` claims a pending comment with `until = now + seconds` (`src/artifact_store.py:674-733`); `TeamStore.list_inbox` returns unacknowledged delivery rows (`src/teams.py:619-629`). |
| `Ack(h)` | `TeamStore.acknowledge_delivery` on a live delivery (`src/teams.py:631-639`). `artifact_store` has no per-recipient ack; its copy stays `claimed` while the lease is live, then expires back to `pending`. |
| `Advance` with `Expiry` | `claim_live` and the prune loop in `inbox` (`src/artifact_store.py:557-561, 704-707`), and the live-claim filter in `with_delivery` (`568-569`). An expired claim is treated as dead, so the next read redelivers. |
| `Finish(m)` | `set_status(..., "resolved")` (`src/artifact_store.py:632-643`) and `close_run` (`src/teams.py:584-596`). A closed message owes no delivery. |

`NoLost` fails in exactly two ways: a copy is `missing` (no delivery record), or it
is `claimed` past its `until` while still blocking a read (a stale lease that never
expires).

## Coverage record

Last confirmed against `origin/main` at commit
`3086208073e08b28f58079c52cb142c220ab03b3` (short `3086208`, 2026-12-13).

```sh
git diff 3086208073e08b28f58079c52cb142c220ab03b3 -- src/artifact_store.py src/teams.py
```

Covered functions:

- `src/artifact_store.py`: `lease_seconds` and `heartbeat` (463-479), `claim_live`
  (557-561), `with_delivery` (564-591), `reply` (609-629), `set_status` (632-643),
  `release` (646-659), `inbox` (674-733).
- `src/teams.py`: `_event` (162-169), `post_message` (523-551), `list_inbox`
  (619-629), `acknowledge_delivery` (631-639), `conclude` (553-565), `close_run`
  (584-596).

If the diff is empty, the model still describes the code. If it is not, read each
changed function against the table above. Move the sync commit forward only after
you confirm the model still describes the new code.

## Tell a real bug from a modeling error

Read the failing behavior with `/statechart`, then translate each step to a call in
the table. A real finding replays in the code; a modeling error does not.

- **Violation in the initial state.** Check the constants first. `RecordDelivery =
  FALSE` or `Expiry = FALSE` is a broken variant, not the current code. This is
  almost always a modeling error.
- **A step the code cannot take.** If the path needs a claim on a copy that has no
  `to` entry and no `deliveries` row, or an ack that the code never performs, the
  model is wrong. Fix the model, not `NoLost`.
- **A step the code can take.** `Read` is a worker's `inbox`/`list_inbox`, `Advance`
  is wall-clock time past a lease, `Ack` is `acknowledge_delivery`, `Finish` is
  resolve/close. If the path uses only those, it is a real lost-message finding.
  Report the function and line in code terms. Do not weaken the property, and do not
  change product code unless the user asks.

A pass covers the model in the scope below. It does not replace replaying the trace
against a real inbox. `test/test_artifact_core.py::test_all_never_steals_a_live_claim`
covers a live claim, not lease expiry and redelivery; no current test covers the
expiry path this model checks.

## Prove the guard still matters

```sh
.agents/skills/verify-message-delivery/scripts/tlc.sh --broken-expiry
.agents/skills/verify-message-delivery/scripts/tlc.sh --broken-delivery
```

Both must fail with `Error: Invariant NoLost is violated.` `--broken-expiry` removes
lease expiry, so one recipient's stale claim keeps the message from ever being
redelivered. `--broken-delivery` writes the message without its delivery record, so
no inbox can return it. If either passes, the model stopped testing that guard;
repair the model before trusting a pass.

## Scope, assumptions, bounds

- Two recipients, one message addressed to both, `Lease = 2`, model time bounded by
  `MaxTime = 3`. The bound limits the time steps, not the number of messages or
  schedules checked within that window.
- Expiry is eager: a claim becomes `pending` at the tick its lease ends. The code
  prunes lazily on the next read. These are equivalent for delivery because an
  expired claim is never treated as live.
- `Ack` models `teams.py` only. An `artifact_store` copy with no resolution simply
  cycles `claimed` to `pending` and stays deliverable, which `NoLost` allows.
- Not modeled: message/elapsed limits, recipient and participant validation,
  `thread_id` integrity, message bodies, the cross-process `guard()` lock, a crash
  between `save` and returning the claim, several sessions for one handle, the
  `--all`/`include_all` widening path, presence/heartbeat liveness, server restart,
  and a second live claim on one comment. Those need their own checks.

## After an intended change

1. Diff the covered files since the sync commit.
2. Update `model/MessageDelivery.tla` to match the new actions and guards; keep
   `NoLost` as it is.
3. Run the pass, then both broken variants; they must still fail.
4. Move the sync commit in this file to the commit you verified.
5. If the model and the code disagree and you cannot tell which changed, use
   `/maintain-formal-verification-skill`.
