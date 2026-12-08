"""Loopback-only simulation of a scoped MCP inbox with an outbound local runner."""

import argparse
import contextlib
import hmac
import json
import os
import re
import secrets
import sqlite3
import stat
import time
from http.client import HTTPException
from pathlib import Path
from urllib import request

from . import cloud_doorway as door

ID = re.compile(r"[a-f0-9]{32}\Z")
KEY = re.compile(r"runner_[A-Za-z0-9_-]{43}\Z")
BATCH = 24
PATH = "/runner/v1"
ACTIVE = ("pending", "claimed", "submitted", "queued", "running")
FINAL = door.TERMINAL | {"denied", "refused", "dispatch_unknown"}
ORDER = {state: rank for rank, state in enumerate(ACTIVE)}


def private_file(root, name, limit):
    path = root / name
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as f:
        info = os.fstat(f.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise door.Refusal("pilot files must be owner-only regular files")
        data = f.read(limit + 1)
    if not data or len(data) > limit:
        raise door.Refusal("invalid pilot file")
    return data


def advertised(root):
    data = json.loads(private_file(root, "inbox-profiles.json", 8192),
                      object_pairs_hook=door.only_items)
    if (not isinstance(data, list) or not 0 < len(data) <= 20
            or any(not isinstance(p, str) or not door.NAME.fullmatch(p) for p in data)
            or len(set(data)) != len(data)):
        raise door.Refusal("invalid inbox profile IDs")
    # Cloud holds no executable registry, prompt or filesystem path.
    return dict.fromkeys(data, None)


def runner_key(root):
    key = private_file(root, "runner.key", 128).decode().strip()
    if not KEY.fullmatch(key):
        raise door.Refusal("invalid runner credential")
    return key


def pull(db, profiles, now):
    if not profiles:
        return {"jobs": []}
    names = tuple(profiles)
    slots = ",".join("?" for _ in names)
    # Filter aliases present on both sides. Count only jobs whose connector still owns
    # the scope so stale entries cannot consume the fixed outbound batch.
    rows = db.execute(f"""
        SELECT j.id,j.profile,j.principal,j.request_id,j.expires,k.scopes
        FROM jobs j JOIN keys k ON j.principal=k.id LEFT JOIN key_expiry e ON k.id=e.id
        WHERE j.status='pending' AND j.expires>? AND k.active=1
          AND (e.expires IS NULL OR e.expires>?) AND j.profile IN ({slots})
        ORDER BY j.created,j.id
    """, (now, now, *names))
    jobs, scopes = [], {}
    for row in rows:
        principal = row["principal"]
        if principal not in scopes:
            scopes[principal] = set(json.loads(row["scopes"]))
        if row["profile"] not in scopes[principal]:
            continue
        jobs.append({"jobId": row["id"], "profile": row["profile"],
                     "connectorId": principal, "requestId": row["request_id"], "expires": row["expires"]})
        if len(jobs) == BATCH:
            break
    return {"jobs": jobs}


def authorize(db, profiles, data, now=None):
    if (set(data) != {"operation", "jobId", "connectorId", "profile", "requestId", "expires", "binding"}
            or not all(isinstance(data[k], str) and ID.fullmatch(data[k]) for k in ("jobId", "connectorId"))
            or not all(isinstance(data[k], str) and door.NAME.fullmatch(data[k]) for k in ("profile", "requestId"))
            or type(data["expires"]) is not int
            or not isinstance(data["binding"], str) or not re.fullmatch(r"[a-f0-9]{64}", data["binding"])):
        raise ValueError
    # This transaction is the authority ordering point. Revoke and replace
    # share this database; a prior commit makes the scoped query refuse.
    with door.transaction(db):
        now = int(time.time()) if now is None else now
        row = db.execute("SELECT * FROM jobs WHERE id=?", (data["jobId"],)).fetchone()
        if (row is None or row["status"] != "pending" or row["expires"] <= now
                or (row["principal"], row["profile"], row["request_id"], row["expires"])
                != (data["connectorId"], data["profile"], data["requestId"], data["expires"])):
            return {"authorized": False}
        try:
            if row["profile"] not in door.scoped(db, row["principal"], profiles, now):
                return {"authorized": False}
        except door.Refusal:
            return {"authorized": False}
        db.execute("CREATE TABLE IF NOT EXISTS inbox_authorizations (job_id TEXT PRIMARY KEY)")
        if not db.execute("INSERT OR IGNORE INTO inbox_authorizations VALUES(?)", (row["id"],)).rowcount:
            return {"authorized": False}
        latest = min(row["expires"], now + door.INBOX_GRANT_TTL)
        return {"authorized": True, "binding": data["binding"], "validUntil": latest}


def record(db, job, state):
    with door.transaction(db):
        row = db.execute("SELECT status FROM jobs WHERE id=?", (job,)).fetchone()
        if row is None:
            raise door.Refusal("unknown job")
        before = row["status"]
        if before not in FINAL and (state in FINAL or ORDER[state] > ORDER[before]):
            db.execute("UPDATE jobs SET status=? WHERE id=?", (state, job))
    return {"accepted": True}


class Inbox(door.Doorway):
    def profiles(self):
        door.private_state(self.server.root)
        return advertised(self.server.root)

    def do_POST(self):
        if self.path != PATH:
            return super().do_POST()
        if (self.headers.get_all("Origin") is not None
                or self.headers.get_all("Host") != [self.server.authority]):
            return self.respond(403)
        lengths = self.headers.get_all("Content-Length") or []
        if (self.headers.get_all("Transfer-Encoding") is not None or len(lengths) != 1
                or not re.fullmatch(r"[0-9]{1,4}", lengths[0])):
            return self.respond(400)
        if self.headers.get_all("Content-Type") != ["application/json"]:
            return self.respond(415)
        auth = self.headers.get_all("Authorization") or []
        try:
            if len(auth) != 1 or not hmac.compare_digest(auth[0].encode(), b"Bearer " +
                                                         runner_key(self.server.root).encode()):
                return self.respond(401)
        except (door.Refusal, ValueError, OSError):
            return self.respond(503)
        length = int(lengths[0])
        if not 0 < length <= door.MAX_BODY:
            return self.respond(413)
        try:
            raw = self.rfile.read(length)
            if len(raw) != length:
                return self.respond(400)
            data = json.loads(raw, object_pairs_hook=door.only_items, parse_constant=door.reject_constant)
        except (ValueError, RecursionError, OSError):
            return self.respond(400)
        if not isinstance(data, dict):
            return self.respond(400)
        try:
            if data.get("operation") == "pull":
                aliases = data.get("profiles")
                if (set(data) != {"operation", "profiles"} or not isinstance(aliases, list)
                        or len(aliases) > door.MAX_LOCAL_PROFILES
                        or any(not isinstance(alias, str) or not door.NAME.fullmatch(alias) for alias in aliases)
                        or len(set(aliases)) != len(aliases)):
                    return self.respond(400)
                eligible = self.profiles().keys() & set(aliases)
                return self.respond(200, pull(self.server.db, eligible, int(time.time())))
            if data.get("operation") == "authorize":
                try:
                    return self.respond(200, authorize(self.server.db, self.profiles(), data))
                except ValueError:
                    return self.respond(400)
            if set(data) == {"operation", "jobId", "status"} and data["operation"] == "report":
                job, state = data["jobId"], data["status"]
                if (isinstance(job, str) and ID.fullmatch(job) and isinstance(state, str)
                        and state in FINAL.union(ACTIVE) and state != "pending"):
                    return self.respond(200, record(self.server.db, job, state))
        except door.Refusal:
            return self.respond(404)
        except (sqlite3.Error, OSError, ValueError):
            return self.respond(503)
        return self.respond(400)


def call_inbox(port, key, data):
    # Simulation deliberately allows only numeric IPv4 loopback. No proxy,
    # redirects, user-controlled URL, or weaker real HTTPS fallback.
    opener = request.build_opener(request.ProxyHandler({}), door.NoRedirect())
    req = request.Request(f"http://127.0.0.1:{port}{PATH}", data=door.encode(data),
                          headers={"Authorization": "Bearer " + key, "Content-Type": "application/json"})
    try:
        with opener.open(req, timeout=4) as res:
            lengths = res.headers.get_all("Content-Length") or []
            if (res.status != 200 or res.headers.get_all("Content-Type") != ["application/json"]
                    or res.headers.get_all("Transfer-Encoding") is not None or len(lengths) != 1
                    or not re.fullmatch(r"[0-9]{1,4}", lengths[0])):
                raise ValueError
            expected = int(lengths[0])
            if not 0 < expected <= door.MAX_BODY:
                raise ValueError
            raw = res.read(expected + 1)
            if len(raw) != expected:
                raise ValueError
        return json.loads(raw, object_pairs_hook=door.only_items, parse_constant=door.reject_constant)
    except (OSError, ValueError, RecursionError, HTTPException):
        raise door.Refusal("inbox unavailable or invalid response; no work was dispatched") from None


def import_jobs(db, reply, local_profiles, now):
    if (not isinstance(reply, dict) or set(reply) != {"jobs"} or not isinstance(reply["jobs"], list)
            or len(reply["jobs"]) > BATCH):
        raise door.Refusal("invalid inbox response")
    accepted = 0
    with door.transaction(db):
        for item in reply["jobs"]:
            if not isinstance(item, dict) or set(item) != {"jobId", "connectorId", "profile", "requestId", "expires"}:
                raise door.Refusal("invalid job envelope")
            jid, source, profile, rid, expires = (item[k] for k in ("jobId", "connectorId", "profile", "requestId", "expires"))
            if (not isinstance(jid, str) or not ID.fullmatch(jid) or not isinstance(source, str)
                    or not ID.fullmatch(source) or not isinstance(profile, str)
                    or not door.NAME.fullmatch(profile) or not isinstance(rid, str) or not door.NAME.fullmatch(rid)
                    or type(expires) is not int):
                raise door.Refusal("invalid job envelope")
            if profile not in local_profiles or not now < expires <= now + door.TTL:
                continue
            existing = db.execute("SELECT * FROM jobs WHERE id=?", (jid,)).fetchone()
            tracked = db.execute("SELECT 1 FROM poll_tracking WHERE id=?", (jid,)).fetchone()
            if existing:
                if (not tracked or (existing["principal"], existing["profile"], existing["request_id"], existing["expires"])
                        != (source, profile, rid, expires)):
                    raise door.Refusal("inbox job ID conflict")
                continue
            db.execute("INSERT INTO keys(id,scopes) VALUES(?,?) ON CONFLICT(id) DO NOTHING",
                       (source, json.dumps(sorted(local_profiles))))
            account = db.execute("SELECT digest,active FROM keys WHERE id=?", (source,)).fetchone()
            if account["digest"] is not None:
                raise door.Refusal("connector ID conflicts with a local connector")
            if not account["active"]:
                continue
            total = db.execute("SELECT count(*) FROM poll_tracking").fetchone()[0]
            capacity = db.execute("""SELECT count(*) FROM jobs j JOIN poll_tracking t ON t.id=j.id
                  WHERE (j.status='pending' AND j.expires>?) OR j.status IN ('claimed','submitted','queued','running')
                  """, (now,)).fetchone()[0]
            if total >= door.MAX_HISTORY or capacity >= BATCH:
                continue
            db.execute("INSERT INTO jobs VALUES(?,?,?,?,?,?,?,'pending',NULL)",
                       (jid, source, profile, rid, door.fingerprint(local_profiles[profile]), now, expires))
            db.execute("INSERT INTO poll_tracking(id) VALUES(?)", (jid,))
            accepted += 1
    return accepted


def sync(db, profiles, remote, now):
    db.execute("CREATE TABLE IF NOT EXISTS poll_tracking (id TEXT PRIMARY KEY, reported TEXT)")
    # Delivery alone never runs Relay. Report only fixed states, never the
    # local task ID, approval digest, repository path, raw output or diagnostics.
    count = import_jobs(db, remote({"operation": "pull", "profiles": sorted(profiles)}), profiles, now)
    for row in db.execute("""
        SELECT j.id,j.status,j.expires FROM poll_tracking t JOIN jobs j ON j.id=t.id
        WHERE j.status<>'pending' AND (t.reported IS NULL OR t.reported<>j.status)
        ORDER BY j.created,j.id LIMIT ?
        """, (BATCH,)).fetchall():
        state = row["status"]
        acknowledged = remote({"operation": "report", "jobId": row["id"], "status": state})
        if acknowledged != {"accepted": True}:
            raise door.Refusal("invalid status acknowledgement")
        db.execute("UPDATE poll_tracking SET reported=? WHERE id=?", (row["status"], row["id"]))
    return count


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--state", type=Path, required=True)
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("init-runner-key")
    command = sub.add_parser("key-add")
    command.add_argument("name")
    command.add_argument("profiles", nargs="+")
    sub.add_parser("key-revoke").add_argument("name")
    for name in ("serve-inbox", "sync-once"):
        sub.add_parser(name).add_argument("--port", type=int, default=43126)
    cfg = parser.parse_args()
    os.umask(0o077)
    root = cfg.state
    try:
        door.private_state(root)
        if cfg.command == "init-runner-key":
            with (root / "runner.key").open("x") as f:
                f.write("runner_" + secrets.token_urlsafe(32) + "\n")
            return
        with contextlib.closing(door.connect(root / "doorway.sqlite3")) as db:
            if cfg.command == "key-add":
                profiles = advertised(root)
                print(door.issue(db, cfg.name, cfg.profiles, profiles))
            elif cfg.command == "key-revoke":
                door.revoke(db, cfg.name)
            elif cfg.command == "serve-inbox":
                advertised(root)
                runner_key(root)
                for name in ("AGENT_RELAY_TOKEN", "A2A_RELAY_TOKEN"):
                    os.environ.pop(name, None)
                with door.DoorwayServer(("127.0.0.1", cfg.port), Inbox) as srv:
                    srv.root, srv.db = root, db
                    srv.authority = f"127.0.0.1:{srv.server_port}"
                    print(f"Toy inbox listening on {srv.authority}", flush=True)
                    srv.serve_forever()
            else:
                key = runner_key(root)
                count = sync(db, door.profiles_at(root),
                             lambda data: call_inbox(cfg.port, key, data), int(time.time()))
                print(f"Imported {count} pending approval(s).")
    except (door.Refusal, OSError, ValueError, sqlite3.Error):
        parser.exit(1, "Doorway poll failed; check private pilot configuration. No work was dispatched.\n")
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
