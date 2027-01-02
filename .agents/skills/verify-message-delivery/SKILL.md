---
name: verify-message-delivery
description: Check that an addressed relay message cannot be silently lost when changing the claims and leases of artifact comments, or the deliveries and acknowledgements of teams. Use when editing inbox, claim, lease, redelivery, delivery or acknowledge code.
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
behavior; TLC exits 12 and `scripts/tlc.sh` passes that code through. Read the
trace top to bottom: the first state is the start, and each later state is one
model action (`Read`, `Ack`, `Advance`, `Finish`). If Java or `tla2tools.jar` is
missing, run `scripts/install-tools.sh` or set `JAVA_HOME` and `TLA2TOOLS_JAR`.

Why TLA+: the question is about order and timing (a claim taken, the holder going
away, the lease expiring, a read racing an ack), so a model checker over every
interleaving in a small model answers it at the lowest cost.

Tool: TLC 2.19 (tla2tools v1.7.4) on Temurin JDK 17.0.21.1+2. The versions and
SHA-256 checksums are pinned in `scripts/install-tools.sh`, which downloads them to
`~/.cache/relay-formal` without sudo. On another host set `JAVA_HOME` and
`TLA2TOOLS_JAR` and run `scripts/tlc.sh` directly.

## What the model is

`model/MessageDelivery.tla` has one record per addressed copy: the pair
`<<message, handle>>` is one `to` entry of an artifact comment, or one
`deliveries(event_id, recipient)` row of a team. `artifactd` keeps the comments in
`rust/src/store.rs`. The relay claims them for the unified inbox in
`rust/relay/src/artifacts/delivery.rs`, and keeps the team rows itself.

| Model | Code it stands for |
|---|---|
| `Init` with `RecordDelivery` | The event and its `deliveries` row are written in one transaction, in `rust/relay/src/teams/messages.rs`, `rust/relay/src/teams/assign.rs`, `rust/relay/src/teams/board.rs` and, for a notice of the relay, `rust/relay/src/teams/recovery.rs`. Without the row the event exists but no inbox join returns it: `missing`. |
| `Read(h)` | `inbox` in `rust/src/store.rs` claims a pending comment with `until = moment + seconds`. The team inbox in `rust/relay/src/teams/messages.rs` returns rows that are not acknowledged. The unified inbox claims comments with `claim` in `rust/relay/src/artifacts/delivery.rs` and team rows with `claim_at` in `rust/relay/src/messages/delivery.rs`. Each treats an expired lease as free. If a batch fails, `release_leases_that_outlive_the_rollback` releases the comments it took, which only makes them `pending` sooner. |
| `Ack(h)` | `finish` in `rust/relay/src/artifacts/delivery.rs` and in `rust/relay/src/messages/delivery.rs`, which need a live claim and its receipt. `acknowledge` in `rust/relay/src/teams/messages.rs` needs no claim. The model leaves that out: an ack only ends an obligation, so it cannot break `NoLost`. |
| `Advance` with `Expiry` | `claim_live` and the `retain` in `inbox` of `rust/src/store.rs`, `live` in `rust/relay/src/artifacts/delivery.rs`, and `lease_until` in the `UPDATE` of `claim_at`. An expired claim is treated as dead, so the next read redelivers. |
| `Finish(m)` | `set_status` with `resolved` in `rust/src/store.rs`. A resolved comment owes no delivery. Closing a team is not a `Finish`: the delivery rows stay, and the inbox still serves them. The behaviors without a `Finish`, which TLC also checks, cover closed teams. |

`NoLost` fails in exactly two ways: a copy is `missing` (no delivery record), or it
is `claimed` past its `until` while still blocking a read (a stale lease that never
expires).

## Coverage record

Last confirmed on 2 January 2027. This shows what changed since then:

```sh
git log -p --since='2027-01-02 12:00 +0530' -- rust/src/store.rs \
  rust/relay/src/artifacts/delivery.rs rust/relay/src/messages/delivery.rs rust/relay/src/teams/messages.rs
```

Covered functions:

- `rust/src/store.rs`: `lease_seconds`, `heartbeat`, `claim_live`, `delivery_view`, `reply`, `set_status`, `release`, `inbox`
- `rust/relay/src/artifacts/delivery.rs`: `live`, `items`, `claim`, `finish`
- `rust/relay/src/messages/delivery.rs`: `team_items`, `claim_at`, `finish`, `claim_items_in_tx`, `release_leases_that_outlive_the_rollback`
- `rust/relay/src/teams/messages.rs`: `acknowledge`, `route_as`

`python3 scripts/verify.py fast` fails when a listed function is gone. If nothing changed since the
date, the model still describes the code. If something did, read each changed function against the
table above. Move the date forward only after you confirm that the model describes the new code.

## Tell a real bug from a modeling error

Read the TLC trace, then translate each step to a call in the table. A real
finding replays in the code; a modeling error does not.

- **Violation in the initial state.** Check the constants first. `RecordDelivery =
  FALSE` or `Expiry = FALSE` is a broken variant, not the current code. This is
  almost always a modeling error.
- **A step the code cannot take.** If the path needs a claim on a copy that has no
  `to` entry and no `deliveries` row, or an ack that the code never performs, the
  model is wrong. Fix the model, not `NoLost`.
- **A step the code can take.** `Read` is a worker that reads its inbox, `Advance`
  is wall-clock time past a lease, `Ack` is `finish` or `acknowledge`, `Finish` is
  resolve/close. If the path uses only those, it is a real lost-message finding.
  Report the function and line in code terms. Do not weaken the property, and do not
  change product code unless the user asks.

A pass covers the model in the scope below. It does not replace replaying the trace
against a real inbox. `claim_lease_expires_and_redelivers` in
`rust/src/store.rs` covers lease expiry and redelivery for one handle and one
lease. The model adds a second recipient and every order of read, ack, resolve and
time inside the bound.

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
- A copy that is never acknowledged or resolved cycles `claimed` to `pending` and
  stays deliverable, which `NoLost` allows.
- Not modeled: message/elapsed limits, recipient and participant validation,
  `thread_id` integrity, message bodies, the cross-process `guard()` lock, a crash
  between `save` and returning the claim, several sessions for one handle, the
  `--all`/`include_all` widening path, presence/heartbeat liveness, server restart,
  a claim released early, a reply (it becomes the new event and clears old acks),
  and a second live claim on one comment. Those need their own checks.

## After an intended change

1. Diff the covered files since the date above.
2. Update `model/MessageDelivery.tla` to match the new actions and guards; keep
   `NoLost` as it is.
3. Run the pass, then both broken variants; they must still fail.
4. Move the date in this file to the day on which you verified it.
5. If the model and the code disagree and you cannot tell which changed, stop
   and report both the model action and the current function body.
