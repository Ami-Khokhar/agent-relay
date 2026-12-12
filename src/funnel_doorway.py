"""Opt-in, scoped Agent Relay MCP doorway. No Relay owner routes are served."""
import argparse
import contextlib
import fcntl
import hashlib
import hmac
import json
import os
import re
import secrets
import sqlite3
import socket
import threading
import time
from http.client import HTTPException
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from urllib import request
from urllib.error import HTTPError, URLError

MAX_BODY = 8192
MAX_PENDING = 3
MAX_HISTORY = 4096
MAX_STORED_JOBS = 8192
MAX_LOCAL_PROFILES = 100
MAX_CALLS = 30
TTL = 900
PROTOCOL = "2025-06-18"
SUPPORTED_PROTOCOLS = (PROTOCOL,)
FUNNEL_HOST = re.compile(r"(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.){2}ts\.net\Z")
NAME = re.compile(r"[A-Za-z0-9_-]{1,64}\Z")
TERMINAL = {"completed", "failed", "cancelled", "timed_out"}
STATES = {"queued", "running"} | TERMINAL


class Refusal(Exception):
    pass

# Exact, pre-enqueue responses from the local owner API. Do not infer refusal
# merely from HTTP class; a changed endpoint or an interrupted reply is unknown.
ADMISSION_REFUSALS = {
    (400, "doorway_policy_mismatch"), (400, "cwd_not_allowed"), (400, "cwd_required"), (400, "input_required"),
    (400, "invalid_cwd"), (400, "invalid_input"), (400, "read_only_unsupported"),
    (401, "unauthorized"), (404, "unknown_agent"),
    (413, "command_input_too_large"),
}


class RelayTaskNotFound(Refusal):
    """The local owner API no longer has this task record."""


class RelayAdmissionRefusal(Refusal):
    def __init__(self, code):
        super().__init__(f"local Relay refused the job ({code}); no task was submitted")



def encode(data):
    return json.dumps(data, sort_keys=True, separators=(",", ":")).encode()


def fingerprint(data):
    return hashlib.sha256(encode(data)).hexdigest()


def connect(path):
    db = sqlite3.connect(path, isolation_level=None, timeout=3)
    db.row_factory = sqlite3.Row
    db.executescript("""
        CREATE TABLE IF NOT EXISTS keys (
          id TEXT PRIMARY KEY, name TEXT UNIQUE, digest TEXT UNIQUE,
          scopes TEXT NOT NULL, active INTEGER NOT NULL DEFAULT 1,
          window INTEGER NOT NULL DEFAULT 0, count INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS jobs (
          id TEXT PRIMARY KEY, principal TEXT NOT NULL, profile TEXT NOT NULL,
          request_id TEXT NOT NULL, config_hash TEXT NOT NULL, created INTEGER NOT NULL,
          expires INTEGER NOT NULL, status TEXT NOT NULL, relay_id TEXT,
          UNIQUE(principal, request_id)
        );
        CREATE TABLE IF NOT EXISTS task_grants (
          principal TEXT, profile TEXT, digest TEXT NOT NULL, PRIMARY KEY(principal,profile));
        CREATE TABLE IF NOT EXISTS screening (
          job TEXT PRIMARY KEY, task TEXT NOT NULL, verdict TEXT);
        CREATE TABLE IF NOT EXISTS events (id INTEGER PRIMARY KEY, at INTEGER NOT NULL,
          kind TEXT NOT NULL, principal TEXT, job TEXT, detail TEXT NOT NULL DEFAULT '');
        CREATE TRIGGER IF NOT EXISTS job_outcomes AFTER UPDATE OF status ON jobs
        WHEN NEW.status != OLD.status AND NEW.status != 'claimed'
        BEGIN
          INSERT INTO events(at,kind,principal,job,detail)
          VALUES(strftime('%s','now'),'outcome',NEW.principal,NEW.id,NEW.status);
        END;
    """)
    # Additive migration for existing private databases.
    db.execute("BEGIN IMMEDIATE")
    for table, columns in (("keys", {"created": "INTEGER NOT NULL DEFAULT 0", "expires": "INTEGER", "last_used": "INTEGER"}),
                           ("jobs", {"archived": "INTEGER NOT NULL DEFAULT 0"})):
        existing = {r[1] for r in db.execute(f"PRAGMA table_info({table})")}
        for name, declaration in columns.items():
            if name not in existing:
                db.execute(f"ALTER TABLE {table} ADD COLUMN {name} {declaration}")
    now = int(time.time())
    db.execute("UPDATE keys SET created=?, expires=? WHERE created=0 AND expires IS NULL",
               (now, now + 90 * 86400))
    db.commit()
    return db


def private_state(root):
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    for file in (root, root / "profiles.json", root / "doorway.sqlite3"):
        if file.is_symlink() or (file.exists() and
                (file.stat().st_uid != os.getuid() or file.stat().st_mode & 0o077)):
            raise Refusal("state must be owner-only and not a symlink")


