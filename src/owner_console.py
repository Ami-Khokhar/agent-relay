"""Explicit loopback-only owner console for a disposable Relay doorway lab."""

import argparse
import contextlib
import hmac
from http.cookies import CookieError, SimpleCookie
import json
import os
from pathlib import Path
import re
import secrets
import sqlite3
import sys
import time
import uuid

from . import cloud_doorway as door
from . import doorway_poll as poll

API = "/api/console/v1"
COOKIE = "relay_console"
STATIC = {"/console/": ("index.html", "text/html"),
          "/console/index.html": ("index.html", "text/html"),
          "/console/console.js": ("console.js", "text/javascript"),
          "/console/console.css": ("console.css", "text/css")}
ASSETS = Path(__file__).with_name("console")
TTL_MIN, TTL_MAX = 300, 3600
SESSION_TTL = 900
BOOT_TTL = 300
MAX_LOGIN_ATTEMPTS = 10
MAX_ANSWER_CHARS = 2000


class TeamNotFound(door.Refusal):
    pass


def named(x):
    return isinstance(x, str) and bool(door.NAME.fullmatch(x))


KINDS = ("message", "question", "proposal", "challenge", "request", "advice", "conclusion")
KINDS_SQL = ",".join("?" for _ in KINDS)


def table_exists(db, name):
    return db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?", (name,)).fetchone() is not None


def column_exists(db, table, column):
    return any(row["name"] == column for row in db.execute(f"PRAGMA table_info({table})"))


def project_segment(value):
    return isinstance(value, str) and 0 < len(value) <= 128 and all(c.isalnum() or c in "_.~:-" for c in value)


def project_summaries(db):
    if not table_exists(db, "projects"):
        return []
    rows = [(r["id"], r["name"], r["parent_id"] if project_segment(r["parent_id"]) else None)
            for r in db.execute("SELECT id,name,parent_id FROM projects WHERE owner='owner' ORDER BY created,id LIMIT 200")
            if isinstance(r["id"], str) and 0 < len(r["id"]) <= 128 and "/" not in r["id"] and isinstance(r["name"], str) and r["name"]]
    by_id = {rid: (name, parent) for rid, name, parent in rows}
    participants, teams, sessions = {}, {}, {}
    if table_exists(db, "project_participants"):
        for r in db.execute("SELECT project_id,participant_id FROM project_participants ORDER BY participant_id LIMIT 2000"):
            if project_segment(r["participant_id"]):
                participants.setdefault(r["project_id"], []).append(r["participant_id"])
    if table_exists(db, "project_links"):
        for r in db.execute("SELECT project_id,kind,ref_id FROM project_links ORDER BY ref_id LIMIT 2000"):
            if project_segment(r["ref_id"]) and r["kind"] in ("team", "session"):
                (teams if r["kind"] == "team" else sessions).setdefault(r["project_id"], []).append(r["ref_id"])
    out = []
    for rid, name, parent in rows:
        names, ids, seen, cursor = [name], [rid], {rid}, parent
        while cursor and cursor not in seen and cursor in by_id:
            seen.add(cursor); found = by_id[cursor]
            names.append(found[0]); ids.append(cursor); cursor = found[1]
        names.reverse(); ids.reverse()
        out.append({"id": rid, "name": name, "parentId": parent, "path": " / ".join(names), "pathIds": ids,
                    "participants": participants.get(rid, []), "teamIds": teams.get(rid, []), "sessionIds": sessions.get(rid, [])})
    return out


@contextlib.contextmanager
def team_reader(path):
    if path is None or path.name != "teams.sqlite3" or path.is_symlink() or not path.is_file():
        raise door.Refusal("no existing team database")
    for item, forbidden in ((path.parent, 0o077), (path, 0o022)):
        if item.is_symlink() or item.stat().st_uid != os.getuid() or item.stat().st_mode & forbidden:
            raise door.Refusal("team database must be protected by its private directory")
    with contextlib.closing(sqlite3.connect(path.resolve().as_uri() + "?mode=ro", uri=True,
                                            timeout=1)) as db:
        db.row_factory = sqlite3.Row
        db.execute("PRAGMA query_only=ON")
        yield db

