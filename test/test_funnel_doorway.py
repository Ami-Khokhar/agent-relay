import json
import os
import threading
import subprocess
import time
import tempfile
from pathlib import Path
import unittest
from unittest import mock
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, HTTPServer

from relay_helpers import PYTHON, TOKEN, Relay, free_port

from src import funnel_doorway as doorway

try:
    from test_doorway_edge import running
except ModuleNotFoundError:
    from test.test_doorway_edge import running


PROFILES = {
    "toy": {"agentId": "reader", "cwd": "/tmp/toy", "input": "Read a fictional work item."},
    "second": {"agentId": "reader", "cwd": "/tmp/second", "input": "Read another fictional item."},
}
NOW = 120


class DoorwayTests(unittest.TestCase):
    def setUp(self):
        self.db = doorway.connect(":memory:")
        self.addCleanup(self.db.close)
        self.key = doorway.issue(self.db, "client-a", ["toy"], PROFILES)
        self.other = doorway.issue(self.db, "client-b", ["second"], PROFILES)
        self.pid = doorway.authenticate(self.db, "Bearer " + self.key, NOW)
        self.other_id = doorway.authenticate(self.db, "Bearer " + self.other, NOW)
        self.calls = []

    def submit(self, rid="ticket", profiles=None, time=NOW):
        return doorway.dispatch_tool(self.db, self.pid, profiles or PROFILES, "submit_job",
                                     {"profile": "toy", "requestId": rid}, time)

    def relay(self, method, path, payload):
        self.calls.append((method, path, payload))
        return {"id": "local-only-id", "status": "queued", "output": "fictional secret"}

    def test_pending_and_exact_approval_with_no_output_or_replay(self):
        job = self.submit()
        self.assertEqual(job["status"], "pending")
        self.assertEqual(self.calls, [])
        self.assertEqual(self.submit(), job)
        _, (effective, code) = doorway.inspect_job(self.db, PROFILES, job["jobId"], NOW)
        with self.assertRaisesRegex(doorway.Refusal, "approval_code_mismatch"):
            doorway.approve(self.db, PROFILES, job["jobId"], "0" * 64, self.relay, NOW)
        doorway.approve(self.db, PROFILES, job["jobId"], code, self.relay, NOW)
        with self.assertRaisesRegex(doorway.Refusal, "job_not_pending"):
            doorway.approve(self.db, PROFILES, job["jobId"], code, self.relay, NOW)
        self.assertEqual(self.calls, [("POST", "/v1/tasks", effective)])
        self.assertEqual(effective["cwd"], "/tmp/toy")
        self.assertTrue(effective["readOnly"])
        self.assertEqual(self.submit(), {"jobId": job["jobId"], "status": "queued"})

    def test_cross_key_named_refusals_and_isolated_request_ids(self):
        job = self.submit()
        with self.assertRaisesRegex(doorway.Refusal, "unknown_job"):
            doorway.dispatch_tool(self.db, self.other_id, PROFILES, "job_status",
                                  {"jobId": job["jobId"]}, NOW)
        with self.assertRaisesRegex(doorway.Refusal, "profile_not_allowed"):
            doorway.dispatch_tool(self.db, self.pid, PROFILES, "submit_job",
                                  {"profile": "second", "requestId": "ticket"}, NOW)
        second = doorway.dispatch_tool(self.db, self.other_id, PROFILES, "submit_job",
                                       {"profile": "second", "requestId": "ticket"}, NOW)
        self.assertNotEqual(job["jobId"], second["jobId"])

    def test_approval_refuses_changed_expired_and_revoked(self):
        job = self.submit()["jobId"]
        _, (_, code) = doorway.inspect_job(self.db, PROFILES, job, NOW)
        changed = {**PROFILES, "toy": {**PROFILES["toy"], "input": "Different"}}
        with self.assertRaisesRegex(doorway.Refusal, "request_id_conflict"):
            self.submit(profiles=changed)
        with self.assertRaisesRegex(doorway.Refusal, "profile_changed"):
            doorway.approve(self.db, changed, job, code, self.relay, NOW)
        with self.assertRaisesRegex(doorway.Refusal, "job_not_pending"):
            doorway.approve(self.db, PROFILES, job, code, self.relay, NOW + doorway.TTL)
        doorway.revoke(self.db, "client-a")
        with self.assertRaisesRegex(doorway.Refusal, "unauthorized"):
            doorway.authenticate(self.db, "Bearer " + self.key, NOW)
        with self.assertRaisesRegex(doorway.Refusal, "unauthorized"):
            doorway.approve(self.db, PROFILES, job, code, self.relay, NOW)
        new_key = doorway.issue(self.db, "client-a", ["toy"], PROFILES)
        new_id = doorway.authenticate(self.db, "Bearer " + new_key, NOW)
        self.assertNotEqual(new_id, self.pid)
        with self.assertRaisesRegex(doorway.Refusal, "unknown_job"):
            doorway.dispatch_tool(self.db, new_id, PROFILES, "job_status", {"jobId": job}, NOW)
        self.assertEqual(self.calls, [])

    def test_expiry_is_checked_after_claim_transaction_starts(self):
        job = self.submit()["jobId"]
        _, (_, code) = doorway.inspect_job(self.db, PROFILES, job, NOW)
        observations = []

        def clock():
            observations.append(self.db.in_transaction)
            return NOW + doorway.TTL

        with mock.patch.object(doorway.time, "time", side_effect=clock):
            with self.assertRaisesRegex(doorway.Refusal, "job_not_pending"):
                doorway.approve(self.db, PROFILES, job, code, self.relay)
        self.assertEqual(observations, [True])
        self.assertEqual(self.calls, [])

    def test_failed_dispatch_leaves_single_use_claim(self):
        job = self.submit()["jobId"]
        _, (_, code) = doorway.inspect_job(self.db, PROFILES, job, NOW)
        def uncertain(*args):
            self.calls.append(args)
            raise doorway.Refusal("no response")
        with self.assertRaisesRegex(doorway.Refusal, "no response"):
            doorway.approve(self.db, PROFILES, job, code, uncertain, NOW)
        with self.assertRaisesRegex(doorway.Refusal, "job_not_pending"):
            doorway.approve(self.db, PROFILES, job, code, uncertain, NOW)
        self.assertEqual(len(self.calls), 1)
        self.assertEqual(self.submit(), {"jobId": job, "status": "claimed"})

    def test_owner_only_args_and_bounded_queue(self):
        for name in ("delegate", "list_tasks", "get_team", "read_artifact"):
            with self.assertRaisesRegex(doorway.Refusal, "tool_not_allowed"):
                doorway.dispatch_tool(self.db, self.pid, PROFILES, name, {}, NOW)
        with self.assertRaisesRegex(doorway.Refusal, "invalid_arguments"):
            doorway.dispatch_tool(self.db, self.pid, PROFILES, "submit_job",
                                  {"profile": "toy", "requestId": "next", "input": "not accepted"}, NOW)
        for n in range(doorway.MAX_PENDING):
            self.submit(str(n))
        with self.assertRaisesRegex(doorway.Refusal, "job_limit"):
            self.submit("overflow")
        self.assertEqual(self.submit("new", time=NOW + doorway.TTL)["status"], "pending")

    def test_denial_is_final_and_never_dispatches(self):
        job = self.submit()["jobId"]
        _, (_, code) = doorway.inspect_job(self.db, PROFILES, job, NOW)
        doorway.deny(self.db, job, NOW)
        self.assertEqual(self.submit(), {"jobId": job, "status": "denied"})
        with self.assertRaisesRegex(doorway.Refusal, "job_not_pending"):
            doorway.approve(self.db, PROFILES, job, code, self.relay, NOW)
        self.assertFalse(self.calls)

    def test_expiring_rotating_inventory_and_revoking_credentials(self):
        expiring = doorway.issue(self.db, "short", ["toy"], PROFILES, NOW, 60)
        ident = expiring.split(".")[0].removeprefix("relay_")
        doorway.authenticate(self.db, "Bearer " + expiring, NOW + 1)
        row = self.db.execute("SELECT created,expires,last_used FROM keys WHERE id=?", (ident,)).fetchone()
        self.assertEqual(tuple(row), (NOW, NOW + 60, NOW + 1))
        with self.assertRaisesRegex(doorway.Refusal, "unauthorized"):
            doorway.authenticate(self.db, "Bearer " + expiring, NOW + 60)
        new = doorway.rotate(self.db, "client-a", ["toy"], PROFILES, NOW + 2, 60)
        with self.assertRaisesRegex(doorway.Refusal, "unauthorized"):
            doorway.authenticate(self.db, "Bearer " + self.key, NOW + 2)
        new_id = doorway.authenticate(self.db, "Bearer " + new, NOW + 2)
        self.assertNotEqual(new_id, self.pid)

    def test_archive_tombstones_replay_and_records_approval_outcomes(self):
        job = self.submit()["jobId"]
        _, (_, proof) = doorway.inspect_job(self.db, PROFILES, job, NOW)
        doorway.approve(self.db, PROFILES, job, proof, self.relay, NOW)
        doorway.refresh_status(self.db, job, lambda *_: {"status": "completed"})
        events = [r["detail"] for r in self.db.execute("SELECT detail FROM events WHERE job=? AND kind='outcome'", (job,))]
        self.assertEqual(events, ["queued", "completed"])
        doorway.archive(self.db, job, NOW)
        with self.assertRaisesRegex(doorway.Refusal, "request_id_archived"):
            self.submit()
        with self.assertRaisesRegex(doorway.Refusal, "unknown_job"):
            doorway.dispatch_tool(self.db, self.pid, PROFILES, "job_status", {"jobId": job}, NOW)

    def test_expired_pending_job_can_be_seen_and_archived(self):
        job = self.submit()["jobId"]
        with self.assertRaisesRegex(doorway.Refusal, "job cannot be archived"):
            doorway.archive(self.db, job, NOW)
        row = self.db.execute("SELECT expires FROM jobs WHERE id=?", (job,)).fetchone()
        self.assertLessEqual(row["expires"], NOW + doorway.TTL)
        doorway.archive(self.db, job, NOW + doorway.TTL)
        self.assertEqual(self.db.execute("SELECT archived FROM jobs WHERE id=?", (job,)).fetchone()[0], 1)

    def test_timeout_is_terminal_releases_quota_and_stale_refresh_cannot_regress(self):
        for i in range(doorway.MAX_PENDING):
            job = self.submit("running-"+str(i))["jobId"]
            _, (_, proof) = doorway.inspect_job(self.db, PROFILES, job, NOW)
            doorway.approve(self.db, PROFILES, job, proof, self.relay, NOW)
        def newer_poll(method, path):
            doorway.refresh_status(self.db, job, lambda *_: {"status": "timed_out"})
            return {"status": "running"}
        doorway.refresh_status(self.db, job, newer_poll)
        self.assertEqual(self.submit("running-2")["status"], "timed_out")
        doorway.refresh_status(self.db, job, lambda *_: self.fail("terminal job was polled again"))
        self.assertEqual(self.submit("fresh")["status"], "pending")

    def test_gone_relay_task_releases_capacity_without_replay(self):
        job = self.submit()["jobId"]
        _, (_, code) = doorway.inspect_job(self.db, PROFILES, job, NOW)
        doorway.approve(self.db, PROFILES, job, code, self.relay, NOW)
        real = Relay({"id": "reader", "command": PYTHON, "args": ["-c", "print('fixture')"]})
        self.addCleanup(real.close)
        with mock.patch.dict(os.environ, {"AGENT_RELAY_TOKEN": TOKEN}):
            doorway.refresh_status(self.db, job, doorway.local_relay(real.port))
        self.assertEqual(self.submit(), {"jobId": job, "status": "status_unavailable"})
        with self.assertRaisesRegex(doorway.Refusal, "job_not_pending"):
            doorway.approve(self.db, PROFILES, job, code, self.relay, NOW)
        self.assertEqual(len(self.calls), 1)

    def test_running_does_not_regress_to_queued(self):
        job = self.submit()["jobId"]
        _, (_, code) = doorway.inspect_job(self.db, PROFILES, job, NOW)
        doorway.approve(self.db, PROFILES, job, code, self.relay, NOW)
        doorway.refresh_status(self.db, job, lambda *_: {"status": "running"})
        doorway.refresh_status(self.db, job, lambda *_: {"status": "queued"})
        self.assertEqual(self.submit()["status"], "running")

    def test_exact_real_relay_refusal_is_terminal_and_releases_quota(self):
        # Negative toy fixture: a fixed command with no readOnly profile may not run.
        real = Relay({"id": "reader", "command": PYTHON, "args": ["-c", "print('never run')"]})
        self.addCleanup(real.close)
        with mock.patch.dict(os.environ, {"AGENT_RELAY_TOKEN": TOKEN}):
            submit_to_relay = doorway.local_relay(real.port)
        for i in range(doorway.MAX_PENDING + 1):
            rid = "refusal-" + str(i)
            job = self.submit(rid)["jobId"]
            _, (_, proof) = doorway.inspect_job(self.db, PROFILES, job, NOW)
            with self.assertRaisesRegex(doorway.RelayAdmissionRefusal, "read_only_unsupported"):
                doorway.approve(self.db, PROFILES, job, proof, submit_to_relay, NOW)
            self.assertEqual(self.submit(rid), {"jobId": job, "status": "refused"})
            with self.assertRaisesRegex(doorway.Refusal, "job_not_pending"):
                doorway.approve(self.db, PROFILES, job, proof, submit_to_relay, NOW)
            with self.assertRaisesRegex(doorway.Refusal, "not an unresolved claim"):
                doorway.resolve_unknown(self.db, job)
        status, payload = real.request("GET", "/v1/tasks")
        self.assertEqual(status, 200)
        self.assertEqual(payload["tasks"], [])

    def test_unrecognized_or_incomplete_loopback_responses_retain_claims(self):
        exact = b'{"error": "read_only_unsupported"}'
        for http_status, body, declared_size, content_type in [
            (500, exact, len(exact), "application/json"),
            (302, exact, len(exact), "application/json"),
            (409, b'{"error":"idempotency_conflict"}', len(b'{"error":"idempotency_conflict"}'), "application/json"),
            (400, b'{"error":"unknown"}', len(b'{"error":"unknown"}'), "application/json"),
            (400, exact, len(exact) + 5, "application/json"),
            (400, exact, len(exact), "text/plain"),
            (400, b'{"error":', 9, "application/json"),
            (400, b'{"error":"read_only_unsupported","error":"read_only_unsupported"}', len(b'{"error":"read_only_unsupported","error":"read_only_unsupported"}'), "application/json"),
            (0, b'', 0, "")
        ]:
            with self.subTest(status=http_status, size=declared_size, mime=content_type):
                class Fixture(BaseHTTPRequestHandler):
                    def do_POST(self):
                        if http_status == 0:
                            self.close_connection = True
                            return
                        self.send_response(http_status)
                        self.send_header("Content-Type", content_type)
                        self.send_header("Content-Length", str(declared_size))
                        if http_status == 302:
                            self.send_header("Location", "/should-not-follow")
                        self.end_headers()
                        self.wfile.write(body)

                    def log_message(self, *_):
                        return

                with HTTPServer(("127.0.0.1", 0), Fixture) as local:
                    thread = threading.Thread(target=local.handle_request, daemon=True)
                    local.timeout = 2
                    thread.start()
                    try:
                        with mock.patch.dict(os.environ, {"AGENT_RELAY_TOKEN": "toy-key"}):
                            submit_to_relay = doorway.local_relay(local.server_port)
                        self._assert_unknown_reply(submit_to_relay)
                    finally:
                        thread.join(3)

    def _assert_unknown_reply(self, submit_to_relay):
        with doorway.contextlib.closing(doorway.connect(":memory:")) as db:
            key = doorway.issue(db, "fixture", ["toy"], PROFILES)
            pid = doorway.authenticate(db, "Bearer " + key, NOW)
            request = {"profile": "toy", "requestId": "potentially-started"}
            job = doorway.dispatch_tool(db, pid, PROFILES, "submit_job", request, NOW)["jobId"]
            _, (_, proof) = doorway.inspect_job(db, PROFILES, job, NOW)
            with self.assertRaisesRegex(doorway.Refusal, "do not replay") as result:
                doorway.approve(db, PROFILES, job, proof, submit_to_relay, NOW)
            self.assertNotIsInstance(result.exception, doorway.RelayAdmissionRefusal)
            self.assertEqual(doorway.dispatch_tool(db, pid, PROFILES, "submit_job", request, NOW),
                             {"jobId": job, "status": "claimed"})

    def test_rate_budget_is_per_key(self):
        for _ in range(doorway.MAX_CALLS - 1):
            doorway.authenticate(self.db, "Bearer " + self.key, NOW)
        with self.assertRaisesRegex(doorway.Refusal, "rate_limited"):
            doorway.authenticate(self.db, "Bearer " + self.key, NOW)
        self.assertEqual(doorway.authenticate(self.db, "Bearer " + self.other, NOW), self.other_id)
        self.assertEqual(doorway.authenticate(self.db, "Bearer " + self.key, NOW + 60), self.pid)