def profiles_at(root, *, isolated=False):
    path = root / "profiles.json"
    if not path.exists():
        return {}
    try:
        if path.stat().st_size > 65536:
            raise ValueError
        data = json.loads(path.read_text())
        if not isinstance(data, dict) or len(data) > MAX_LOCAL_PROFILES:
            raise ValueError
        for key, p in data.items():
            if not NAME.fullmatch(key) or not isinstance(p, dict):
                raise ValueError
            if "doorwayPin" in p and (
                    not isinstance(p["doorwayPin"], str)
                    or not re.fullmatch(r"[0-9a-f]{64}", p["doorwayPin"])
                    or p.get("cwd") == "/"):
                raise ValueError
            if not all(isinstance(x, str) and x.strip() for x in p.values()):
                raise ValueError
            if "mode" in p:
                if (set(p) != {"agentId", "cwd", "doorwayPin", "mode", "policy"}
                        or p["mode"] not in {"manual", "auto"} or len(p["policy"]) > 1024):
                    raise ValueError
            elif set(p) - {"doorwayPin"} != {"agentId", "cwd", "input"}:
                raise ValueError
            if not NAME.fullmatch(p["agentId"]) or not Path(p["cwd"]).is_absolute():
                raise ValueError
            if len(p.get("input", "")) > 4096 or len(p["cwd"]) > 1024:
                raise ValueError
        if isolated:
            return {k: v for k, v in data.items() if "doorwayPin" in v}
        return data
    except (ValueError, UnicodeError) as exc:
        raise Refusal("invalid private profiles.json") from exc


@contextlib.contextmanager
def transaction(db):
    db.execute("BEGIN IMMEDIATE")
    try:
        yield
    except BaseException:
        db.rollback()
        raise
    else:
        db.commit()


def grant_tasks(db, principal, scopes, profiles):
    # Reusing an alias must never upgrade an existing key to open-ended work.
    db.executemany("INSERT INTO task_grants VALUES(?,?,?)",
                   [(principal, alias, fingerprint(profiles[alias]))
                    for alias in set(scopes) if "mode" in profiles[alias]])


def issue(db, name, scopes, profiles, now=None, ttl=90 * 86400):
    if not NAME.fullmatch(name) or not scopes or any(scope not in profiles for scope in scopes):
        raise Refusal("invalid connector name or profile scope")
    now = int(time.time()) if now is None else now
    if not isinstance(ttl, int) or not 60 <= ttl <= 366 * 86400:
        raise Refusal("credential lifetime must be 60 seconds to 366 days")
    secret = secrets.token_urlsafe(32)
    principal = secrets.token_hex(16)
    with transaction(db):
        if db.execute("SELECT count(*) FROM keys").fetchone()[0] >= 256:
            raise Refusal("connector history limit")
        db.execute("INSERT INTO keys(id,name,digest,scopes,created,expires) VALUES(?,?,?,?,?,?)",
                   (principal, name, hashlib.sha256(secret.encode()).hexdigest(), json.dumps(sorted(set(scopes))), now, now + ttl))
        grant_tasks(db, principal, scopes, profiles)
        db.execute("INSERT INTO events(at,kind,principal,detail) VALUES(?,?,?,?)", (now, "key_issued", principal, ""))
    return "relay_" + principal + "." + secret


def revoke(db, name):
    with transaction(db):
        row = db.execute("SELECT id FROM keys WHERE name=? AND active=1", (name,)).fetchone()
        if row is None:
            raise Refusal("unknown connector")
        db.execute("UPDATE keys SET active=0, name=NULL WHERE id=?", (row["id"],))
        db.execute("INSERT INTO events(at,kind,principal,detail) VALUES(?,?,?,?)", (int(time.time()), "key_revoked", row["id"], ""))


def rotate(db, name, scopes, profiles, now, ttl):
    if not NAME.fullmatch(name) or not scopes or any(scope not in profiles for scope in scopes):
        raise Refusal("invalid connector name or profile scope")
    if not isinstance(ttl, int) or not 60 <= ttl <= 366 * 86400:
        raise Refusal("credential lifetime must be 60 seconds to 366 days")
    secret, principal = secrets.token_urlsafe(32), secrets.token_hex(16)
    with transaction(db):
        old = db.execute("SELECT id FROM keys WHERE name=? AND active=1", (name,)).fetchone()
        if old is None:
            raise Refusal("unknown connector")
        db.execute("UPDATE keys SET active=0,name=NULL WHERE id=?", (old["id"],))
        if db.execute("SELECT count(*) FROM keys").fetchone()[0] >= 256:
            raise Refusal("connector history limit")
        db.execute("INSERT INTO keys(id,name,digest,scopes,created,expires) VALUES(?,?,?,?,?,?)",
                   (principal,name,hashlib.sha256(secret.encode()).hexdigest(),json.dumps(sorted(set(scopes))),now,now+ttl))
        grant_tasks(db, principal, scopes, profiles)
        db.execute("INSERT INTO events(at,kind,principal,detail) VALUES(?,?,?,?)", (now,"key_rotated",principal,""))
        db.execute("INSERT INTO events(at,kind,principal,detail) VALUES(?,?,?,?)", (now,"key_revoked",old["id"],"rotated"))
    return "relay_" + principal + "." + secret