@contextlib.contextmanager
def team_writer(path):
    if path is None or path.name != "teams.sqlite3" or path.is_symlink() or not path.is_file():
        raise door.Refusal("no existing team database")
    for item, forbidden in ((path.parent, 0o077), (path, 0o022)):
        if item.is_symlink() or item.stat().st_uid != os.getuid() or item.stat().st_mode & forbidden:
            raise door.Refusal("team database must be protected by its private directory")
    with contextlib.closing(sqlite3.connect(path.resolve().as_uri() + "?mode=rw", uri=True,
                                            timeout=10, isolation_level=None)) as db:
        db.row_factory = sqlite3.Row
        db.execute("PRAGMA foreign_keys=ON")
        db.execute("BEGIN IMMEDIATE")
        try:
            yield db
            db.execute("COMMIT")
        except Exception:
            if db.in_transaction:
                db.execute("ROLLBACK")
            raise


def resolve_decision(path, data):
    if set(data) != {"teamId", "questionId", "answer"}:
        raise ValueError
    team_id, question_id, answer = data["teamId"], data["questionId"], data["answer"]
    if not named(team_id) or not named(question_id) or not isinstance(answer, str):
        raise ValueError
    trimmed = answer.strip()
    if not trimmed or len(trimmed) > MAX_ANSWER_CHARS:
        raise ValueError
    with team_writer(path) as db:
        run = db.execute(
            "SELECT lead,closed,limits,created,window_started FROM runs WHERE id=?", (team_id,)
        ).fetchone()
        if not run or not named(run["lead"]):
            raise TeamNotFound("run not found")
        qrow = db.execute(
            """SELECT q.answer_event_id FROM user_questions q
               JOIN events e ON e.id=q.event_id
               WHERE q.event_id=? AND e.run_id=? AND e.kind='user_question'""",
            (question_id, team_id),
        ).fetchone()
        if not qrow:
            raise TeamNotFound("question not found")
        if run["closed"]:
            raise door.Refusal("run is closed")
        limits = json.loads(run["limits"]) if run["limits"] else {}
        started = run["window_started"] if run["window_started"] is not None else run["created"]
        max_elapsed = limits.get("max_elapsed_seconds") if isinstance(limits, dict) else None
        now = time.time()
        if max_elapsed is not None and now - started >= max_elapsed:
            raise door.Refusal("time limit reached")
        actor = db.execute(
            "SELECT 1 FROM participants WHERE run_id=? AND id=?", (team_id, run["lead"])
        ).fetchone()
        if not actor:
            raise door.Refusal("lead is not a participant")
        existing_id = qrow["answer_event_id"]
        if existing_id is not None:
            existing = db.execute(
                "SELECT id,seq,body FROM events WHERE id=? AND run_id=? AND kind='user_answer'",
                (existing_id, team_id),
            ).fetchone()
            if existing and existing["body"] == trimmed:
                return {"ok": True, "teamId": team_id, "questionId": question_id,
                        "eventId": existing["id"], "seq": existing["seq"], "idempotent": True}
            raise door.Refusal("question already resolved")
        event_id = uuid.uuid4().hex
        db.execute(
            """INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created)
               VALUES(?,?,'user_answer',?,NULL,?,NULL,?,?)""",
            (event_id, team_id, run["lead"], question_id, trimmed, now),
        )
        seq = db.execute("SELECT seq FROM events WHERE id=?", (event_id,)).fetchone()[0]
        db.execute("UPDATE user_questions SET answer_event_id=? WHERE event_id=?", (event_id, question_id))
        db.execute("UPDATE runs SET updated=? WHERE id=?", (now, team_id))
        return {"ok": True, "teamId": team_id, "questionId": question_id,
                "eventId": event_id, "seq": seq, "idempotent": False}


