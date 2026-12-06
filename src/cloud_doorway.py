"""Opt-in, loopback-only MCP doorway for owner-defined read-only Relay jobs.

The HTTP process has no Relay owner credential and cannot dispatch work.
Run this file with --help for local provisioning and approval commands.
"""

import argparse
import contextlib
import hashlib
import hmac
import json
import os
import re
import secrets
import sqlite3
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from urllib import request
from urllib.error import URLError

MAX_BODY = 8192
MAX_PENDING = 3
MAX_HISTORY = 4096
MAX_CALLS = 30
TTL = 900
PROTOCOL = "2025-11-25"
NAME = re.compile(r"[A-Za-z0-9_-]{1,64}\Z")
STATES = {"queued", "running", "completed", "failed", "cancelled", "stopped"}


class Refusal(Exception):
    pass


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
    """)
    return db


def private_state(root):
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    for file in (root, root / "profiles.json", root / "doorway.sqlite3"):
        if file.is_symlink() or (file.exists() and
                (file.stat().st_uid != os.getuid() or file.stat().st_mode & 0o077)):
            raise Refusal("state must be owner-only and not a symlink")


def profiles_at(root):
    path = root / "profiles.json"
    if not path.exists():
        return {}
    try:
        if path.stat().st_size > 65536:
            raise ValueError
        data = json.loads(path.read_text())
        if not isinstance(data, dict) or len(data) > 100:
            raise ValueError
        for key, p in data.items():
            if not NAME.fullmatch(key) or not isinstance(p, dict):
                raise ValueError
            if set(p) != {"agentId", "cwd", "input"} or not all(
                    isinstance(x, str) and x.strip() for x in p.values()):
                raise ValueError
            if not NAME.fullmatch(p["agentId"]) or not Path(p["cwd"]).is_absolute():
                raise ValueError
            if len(p["input"]) > 4096 or len(p["cwd"]) > 1024:
                raise ValueError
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


def issue(db, name, scopes, profiles):
    if not NAME.fullmatch(name) or not scopes or any(scope not in profiles for scope in scopes):
        raise Refusal("invalid connector name or profile scope")
    secret = secrets.token_urlsafe(32)
    principal = secrets.token_hex(16)
    db.execute("INSERT INTO keys(id,name,digest,scopes) VALUES(?,?,?,?)",
               (principal, name, hashlib.sha256(secret.encode()).hexdigest(), json.dumps(sorted(set(scopes)))))
    return "relay_" + principal + "." + secret


def revoke(db, name):
    if not db.execute("UPDATE keys SET active=0, name=NULL WHERE name=? AND active=1", (name,)).rowcount:
        raise Refusal("unknown connector")


def authenticate(db, header, now):
    m = re.fullmatch(r"Bearer relay_([a-f0-9]{32})\.([A-Za-z0-9_-]{43})", header or "")
    if not m:
        raise Refusal("unauthorized")
    principal, secret = m.groups()
    digest = hashlib.sha256(secret.encode()).hexdigest()
    with transaction(db):
        row = db.execute("SELECT * FROM keys WHERE id=? AND active=1", (principal,)).fetchone()
        if row is None or not hmac.compare_digest(digest, row["digest"]):
            raise Refusal("unauthorized")
        slot = now // 60
        count = row["count"] if slot == row["window"] else 0
        if count >= MAX_CALLS:
            raise Refusal("rate_limited")
        db.execute("UPDATE keys SET window=?,count=? WHERE id=?", (slot, count + 1, principal))
    return principal


def scoped(db, principal, profiles):
    row = db.execute("SELECT scopes FROM keys WHERE id=? AND active=1", (principal,)).fetchone()
    if row is None:
        raise Refusal("unauthorized")
    return set(json.loads(row["scopes"])) & profiles.keys()


def status(row, now):
    state = row["status"]
    if state == "pending" and row["expires"] <= now:
        state = "expired"
    # This is the entire public response. No local Relay task id, labels, cwd,
    # payload, stderr, outputs, agent identity, or session handle.
    return {"jobId": row["id"], "status": state}


def dispatch_tool(db, principal, profiles, name, args, now):
    if not isinstance(args, dict):
        raise Refusal("invalid_arguments")
    with transaction(db):
        pool = scoped(db, principal, profiles)
        if name == "list_profiles" and not args:
            return {"profiles": sorted(pool)}
        if name == "submit_job" and set(args) == {"profile", "requestId"}:
            profile, rid = args["profile"], args["requestId"]
            if not isinstance(profile, str) or profile not in pool:
                raise Refusal("profile_not_allowed")
            if not isinstance(rid, str) or not NAME.fullmatch(rid):
                raise Refusal("invalid_request_id")
            digest = fingerprint(profiles[profile])
            old = db.execute("SELECT * FROM jobs WHERE principal=? AND request_id=?",
                             (principal, rid)).fetchone()
            if old:
                if old["profile"] != profile or old["config_hash"] != digest:
                    raise Refusal("request_id_conflict")
                return status(old, now)
            history = db.execute("SELECT count(*) FROM jobs WHERE principal=?", (principal,)).fetchone()[0]
            if history >= MAX_HISTORY:
                raise Refusal("history_limit")
            count = db.execute("""
                SELECT count(*) FROM jobs WHERE principal=?
                AND ((status='pending' AND expires>?) OR status IN ('claimed','submitted','queued','running'))
                """, (principal, now)).fetchone()[0]
            if count >= MAX_PENDING:
                raise Refusal("job_limit")
            job = secrets.token_hex(16)
            db.execute("INSERT INTO jobs VALUES(?,?,?,?,?,?,?,'pending',NULL)",
                       (job, principal, profile, rid, digest, now, now + TTL))
            return {"jobId": job, "status": "pending"}
        if name == "job_status" and set(args) == {"jobId"} and isinstance(args["jobId"], str):
            row = db.execute("SELECT * FROM jobs WHERE id=? AND principal=?", (args["jobId"], principal)).fetchone()
            if row and row["profile"] in pool:
                return status(row, now)
            raise Refusal("unknown_job")
        if name not in {"list_profiles", "submit_job", "job_status"}:
            raise Refusal("tool_not_allowed")
        raise Refusal("invalid_arguments")


def approval_view(row, profile):
    effective = {"agentId": profile["agentId"], "cwd": profile["cwd"], "input": profile["input"],
                 "readOnly": True, "requestId": "doorway-" + row["id"]}
    # Job ID and connector identity bind the exact effective payload to one request.
    digest = fingerprint([row["id"], row["principal"], row["profile"], row["request_id"], effective])
    return effective, digest


def inspect_job(db, profiles, job, now):
    row = db.execute("SELECT * FROM jobs WHERE id=?", (job,)).fetchone()
    if not row:
        raise Refusal("unknown_job")
    if row["status"] != "pending" or row["expires"] <= now:
        raise Refusal("job_not_pending")
    if row["profile"] not in scoped(db, row["principal"], profiles):
        raise Refusal("profile_not_allowed")
    profile = profiles[row["profile"]]
    if fingerprint(profile) != row["config_hash"]:
        raise Refusal("profile_changed")
    return row, approval_view(row, profile)


def approve(db, profiles, job, digest, relay, now):
    with transaction(db):
        row, (effective, expected) = inspect_job(db, profiles, job, now)
        if not hmac.compare_digest(digest, expected):
            raise Refusal("approval_code_mismatch")
        db.execute("UPDATE jobs SET status='claimed' WHERE id=?", (job,))
    # Deliberately no retry after this point. If an owner process or network call
    # dies after claiming, it may have reached Relay; never replay on restart.
    result = relay("POST", "/v1/tasks", effective)
    relay_id = result.get("taskId") or result.get("id")
    if not isinstance(relay_id, str) or not NAME.fullmatch(relay_id):
        raise Refusal("unknown_dispatch_result; claim retained")
    reported = result.get("status")
    db.execute("UPDATE jobs SET status=?,relay_id=? WHERE id=? AND status='claimed'",
               (reported if reported in STATES else "submitted", relay_id, row["id"]))


def deny(db, job, now):
    changed = db.execute("UPDATE jobs SET status='denied' WHERE id=? AND status='pending' AND expires>?",
                         (job, now)).rowcount
    if not changed:
        raise Refusal("job_not_pending")


def schema(name, description, fields):
    return {"name": name, "description": description,
            "inputSchema": {"type": "object", "properties": {k: {"type": "string"} for k in fields},
                            "additionalProperties": False, "required": fields}}


TOOLS = [schema("list_profiles", "List your approved profile identifiers", []),
         schema("submit_job", "Request a fixed profile; waits for separate local owner approval", ["profile", "requestId"]),
         schema("job_status", "Read only your job's sanitized status", ["jobId"])]


class Doorway(BaseHTTPRequestHandler):
    server_version = "RelayDoorway"
    def setup(self):
        self.request.settimeout(3)
        super().setup()

    def log_message(self, *_):
        # Never log header/cookie values, payloads or local task data.
        pass

    def respond(self, code, body=None):
        payload = encode(body) if body is not None else b""
        self.send_response(code)
        if payload:
            self.send_header("Content-Type", "application/json")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(payload)))
        if code == 401:
            self.send_header("WWW-Authenticate", "Bearer")
        self.end_headers()
        self.wfile.write(payload)

    def do_GET(self):
        self.respond(405 if self.path == "/mcp" else 404)

    def do_POST(self):
        if self.path != "/mcp":
            return self.respond(404)
        # This listener has no browser CORS mode. A future proxy must not grant it
        # one or pass connections to the owner listener.
        if self.headers.get("Origin"):
            return self.respond(403)
        if self.headers.get("Host") != self.server.authority:
            return self.respond(403)
        if self.headers.get_content_type() != "application/json":
            return self.respond(415)
        try:
            n = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            return self.respond(400)
        if not 0 < n <= MAX_BODY:
            return self.respond(413)
        now = int(time.time())
        try:
            principal = authenticate(self.server.db, self.headers.get("Authorization"), now)
        except Refusal as exc:
            return self.respond(429 if str(exc) == "rate_limited" else 401)
        try:
            obj = json.loads(self.rfile.read(n))
        except (ValueError, UnicodeError, TimeoutError, OSError):
            return self.respond(400)
        if not isinstance(obj, dict) or obj.get("jsonrpc") != "2.0":
            return self.respond(400)
        method, ident = obj.get("method"), obj.get("id")
        if method == "notifications/initialized" and "id" not in obj:
            return self.respond(202)
        if not isinstance(ident, (str, int)) or isinstance(ident, bool):
            return self.respond(400)
        result = {"jsonrpc": "2.0", "id": ident}
        params = obj.get("params", {})
        try:
            if method == "initialize":
                offered = params.get("protocolVersion") if isinstance(params, dict) else None
                version = offered if offered in ("2025-03-26", "2025-06-18", PROTOCOL) else PROTOCOL
                result["result"] = {"protocolVersion": version, "capabilities": {"tools": {}},
                                    "serverInfo": {"name": "agent-relay-doorway", "version": "0.1.0"}}
            elif method == "tools/list":
                result["result"] = {"tools": TOOLS}
            elif method == "tools/call" and isinstance(params, dict):
                root = self.server.root
                private_state(root)
                value = dispatch_tool(self.server.db, principal, profiles_at(root),
                                      params.get("name"), params.get("arguments", {}), now)
                result["result"] = {"content": [{"type": "text", "text": encode(value).decode()}]}
            else:
                result["error"] = {"code": -32601, "message": "Method not found"}
        except Refusal as exc:
            reason = str(exc)
            if reason not in {"invalid_arguments", "profile_not_allowed", "invalid_request_id",
                              "request_id_conflict", "job_limit", "history_limit", "unknown_job", "tool_not_allowed", "unauthorized"}:
                reason = "unavailable"
            result["result"] = {"isError": True, "content": [{"type": "text", "text": reason}]}
        return self.respond(200, result)


class NoRedirect(request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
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
        except (URLError, TimeoutError, OSError, ValueError) as exc:
            raise Refusal("Relay call did not return a usable result; do not replay a claimed job") from exc
    return call


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--state", type=Path, default=Path.home() / ".agent-relay" / "doorway")
    parser.add_argument("--relay-port", default=43124, type=int)
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("serve").add_argument("--port", default=43125, type=int)
    key = sub.add_parser("key-add")
    key.add_argument("name")
    key.add_argument("profiles", nargs="+")
    sub.add_parser("key-revoke").add_argument("name")
    sub.add_parser("pending")
    job = sub.add_parser("inspect")
    job.add_argument("job")
    job = sub.add_parser("approve")
    job.add_argument("job")
    job.add_argument("digest")
    sub.add_parser("deny").add_argument("job")
    sub.add_parser("refresh").add_argument("job")
    sub.add_parser("resolve-unknown").add_argument("job")
    args = parser.parse_args()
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
                with HTTPServer(("127.0.0.1", args.port), Doorway) as server:
                    server.root, server.db = root, db
                    server.authority = f"127.0.0.1:{server.server_port}"
                    print(f"Local pilot listening at http://{server.authority}/mcp", flush=True)
                    server.serve_forever()
            elif args.command == "key-add":
                print(issue(db, args.name, args.profiles, cfg))
            elif args.command == "key-revoke":
                revoke(db, args.name)
            elif args.command == "pending":
                print(json.dumps([dict(r) for r in db.execute(
                    "SELECT id,profile,principal,expires FROM jobs WHERE status='pending' AND expires>? ORDER BY created",
                    (now,))], indent=2))
            elif args.command == "inspect":
                row, (payload, digest) = inspect_job(db, cfg, args.job, now)
                print(json.dumps({"job": row["id"], "connectorId": row["principal"], "expires": row["expires"],
                                  "profile": row["profile"], "effective": payload, "approvalDigest": digest}, indent=2))
            elif args.command == "approve":
                approve(db, cfg, args.job, args.digest, local_relay(args.relay_port), now)
            elif args.command == "deny":
                deny(db, args.job, now)
            elif args.command == "refresh":
                row = db.execute("SELECT * FROM jobs WHERE id=?", (args.job,)).fetchone()
                if not row or not row["relay_id"]:
                    raise Refusal("job has no Relay task id")
                result = local_relay(args.relay_port)("GET", "/v1/tasks/" + row["relay_id"])
                state = result.get("status")
                if state not in STATES:
                    raise Refusal("unknown Relay status")
                db.execute("UPDATE jobs SET status=? WHERE id=?", (state, args.job))
            elif args.command == "resolve-unknown":
                if not db.execute("UPDATE jobs SET status='dispatch_unknown' WHERE id=? AND status='claimed'",
                                  (args.job,)).rowcount:
                    raise Refusal("job is not an unresolved claim")
    except (Refusal, OSError, sqlite3.Error) as exc:
        parser.exit(1, f"Doorway: {exc}\n")
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
