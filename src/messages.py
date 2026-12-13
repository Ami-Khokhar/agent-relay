"""One message, thread and delivery record shared by every relay feature.

A message is the unit of communication. It carries who sent it, the context it
belongs to (an artifact, team, task, workflow or session), the thread it is part
of, its body, and a per-context sequence number. Recipients and delivery state
live in ``deliveries``: an addressed message always gets a delivery row, so a
recipient is never silently dropped. A claim is a lease; an expired claim is
reclaimable, which is what makes redelivery converge instead of losing work.

Feature-specific fields (an artifact anchor, a team assignment) stay in that
feature's own storage, keyed by the message id. The core never interprets them.

The delivery invariant this store must keep, verified with TLC in
``.agents/skills/verify-message-delivery``: for every addressed message, a
recipient's copy is acked, claimable now, or under a live claim. It is never
missing.
"""
from __future__ import annotations

import contextlib
import json
import secrets
import sqlite3
import time

SCHEMA = """
CREATE TABLE IF NOT EXISTS messages(
    id TEXT PRIMARY KEY,
    context_kind TEXT NOT NULL,
    context_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    sender TEXT NOT NULL,
    kind TEXT NOT NULL,
    body TEXT NOT NULL,
    seq INTEGER NOT NULL,
    created REAL NOT NULL,
    data TEXT
);
CREATE INDEX IF NOT EXISTS messages_thread
    ON messages(context_kind, context_id, thread_id, seq);
CREATE TABLE IF NOT EXISTS deliveries(
    message_id TEXT NOT NULL,
    recipient TEXT NOT NULL,
    state TEXT NOT NULL,
    claimed_until REAL,
    claimed_session TEXT,
    acked_at REAL,
    PRIMARY KEY(message_id, recipient)
);
CREATE INDEX IF NOT EXISTS deliveries_recipient
    ON deliveries(recipient, state);
"""

PENDING = "pending"
CLAIMED = "claimed"
ACKED = "acked"
RESOLVED = "resolved"


def _now():
    return time.time()


SCHEMA_STATEMENTS = [statement.strip() for statement in SCHEMA.split(";") if statement.strip()]


def ensure_schema(db):
    for statement in SCHEMA_STATEMENTS:
        db.execute(statement)


def message_row(row):
    data = row["data"]
    return {"id": row["id"], "context_kind": row["context_kind"], "context_id": row["context_id"],
            "thread_id": row["thread_id"], "sender": row["sender"], "kind": row["kind"],
            "body": row["body"], "seq": row["seq"], "created": row["created"],
            "data": json.loads(data) if data else None}


def append_into(db, context_kind, context_id, sender, kind, body, *,
                thread_id=None, recipients=None, data=None, created=None,
                id=None, seq=None):
    message_id = id or "m" + secrets.token_hex(10)
    created = _now() if created is None else float(created)
    recipients = list(dict.fromkeys(recipients or []))
    if seq is None:
        seq = db.execute(
            "SELECT COALESCE(MAX(seq),0)+1 FROM messages WHERE context_kind=? AND context_id=?",
            (context_kind, context_id)).fetchone()[0]
    if thread_id is None:
        thread_id = message_id
    else:
        exists = db.execute(
            "SELECT 1 FROM messages WHERE context_kind=? AND context_id=? AND thread_id=?",
            (context_kind, context_id, thread_id)).fetchone()
        if exists is None:
            raise KeyError(thread_id)
    db.execute(
        "INSERT INTO messages(id,context_kind,context_id,thread_id,sender,kind,body,seq,created,data)"
        " VALUES(?,?,?,?,?,?,?,?,?,?)",
        (message_id, context_kind, context_id, thread_id, sender, kind, body, seq, created,
         json.dumps(data) if data is not None else None))
    for recipient in recipients:
        deliver_into(db, message_id, recipient)
    return {"id": message_id, "thread_id": thread_id, "seq": seq}


def deliver_into(db, message_id, recipient, state=PENDING):
    db.execute("INSERT INTO deliveries(message_id,recipient,state) VALUES(?,?,?)",
               (message_id, recipient, state))