def send_team_message(path, data):
    allowed = {"teamId", "recipient", "body", "threadId", "assignmentId", "visibility"}
    visibility = data.get("visibility") or "direct"
    if (not isinstance(visibility, str) or visibility not in ("direct", "team")
            or not {"teamId", "body"}.issubset(data) or not set(data).issubset(allowed)):
        raise ValueError
    team_id, body = data["teamId"], data["body"]
    thread_id = data.get("threadId")
    assignment_id = data.get("assignmentId")
    if visibility == "team":
        if data.get("recipient") is not None or data.get("assignmentId") is not None:
            raise ValueError
        recipient = None
    else:
        recipient = data.get("recipient")
        if not named(recipient):
            raise ValueError
    if (not named(team_id) or not isinstance(body, str)
            or (thread_id is not None and not named(thread_id))
            or (assignment_id is not None and not named(assignment_id))):
        raise ValueError
    trimmed = body.strip()
    if not trimmed or len(trimmed) > MAX_ANSWER_CHARS:
        raise ValueError
    with team_writer(path) as db:
        run = db.execute(
            "SELECT lead,closed,limits,created,window_started FROM runs WHERE id=?", (team_id,)
        ).fetchone()
        if not run or not named(run["lead"]):
            raise TeamNotFound("run not found")
        if run["closed"]:
            raise door.Refusal("run is closed")
        limits = json.loads(run["limits"]) if run["limits"] else {}
        started = run["window_started"] if run["window_started"] is not None else run["created"]
        now = time.time()
        max_elapsed = limits.get("max_elapsed_seconds") if isinstance(limits, dict) else None
        if max_elapsed is not None and now - started >= max_elapsed:
            raise door.Refusal("time limit reached")
        max_messages = limits.get("max_messages") if isinstance(limits, dict) else None
        if max_messages is not None:
            count = db.execute(
                f"SELECT count(*) FROM events WHERE run_id=? AND kind IN ({KINDS_SQL})",
                (team_id, *KINDS),
            ).fetchone()[0]
            if count >= max_messages:
                raise door.Refusal("message limit reached")
        if not db.execute("SELECT 1 FROM participants WHERE run_id=? AND id=?", (team_id, run["lead"])).fetchone():
            raise door.Refusal("lead is not a participant")
        if not column_exists(db, "events", "visibility"):
            db.execute("ALTER TABLE events ADD COLUMN visibility TEXT NOT NULL DEFAULT 'direct'")
        if recipient is not None and not db.execute(
                "SELECT 1 FROM participants WHERE run_id=? AND id=?", (team_id, recipient)).fetchone():
            raise TeamNotFound("recipient not found")
        eff_thread = thread_id
        if thread_id is not None:
            if visibility == "team":
                row = db.execute("""SELECT e.thread_id FROM events e JOIN events r ON r.run_id=e.run_id AND r.id=e.thread_id
                    WHERE e.run_id=? AND (e.id=? OR e.thread_id=?) AND e.visibility='team' AND r.visibility='team'
                    AND e.thread_id IS NOT NULL AND e.thread_id<>'' LIMIT 1""", (team_id, thread_id, thread_id)).fetchone()
                if not row:
                    raise TeamNotFound("thread not found")
                eff_thread = row["thread_id"]
            elif not db.execute("SELECT 1 FROM events WHERE run_id=? AND (id=? OR thread_id=?)",
                                (team_id, thread_id, thread_id)).fetchone():
                raise TeamNotFound("thread not found")
        if assignment_id is not None and not db.execute(
                "SELECT 1 FROM assignments WHERE run_id=? AND id=?",
                (team_id, assignment_id)).fetchone():
            raise TeamNotFound("assignment not found")
        event_id = uuid.uuid4().hex
        eff_thread = eff_thread or event_id
        db.execute(
            """INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created,visibility)
               VALUES(?,?,'message',?,?,?,?,?,?,?)""",
            (event_id, team_id, run["lead"], recipient, eff_thread, assignment_id, trimmed, now, visibility),
        )
        if recipient is not None:
            db.execute("INSERT INTO deliveries(event_id,recipient) VALUES(?,?)", (event_id, recipient))
        seq = db.execute("SELECT seq FROM events WHERE id=?", (event_id,)).fetchone()[0]
        db.execute("UPDATE runs SET updated=? WHERE id=?", (now, team_id))
        return {"ok": True, "teamId": team_id, "eventId": event_id, "seq": seq,
                "threadId": eff_thread, "recipient": recipient, "visibility": visibility}