def archive(db, job, now=None):
    now = int(time.time()) if now is None else now
    with transaction(db):
        changed = db.execute("""UPDATE jobs SET archived=1 WHERE id=? AND archived=0 AND
            ((status='pending' AND expires<=?) OR status IN
             ('completed','failed','cancelled','timed_out','denied','refused','status_unavailable'))""",
                             (job, now)).rowcount
        if not changed:
            raise Refusal("job cannot be archived")
        db.execute("UPDATE screening SET task='' WHERE job=?", (job,))
        db.execute("INSERT INTO events(at,kind,job) VALUES(?,?,?)", (now, "job_archived", job))


def authenticate(db, header, now):
    m = re.fullmatch(r"Bearer relay_([a-f0-9]{32})\.([A-Za-z0-9_-]{43})", header or "")
    if not m:
        raise Refusal("unauthorized")
    principal, secret = m.groups()
    digest = hashlib.sha256(secret.encode()).hexdigest()
    expired = False
    with transaction(db):
        row = db.execute("SELECT * FROM keys WHERE id=? AND active=1", (principal,)).fetchone()
        if row is None or not hmac.compare_digest(digest, row["digest"]):
            raise Refusal("unauthorized")
        if row["expires"] is not None and row["expires"] <= now:
            db.execute("UPDATE keys SET active=0 WHERE id=?", (principal,))
            db.execute("INSERT INTO events(at,kind,principal,detail) VALUES(?,?,?,?)", (now,"key_expired",principal,""))
            expired = True
        else:
            slot = now // 60
            count = row["count"] if slot == row["window"] else 0
            if count >= MAX_CALLS:
                raise Refusal("rate_limited")
            db.execute("UPDATE keys SET window=?,count=?,last_used=? WHERE id=?", (slot, count + 1, now, principal))
    if expired:
        raise Refusal("unauthorized")
    return principal


def scoped(db, principal, profiles, now=None):
    row = db.execute("SELECT scopes,expires FROM keys WHERE id=? AND active=1", (principal,)).fetchone()
    if row is None:
        raise Refusal("unauthorized")
    if row["expires"] is not None and row["expires"] <= (int(time.time()) if now is None else now):
        raise Refusal("unauthorized")
    grants = dict(db.execute("SELECT profile,digest FROM task_grants WHERE principal=?", (principal,)))
    return {alias for alias in set(json.loads(row["scopes"])) & profiles.keys()
            if ("mode" not in profiles[alias] and alias not in grants)
            or grants.get(alias) == fingerprint(profiles[alias])}


def status(row, now):
    state = row["status"]
    if state == "pending" and row["expires"] <= now:
        state = "expired"
    # This is the entire public response. No local Relay task id, labels, cwd,
    # payload, stderr, outputs, agent identity, or session handle.
    return {"jobId": row["id"], "status": state}


