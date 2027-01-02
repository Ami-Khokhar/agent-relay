#!/usr/bin/env python3
"""Measure native relay startup and request latency on a disposable daemon."""
from __future__ import annotations

import json
import os
import socket
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BIN = Path(os.environ.get("AGENT_RELAY_NATIVE_BIN", ROOT / "rust/relay/target/release/agent-relay"))
TOKEN = "bench-token"


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def stats(samples):
    s = sorted(samples)
    return {
        "n": len(s),
        "median_ms": statistics.median(s),
        "min_ms": s[0],
        "max_ms": s[-1],
        "p90_ms": s[max(0, int(len(s) * 0.9) - 1)],
    }


def fmt(name, st):
    print(
        f"{name}: median={st['median_ms']:.3f} min={st['min_ms']:.3f} "
        f"p90={st['p90_ms']:.3f} max={st['max_ms']:.3f} n={st['n']}"
    )


class Daemon:
    def __init__(self, binary):
        self.binary = Path(binary)
        self.tmp = tempfile.TemporaryDirectory(prefix="relay-bench-")
        self.dir = Path(self.tmp.name)
        self.port = free_port()
        agents = self.dir / "agents.json"
        agents.write_text(json.dumps({"agents": [{"id": "echo", "type": "command", "command": "/bin/echo"}]}))
        self.env = os.environ.copy()
        for key in (
            "AGENT_RELAY_WORKER_TOKEN",
            "AGENT_RELAY_TEAM_TOKEN",
            "AGENT_RELAY_PARENT_TASK_ID",
            "AGENT_RELAY_URL",
        ):
            self.env.pop(key, None)
        self.env.update(
            AGENT_RELAY_HOST="127.0.0.1",
            AGENT_RELAY_PORT=str(self.port),
            AGENT_RELAY_TOKEN=TOKEN,
            AGENT_RELAY_AGENTS_FILE=str(agents),
            AGENT_RELAY_STATE_DIR=str(self.dir / "state"),
            AGENT_RELAY_SYSCTL="",
            AGENT_RELAY_PMSET="",
            HOME=str(self.dir),
        )
        self.proc = None

    def start(self):
        t0 = time.perf_counter()
        self.proc = subprocess.Popen(
            [str(self.binary), "serve"],
            env=self.env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(self.proc.stderr.read().decode())
            try:
                self.request("GET", "/healthz", auth=False, timeout=0.2)
                return (time.perf_counter() - t0) * 1000
            except Exception:
                time.sleep(0.01)
        raise RuntimeError("daemon did not start")

    def stop(self):
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()
        if self.proc:
            self.proc.stderr.close()
        self.tmp.cleanup()

    def request(self, method, path, body=None, auth=True, timeout=30):
        headers = {"Content-Type": "application/json"}
        if auth:
            headers["Authorization"] = "Bearer " + TOKEN
        req = urllib.request.Request(
            f"http://127.0.0.1:{self.port}{path}",
            data=None if body is None else json.dumps(body).encode(),
            headers=headers,
            method=method,
        )
        with urllib.request.urlopen(req, timeout=timeout) as response:
            return response.status, json.load(response)


def timed(fn, n=21, warmup=3):
    for _ in range(warmup):
        fn()
    samples = []
    for _ in range(n):
        t0 = time.perf_counter()
        fn()
        samples.append((time.perf_counter() - t0) * 1000)
    return stats(samples)


def seed_pending(state, run_id, recipient, extra_runs=20, events_per_run=200, pending=2000):
    path = Path(state) / "teams.sqlite3"
    db = sqlite3.connect(path, timeout=10)
    now = time.time()
    for r in range(extra_runs):
        run = f"hist{r:04d}"
        db.execute(
            "INSERT INTO runs VALUES(?,?,?,'exploration',NULL,1,0,'{}',?,?,?)",
            (run, "obj", "lead", now, now, now),
        )
        db.execute("INSERT INTO participants VALUES(?,?, 'lead', NULL, NULL, NULL)", (run, "lead"))
        db.execute(
            "INSERT INTO participants VALUES(?,?, 'implementation', NULL, NULL, 'echo')",
            (run, recipient),
        )
        for e in range(events_per_run):
            eid = f"{run}-ev{e}"
            thread = f"{run}-th{e // 4}"
            db.execute(
                "INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created) VALUES(?,?,?,?,?,?,?,?,?)",
                (eid, run, "message", "lead", recipient, thread, None, "history", now + e),
            )
            db.execute(
                "INSERT INTO deliveries(event_id,recipient,acknowledged) VALUES(?,?,?)",
                (eid, recipient, now),
            )
    for i in range(pending):
        eid = f"{run_id}-pend{i}"
        thread = f"{run_id}-th{i // 4}"
        db.execute(
            "INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created) VALUES(?,?,?,?,?,?,?,?,?)",
            (eid, run_id, "message", "lead", recipient, thread, None, "pending", now + i),
        )
        db.execute("INSERT INTO deliveries(event_id,recipient) VALUES(?,?)", (eid, recipient))
        if i % 20 == 0:
            db.execute(
                "INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created) VALUES(?,?,?,?,?,?,?,?,?)",
                (f"{run_id}-conc{i}", run_id, "conclusion", "lead", None, thread, None, "done", now + i),
            )
    db.commit()
    counts = {
        "events": db.execute("SELECT count(*) FROM events").fetchone()[0],
        "pending": db.execute(
            "SELECT count(*) FROM deliveries WHERE recipient=? AND acknowledged IS NULL",
            (recipient,),
        ).fetchone()[0],
        "journal_mode": db.execute("PRAGMA journal_mode").fetchone()[0],
    }
    db.close()
    return counts


def mcp_tools_list(daemon):
    env = daemon.env.copy()
    env["AGENT_RELAY_URL"] = f"http://127.0.0.1:{daemon.port}"
    proc = subprocess.Popen(
        [str(daemon.binary), "mcp"],
        env=env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        def rpc(payload):
            proc.stdin.write(json.dumps(payload) + "\n")
            proc.stdin.flush()
            line = proc.stdout.readline()
            return json.loads(line)

        rpc({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "bench", "version": "0"}}})
        proc.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
        proc.stdin.flush()

        def once():
            reply = rpc({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
            if "result" not in reply:
                raise RuntimeError(reply)

        return timed(once, n=15, warmup=2)
    finally:
        proc.kill()
        proc.wait()


def main():
    binary = Path(sys.argv[1]) if len(sys.argv) > 1 else BIN
    print("binary", binary, "size", binary.stat().st_size)
    startups = []
    for _ in range(7):
        d = Daemon(binary)
        try:
            startups.append(d.start())
        finally:
            d.stop()
    fmt("startup_to_healthz", stats(startups[1:]))

    d = Daemon(binary)
    try:
        d.start()
        fmt("healthz", timed(lambda: d.request("GET", "/healthz", auth=False), n=51, warmup=10))

        def health_burst():
            with ThreadPoolExecutor(max_workers=8) as pool:
                list(pool.map(lambda _: d.request("GET", "/healthz", auth=False), range(32)))

        fmt("healthz_32_concurrent", timed(health_burst, n=11, warmup=2))
        fmt("status", timed(lambda: d.request("GET", "/v1/status"), n=31, warmup=5))

        def submit():
            status, task = d.request("POST", "/v1/tasks", {"agentId": "echo", "input": "hello"})
            if status not in (200, 202):
                raise RuntimeError((status, task))
            return task

        fmt("task_submit", timed(submit, n=21, warmup=3))

        status, team = d.request(
            "POST",
            "/v1/teams",
            {
                "objective": "bench",
                "participants": [{"id": "codex", "agentId": "echo"}],
                "limits": {"max_messages": 10000, "max_concurrency": 2},
            },
        )
        if status != 201:
            raise RuntimeError((status, team))
        run_id = team["team"]["id"]
        fmt("team_get", timed(lambda: d.request("GET", f"/v1/teams/{run_id}"), n=21, warmup=3))

        counts = seed_pending(d.dir / "state", run_id, "codex")
        print("seeded", counts)
        fmt(
            "inbox_peek",
            timed(
                lambda: d.request("POST", "/v1/inbox/peek", {"recipient": "codex", "limit": 50}),
                n=7,
                warmup=1,
            ),
        )
        status, peek = d.request("POST", "/v1/inbox/peek", {"recipient": "codex", "limit": 50})
        if status != 200 or len(peek["items"]) != 50:
            raise RuntimeError(peek)
        concluded = sum(1 for item in peek["items"] if item["status"] == "concluded")
        print("inbox_peek_sample", {"items": len(peek["items"]), "concluded": concluded, "open": 50 - concluded})
        fmt("team_get_after_history", timed(lambda: d.request("GET", f"/v1/teams/{run_id}"), n=11, warmup=2))
        def claim_batch():
            status, body = d.request("POST", "/v1/inbox/claim", {"recipient": "codex", "limit": 50, "lease": 300})
            if status != 200 or len(body["items"]) != 50:
                raise RuntimeError((status, len(body.get("items", []))))
        fmt("inbox_claim", timed(claim_batch, n=10, warmup=1))
        fmt("mcp_tools_list", mcp_tools_list(d))
        fmt("history_tasks", timed(lambda: d.request("GET", "/v1/history/tasks?limit=50"), n=15, warmup=3))
        fmt("history_usage", timed(lambda: d.request("GET", "/v1/history/usage"), n=15, warmup=3))
    finally:
        d.stop()


if __name__ == "__main__":
    main()