def team_metadata(path, show_text=False):
    try:
        with team_reader(path) as db:
            teams = [{"id": row["id"], "name": "Team " + row["id"][:8], "status": row["phase"]}
                     for row in db.execute("SELECT id,phase FROM runs ORDER BY updated DESC LIMIT 40")
                     if named(row["id"]) and named(row["phase"])]
            tasks = [{"id": row["id"], "teamId": row["run_id"],
                      "participant": row["participant_id"], "status": row["status"] or "not_started",
                      "updatedAt": row["updated"], "dependencies": json.loads(row["dependencies"])}
                     for row in db.execute("""SELECT a.id,a.run_id,a.participant_id,a.updated,a.dependencies,
                         (SELECT status FROM attempts t WHERE t.assignment_id=a.id
                          AND t.assignment_revision=a.revision ORDER BY t.updated DESC,t.id DESC LIMIT 1) AS status
                         FROM assignments a WHERE a.run_id IN
                         (SELECT id FROM runs ORDER BY updated DESC LIMIT 40)
                         ORDER BY a.updated DESC,a.id LIMIT 200""")
                     if named(row["id"]) and named(row["run_id"]) and named(row["participant_id"])]
            shared = "MAX(CASE WHEN visibility='team' THEN 1 ELSE 0 END)" if column_exists(db, "events", "visibility") else "0"
            threads = [{"id": row["thread_id"], "teamId": row["run_id"],
                        "status": "concluded" if row["concluded"] else "open",
                        "visibility": "team" if row["shared"] else "direct"}
                       for row in db.execute(f"""SELECT run_id,thread_id,
                           MAX(CASE WHEN kind='conclusion' THEN 1 ELSE 0 END) AS concluded,{shared} AS shared
                           FROM events WHERE thread_id IS NOT NULL AND kind IN ({KINDS_SQL})
                           GROUP BY run_id,thread_id ORDER BY MAX(seq) DESC LIMIT 100""", KINDS)
                       if named(row["thread_id"]) and named(row["run_id"])]
            projects = project_summaries(db)
            questions = [{"id": row["id"], "teamId": row["run_id"],
                          **({"question": row["question"]} if show_text else {})}
                         for row in db.execute("""SELECT e.id,e.run_id,substr(e.body,1,2000) AS question
                             FROM user_questions q JOIN events e ON e.id=q.event_id
                             JOIN runs r ON r.id=e.run_id AND r.closed=0
                             WHERE q.answer_event_id IS NULL AND e.kind='user_question'
                             ORDER BY e.seq DESC LIMIT 100""")
                         if named(row["id"]) and named(row["run_id"])]
    except (door.Refusal, OSError, sqlite3.Error, ValueError, TypeError):
        return False, False, [], [], [], [], []
    return True, True, teams, threads, tasks, questions, projects


def parse_after_seq(query):
    match = re.fullmatch(r"after_seq=([0-9]{1,19})", query)
    if not match:
        raise ValueError("invalid_request")
    value = int(match.group(1))
    if value > (1 << 63) - 1:
        raise ValueError("invalid_request")
    return value


