import json
import os
import tempfile
import threading
import time
import unittest
from pathlib import Path
from urllib import error, request
from unittest import mock

from relay_helpers import PYTHON, TOKEN, Relay
from src import cloud_doorway as door
from src import doorway_poll as poll


class PollTests(unittest.TestCase):
    def test_real_relay_owner_approval_and_sanitized_outbound_sync(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            profiles = {"toy": {"agentId": "toy", "cwd": folder, "input": "fictional private input"}}
            toy = Relay({"id": "toy", "command": PYTHON, "args": ["-c", "print('private output')"],
                         "allowedRoots": [folder], "inheritEnv": [], "env": {},
                         "readOnly": {"args": ["--toy-read-only"]}})
            self.addCleanup(toy.close)
            key = "runner_" + "x" * 43
            for fname, content in (("runner.key", key), ("inbox-profiles.json", '["toy"]')):
                path = root / fname
                path.write_text(content)
                path.chmod(0o600)
            with door.DoorwayServer(("127.0.0.1", 0), poll.Inbox) as server:
                server.root = root
                server.authority = f"127.0.0.1:{server.server_port}"
                def serve():
                    with door.connect(":memory:") as db:
                        server.db = db
                        keys.append(door.issue(db, "connector-a", ["toy"], {"toy": None}))
                        keys.append(door.issue(db, "connector-b", ["toy"], {"toy": None}))
                        ready.set()
                        server.serve_forever()
                keys, ready = [], threading.Event()
                thread = threading.Thread(target=serve, daemon=True)
                thread.start()
                self.assertTrue(ready.wait(4))
                def call_rpc(secret, name, arguments):
                    data = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                            "params": {"name": name, "arguments": arguments}}
                    req = request.Request(f"http://{server.authority}/mcp", data=door.encode(data),
                                          headers={"Content-Type": "application/json", "Authorization": "Bearer " + secret})
                    with request.urlopen(req, timeout=3) as result:
                        return json.load(result)["result"]["content"][0]["text"]
                db = door.connect(folder + "/owner.sqlite3")
                try:
                    def send(payload):
                        response = poll.call_inbox(server.server_port, key, payload)
                        for sensitive in ("private input", "private output", "approvalDigest", "relay_id", "cwd"):
                            self.assertNotIn(sensitive, str(payload) + str(response))
                        return response
                    with self.assertRaisesRegex(door.Refusal, "unavailable"):
                        poll.call_inbox(server.server_port, keys[0], {"operation": "pull"})
                    with self.assertRaises(error.HTTPError) as refusal:
                        call_rpc(key, "list_profiles", {})
                    self.assertEqual(refusal.exception.code, 401)
                    job = json.loads(call_rpc(keys[0], "submit_job", {"profile": "toy", "requestId": "fixture"}))
                    jid = job["jobId"]
                    self.assertEqual(job["status"], "pending")
                    self.assertEqual(poll.sync(db, profiles, send, int(time.time())), 1)
                    self.assertEqual(poll.sync(db, profiles, send, int(time.time())), 0)
                    self.assertEqual(toy.request("GET", "/v1/tasks")[1]["tasks"], [])
                    _, (_, digest) = door.inspect_job(db, profiles, jid, int(time.time()))
                    with mock.patch.dict(os.environ, {"AGENT_RELAY_TOKEN": TOKEN}):
                        owner = door.local_relay(toy.port)
                    door.approve(db, profiles, jid, digest, owner, int(time.time()))
                    with self.assertRaisesRegex(door.Refusal, "not_pending"):
                        door.approve(db, profiles, jid, digest, owner, int(time.time()))
                    task = db.execute("SELECT relay_id FROM jobs WHERE id=?", (jid,)).fetchone()[0]
                    self.assertEqual(toy.wait_task(task)["status"], "completed")
                    door.refresh_status(db, jid, owner)
                    self.assertEqual(poll.sync(db, profiles, send, int(time.time())), 0)
                    # Late duplicate can't overwrite a terminal result.
                    send({"operation": "report", "jobId": jid, "status": "running"})
                    self.assertEqual(json.loads(call_rpc(keys[0], "job_status", {"jobId": jid})),
                                     {"jobId": jid, "status": "completed"})
                    self.assertEqual(call_rpc(keys[1], "job_status", {"jobId": jid}), "unknown_job")
                finally:
                    db.close()
                    server.shutdown()
                    thread.join(3)

    def test_removed_profiles_do_not_fill_the_pull_batch(self):
        with door.connect(":memory:") as db:
            profiles = {"old": None, "current": None}
            for i in range(8):
                secret = door.issue(db, f"older-{i}", ["old"], profiles)
                principal = door.authenticate(db, "Bearer " + secret, 100)
                for j in range(3):
                    door.dispatch_tool(db, principal, profiles, "submit_job",
                                       {"profile": "old", "requestId": f"job-{j}"}, 100)
            secret = door.issue(db, "current-key", ["current"], profiles)
            principal = door.authenticate(db, "Bearer " + secret, 101)
            current = door.dispatch_tool(db, principal, profiles, "submit_job",
                                         {"profile": "current", "requestId": "new"}, 101)
            self.assertEqual(
                [job["jobId"] for job in poll.pull(db, {"current": None}, 102)["jobs"]],
                [current["jobId"]],
            )

    def test_remote_payload_rollback_and_private_profiles(self):
        with door.connect(":memory:") as db:
            config = {"toy": {"agentId": "toy", "cwd": "/tmp/toy", "input": "fictional"}}
            job = {"jobId": "a" * 32, "connectorId": "b" * 32, "profile": "toy", "expires": 100}
            with self.assertRaisesRegex(door.Refusal, "envelope"):
                poll.sync(db, config, lambda _: {"jobs": [job, {**job, "input": "not permitted"}]}, 1)
            self.assertEqual(db.execute("SELECT count(*) FROM jobs").fetchone()[0], 0)
            self.assertEqual(poll.sync(db, config, lambda _: {"jobs": [{**job, "profile": "missing"}]}, 1), 0)
            self.assertEqual(poll.sync(db, config, lambda _: {"jobs": [{**job, "expires": 0}]}, 1), 0)

    def test_lost_ack_retries_only_status_across_local_restart(self):
        with tempfile.TemporaryDirectory() as root:
            dbfile = Path(root) / "state.sqlite"
            config = {"toy": {"agentId": "toy", "cwd": "/tmp/toy", "input": "fictional"}}
            job = {"jobId": "a" * 32, "connectorId": "b" * 32, "profile": "toy", "expires": 100}
            with door.connect(dbfile) as db:
                poll.sync(db, config, lambda _: {"jobs": [job]}, 1)
                door.deny(db, job["jobId"], 1)
                with self.assertRaises(door.Refusal):
                    poll.sync(db, config, lambda op: {"jobs": [job]} if op["operation"] == "pull" else {}, 1)
            db.close()
            events = []
            def remote(op):
                events.append(op)
                return {"jobs": [job]} if op["operation"] == "pull" else {"accepted": True}
            with door.connect(dbfile) as db:
                self.assertEqual(poll.sync(db, config, remote, 1), 0)
                self.assertEqual(poll.sync(db, config, remote, 1), 0)
            db.close()
            self.assertEqual([op for op in events if op["operation"] == "report"],
                             [{"operation": "report", "jobId": job["jobId"], "status": "denied"}])

    def test_projected_expiry_cannot_preempt_genuine_local_outcome(self):
        # The runner can observe the deadline while the local owner is
        # committing a valid pre-deadline claim. Expiry is only a projection;
        # it must not become a terminal outcome on the inbox first.
        config = {"toy": {"agentId": "toy", "cwd": "/tmp/toy", "input": "fictional"}}
        with door.connect(":memory:") as local, door.connect(":memory:") as cloud:
            key = door.issue(cloud, "client", ["toy"], {"toy": None})
            principal = door.authenticate(cloud, "Bearer " + key, 1)
            job = door.dispatch_tool(cloud, principal, {"toy": None}, "submit_job",
                                     {"profile": "toy", "requestId": "expiry-race"}, 1)["jobId"]
            deadline = 1 + door.TTL
            reports = []
            def remote(data):
                if data["operation"] == "pull":
                    return poll.pull(cloud, {"toy": None}, now)
                reports.append(data["status"])
                return poll.record(cloud, data["jobId"], data["status"])
            now = 1
            self.assertEqual(poll.sync(local, config, remote, now), 1)
            _, (_, digest) = door.inspect_job(local, config, job, deadline - 1)
            now = deadline
            self.assertEqual(poll.sync(local, config, remote, now), 0)
            self.assertEqual(reports, [])
            self.assertEqual(door.dispatch_tool(cloud, principal, {"toy": None}, "job_status",
                                                {"jobId": job}, now)["status"], "expired")
            # Commit the result of the owner operation timestamped before expiry.
            door.approve(local, config, job, digest,
                         lambda *_: {"id": "local-only", "status": "completed"}, deadline - 1)
            self.assertEqual(poll.sync(local, config, remote, now), 0)
            self.assertEqual(reports, ["completed"])
            self.assertEqual(door.dispatch_tool(cloud, principal, {"toy": None}, "job_status",
                                                {"jobId": job}, now)["status"], "completed")
