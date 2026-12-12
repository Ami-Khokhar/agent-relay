import json
import tempfile
import time
import unittest
from pathlib import Path

from src import funnel_doorway as d


class ScreenedIntake(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.profile = dict(agentId="reader", cwd=tmp.name, doorwayPin="a"*64,
                            policy="Read the demo workspace only.", mode="auto")
        self.write()
        self.db = d.connect(":memory:")
        self.addCleanup(self.db.close)
        self.now = int(time.time())
        self.key = d.issue(self.db, "client", ["demo"], self.profiles)
        self.pid = d.authenticate(self.db, "Bearer " + self.key, self.now)
        self.calls = []
        self.args = dict(profile="demo", requestId="one", task="Review the tests.")

    def write(self):
        path = self.root / "profiles.json"
        path.write_text(json.dumps({"demo": self.profile}))
        path.chmod(0o600)
        self.profiles = d.profiles_at(self.root)

    def submit(self, **changes):
        return d.dispatch_tool(self.db, self.pid, self.profiles, "submit_task", dict(self.args, **changes))

    def relay(self, method, path, body):
        self.calls.append((method, path, body))
        return {"id": "private", "status": "queued"}

    def route(self, answer):
        return d.route_next(self.db, self.root, self.relay, lambda text, policy, key: answer, "fixture")

    def test_exact_text_once_and_status_only(self):
        pending = self.submit()
        self.assertEqual(set(pending), {"jobId", "status"})
        self.assertEqual(self.submit(), pending)
        with self.assertRaisesRegex(d.Refusal, "request_id_conflict"):
            self.submit(task="Different task")
        with self.assertRaises(d.Refusal):
            self.submit(doorwayAuto=True)
        with self.assertRaises(d.Refusal):
            d.dispatch_tool(self.db, self.pid, self.profiles, "submit_job",
                            {"profile": "demo", "requestId": "bypass"})
        self.route("allow")
        self.route("allow")
        self.assertEqual(len(self.calls), 1)
        method, path, body = self.calls[0]
        self.assertEqual((method, path), ("POST", "/v1/doorway-tasks"))
        self.assertEqual(body["input"], self.args["task"])
        self.assertTrue(body["doorwayAuto"])
        self.assertEqual(body["doorwayState"], str(self.root.resolve()))
        self.assertEqual(self.submit()["status"], "queued")

    def test_no_bypass_before_screening_or_after_outage(self):
        job = self.submit()["jobId"]
        _, (_, digest) = d.inspect_job(self.db, self.profiles, job, self.now)
        for answer in (None, "hold"):
            if answer:
                self.route(answer)
            with self.assertRaises(d.Refusal):
                d.approve(self.db, self.profiles, job, digest, self.relay)
        self.assertFalse(self.calls)

    def test_suspicious_requests_never_auto_dispatch(self):
        for verdict in ("deny", "review", "escalate"):
            job = self.submit(requestId=verdict)["jobId"]
            self.route(verdict)
            self.assertEqual(self.submit(requestId=verdict)["status"],
                             "denied" if verdict == "deny" else "pending")
        self.assertFalse(self.calls)
        _, (_, digest) = d.inspect_job(self.db, self.profiles, job, self.now)
        d.approve(self.db, self.profiles, job, digest, self.relay)
        self.assertFalse(self.calls[0][2]["doorwayAuto"])

    def test_revoke_during_screening_blocks_dispatch(self):
        self.submit()
        def revoke(*_):
            d.revoke(self.db, "client")
            return "allow"
        d.route_next(self.db, self.root, self.relay, revoke, "fixture")
        self.assertFalse(self.calls)

    def test_existing_key_cannot_inherit_changed_grant(self):
        self.profile["policy"] = "Expanded permission"
        self.write()
        with self.assertRaises(d.Refusal):
            self.submit()

    def test_ambiguous_send_is_never_replayed(self):
        job = self.submit()["jobId"]
        def lost(*args):
            self.calls.append(args)
            raise OSError("dropped")
        d.route_next(self.db, self.root, lost, lambda *_: "allow", "fixture")
        self.route("allow")
        self.assertEqual(len(self.calls), 1)
        self.assertEqual(self.submit(), {"jobId": job, "status": "claimed"})

    def test_daily_budget_survives_archival(self):
        for number in range(10):
            job = self.submit(requestId=str(number))["jobId"]
            self.route("deny")
            d.archive(self.db, job)
        with self.assertRaisesRegex(d.Refusal, "job_limit"):
            self.submit(requestId="another")
        self.assertFalse(self.db.execute("SELECT count(*) FROM screening WHERE task!=''").fetchone()[0])

    def test_manual_profile_real_native_relay_with_synthetic_worker(self):
        import os
        import subprocess
        from unittest.mock import patch
        from relay_helpers import Relay, PYTHON, TOKEN
        reader = {"id": "reader", "command": PYTHON, "args": ["-c", "print('fixture')"],
                  "readOnly": {"args": ["--read-only"]}, "cwd": str(self.root)}
        relay = Relay(reader)
        self.addCleanup(relay.close)
        env = dict(os.environ, A2A_AGENTS_FILE=relay.config, AGENT_RELAY_TOKEN=TOKEN)
        pin = subprocess.check_output([PYTHON, "src/cli.py", "doorway-pin", "reader", str(self.root)],
                                      env=env, text=True).strip()
        self.profile.update(mode="manual", doorwayPin=pin)
        self.write()
        key = d.rotate(self.db, "client", ["demo"], self.profiles, self.now, 300)
        self.pid = d.authenticate(self.db, "Bearer " + key, self.now)
        job = self.submit()["jobId"]
        self.route("allow")
        self.assertFalse(self.calls)
        _, (_, digest) = d.inspect_job(self.db, self.profiles, job, self.now)
        with patch.dict(os.environ, env):
            owner = d.local_relay(relay.port)
            with self.assertRaises(d.RelayAdmissionRefusal) as refusal:
                owner("POST", "/v1/doorway-tasks", {
                    "agentId": "reader", "input": "test", "cwd": str(self.root),
                    "readOnly": True, "doorwayAuto": True, "doorwayPin": pin,
                    "doorwayState": "invalid-directory"})
            self.assertIn("doorway_policy_mismatch", str(refusal.exception))
            d.approve(self.db, self.profiles, job, digest, owner)
            task = self.db.execute("SELECT relay_id FROM jobs WHERE id=?", (job,)).fetchone()[0]
            self.assertEqual(relay.wait_task(task)["status"], "completed")
            d.refresh_status(self.db, job, owner)
        self.assertEqual(self.submit(), {"jobId": job, "status": "completed"})