def run_trace(path, run_id, after_seq=None):
    if path is None or not named(run_id):
        raise door.Refusal("run not found")
    with team_reader(path) as db:
        run = db.execute("SELECT id,phase FROM runs WHERE id=?", (run_id,)).fetchone()
        if not run or not named(run["id"]) or not named(run["phase"]):
            raise door.Refusal("run not found")
        tasks = [{"id": row["id"], "teamId": row["run_id"],
                  "participant": row["participant_id"], "status": row["status"] or "not_started",
                  "updatedAt": row["updated"], "dependencies": json.loads(row["dependencies"])}
                 for row in db.execute("""SELECT a.id,a.run_id,a.participant_id,a.updated,a.dependencies,
                     (SELECT status FROM attempts t WHERE t.assignment_id=a.id
                      AND t.assignment_revision=a.revision ORDER BY t.updated DESC,t.id DESC LIMIT 1) AS status
                     FROM assignments a WHERE a.run_id=? ORDER BY a.updated DESC,a.id LIMIT 200""", (run_id,))
                 if named(row["id"]) and named(row["run_id"]) and named(row["participant_id"])]
        visibility = "visibility" if column_exists(db, "events", "visibility") else "'direct'"
        if after_seq is None:
            rows = db.execute(f"""SELECT seq,id,kind,actor,recipient,thread_id,assignment_id,created,{visibility} AS visibility
                                 FROM events WHERE run_id=? ORDER BY seq DESC LIMIT 201""", (run_id,)).fetchall()
            truncated = len(rows) > 200
            ordered = reversed(rows[:200])
        else:
            rows = db.execute(f"""SELECT seq,id,kind,actor,recipient,thread_id,assignment_id,created,{visibility} AS visibility
                                 FROM events WHERE run_id=? AND seq>? ORDER BY seq ASC LIMIT 201""",
                              (run_id, after_seq)).fetchall()
            truncated = len(rows) > 200
            ordered = rows[:200]
        events = []
        for row in ordered:
            if not named(row["id"]) or not named(row["kind"]) or not isinstance(row["seq"], int):
                continue
            events.append({"id": row["id"], "seq": row["seq"], "kind": row["kind"],
                           "actor": row["actor"] if named(row["actor"]) else "unknown",
                           "recipient": row["recipient"] if named(row["recipient"]) else None,
                           "threadId": row["thread_id"] if named(row["thread_id"]) else None,
                           "assignmentId": row["assignment_id"] if named(row["assignment_id"]) else None,
                           "createdAt": row["created"], "source": "team",
                           "visibility": "team" if row["visibility"] == "team" else "direct"})
        has_participants = db.execute(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='participants'"
        ).fetchone()
        participants = ([row["id"] for row in db.execute(
            "SELECT id FROM participants WHERE run_id=? ORDER BY id LIMIT 100", (run_id,))
            if named(row["id"])] if has_participants else [])
        return {"runId": run["id"], "name": "Team " + run["id"][:8], "status": run["phase"],
                "source": "team", "truncated": truncated, "participants": participants,
                "tasks": tasks, "events": events}


def thread_messages(path, team, thread):
    with team_reader(path) as db:
        messages = [{"kind": row["kind"], "actor": row["actor"] if named(row["actor"]) else "unknown",
                     "body": row["body"]} for row in db.execute(f"""SELECT kind,actor,substr(body,1,2000) AS body
                      FROM events WHERE run_id=? AND thread_id=? AND kind IN ({KINDS_SQL})
                      ORDER BY seq DESC LIMIT 40""", (team, thread, *KINDS))]
    if not messages:
        raise door.Refusal("thread not found")
    return {"id": thread, "teamId": team, "messages": messages[::-1]}


def issue_console_key(db, name, profiles, public_profiles, expiry):
    key = door.issue(db, name, profiles, public_profiles)
    pid = key.removeprefix("relay_").split(".", 1)[0]
    db.execute("INSERT INTO key_expiry VALUES(?,?)", (pid, expiry))
    return {"name": name, "key": key, "profiles": sorted(profiles), "expiresAt": expiry, "revision": door.fingerprint(pid)}


