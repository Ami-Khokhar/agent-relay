------------------------------ MODULE MessageDelivery ------------------------------
(***************************************************************************)
(* A small model of how an addressed relay message moves between           *)
(* "deliverable" and "claimed by one recipient" states, so that TLC can    *)
(* check that no addressed message can be silently lost.                   *)
(*                                                                         *)
(* It models the two mechanisms in this repo that carry a delivery:        *)
(*                                                                         *)
(*  - artifact_store.py: a comment's `to` list plus the per-handle `claims`*)
(*    lease. `inbox` prunes an expired claim and redelivers; `claim_live`  *)
(*    is the lease test.                                                   *)
(*  - teams.py: the `deliveries(event_id, recipient)` row, created with    *)
(*    the event and only ever read/updated, never deleted; `acknowledged`  *)
(*    is its permanent ack.                                                *)
(*                                                                         *)
(* A pair <<m, h>> in Addressed is one addressed copy of message m for     *)
(* recipient h: one `to` entry in artifact_store.py, one deliveries row in *)
(* teams.py.                                                               *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Handles,        \* recipient identities
    Messages,       \* message ids
    Lease,          \* claim lease in time units (artifact_store lease_seconds)
    MaxTime,        \* bound on time, so TLC terminates
    RecordDelivery, \* teams.py _event inserts the deliveries row
    Expiry          \* artifact_store.py claim_live: an expired claim is dead

VARIABLES
    status,   \* [Addressed -> {"pending", "claimed", "acked", "missing"}]
    until,    \* [Addressed -> Nat], claim deadline while claimed
    now,      \* Nat, model time
    acked,    \* set of pairs already acknowledged
    resolved  \* set of messages closed without needing delivery

(* The worst case: every message is addressed to every handle. *)
Addressed == {[msg |-> m, who |-> h] : m \in Messages, h \in Handles}

vars == <<status, until, now, acked, resolved>>

Msg(p) == p.msg
Who(p) == p.who

(***************************************************************************)
(* A message exists. RecordDelivery is the `_event` row insert in           *)
(* teams.py: with it, the copy starts pending and can be read; without it,  *)
(* the event exists but no inbox join can ever return it.                   *)
(***************************************************************************)
Init ==
    /\ status   = [p \in Addressed |-> IF RecordDelivery THEN "pending" ELSE "missing"]
    /\ until    = [p \in Addressed |-> 0]
    /\ now      = 0
    /\ acked    = {}
    /\ resolved = {}

(***************************************************************************)
(* A recipient reads its inbox and takes a live lease on a pending copy.    *)
(* artifact_store.py `inbox`: claims[handle] = {until: now + seconds}.      *)
(***************************************************************************)
Read(h) ==
    /\ \E p \in Addressed :
         /\ Who(p) = h
         /\ status[p] = "pending"
         /\ Msg(p) \notin resolved
         /\ status' = [status EXCEPT ![p] = "claimed"]
         /\ until'  = [until EXCEPT ![p] = now + Lease]
         /\ UNCHANGED <<now, acked, resolved>>

(***************************************************************************)
(* The recipient acknowledges a copy it still holds a live claim on.        *)
(* teams.py acknowledge_delivery. artifact_store.py has no per-recipient    *)
(* ack: its copy stays claimed while the lease is live, then expires back   *)
(* to pending, and the owner ends it with Finish. An expired claim cannot   *)
(* acknowledge, which is what forces a lease to expire or be redelivered.   *)
(***************************************************************************)
Ack(h) ==
    /\ \E p \in Addressed :
         /\ Who(p) = h
         /\ status[p] = "claimed"
         /\ until[p] > now
         /\ status' = [status EXCEPT ![p] = "acked"]
         /\ acked'  = acked \cup {p}
         /\ UNCHANGED <<until, now, resolved>>

(***************************************************************************)
(* Time passes. With Expiry, a claim whose deadline passed goes back to     *)
(* pending: artifact_store.py prunes it on the next read and redelivers.    *)
(* Without Expiry (the broken variant), the stale claim keeps blocking.     *)
(***************************************************************************)
Advance ==
    /\ now < MaxTime
    /\ now' = now + 1
    /\ status' = [p \in Addressed |->
          IF Expiry /\ status[p] = "claimed" /\ until[p] <= now'
          THEN "pending"
          ELSE status[p]]
    /\ UNCHANGED <<until, acked, resolved>>

(***************************************************************************)
(* The owner closes a message (set_status resolved / close_run). A closed   *)
(* message no longer owes anyone a delivery.                                *)
(***************************************************************************)
Finish(m) ==
    /\ m \in Messages
    /\ resolved' = resolved \cup {m}
    /\ UNCHANGED <<status, until, now, acked>>

Idle == UNCHANGED vars

Next ==
    \/ (\E h \in Handles : Read(h))
    \/ (\E h \in Handles : Ack(h))
    \/ Advance
    \/ (\E m \in Messages : Finish(m))
    \/ Idle

Spec == Init /\ [][Next]_vars

(***************************************************************************)
(* NoLost: for every addressed copy of a message that is not closed, the    *)
(* copy is acknowledged, or still pending (deliverable on the next read),   *)
(* or under a claim whose lease has not expired. "missing" (no delivery     *)
(* record) and "claimed" past its lease are the two ways a recipient is     *)
(* silently dropped.                                                        *)
(***************************************************************************)
NoLost ==
    \A p \in Addressed :
        Msg(p) \notin resolved =>
            \/ status[p] = "acked"
            \/ status[p] = "pending"
            \/ (status[p] = "claimed" /\ until[p] > now)

=============================================================================