class PersistenceTests(unittest.TestCase):
    def test_another_operator_cannot_resolve_while_approver_holds_the_lock(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with doorway.owner_dispatch_lock(root):
                with self.assertRaisesRegex(doorway.Refusal, "dispatch is active"):
                    with doorway.owner_dispatch_lock(root):
                        self.fail("concurrent owner operation entered")
            with doorway.owner_dispatch_lock(root):
                pass


    def test_rate_revocation_and_request_id_survive_opening_db_again(self):
        with tempfile.TemporaryDirectory() as directory:
            path = str(Path(directory) / "doorway.sqlite3")
            with doorway.contextlib.closing(doorway.connect(path)) as db:
                key = doorway.issue(db, "client", ["toy"], PROFILES)
                pid = doorway.authenticate(db, "Bearer " + key, NOW)
                args = {"profile": "toy", "requestId": "reopen"}
                first = doorway.dispatch_tool(db, pid, PROFILES, "submit_job", args, NOW)
                for _ in range(doorway.MAX_CALLS - 1):
                    doorway.authenticate(db, "Bearer " + key, NOW)
            with doorway.contextlib.closing(doorway.connect(path)) as db:
                self.assertEqual(doorway.dispatch_tool(db, pid, PROFILES, "submit_job", args, NOW), first)
                with self.assertRaisesRegex(doorway.Refusal, "rate_limited"):
                    doorway.authenticate(db, "Bearer " + key, NOW)
                doorway.revoke(db, "client")
            with doorway.contextlib.closing(doorway.connect(path)) as db:
                with self.assertRaisesRegex(doorway.Refusal, "unauthorized"):
                    doorway.authenticate(db, "Bearer " + key, NOW + 60)

    def test_uncertain_claim_survives_reopen_without_running_again(self):
        calls = []
        def ambiguous(*args):
            calls.append(args)
            raise doorway.Refusal("ambiguous")
        with tempfile.TemporaryDirectory() as directory:
            path = str(Path(directory) / "doorway.sqlite3")
            with doorway.contextlib.closing(doorway.connect(path)) as db:
                key = doorway.issue(db, "client", ["toy"], PROFILES)
                pid = doorway.authenticate(db, "Bearer " + key, NOW)
                request = {"profile": "toy", "requestId": "reopen-claim"}
                job = doorway.dispatch_tool(db, pid, PROFILES, "submit_job", request, NOW)["jobId"]
                _, (_, digest) = doorway.inspect_job(db, PROFILES, job, NOW)
                with self.assertRaisesRegex(doorway.Refusal, "ambiguous"):
                    doorway.approve(db, PROFILES, job, digest, ambiguous, NOW)
            with doorway.contextlib.closing(doorway.connect(path)) as db:
                self.assertEqual(doorway.dispatch_tool(db, pid, PROFILES, "submit_job", request, NOW),
                                 {"jobId": job, "status": "claimed"})
                with self.assertRaisesRegex(doorway.Refusal, "job_not_pending"):
                    doorway.approve(db, PROFILES, job, digest, ambiguous, NOW)
            self.assertEqual(len(calls), 1)

class ConnectionBudgetTests(unittest.TestCase):
    def test_global_admission_limit_resets_at_the_next_second(self):
        with doorway.DoorwayServer(("127.0.0.1", 0), doorway.Doorway) as server:
            self.assertTrue(all(server.admit(42.0) for _ in range(20)))
            self.assertFalse(server.admit(42.99))
            self.assertTrue(server.admit(43.0))


class EndToEndTests(unittest.TestCase):
    def test_split_ingress_broker_scoped_mcp_approval_and_status(self):
        from src import doorway_edge as edge

        with tempfile.TemporaryDirectory() as tmp, doorway.contextlib.closing(
                doorway.connect(Path(tmp) / "doorway.sqlite3")) as db:
            root = Path(tmp)
            (root / "doorway.sqlite3").chmod(0o600)
            profiles = {"toy": {"agentId": "reader", "cwd": tmp,
                                "input": "Read a synthetic fixture."}}
            (root / "profiles.json").write_text(json.dumps(profiles))
            (root / "profiles.json").chmod(0o600)
            worker = {"id": "reader", "command": PYTHON, "args": ["-c", "print('synthetic fixture')"],
                      "readOnly": {"args": ["--read-only"]}, "cwd": tmp}
            real = Relay(worker, env={"AGENT_RELAY_STATE_DIR": str(root / "relay-state")})
            self.addCleanup(real.close)
            relay_env = {**os.environ, "A2A_AGENTS_FILE": real.config, "AGENT_RELAY_TOKEN": TOKEN}
            pin = subprocess.check_output([PYTHON, "src/cli.py", "doorway-pin", "reader", tmp],
                                          env=relay_env, text=True).strip()
            profiles["toy"]["doorwayPin"] = pin
            (root / "profiles.json").write_text(json.dumps(profiles))
            key = doorway.issue(db, "connector-a", ["toy"], profiles)
            other = doorway.issue(db, "connector-b", ["toy"], profiles)
            socket_path = root / "broker.sock"
            with running(edge.Broker(str(socket_path), edge.Session)) as broker:
                broker.root = root
                socket_path.chmod(0o660)
                with running(edge.PublicServer(("127.0.0.1", 0), edge.Public)) as server:
                    server.hosts = {"relay.example.ts.net"}
                    server.path = socket_path

                    def call(tool, args, bearer=key):
                        msg = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                               "params": {"name": tool, "arguments": args}}
                        with doorway.contextlib.closing(HTTPConnection(*server.server_address,
                                                                        timeout=3)) as conn:
                            conn.request("POST", "/mcp", json.dumps(msg), {
                                "Host": "relay.example.ts.net", "Authorization": "Bearer " + bearer,
                                "Content-Type": "application/json"})
                            response = conn.getresponse()
                            return response.status, json.loads(response.read())

                    def value(tool, args, bearer=key):
                        status, reply = call(tool, args, bearer)
                        self.assertEqual(status, 200)
                        text = reply["result"]["content"][0]["text"]
                        try:
                            return json.loads(text)
                        except json.JSONDecodeError:
                            return text

                    with doorway.contextlib.closing(HTTPConnection(*server.server_address, timeout=3)) as conn:
                        init = {"jsonrpc": "2.0", "id": 1, "method": "initialize",
                                "params": {"protocolVersion": doorway.PROTOCOL}}
                        conn.request("POST", "/mcp", json.dumps(init), {"Host": "relay.example.ts.net",
                            "Authorization": "Bearer " + key, "Content-Type": "application/json"})
                        self.assertEqual(json.loads(conn.getresponse().read())["result"]["protocolVersion"],
                                         doorway.PROTOCOL)
                    with doorway.contextlib.closing(HTTPConnection(*server.server_address, timeout=3)) as conn:
                        listing = {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}
                        conn.request("POST", "/mcp", json.dumps(listing), {"Host": "relay.example.ts.net",
                            "Authorization": "Bearer " + key, "Content-Type": "application/json"})
                        tools = json.loads(conn.getresponse().read())["result"]["tools"]
                        self.assertEqual([tool["name"] for tool in tools],
                                         ["list_profiles", "submit_job", "submit_task", "job_status"])
                    self.assertEqual(value("list_profiles", {}), {"profiles": ["toy"]})
                    request = {"profile": "toy", "requestId": "split-proof"}
                    pending = value("submit_job", request)
                    self.assertEqual(pending["status"], "pending")
                    job = pending["jobId"]
                    self.assertEqual(value("submit_job", request), pending)
                    self.assertEqual(value("job_status", {"jobId": job}), pending)
                    self.assertEqual(value("job_status", {"jobId": job}, other), "unknown_job")

                    current_profiles = doorway.profiles_at(root)
                    _, (_, proof) = doorway.inspect_job(db, current_profiles, job, int(time.time()))
                    self.assertEqual(real.request("GET", "/v1/tasks")[1]["tasks"], [])
                    with mock.patch.dict(os.environ, relay_env):
                        owner_relay = doorway.local_relay(real.port)
                        doorway.approve(db, current_profiles, job, proof, owner_relay, int(time.time()))
                        task_id = db.execute("SELECT relay_id FROM jobs WHERE id=?", (job,)).fetchone()[0]
                        self.assertEqual(real.wait_task(task_id)["status"], "completed")
                        doorway.refresh_status(db, job, owner_relay)
                    final = value("job_status", {"jobId": job})
                    self.assertEqual(final, {"jobId": job, "status": "completed"})
                    self.assertNotIn(task_id, json.dumps(final))
                    self.assertEqual(len(real.request("GET", "/v1/tasks")[1]["tasks"]), 1)

    def test_mcp_to_exact_owner_approval_to_one_real_task_and_status(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            profiles = {"toy": {"agentId": "reader", "cwd": tmp, "input": "fixture input"}}
            (root / "profiles.json").write_text(json.dumps(profiles))
            (root / "profiles.json").chmod(0o600)
            real = Relay({"id": "reader", "command": PYTHON, "args": ["-c", "print('private synthetic output')"],
                          "cwd": tmp, "readOnly": {"args": ["--read-only"]}},
                         env={"AGENT_RELAY_STATE_DIR": str(root / "relay-state")})
            self.addCleanup(real.close)
            cli = [PYTHON, "-m", "src.funnel_doorway", "--state", tmp, "--relay-port", str(real.port)]
            env = {**os.environ, "AGENT_RELAY_TOKEN": TOKEN}

            def run(*args, check=True):
                return subprocess.run([*cli, *args], env=env, check=check, capture_output=True,
                                      text=True, timeout=8)

            key = run("key-add", "connector-a", "toy").stdout.strip()
            other = run("key-add", "connector-b", "toy").stdout.strip()
            port = free_port()
            host = f"127.0.0.1:{port}"
            server = subprocess.Popen([*cli, "serve", "--port", str(port)],
                                      env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
            try:
                def rpc(method, params=None, bearer=key, path="/mcp", request_host=host,
                        http_method="POST", notification=False, extra_headers=None):
                    headers = {"Host": request_host, "Content-Type": "application/json", **(extra_headers or {})}
                    message = {"jsonrpc": "2.0", "method": method, "params": {} if params is None else params}
                    if not notification:
                        message["id"] = 1
                    if bearer:
                        headers["Authorization"] = "Bearer " + bearer
                    with doorway.contextlib.closing(HTTPConnection("127.0.0.1", port, timeout=4)) as conn:
                        conn.request(http_method, path, json.dumps(message), headers)
                        response = conn.getresponse()
                        body = response.read()
                        return response.status, json.loads(body) if body else None

                for _ in range(100):
                    try:
                        self.assertEqual(rpc("ping", bearer=None)[0], 401)
                        break
                    except ConnectionRefusedError:
                        time.sleep(.03)
                else:
                    self.fail("doorway never started")
                self.assertEqual(rpc("ping", request_host="other.tail0123.ts.net")[0], 403)
                self.assertEqual(rpc("ping", path="/v1/tasks")[0], 404)
                self.assertEqual(rpc("ping", extra_headers={"Origin": "https://fixture.invalid"})[0], 403)
                self.assertEqual(rpc("ping", extra_headers={"Content-Type": "text/plain"})[0], 415)
                self.assertEqual(rpc("ping", {"padding": "x" * doorway.MAX_BODY})[0], 413)
                self.assertEqual(rpc("ping", bearer=None, http_method="PUT")[0], 401)
                self.assertEqual(rpc("ping", http_method="PUT")[0], 405)
                self.assertEqual(rpc("initialize", {"protocolVersion": "2025-06-18"})[1]["result"]
                                 ["protocolVersion"], "2025-06-18")

                def call(tool, args, bearer=key):
                    code, obj = rpc("tools/call", {"name": tool, "arguments": args}, bearer)
                    self.assertEqual(code, 200)
                    return obj["result"]

                def value(tool, args):
                    return json.loads(call(tool, args)["content"][0]["text"])

                request = {"profile": "toy", "requestId": "synthetic-1"}
                pending = value("submit_job", request)
                job = pending["jobId"]
                self.assertEqual(pending, {"jobId": job, "status": "pending"})
                self.assertEqual(rpc("notifications/cancelled", {"requestId": 1}, notification=True),
                                 (202, None))
                self.assertEqual(rpc("notifications/initialized", notification=True), (202, None))
                self.assertEqual(rpc("notifications/cancelled", [], notification=True), (400, None))
                self.assertEqual(rpc("tools/call", {"name": "submit_job", "arguments": {
                    "profile": "toy", "requestId": "no-side-effect"}}, notification=True), (202, None))
                self.assertEqual([r["id"] for r in json.loads(run("pending").stdout)], [job])
                self.assertEqual(value("job_status", {"jobId": job}), pending)
                self.assertEqual(value("submit_job", request), pending)
                self.assertTrue(call("job_status", {"jobId": job}, other)["isError"])
                self.assertEqual(real.request("GET", "/v1/tasks")[1]["tasks"], [])
                proof = json.loads(run("inspect", job).stdout)["approvalDigest"]
                self.assertNotEqual(run("approve", job, "0" * 64, check=False).returncode, 0)
                approved = run("approve", job, proof, check=False)
                self.assertEqual(approved.returncode, 0, approved.stderr)
                self.assertNotEqual(run("approve", job, proof, check=False).returncode, 0)
                for _ in range(30):
                    run("refresh", job)
                    observed = value("job_status", {"jobId": job})
                    if observed["status"] in doorway.TERMINAL:
                        break
                    time.sleep(.05)
                self.assertEqual(observed, {"jobId": job, "status": "completed"})
                self.assertEqual(len(real.request("GET", "/v1/tasks")[1]["tasks"]), 1)
            finally:
                server.terminate()
                server.communicate(timeout=5)