class ConsoleState:
    def __init__(self, inbox, local, team_db=None, show_text=False, keys_write=False, job_deny=False, team_write=False):
        self.inbox, self.local, self.team_db = inbox, local, team_db
        self.show_text = show_text
        self.keys_write, self.job_deny, self.team_write = keys_write, job_deny, team_write
        self.bootstrap = secrets.token_urlsafe(24)
        self.bootstrap_until = time.monotonic() + BOOT_TTL
        self.attempts = 0
        self.session = None

    def exchange(self, code):
        self.attempts += 1
        if (not isinstance(code, str) or self.attempts > MAX_LOGIN_ATTEMPTS or not self.bootstrap
                or time.monotonic() >= self.bootstrap_until
                or not hmac.compare_digest(code.encode(), self.bootstrap.encode())):
            return None
        self.bootstrap = None
        self.session = (secrets.token_urlsafe(32), secrets.token_urlsafe(32), time.monotonic() + SESSION_TTL)
        return self.session

    @contextlib.contextmanager
    def database(self, root, *, write=False):
        door.private_state(root)
        path = root / "lab.sqlite3"
        if not path.is_file():
            raise door.Refusal("start the disposable lab first")
        with contextlib.closing(sqlite3.connect(path.resolve().as_uri() + ("?mode=rw" if write else "?mode=ro"),
                                                 uri=True, timeout=3, isolation_level=None)) as db:
            db.row_factory = sqlite3.Row
            if not write:
                db.execute("PRAGMA query_only=ON")
            yield db

    def summary(self):
        now = int(time.time())
        profiles = poll.advertised(self.inbox)
        with self.database(self.inbox) as db:
            keys = [{"name": row["name"], "profiles": json.loads(row["scopes"]), "expiresAt": row["expires"],
                     "active": row["expires"] is None or row["expires"] > now,
                     "revision": door.fingerprint(row["id"])}
                    for row in db.execute("""SELECT id,name,scopes,expires FROM keys LEFT JOIN key_expiry USING(id)
                      WHERE active=1 AND name IS NOT NULL
                      ORDER BY (expires IS NULL OR expires>?) DESC,name LIMIT 100""", (now,))]
            inbox = self.jobs(db, now, "inbox")
        with self.database(self.local) as db:
            local = self.jobs(db, now, "local")
        local_ids = {j["id"] for j in local}
        jobs = local + [job for job in inbox if job["id"] not in local_ids]
        board, conversations, teams, threads, tasks, questions, projects = team_metadata(self.team_db, self.show_text)
        return {"capabilities": {"teamBoard": board, "conversations": conversations, "keys": True,
                                 "doorway": True, "approval": False, "keysWrite": self.keys_write, "jobDeny": self.job_deny,
                                 "conversationText": conversations and self.show_text, "teamWrite": board and self.team_write}, "teams": teams,
                "conversations": threads, "projects": projects, "tasks": tasks, "questions": questions, "keys": keys, "jobs": jobs, "profiles": sorted(profiles)}

    @staticmethod
    def jobs(db, now, source):
        return [{"id": row["id"], "profile": row["profile"], "status": door.status(row, now)["status"],
                 "expiresAt": row["expires"], "source": source}
                for row in db.execute("""SELECT id,profile,status,expires FROM jobs
                    ORDER BY (status='pending' AND expires>?) DESC,created DESC,id LIMIT 100""",
                    (now,))]

    def mutate(self, path, data):
        if path == "/decisions/resolve":
            return resolve_decision(self.team_db, data)
        if path == "/messages":
            return send_team_message(self.team_db, data)
        if path == "/jobs/deny":
            if set(data) != {"id"} or not named(data["id"]):
                raise ValueError
            with self.database(self.local, write=True) as db:
                door.deny(db, data["id"], int(time.time()))
            return {"ok": True}
        needed = {"/keys": {"name", "profiles", "ttlSeconds"},
                  "/keys/replace": {"name", "revision", "ttlSeconds"}, "/keys/revoke": {"name", "revision"}}[path]
        if set(data) != needed or not named(data["name"]):
            raise ValueError
        name = data["name"]
        with self.database(self.inbox, write=True) as db, door.transaction(db):
            row = db.execute("SELECT id,scopes FROM keys WHERE name=? AND active=1", (name,)).fetchone()
            if path in ("/keys/replace", "/keys/revoke"):
                revision = data["revision"]
                if (not isinstance(revision, str) or not re.fullmatch(r"[a-f0-9]{64}", revision)):
                    raise ValueError
                if row is None or not hmac.compare_digest(door.fingerprint(row["id"]), revision):
                    raise door.Refusal("connector revision changed")
            if path == "/keys/revoke":
                door.revoke(db, name)
                return {"ok": True}
            ttl = data["ttlSeconds"]
            if type(ttl) is not int or not TTL_MIN <= ttl <= TTL_MAX:
                raise ValueError
            visible = poll.advertised(self.inbox)
            if path == "/keys/replace":
                if row is None:
                    raise door.Refusal("unknown connector")
                profiles = json.loads(row["scopes"])
                door.revoke(db, name)
            else:
                profiles = data["profiles"]
                if row is not None:
                    raise door.Refusal("connector already exists")
            if (not isinstance(profiles, list) or not profiles or len(profiles) > len(visible)
                    or any(not named(p) or p not in visible for p in profiles) or len(set(profiles)) != len(profiles)):
                raise ValueError
            return issue_console_key(db, name, profiles, visible, int(time.time()) + ttl)


