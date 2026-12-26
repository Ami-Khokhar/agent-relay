import json
import os
import threading
import tempfile
import time
from pathlib import Path
import unittest
from unittest import mock
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, HTTPServer

from relay_helpers import PYTHON, TOKEN, Relay

from src import cloud_doorway as doorway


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

    def test_lab_refuses_funnel_state_without_changing_it(self):
        for name in ("doorway.sqlite3", "profiles.json"):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                broker = root / name
                broker.write_bytes(b"private broker state")
                broker.chmod(0o600)
                with self.assertRaisesRegex(doorway.Refusal, "separate"):
                    doorway.private_state(root)
                self.assertEqual(broker.read_bytes(), b"private broker state")
                self.assertFalse((root / "lab.sqlite3").exists())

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
            doorway.approve(self.db, PROFILES, job["jobId"], "no", self.relay, NOW)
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

class HttpTests(unittest.TestCase):
    def test_auth_precedes_discovery_and_non_mcp_routes_are_unavailable(self):
        local = doorway.DoorwayServer(("127.0.0.1", 0), doorway.Doorway)
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        local.root = Path(directory.name)
        profile_file = local.root / "lab-profiles.json"
        profile_file.write_text(json.dumps(PROFILES))
        profile_file.chmod(0o600)
        local.authority = "127.0.0.1:" + str(local.server_port)
        ready = threading.Event()
        def loop():
            with doorway.contextlib.closing(doorway.connect(":memory:")) as db:
                local.db = db
                local.key = doorway.issue(db, "client", ["toy"], PROFILES)
                local.other_key = doorway.issue(db, "other-client", ["second"], PROFILES)
                ready.set()
                local.serve_forever()
        thread = threading.Thread(target=loop, daemon=True)
        thread.start()
        self.assertTrue(ready.wait(4))
        self.addCleanup(local.server_close)
        self.addCleanup(thread.join, 4)
        self.addCleanup(local.shutdown)
        def send(path="/mcp", key=None, content=None, origin=None, content_type="application/json", extra=None):
            with doorway.contextlib.closing(HTTPConnection("127.0.0.1", local.server_port, timeout=4)) as http:
                headers = {"Content-Type": content_type}
                if key:
                    headers["Authorization"] = "Bearer " + key
                if origin is not None:
                    headers["Origin"] = origin
                headers.update(extra or {})
                body = content if isinstance(content, str) else json.dumps(content or {"jsonrpc": "2.0", "id": 1, "method": "tools/list"})
                http.request("POST", path, body=body, headers=headers)
                result = http.getresponse()
                return result.status, result.read()
        self.assertEqual(send()[0], 401)
        self.assertEqual(send("/v1/tasks", local.key)[0], 404)
        self.assertEqual(send(key=local.key, origin="https://elsewhere.invalid")[0], 403)
        self.assertEqual(send(key=local.key, origin="")[0], 403)
        self.assertEqual(send(key=local.key, extra={"Transfer-Encoding": "chunked"})[0], 400)
        self.assertEqual(send(key=local.key, extra={"MCP-Protocol-Version": "9999-01-01"})[0], 400)
        self.assertEqual(send(key=local.key, extra={"MCP-Protocol-Version": "2025-11-25"})[0], 200)
        with doorway.contextlib.closing(HTTPConnection("127.0.0.1", local.server_port, timeout=4)) as http:
            http.putrequest("POST", "/mcp")
            http.putheader("Content-Length", "0")
            http.putheader("Content-Length", "1")
            http.endheaders()
            response = http.getresponse()
            self.assertEqual(response.status, 400)
            response.read()
        for method, params in [(1, {}), ("tools/list", []), ("tools/call", {"name": []}),
                               ("tools/call", {"name": "list_profiles", "arguments": []}),
                               ("initialize", {"protocolVersion": []})]:
            self.assertEqual(send(key=local.key, content={"jsonrpc": "2.0", "id": 1,
                                                          "method": method, "params": params})[0], 400)
        self.assertEqual(send(key=local.key, content='{"jsonrpc":"2.0","id":1,"method":"tools/list","method":"initialize"}')[0], 400)
        with mock.patch.object(doorway, "authenticate", side_effect=doorway.sqlite3.OperationalError("private")):
            self.assertEqual(send(key=local.key), (503, b""))
        with mock.patch.object(doorway, "profiles_at", side_effect=OSError("private")):
            self.assertEqual(send(key=local.key, content={"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                                                          "params":{"name": "list_profiles"}}), (503, b""))

        self.assertEqual(send(key=local.key, content_type="text/plain")[0], 415)
        self.assertEqual(send(key=local.key, content={"padding": "x"*doorway.MAX_BODY})[0], 413)
        status, payload = send(key=local.key)
        self.assertEqual(status, 200)
        self.assertEqual([x["name"] for x in json.loads(payload)["result"]["tools"]],
                         ["list_profiles", "submit_job", "job_status"])

        def call_tool(key, ident, name, arguments):
            status, body = send(key=key, content={"jsonrpc": "2.0", "id": ident,
                "method": "tools/call", "params": {"name": name, "arguments": arguments}})
            self.assertEqual(status, 200)
            return json.loads(body)

        listed = call_tool(local.key, 2, "list_profiles", {})
        self.assertEqual(json.loads(listed["result"]["content"][0]["text"]), {"profiles": ["toy"]})
        self.assertEqual(json.loads(call_tool(local.other_key, 3, "list_profiles", {})
                                    ["result"]["content"][0]["text"]), {"profiles": ["second"]})
        args = {"profile": "toy", "requestId": "public-proof"}
        submitted = json.loads(call_tool(local.key, 4, "submit_job", args)
                               ["result"]["content"][0]["text"])
        self.assertEqual(submitted["status"], "pending")
        job = submitted["jobId"]
        self.assertEqual(json.loads(call_tool(local.key, 5, "submit_job", args)
                                    ["result"]["content"][0]["text"]), submitted)
        self.assertEqual(json.loads(call_tool(local.key, 6, "job_status", {"jobId": job})
                                    ["result"]["content"][0]["text"]), submitted)
        denied = call_tool(local.other_key, 7, "job_status", {"jobId": job})
        self.assertEqual(denied["result"]["content"][0]["text"], "unknown_job")

        _, (effective, proof) = doorway.inspect_job(local.db, PROFILES, job, int(time.time()))
        dispatched = []
        def fake_relay(method, path, body=None):
            dispatched.append((method, path, body))
            return {"id": "synthetic-task", "status": "queued"}
        doorway.approve(local.db, PROFILES, job, proof, fake_relay, int(time.time()))
        self.assertEqual(dispatched, [("POST", "/v1/tasks", effective)])
        self.assertEqual(json.loads(call_tool(local.key, 8, "job_status", {"jobId": job})
                                    ["result"]["content"][0]["text"])["status"], "queued")
        doorway.refresh_status(local.db, job,
                               lambda method, path: {"status": "completed"})
        final = json.loads(call_tool(local.key, 9, "job_status", {"jobId": job})
                           ["result"]["content"][0]["text"])
        self.assertEqual(final, {"jobId": job, "status": "completed"})
        self.assertNotIn("synthetic-task", json.dumps(final))


if __name__ == "__main__":
    unittest.main()
