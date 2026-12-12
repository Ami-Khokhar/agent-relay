import json
import tempfile
import unittest
from pathlib import Path

from src import funnel_doorway as d


class ImageApprovalTests(unittest.TestCase):
    def test_only_pinned_jobs_are_public_and_image_change_voids_approval(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            path = root / "profiles.json"
            toy = {"agentId": "reader", "input": "check", "cwd": "/"}
            image = "sha256:" + "a" * 64
            path.write_text(json.dumps({"local": toy, "check": dict(toy, doorwayImage=image)}))
            profiles = d.profiles_at(root, isolated=True)
            self.assertEqual(list(profiles), ["check"])
            db = d.connect(":memory:")
            self.addCleanup(db.close)
            key = d.issue(db, "test", ["check"], profiles)
            principal = d.authenticate(db, "Bearer " + key, 10)
            job = d.dispatch_tool(db, principal, profiles, "submit_job",
                                  {"profile": "check", "requestId": "one"}, 10)["jobId"]
            _, (payload, digest) = d.inspect_job(db, profiles, job, 11)
            self.assertEqual(payload["doorwayImage"], image)
            profiles["check"]["doorwayImage"] = "sha256:" + "b" * 64
            with self.assertRaisesRegex(d.Refusal, "profile_changed"):
                d.approve(db, profiles, job, digest, None, 12)

    def test_invalid_image_reference_or_workspace_fails_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for image, cwd in [("latest", "/"), ("sha256:" + "a" * 64, "/private")]:
                (root / "profiles.json").write_text(json.dumps({
                    "check": {"agentId": "reader", "input": "x", "cwd": cwd, "doorwayImage": image}}))
                with self.assertRaises(d.Refusal):
                    d.profiles_at(root)

    def test_queued_image_change_and_unpinned_admission_are_refused(self):
        from relay_helpers import Relay, PYTHON
        image = "sha256:" + "a" * 64
        reader = {"id": "reader", "doorwayImage": image}
        blocker = {"id": "busy", "command": PYTHON, "args": ["-c", "import time; time.sleep(15)"]}
        relay = Relay([reader, blocker], env={"AGENT_RELAY_MAX_ACTIVE": "1"})
        self.addCleanup(relay.close)
        path = "/v1/doorway-tasks"
        payload = dict(agentId="reader", input="check", readOnly=True, cwd="/")
        self.assertEqual(relay.request("POST", path, payload)[0], 400)
        payload.update(doorwayImage=image)
        self.assertEqual(relay.request("POST", path, dict(payload, agentId="busy"))[0], 400)
        _, busy = relay.request("POST", "/v1/tasks", {"agentId": "busy", "input": "wait"})
        status, task = relay.request("POST", path, payload)
        self.assertEqual(status, 202, task)
        relay.write_registry([dict(reader, doorwayImage="sha256:" + "b"*64), blocker])
        self.assertEqual(relay.reload()[0], 200)
        self.assertEqual(relay.request("DELETE", "/v1/tasks/" + busy["id"])[0], 200)
        result = relay.wait_task(task["id"])
        self.assertEqual(result["status"], "failed")
        self.assertIn("doorway_policy_mismatch", result["error"])