class Console(door.Doorway):
    def respond(self, code, body=None, *, raw=None, mime="application/json", cookie=None):
        data = door.encode(body) if body is not None else (raw or b"")
        self.send_response(code)
        self.send_header("Content-Type", mime + "; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header("Cross-Origin-Resource-Policy", "same-origin")
        self.send_header("X-Frame-Options", "DENY")
        self.send_header("Content-Security-Policy", "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; form-action 'none'; base-uri 'none'")
        if cookie is not None:
            self.send_header("Set-Cookie", COOKIE + "=" + cookie + "; HttpOnly; SameSite=Strict; Path=/api/console/; Max-Age=" + str(SESSION_TTL if cookie else 0))
        self.end_headers()
        self.wfile.write(data)

    def same_origin(self, mutation=False):
        origin = self.headers.get_all("Origin")
        fetch = self.headers.get_all("Sec-Fetch-Site")
        if self.headers.get_all("Host") != [self.server.authority]:
            return False
        return ((origin is None or origin == ["http://" + self.server.authority])
                and (fetch is None or fetch in (["same-origin"], ["none"]))
                and (not mutation or origin == ["http://" + self.server.authority]))

    def session(self, mutation=False):
        sessions = self.server.state.session
        if not sessions or time.monotonic() >= sessions[2]:
            return None
        values = self.headers.get_all("Cookie") or []
        try:
            jar = SimpleCookie()
            if len(values) != 1 or len(re.findall(r"(?:^|;)\s*" + COOKIE + r"\s*=", values[0])) != 1:
                return None
            jar.load(values[0])
            if COOKIE not in jar or not hmac.compare_digest(jar[COOKIE].value.encode(), sessions[0].encode()):
                return None
        except (CookieError, UnicodeError):
            return None
        if mutation:
            csrf = self.headers.get_all("X-Console-CSRF")
            if not csrf or len(csrf) != 1 or not hmac.compare_digest(csrf[0].encode(), sessions[1].encode()):
                return None
        return sessions

    def payload(self):
        lengths = self.headers.get_all("Content-Length") or []
        if (self.headers.get_all("Transfer-Encoding") is not None
                or len(lengths) != 1 or not re.fullmatch(r"[1-9][0-9]{0,3}", lengths[0])
                or self.headers.get_all("Content-Type") != ["application/json"]):
            raise ValueError
        n = int(lengths[0])
        if n > door.MAX_BODY:
            raise ValueError
        raw = self.rfile.read(n)
        if len(raw) != n:
            raise ValueError
        data = json.loads(raw, object_pairs_hook=door.only_items, parse_constant=door.reject_constant)
        if not isinstance(data, dict):
            raise ValueError
        return data

    def fail(self, status, code):
        return self.respond(status, {"error": code})

    def do_GET(self):
        if not self.same_origin():
            return self.fail(403, "origin_not_allowed")
        if self.path in STATIC:
            name, mime = STATIC[self.path]
            try:
                return self.respond(200, raw=(ASSETS / name).read_bytes(), mime=mime)
            except OSError:
                return self.fail(404, "asset_not_installed")
        route, sep, query = self.path.partition("?")
        thread = None if sep else re.fullmatch(API + r"/conversations/([A-Za-z0-9_-]{1,64})/([A-Za-z0-9_-]{1,64})", route)
        trace = re.fullmatch(API + r"/trace/([A-Za-z0-9_-]{1,64})", route)
        if self.path not in (API + "/session", API + "/summary") and not thread and not trace:
            return self.fail(404, "not_found")
        session = self.session()
        if not session:
            return self.fail(401, "session_required")
        if self.path == API + "/session":
            return self.respond(200, {"csrf": session[1]})
        if thread:
            if not self.server.state.show_text:
                return self.fail(403, "conversation_text_disabled")
            try:
                return self.respond(200, thread_messages(self.server.state.team_db, *thread.groups()))
            except door.Refusal:
                return self.fail(404, "not_found")
            except (OSError, ValueError, sqlite3.Error):
                return self.fail(503, "lab_unavailable")
        if trace:
            try:
                after_seq = parse_after_seq(query) if sep else None
            except ValueError:
                return self.fail(400, "invalid_request")
            try:
                return self.respond(200, run_trace(self.server.state.team_db, trace.group(1), after_seq=after_seq))
            except door.Refusal:
                return self.fail(404, "not_found")
            except (OSError, ValueError, sqlite3.Error, TypeError):
                return self.fail(503, "lab_unavailable")
        try:
            return self.respond(200, self.server.state.summary())
        except (OSError, ValueError, sqlite3.Error, door.Refusal, RecursionError):
            return self.fail(503, "lab_unavailable")

    def do_POST(self):
        if not self.same_origin(mutation=True):
            return self.fail(403, "origin_not_allowed")
        path = self.path.removeprefix(API)
        if self.path == API + "/session":
            try:
                data = self.payload()
                if set(data) != {"code"}:
                    raise ValueError
            except (ValueError, OSError, RecursionError):
                return self.fail(400, "invalid_request")
            session = self.server.state.exchange(data["code"])
            return self.respond(200, {"csrf": session[1]}, cookie=session[0]) if session else self.fail(401, "invalid_or_expired_code")
        if self.path not in [API + p for p in ("/keys", "/keys/replace", "/keys/revoke", "/jobs/deny", "/decisions/resolve", "/messages")]:
            return self.fail(404, "not_found")
        if not self.session(mutation=True):
            return self.fail(403, "session_or_csrf_required")
        if (path == "/jobs/deny" and not self.server.state.job_deny
                or path.startswith("/keys") and not self.server.state.keys_write
                or path in ("/decisions/resolve", "/messages") and not self.server.state.team_write):
            return self.fail(403, "mutation_disabled")
        try:
            return self.respond(200, self.server.state.mutate(path, self.payload()))
        except (ValueError, RecursionError):
            return self.fail(400, "invalid_request")
        except TeamNotFound:
            return self.fail(404, "not_found")
        except door.Refusal:
            return self.fail(409, "operation_not_available")
        except (OSError, sqlite3.Error):
            return self.fail(503, "lab_unavailable")

    def do_DELETE(self):
        if self.path != API + "/session":
            return self.fail(404, "not_found")
        if not self.same_origin(mutation=True) or not self.session(mutation=True):
            return self.fail(403, "session_or_csrf_required")
        self.server.state.session = None
        return self.respond(200, {"ok": True}, cookie="")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--inbox-state", type=Path, required=True)
    parser.add_argument("--local-state", type=Path, required=True)
    parser.add_argument("--port", type=int, default=43130)
    parser.add_argument("--team-db", type=Path)
    parser.add_argument("--show-conversation-text", action="store_true")
    parser.add_argument("--allow-key-management", action="store_true")
    parser.add_argument("--allow-job-denial", action="store_true")
    parser.add_argument("--allow-team-writes", action="store_true")
    args = parser.parse_args()
    os.umask(0o077)
    try:
        if not sys.stdout.isatty():
            raise door.Refusal("start the console manually in a private terminal")
        for root in (args.inbox_state, args.local_state):
            if not root.is_dir() or not (root / "lab.sqlite3").is_file():
                raise door.Refusal("use initialized disposable lab state directories")
            door.private_state(root)
        if args.inbox_state.samefile(args.local_state):
            raise door.Refusal("inbox and local state must be separate")
        if args.show_conversation_text and args.team_db is None:
            raise door.Refusal("conversation text requires an explicitly selected team database")
        if args.allow_team_writes and args.team_db is None:
            raise door.Refusal("team writes require an explicitly selected team database")
        if args.team_db:
            with team_reader(args.team_db):
                pass
        with door.DoorwayServer(("127.0.0.1", args.port), Console) as server:
            server.authority = f"127.0.0.1:{server.server_port}"
            server.state = ConsoleState(args.inbox_state, args.local_state, args.team_db, args.show_conversation_text, args.allow_key_management, args.allow_job_denial, args.allow_team_writes)
            print(f"http://{server.authority}/console/\nOne-time code: {server.state.bootstrap}", flush=True)
            server.serve_forever()
    except (OSError, ValueError, sqlite3.Error, door.Refusal) as exc:
        parser.exit(1, str(exc) + "\n")
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