def dispatch_tool(db, principal, profiles, name, args, now=None):
    if not isinstance(args, dict):
        raise Refusal("invalid_arguments")
    with transaction(db):
        now = int(time.time()) if now is None else now
        pool = scoped(db, principal, profiles, now)
        if name == "list_profiles" and not args:
            return {"profiles": sorted(pool)}
        free = name == "submit_task"
        if name in {"submit_job", "submit_task"}:
            if set(args) != ({"profile", "requestId", "task"} if free else {"profile", "requestId"}):
                raise Refusal("invalid_arguments")
            task = args.get("task")
            if free and (not isinstance(task, str) or not task.strip() or len(task) > 4096
                         or "\0" in task or any(0xd800 <= ord(c) <= 0xdfff for c in task)):
                raise Refusal("invalid_arguments")
            profile, rid = args["profile"], args["requestId"]
            if not isinstance(profile, str) or profile not in pool:
                raise Refusal("profile_not_allowed")
            if not isinstance(rid, str) or not NAME.fullmatch(rid):
                raise Refusal("invalid_request_id")
            if free != ("mode" in profiles[profile]):
                raise Refusal("profile_not_allowed")
            digest = fingerprint([profiles[profile], task] if free else profiles[profile])
            old = db.execute("SELECT * FROM jobs WHERE principal=? AND request_id=?",
                             (principal, rid)).fetchone()
            if old:
                if old["profile"] != profile or old["config_hash"] != digest:
                    raise Refusal("request_id_conflict")
                if old["archived"]:
                    raise Refusal("request_id_archived")
                return status(old, now)
            if free and db.execute("""SELECT count(*) FROM screening JOIN jobs ON job=id
                    WHERE principal=? AND created>?""", (principal, now - 86400)).fetchone()[0] >= 10:
                raise Refusal("job_limit")
            history = db.execute("SELECT count(*) FROM jobs WHERE principal=? AND archived=0", (principal,)).fetchone()[0]
            if history >= MAX_HISTORY:
                raise Refusal("history_limit")
            stored = db.execute("SELECT count(*) FROM jobs WHERE principal=?", (principal,)).fetchone()[0]
            if stored >= MAX_STORED_JOBS:
                raise Refusal("storage_limit")
            count = db.execute("""
                SELECT count(*) FROM jobs WHERE principal=?
                AND ((status='pending' AND expires>?) OR status IN ('claimed','submitted','queued','running'))
                """, (principal, now)).fetchone()[0]
            if count >= MAX_PENDING:
                raise Refusal("job_limit")
            deadline = now + TTL
            job = secrets.token_hex(16)
            db.execute("INSERT INTO jobs(id,principal,profile,request_id,config_hash,created,expires,status,relay_id) VALUES(?,?,?,?,?,?,?,'pending',NULL)",
                       (job, principal, profile, rid, digest, now, deadline))
            db.execute("INSERT INTO events(at,kind,principal,job,detail) VALUES(?,?,?,?,?)", (now,"job_requested",principal,job,""))
            if free:
                db.execute("INSERT INTO screening(job,task) VALUES(?,?)", (job, task))
            return {"jobId": job, "status": "pending"}
        if name == "job_status" and set(args) == {"jobId"} and isinstance(args["jobId"], str):
            row = db.execute("SELECT * FROM jobs WHERE id=? AND principal=?", (args["jobId"], principal)).fetchone()
            if row and not row["archived"] and row["profile"] in pool:
                return status(row, now)
            raise Refusal("unknown_job")
        if name not in {"list_profiles", "submit_job", "submit_task", "job_status"}:
            raise Refusal("tool_not_allowed")
        raise Refusal("invalid_arguments")


def approval_view(row, profile, auto_root=None):
    effective = {"agentId": profile["agentId"], "cwd": profile["cwd"], "input": profile["input"],
                 "readOnly": True, "requestId": "doorway-" + row["id"]}
    if "doorwayPin" in profile:
        effective["doorwayPin"] = profile["doorwayPin"]
        effective["doorwayAuto"] = auto_root is not None
        if auto_root is not None:
            effective["doorwayState"] = str(auto_root.resolve(strict=True))
    # Job ID and connector identity bind the exact effective payload to one request.
    digest = fingerprint([row["id"], row["principal"], row["profile"], row["request_id"], effective])
    return effective, digest


def inspect_job(db, profiles, job, now, *, auto_root=None):
    row = db.execute("SELECT * FROM jobs WHERE id=?", (job,)).fetchone()
    if not row:
        raise Refusal("unknown_job")
    if row["status"] != "pending" or row["expires"] <= now:
        raise Refusal("job_not_pending")
    if row["profile"] not in scoped(db, row["principal"], profiles, now):
        raise Refusal("profile_not_allowed")
    profile = profiles[row["profile"]]
    if "mode" in profile:
        task = db.execute("SELECT task FROM screening WHERE job=?", (job,)).fetchone()
        if not task or fingerprint([profile, task[0]]) != row["config_hash"]:
            raise Refusal("profile_changed")
        profile = dict(profile, input=task[0])
    elif fingerprint(profile) != row["config_hash"]:
        raise Refusal("profile_changed")
    return row, approval_view(row, profile, auto_root)


def approve(db, profiles, job, digest, relay, now=None, *, auto_root=None):
    if re.fullmatch(r"[a-f0-9]{64}", digest) is None:
        raise Refusal("invalid approval digest")
    with transaction(db):
        now = int(time.time()) if now is None else now
        row, (effective, expected) = inspect_job(db, profiles, job, now, auto_root=auto_root)
        if not hmac.compare_digest(digest, expected):
            raise Refusal("approval_code_mismatch")
        profile = profiles[row["profile"]]
        if "mode" in profile:
            verdict = db.execute("SELECT verdict FROM screening WHERE job=?", (job,)).fetchone()[0]
            if verdict not in {"allow", "review", "escalate"}:
                raise Refusal("assessment_required")
            if auto_root is not None:
                if profile["mode"] != "auto" or verdict != "allow":
                    raise Refusal("manual_approval_required")
        elif auto_root is not None:
            raise Refusal("manual_approval_required")
        db.execute("UPDATE jobs SET status='claimed' WHERE id=?", (job,))
        db.execute("INSERT INTO events(at,kind,principal,job,detail) VALUES(?,?,?,?,?)", (now, "auto_granted" if auto_root is not None else "approval_granted", row["principal"], job, ""))
    # Claim is the authorization point. A revoke serialized before it wins.
    # No replay is permitted after claiming, including after a lost reply.
    try:
        path = "/v1/doorway-tasks" if "doorwayPin" in effective else "/v1/tasks"
        result = relay("POST", path, effective)
    except RelayAdmissionRefusal:
        db.execute("UPDATE jobs SET status='refused' WHERE id=? AND status='claimed'", (job,))
        raise
    relay_id = result.get("taskId") or result.get("id")
    if not isinstance(relay_id, str) or not NAME.fullmatch(relay_id):
        raise Refusal("unknown_dispatch_result; claim retained")
    reported = result.get("status")
    state = reported if isinstance(reported, str) and reported in STATES else "submitted"
    db.execute("UPDATE jobs SET status=?,relay_id=? WHERE id=? AND status='claimed'", (state, relay_id, job))