def claim_into_db(db, message_id, recipient, *, session=None, until=None, now=None,
                  require_no_live_claims=False):
    now = _now() if now is None else now
    until = now if until is None else until
    rows = db.execute(
        "SELECT recipient,state,claimed_until FROM deliveries WHERE message_id=?",
        (message_id,)).fetchall()
    mine = next((row for row in rows if row["recipient"] == recipient), None)
    others_live = any(row["recipient"] != recipient and row["state"] == CLAIMED
                      and (row["claimed_until"] or 0) > now for row in rows)
    if require_no_live_claims and others_live:
        return False
    if mine is not None:
        if mine["state"] in (ACKED, RESOLVED):
            return False
        if mine["state"] == CLAIMED and (mine["claimed_until"] or 0) > now:
            return False
        db.execute(
            "UPDATE deliveries SET state=?,claimed_until=?,claimed_session=? "
            "WHERE message_id=? AND recipient=?",
            (CLAIMED, until, session, message_id, recipient))
        return True
    db.execute(
        "INSERT INTO deliveries(message_id,recipient,state,claimed_until,claimed_session)"
        " VALUES(?,?,?,?,?)", (message_id, recipient, CLAIMED, until, session))
    return True


def ack_into(db, message_id, recipient, now=None):
    now = _now() if now is None else now
    changed = db.execute(
        "UPDATE deliveries SET state=?,acked_at=?,claimed_until=NULL,claimed_session=NULL "
        "WHERE message_id=? AND recipient=? AND state IN (?,?)",
        (ACKED, now, message_id, recipient, PENDING, CLAIMED)).rowcount
    return changed == 1


def release_into(db, message_id, recipient):
    db.execute(
        "UPDATE deliveries SET state=?,claimed_until=NULL,claimed_session=NULL "
        "WHERE message_id=? AND recipient=? AND state=?",
        (PENDING, message_id, recipient, CLAIMED))
    return True


def resolve_into(db, message_id):
    db.execute("UPDATE deliveries SET state=? WHERE message_id=?", (RESOLVED, message_id))


def thread_from(db, context_kind, context_id, thread_id):
    rows = db.execute(
        "SELECT * FROM messages WHERE context_kind=? AND context_id=? AND thread_id=? "
        "ORDER BY seq", (context_kind, context_id, thread_id)).fetchall()
    return [message_row(row) for row in rows]


def inbox_from(db, context_kind, context_id, recipient, *, session=None, until=None,
               now=None, since=None):
    now = _now() if now is None else now
    claimed = []
    query = ("SELECT m.* FROM messages m JOIN deliveries d ON d.message_id=m.id "
             "WHERE m.context_kind=? AND m.context_id=? AND d.recipient=? "
             "AND d.state IN (?,?)")
    params = [context_kind, context_id, recipient, PENDING, CLAIMED]
    if since is not None:
        query += " AND m.seq>?"
        params.append(int(since))
    query += " ORDER BY m.seq"
    for row in db.execute(query, params).fetchall():
        if row["id"] in claimed:
            continue
        live = db.execute(
            "SELECT state,claimed_until FROM deliveries WHERE message_id=? AND recipient=?",
            (row["id"], recipient)).fetchone()
        if live["state"] == CLAIMED and (live["claimed_until"] or 0) > now:
            continue
        db.execute(
            "UPDATE deliveries SET state=?,claimed_until=?,claimed_session=? "
            "WHERE message_id=? AND recipient=?",
            (CLAIMED, now if until is None else until, session, row["id"], recipient))
        claimed.append(row["id"])
    return [message_row(db.execute("SELECT * FROM messages WHERE id=?", (mid,)).fetchone())
            for mid in claimed]


class MessageStore:
    def __init__(self, path):
        self.path = str(path)
        with self._db(write=True) as db:
            db.executescript(SCHEMA)

    @contextlib.contextmanager
    def _db(self, write=False):
        db = sqlite3.connect(self.path, timeout=10)
        db.row_factory = sqlite3.Row
        db.execute("PRAGMA foreign_keys=ON")
        try:
            db.execute("BEGIN IMMEDIATE" if write else "BEGIN")
            yield db
            db.commit()
        except Exception:
            db.rollback()
            raise
        finally:
            db.close()

    def append(self, context_kind, context_id, sender, kind, body, *,
               thread_id=None, recipients=None, data=None, created=None,
               id=None, seq=None):
        """Store one message and one delivery row per recipient.

        A message with no ``thread_id`` starts a thread (its thread id is its own
        id). A reply must name a thread that already exists in the same context;
        otherwise it would be an orphan. ``id`` and ``seq`` are accepted so a
        migration can preserve the identifiers a feature already handed out.
        """
        with self._db(write=True) as db:
            return append_into(db, context_kind, context_id, sender, kind, body,
                               thread_id=thread_id, recipients=recipients, data=data,
                               created=created, id=id, seq=seq)

    def claim(self, message_id, recipient, session=None, until=None, now=None):
        """Take a lease on one recipient's copy. Refuses a live claim or a settled one."""
        now = _now() if now is None else now
        until = now if until is None else until
        with self._db(write=True) as db:
            row = db.execute(
                "SELECT state,claimed_until FROM deliveries WHERE message_id=? AND recipient=?",
                (message_id, recipient)).fetchone()
            if row is None:
                return False
            if row["state"] in (ACKED, RESOLVED):
                return False
            if row["state"] == CLAIMED and (row["claimed_until"] or 0) > now:
                return False
            db.execute(
                "UPDATE deliveries SET state=?,claimed_until=?,claimed_session=? "
                "WHERE message_id=? AND recipient=?",
                (CLAIMED, until, session, message_id, recipient))
        return True

    def ack(self, message_id, recipient, now=None):
        with self._db(write=True) as db:
            return ack_into(db, message_id, recipient, now)

    def release(self, message_id, recipient):
        """Hand a claim back so the next reader can pick it up."""
        with self._db(write=True) as db:
            return release_into(db, message_id, recipient)

    def resolve(self, message_id):
        with self._db(write=True) as db:
            resolve_into(db, message_id)

    def requeue(self, message_id, keep=None):
        """Return a message to its other recipients after new thread activity.

        ``keep`` names the sender whose claim is left in place so their own reply
        is not echoed back to them.
        """
        with self._db(write=True) as db:
            rows = db.execute(
                "SELECT recipient FROM deliveries WHERE message_id=? AND state IN (?,?)",
                (message_id, CLAIMED, ACKED)).fetchall()
            for row in rows:
                if keep is not None and row["recipient"] == keep:
                    continue
                db.execute(
                    "UPDATE deliveries SET state=?,claimed_until=NULL,claimed_session=NULL,acked_at=NULL "
                    "WHERE message_id=? AND recipient=?",
                    (PENDING, message_id, row["recipient"]))

    def delivery_state(self, message_id, recipient, now=None):
        now = _now() if now is None else now
        with self._db() as db:
            row = db.execute(
                "SELECT state,claimed_until,claimed_session,acked_at FROM deliveries "
                "WHERE message_id=? AND recipient=?", (message_id, recipient)).fetchone()
        if row is None:
            return None
        state = row["state"]
        if state == CLAIMED and (row["claimed_until"] or 0) <= now:
            state = PENDING
        return {"state": state, "session": row["claimed_session"], "acked_at": row["acked_at"],
                "claimed_until": row["claimed_until"]}

    def recipients(self, message_id):
        with self._db() as db:
            return [row["recipient"] for row in db.execute(
                "SELECT recipient FROM deliveries WHERE message_id=? ORDER BY recipient",
                (message_id,)).fetchall()]

    def message(self, message_id):
        with self._db() as db:
            row = db.execute("SELECT * FROM messages WHERE id=?", (message_id,)).fetchone()
        return self._message(row) if row is not None else None

    def deliveries(self, message_id):
        with self._db() as db:
            rows = db.execute(
                "SELECT recipient,state,claimed_until,claimed_session,acked_at FROM deliveries "
                "WHERE message_id=? ORDER BY recipient", (message_id,)).fetchall()
        return [{"recipient": row["recipient"], "state": row["state"],
                 "claimed_until": row["claimed_until"], "session": row["claimed_session"],
                 "acked_at": row["acked_at"]} for row in rows]

    def claim_into(self, message_id, recipient, *, session=None, until=None, now=None,
                   require_no_live_claims=False):
        """Claim a copy for a recipient that may not have a delivery row yet.

        ``require_no_live_claims`` refuses unless no other copy is under a live
        lease, which is how a widened read avoids taking work twice.
        """
        with self._db(write=True) as db:
            return claim_into_db(db, message_id, recipient, session=session, until=until,
                                 now=now, require_no_live_claims=require_no_live_claims)

    def claim_unaddressed(self, message_id, recipient, *, session=None, until=None, now=None):
        """Claim a message nobody was addressed on, keeping at most one live claim."""
        now = _now() if now is None else now
        until = now if until is None else until
        with self._db(write=True) as db:
            rows = db.execute(
                "SELECT recipient,state,claimed_until FROM deliveries WHERE message_id=?",
                (message_id,)).fetchall()
            if any(row["state"] == CLAIMED and (row["claimed_until"] or 0) > now for row in rows):
                return False
            if len(rows) == 1:
                row = rows[0]
                if row["state"] == RESOLVED:
                    return False
                if row["recipient"] == recipient:
                    db.execute(
                        "UPDATE deliveries SET state=?,claimed_until=?,claimed_session=?,acked_at=NULL "
                        "WHERE message_id=? AND recipient=?",
                        (CLAIMED, until, session, message_id, recipient))
                else:
                    db.execute(
                        "UPDATE deliveries SET recipient=?,state=?,claimed_until=?,"
                        "claimed_session=?,acked_at=NULL WHERE message_id=? AND recipient=?",
                        (recipient, CLAIMED, until, session, message_id, row["recipient"]))
                return True
            db.execute("DELETE FROM deliveries WHERE message_id=?", (message_id,))
            db.execute(
                "INSERT INTO deliveries(message_id,recipient,state,claimed_until,claimed_session)"
                " VALUES(?,?,?,?,?)", (message_id, recipient, CLAIMED, until, session))
        return True

    def reopen(self, message_id):
        """Return every delivery to pending so the message can be claimed again."""
        with self._db(write=True) as db:
            db.execute(
                "UPDATE deliveries SET state=?,claimed_until=NULL,claimed_session=NULL,acked_at=NULL "
                "WHERE message_id=?", (PENDING, message_id))

    def set_data(self, message_id, data):
        with self._db(write=True) as db:
            db.execute("UPDATE messages SET data=? WHERE id=?",
                       (json.dumps(data) if data is not None else None, message_id))

    def delete_context(self, context_kind, context_id):
        with self._db(write=True) as db:
            db.execute(
                "DELETE FROM deliveries WHERE message_id IN "
                "(SELECT id FROM messages WHERE context_kind=? AND context_id=?)",
                (context_kind, context_id))
            db.execute("DELETE FROM messages WHERE context_kind=? AND context_id=?",
                       (context_kind, context_id))

    def thread(self, context_kind, context_id, thread_id):
        with self._db() as db:
            return thread_from(db, context_kind, context_id, thread_id)

    def list_context(self, context_kind, context_id):
        with self._db() as db:
            rows = db.execute(
                "SELECT * FROM messages WHERE context_kind=? AND context_id=? ORDER BY seq",
                (context_kind, context_id)).fetchall()
        return [self._message(row) for row in rows]

    def inbox(self, context_kind, context_id, recipient, *, session=None, until=None,
              now=None, since=None):
        """Claim every message addressed to ``recipient`` that is pending or whose
        lease expired, in sequence order. Returns the messages claimed this call."""
        with self._db(write=True) as db:
            return inbox_from(db, context_kind, context_id, recipient, session=session,
                              until=until, now=now, since=since)

    @staticmethod
    def _message(row):
        return message_row(row)