def deny(db, job, now):
    changed = db.execute("UPDATE jobs SET status='denied' WHERE id=? AND status='pending' AND expires>?",
                         (job, now)).rowcount
    if not changed:
        raise Refusal("job_not_pending")


@contextlib.contextmanager
def owner_dispatch_lock(root):
    """A local, crash-released lock shared by approve and resolve-unknown."""
    path = root / "owner-dispatch.lock"
    fd = os.open(path, os.O_CREAT | os.O_NOFOLLOW | os.O_RDWR, 0o600)
    try:
        info = os.fstat(fd)
        if info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise Refusal("owner dispatch lock must be owner-only")
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as exc:
            raise Refusal("owner dispatch is active; try again after it finishes") from exc
        yield
    finally:
        os.close(fd)


def route_next(db, root, relay, screen, key):
    """Run under the owner lock. Reserve before sending text, never retry after a crash."""
    with transaction(db):
        now = int(time.time())
        profiles = profiles_at(root)
        for entry in db.execute("""SELECT job FROM screening JOIN jobs ON id=job
                WHERE verdict IS NULL AND status='pending' AND expires>? ORDER BY created""", (now,)):
            job = entry[0]
            try:
                row, (payload, digest) = inspect_job(db, profiles, job, now, auto_root=root)
            except Refusal:
                continue
            profile = profiles[row["profile"]]
            db.execute("UPDATE screening SET verdict='hold' WHERE job=?", (job,))
            db.execute("INSERT INTO events(at,kind,job) VALUES(?,?,?)", (now, "screen_started", job))
            break
        else:
            return
    verdict = screen(payload["input"], profile["policy"], key)
    if verdict not in ("allow", "deny", "review", "escalate", "hold"):
        verdict = "hold"
    with transaction(db):
        now = int(time.time())
        try:
            inspect_job(db, profiles_at(root), job, now)
        except Refusal:
            verdict = "hold"
        db.execute("UPDATE screening SET verdict=? WHERE job=?", (verdict, job))
        db.execute("INSERT INTO events(at,kind,job,detail) VALUES(?,?,?,?)",
                   (now, "screened", job, verdict))
        if verdict == "deny":
            deny(db, job, now)
    if verdict == "allow" and profile["mode"] == "auto":
        try:
            approve(db, profiles_at(root), job, digest, relay, auto_root=root)
        except (Refusal, OSError):
            # A concurrent revocation, refusal or ambiguous send never triggers a retry.
            db.execute("INSERT INTO events(at,kind,job) VALUES(?,?,?)",
                       (int(time.time()), "auto_stopped", job))


def refresh_status(db, job, relay):
    row = db.execute("SELECT relay_id,status FROM jobs WHERE id=?", (job,)).fetchone()
    if not row or not row["relay_id"]:
        raise Refusal("job has no Relay task id")
    if row["status"] in TERMINAL or row["status"] == "status_unavailable":
        return
    try:
        result = relay("GET", "/v1/tasks/" + row["relay_id"])
    except RelayTaskNotFound:
        state = "status_unavailable"
    else:
        state = result.get("status")
        if not isinstance(state, str) or state not in STATES:
            raise Refusal("unknown Relay status")
    if state == "queued":
        predecessors = ("submitted",)
    elif state == "running":
        predecessors = ("submitted", "queued")
    else:
        predecessors = ("submitted", "queued", "running")
    # A late poll response cannot replace a higher state or any terminal result.
    placeholders = ",".join("?" for _ in predecessors)
    db.execute(f"UPDATE jobs SET status=? WHERE id=? AND relay_id=? AND status IN ({placeholders})",
                         (state, job, row["relay_id"], *predecessors))



def resolve_unknown(db, job):
    if not db.execute("UPDATE jobs SET status='dispatch_unknown' WHERE id=? AND status='claimed'",
                      (job,)).rowcount:
        raise Refusal("job is not an unresolved claim")


def only_items(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate field")
        result[key] = value
    return result


def reject_constant(_value):
    raise ValueError("not a JSON value")


def schema(name, description, fields):
    return {"name": name, "description": description,
            "inputSchema": {"type": "object", "properties": {k: {"type": "string"} for k in fields},
                            "additionalProperties": False, "required": fields}}


TOOLS = [schema("list_profiles", "List your approved profile identifiers", []),
         schema("submit_job", "Request a fixed profile; waits for separate local owner approval", ["profile", "requestId"]),
         schema("submit_task", "Submit task text to a granted screened profile",
                ["profile", "requestId", "task"]),
         schema("job_status", "Read only your job's sanitized status", ["jobId"])]


class Doorway(BaseHTTPRequestHandler):
    server_version = "RelayDoorway"
    def version_string(self):
        return self.server_version

    def setup(self):
        super().setup()
        self.connection.settimeout(3)
        self.deadline = threading.Timer(3, self.end_exchange)
        self.deadline.daemon = True
        self.deadline.start()

    def end_exchange(self):
        with contextlib.suppress(OSError):
            self.connection.shutdown(socket.SHUT_RDWR)

    def finish(self):
        self.deadline.cancel()
        super().finish()

    def send_error(self, code, *_):
        self.close_connection = True
        self.respond(code)

    def log_message(self, *_):
        # Never log header/cookie values, payloads or local task data.
        pass

    def respond(self, code, body=None):
        payload = encode(body) if body is not None else b""
        self.send_response(code)
        if payload:
            self.send_header("Content-Type", "application/json")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Connection", "close")
        self.send_header("Content-Length", str(len(payload)))
        if code == 401:
            self.send_header("WWW-Authenticate", "Bearer")
        self.end_headers()
        self.wfile.write(payload)

    def authorize(self, header):
        self.principal = authenticate(self.server.db, header, int(time.time()))

    def invoke(self, name, args):
        return dispatch_tool(self.server.db, self.principal, self.profiles(), name, args)

    def profiles(self):
        private_state(self.server.root)
        return profiles_at(self.server.root)

    def parse_request(self):
        if not super().parse_request():
            return False
        self.close_connection = True
        hosts = self.headers.get_all("Host") or []
        if len(hosts) != 1 or hosts[0].lower() not in self.server.hosts:
            self.respond(403)
        elif self.path != "/mcp":
            self.respond(404)
        elif self.headers.get_all("Origin") is not None:
            self.respond(403)
        elif not self.server.admit(time.monotonic()):
            self.respond(429)
        else:
            auth = self.headers.get_all("Authorization") or []
            if len(auth) != 1:
                self.respond(401)
                return False
            try:
                self.authorize(auth[0])
            except Refusal as exc:
                self.respond(429 if str(exc) == "rate_limited" else 401)
            except (sqlite3.Error, OSError):
                self.respond(503)
            else:
                if self.command == "POST":
                    return True
                self.respond(405)
        return False

    def do_POST(self):
        versions = self.headers.get_all("MCP-Protocol-Version") or []
        if len(versions) > 1 or (versions and versions[0] not in SUPPORTED_PROTOCOLS):
            return self.respond(400)
        lengths = self.headers.get_all("Content-Length") or []
        if (self.headers.get_all("Transfer-Encoding") is not None or len(lengths) != 1
                or not re.fullmatch(r"[0-9]{1,10}", lengths[0])):
            return self.respond(400)
        content_types = self.headers.get_all("Content-Type") or []
        if len(content_types) != 1 or self.headers.get_content_type() != "application/json":
            return self.respond(415)
        n = int(lengths[0])
        if not 0 < n <= MAX_BODY:
            return self.respond(413)
        try:
            body = self.rfile.read(n)
            if len(body) != n:
                return self.respond(400)
            obj = json.loads(body, object_pairs_hook=only_items, parse_constant=reject_constant)
        except (ValueError, RecursionError, TimeoutError, OSError):
            return self.respond(400)
        if not isinstance(obj, dict) or obj.get("jsonrpc") != "2.0":
            return self.respond(400)
        method, ident, params = obj.get("method"), obj.get("id"), obj.get("params", {})
        if not isinstance(method, str) or not isinstance(params, dict):
            return self.respond(400)
        # Notifications get an empty acknowledgement, never a tool side effect.
        if "id" not in obj:
            return self.respond(202)
        if not isinstance(ident, (str, int)) or isinstance(ident, bool):
            return self.respond(400)
        result = {"jsonrpc": "2.0", "id": ident}
        try:
            if method == "initialize":
                offered = params.get("protocolVersion")
                if not isinstance(offered, str):
                    return self.respond(400)
                result["result"] = {"protocolVersion": PROTOCOL, "capabilities": {"tools": {}},
                                    "serverInfo": {"name": "agent-relay-doorway", "version": "0.1.0"}}
            elif method == "ping":
                result["result"] = {}
            elif method == "tools/list":
                result["result"] = {"tools": TOOLS}
            elif method == "tools/call":
                name, args = params.get("name"), params.get("arguments", {})
                if not isinstance(name, str) or not isinstance(args, dict):
                    return self.respond(400)
                value = self.invoke(name, args)
                result["result"] = {"content": [{"type": "text", "text": encode(value).decode()}]}
            else:
                result["error"] = {"code": -32601, "message": "Method not found"}
        except Refusal as exc:
            reason = str(exc)
            if reason not in {"invalid_arguments", "profile_not_allowed", "invalid_request_id",
                              "request_id_conflict", "request_id_archived", "job_limit", "history_limit", "storage_limit", "unknown_job", "tool_not_allowed", "unauthorized"}:
                return self.respond(503)
            result["result"] = {"isError": True, "content": [{"type": "text", "text": reason}]}
        except (sqlite3.Error, OSError, RecursionError):
            return self.respond(503)
        return self.respond(200, result)


class DoorwayServer(HTTPServer):
    request_queue_size = 8
    window, count = -1, 0

    def admit(self, now):
        slot = int(now)
        if self.window != slot:
            self.window, self.count = slot, 0
        self.count += 1
        return self.count <= 20

    def handle_error(self, request_socket, client_address):
        # The client can drop a socket while a response is being written. Keep
        # tracebacks and request internals out of the listener logs.
        pass


class NoRedirect(request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def exact_refusal(response, accepted):
    """Return only a recognized refusal code from a complete, bounded local response."""
    if response.code not in {status for status, _ in accepted}:
        return None
    if response.headers.get_all("Transfer-Encoding") is not None:
        return None
    lengths = response.headers.get_all("Content-Length") or []
    if len(lengths) != 1 or not re.fullmatch(r"[0-9]{1,4}", lengths[0]):
        return None
    types = response.headers.get_all("Content-Type") or []
    if len(types) != 1 or response.headers.get_content_type() != "application/json":
        return None
    length = int(lengths[0])
    if not 0 < length <= MAX_BODY:
        return None
    try:
        body = response.read(length + 1)
        if len(body) != length:
            return None
        reply = json.loads(body, object_pairs_hook=only_items, parse_constant=reject_constant)
    except (ValueError, RecursionError, OSError, HTTPException):
        return None
    if (not isinstance(reply, dict) or set(reply) - {"error", "message"}
            or not isinstance(reply.get("message", ""), str)):
        return None
    error = reply.get("error")
    if isinstance(error, str) and (response.code, error) in accepted:
        return error
    return None


def local_relay(port):
    key = os.environ.get("AGENT_RELAY_TOKEN")
    if not key:
        raise Refusal("set AGENT_RELAY_TOKEN in the local operator environment only")
    opener = request.build_opener(request.ProxyHandler({}), NoRedirect())
    def call(method, path, payload=None):
        data = encode(payload) if payload is not None else None
        req = request.Request(f"http://127.0.0.1:{port}{path}", data=data, method=method,
                              headers={"Authorization": "Bearer " + key, "Content-Type": "application/json"})
        try:
            with opener.open(req, timeout=5) as response:
                result = json.loads(response.read(1024 * 1024))
            if not isinstance(result, dict):
                raise ValueError
            return result
        except HTTPError as exc:
            with exc:
                code = None
                if method == "POST" and path in {"/v1/tasks", "/v1/doorway-tasks"}:
                    code = exact_refusal(exc, ADMISSION_REFUSALS)
                elif method == "GET" and path.startswith("/v1/tasks/"):
                    if exact_refusal(exc, {(404, "unknown_task")}):
                        raise RelayTaskNotFound("local Relay task status unavailable") from None
            if code is not None:
                raise RelayAdmissionRefusal(code) from None
            raise Refusal("Relay call did not return a usable result; do not replay a claimed job") from exc
        except (URLError, OSError, ValueError, RecursionError, HTTPException) as exc:
            raise Refusal("Relay call did not return a usable result; do not replay a claimed job") from exc
    return call


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--state", type=Path, default=Path.home() / ".agent-relay" / "funnel-doorway")
    parser.add_argument("--relay-port", type=int, help="Dedicated local Relay instance port (operator commands only)")
    sub = parser.add_subparsers(dest="command", required=True)
    serve = sub.add_parser("serve")
    serve.add_argument("--port", default=43125, type=int)
    key = sub.add_parser("key-add")
    key.add_argument("name")
    key.add_argument("profiles", nargs="+")
    key.add_argument("--ttl", type=int, default=90 * 86400)
    sub.add_parser("key-revoke").add_argument("name")
    sub.add_parser("key-list")
    rotate = sub.add_parser("key-rotate")
    rotate.add_argument("name")
    rotate.add_argument("profiles", nargs="+")
    rotate.add_argument("--ttl", type=int, default=90 * 86400)
    sub.add_parser("pending")
    sub.add_parser("jobs")
    job = sub.add_parser("inspect")
    job.add_argument("job")
    job = sub.add_parser("approve")
    job.add_argument("job")
    job.add_argument("digest")
    sub.add_parser("deny").add_argument("job")
    sub.add_parser("refresh").add_argument("job")
    sub.add_parser("resolve-unknown").add_argument("job")
    sub.add_parser("archive").add_argument("job")
    sub.add_parser("history").add_argument("--limit", type=int, default=100)
    sub.add_parser("watch")
    sub.add_parser("route", help="Screen pending natural-language jobs and forward eligible ones")
    args = parser.parse_args()
    if args.command in {"approve", "refresh", "watch", "route"} and not (args.relay_port and 0 < args.relay_port <= 65535):
        parser.error("operator commands need --relay-port for a dedicated local Relay instance")
    if args.command == "serve":
        if not 0 <= args.port <= 65535:
            parser.error("--port out of range")
    os.umask(0o077)
    root = args.state
    now = int(time.time())
    try:
        private_state(root)
        cfg = profiles_at(root)
        with contextlib.closing(connect(root / "doorway.sqlite3")) as db:
            if args.command == "serve":
                for name in ("AGENT_RELAY_TOKEN", "A2A_RELAY_TOKEN"):
                    os.environ.pop(name, None)
                with DoorwayServer(("127.0.0.1", args.port), Doorway) as server:
                    server.root, server.db = root, db
                    authority = f"127.0.0.1:{server.server_port}"
                    server.hosts = {authority}
                    print(f"Doorway listening at http://{authority}/mcp", flush=True)
                    server.serve_forever()
            elif args.command == "key-add":
                print(issue(db, args.name, args.profiles, cfg, now, args.ttl))
            elif args.command == "key-revoke":
                revoke(db, args.name)
            elif args.command == "key-list":
                rows = db.execute("""SELECT id,name,scopes,created,expires,last_used,
                    active AND (expires IS NULL OR expires>?) AS active FROM keys ORDER BY created""", (now,))
                print(json.dumps([dict(r) for r in rows], indent=2))
            elif args.command == "key-rotate":
                print(rotate(db, args.name, args.profiles, cfg, now, args.ttl))
            elif args.command == "archive":
                archive(db, args.job, now)
            elif args.command == "history":
                if not 1 <= args.limit <= 1000:
                    parser.error("--limit must be 1..1000")
                print(json.dumps([dict(r) for r in db.execute("SELECT at,kind,principal,job,detail FROM events ORDER BY id DESC LIMIT ?", (args.limit,))], indent=2))
            elif args.command == "pending":
                print(json.dumps([dict(r) for r in db.execute(
                    "SELECT id,profile,principal,expires,(SELECT verdict FROM screening WHERE job=id) AS screening,CASE WHEN expires<=? THEN 'expired' ELSE status END AS status FROM jobs WHERE status='pending' AND archived=0 ORDER BY created",
                    (now,))], indent=2))
            elif args.command == "jobs":
                print(json.dumps([dict(r) for r in db.execute("SELECT id,profile,principal,created,expires,status,archived FROM jobs ORDER BY created DESC LIMIT 1000")], indent=2))
            elif args.command == "inspect":
                row, (payload, digest) = inspect_job(db, cfg, args.job, now)
                assessment = db.execute("SELECT verdict FROM screening WHERE job=?", (args.job,)).fetchone()
                print(json.dumps({"screening": assessment[0] if assessment else "fixed", "job": row["id"], "connectorId": row["principal"], "expires": row["expires"],
                                  "profile": row["profile"], "effective": payload, "approvalDigest": digest}, indent=2))
            elif args.command == "approve":
                with owner_dispatch_lock(root):
                    approve(db, profiles_at(root), args.job, args.digest, local_relay(args.relay_port))
            elif args.command == "deny":
                deny(db, args.job, now)
            elif args.command == "refresh":
                refresh_status(db, args.job, local_relay(args.relay_port))
            elif args.command == "route":
                from .doorway_jev import screen
                key = os.environ.get("TYPESAFE_API_KEY")
                if not key:
                    raise Refusal("route requires TYPESAFE_API_KEY")
                relay = local_relay(args.relay_port)
                while True:
                    try:
                        with owner_dispatch_lock(root):
                            route_next(db, root, relay, screen, key)
                    except (Refusal, OSError, sqlite3.Error):
                        print("Doorway routing paused. Check the owner lock, state and permissions.", flush=True)
                    time.sleep(2)
            elif args.command == "watch":
                relay = local_relay(args.relay_port)
                while True:
                    rows = db.execute("SELECT id FROM jobs WHERE status IN ('submitted','queued','running') "
                                      "ORDER BY id").fetchall()
                    for row in rows:
                        with contextlib.suppress(Refusal):
                            refresh_status(db, row["id"], relay)
                    time.sleep(2)
            elif args.command == "resolve-unknown":
                with owner_dispatch_lock(root):
                    resolve_unknown(db, args.job)

    except (Refusal, OSError, sqlite3.Error) as exc:
        parser.exit(1, f"Doorway: {exc}\n")
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
