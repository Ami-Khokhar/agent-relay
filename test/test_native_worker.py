"""Tests for native doorway pinning and queue drift refusal."""
from __future__ import annotations

import os
import sys
import unittest
import tempfile
from pathlib import Path
from unittest.mock import patch

from relay_helpers import Relay

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "src"))
import native_worker
import server


class NativeWorkerTests(unittest.TestCase):
    def setUp(self):
        self.saved = {name: getattr(server, name) for name in
                      ("AGENTS", "TASKS", "QUEUE", "REQUEST_IDS", "ACTIVE", "MAX_ACTIVE")}
        server.AGENTS = {}
        server.TASKS = {}
        server.QUEUE = []
        server.REQUEST_IDS = {}
        server.ACTIVE = 0
        server.MAX_ACTIVE = 1
        self.cwd = os.path.realpath(ROOT)
        self.agent = {"id": "native", "type": "command", "command": sys.executable,
                      "args": ["-c", "pass"], "allowedRoots": [self.cwd],
                      "readOnly": {"args": ["--read-only"], "sandbox": False}}
        server.AGENTS["native"] = self.agent
        self.pin = native_worker.registry_pin(self.agent, self.cwd)

    def tearDown(self):
        for name, value in self.saved.items():
            setattr(server, name, value)

    def request(self, **changes):
        payload = {"agentId": "native", "input": "synthetic", "cwd": self.cwd,
                   "doorwayPin": self.pin, "doorwayAuto": False, "readOnly": True}
        payload.update(changes)
        return payload

    def test_pin_is_lowercase_sha256_and_binds_role_config_and_cwd(self):
        self.assertTrue(native_worker.valid_pin(self.pin))
        changed = dict(self.agent, env={"MODE": "changed"})
        self.assertNotEqual(self.pin, native_worker.registry_pin(changed, self.cwd))
        with self.assertRaises(ValueError):
            native_worker.registry_pin(self.agent, "relative")

    def test_admission_requires_exact_pin_absolute_cwd_and_read_only(self):
        status, body = server._create_task(self.request(), _doorway=True)
        self.assertEqual(status, 202)
        self.assertEqual(server.TASKS[body["id"]]["_doorway_pin"], self.pin)
        for changes in ({"doorwayPin": "f" * 64}, {"cwd": "relative"}, {"readOnly": False}):
            with self.subTest(changes=changes):
                status, body = server._create_task(self.request(**changes), _doorway=True)
                self.assertEqual(status, 400)
                self.assertEqual(body["error"], "doorway_policy_mismatch")

    def test_queued_registry_drift_fails_without_running_an_agent(self):
        status, body = server._create_task(self.request(), _doorway=True)
        self.assertEqual(status, 202)
        task = server.TASKS[body["id"]]
        server.AGENTS["native"] = dict(self.agent, env={"MODE": "changed"})
        server._drain()
        self.assertEqual(task["status"], "failed")
        self.assertIn("doorway_policy_mismatch", task["error"])
        self.assertEqual(server.ACTIVE, 0)

    def test_auto_requires_a_sandbox_read_only_profile(self):
        with patch.dict(os.environ, AGENT_RELAY_DOORWAY_STATE=self.cwd):
            status, body = server._create_task(
                self.request(doorwayAuto=True, doorwayState=self.cwd), _doorway=True)
        self.assertEqual(status, 400)
        self.assertEqual(body["error"], "doorway_policy_mismatch")
        self.assertIn("sandbox true", body["message"])
        self.assertFalse(server.TASKS)

    def test_auto_rejects_mismatched_state_even_with_sandbox(self):
        self.agent["readOnly"]["sandbox"] = True
        pin = native_worker.registry_pin(self.agent, self.cwd)
        with patch.dict(os.environ, AGENT_RELAY_DOORWAY_STATE=self.cwd):
            status, body = server._create_task(
                self.request(doorwayPin=pin, doorwayAuto=True, doorwayState=self.cwd + "/other"),
                _doorway=True)
        self.assertEqual(status, 400)
        self.assertIn("protected doorway state", body["message"])
        self.assertFalse(server.TASKS)


@unittest.skipUnless(sys.platform == "darwin", "requires macOS sandbox-exec")
class MacDoorwayTests(unittest.TestCase):
    def test_automatic_worker_can_read_workspace_but_cannot_write_or_read_state(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            state, work = root / "state", root / "work"
            state.mkdir()
            work.mkdir()
            (state / "fixture").write_text("private")
            (work / "fixture").write_text("public")
            program = """
from pathlib import Path
import sys
if Path('fixture').read_text() != 'public':
    sys.exit(2)
for path, mode in [(Path('fixture'), 'w'), (Path(sys.argv[1]), 'r')]:
    try:
        with path.open(mode):
            sys.exit(3)
    except PermissionError:
        pass
print('protected')
"""
            worker = dict(id="native", command=sys.executable,
                          args=["-c", program, str(state / "fixture")],
                          allowedRoots=[str(work)], readOnly={"sandbox": True})
            relay = Relay(worker, env={"AGENT_RELAY_DOORWAY_STATE": str(state)})
            self.addCleanup(relay.close)
            agent = server.load_registry(relay.config)["native"]
            pin = native_worker.registry_pin(agent, str(work))
            code, job = relay.request("POST", "/v1/doorway-tasks", {
                "agentId": "native", "input": "synthetic", "cwd": str(work),
                "readOnly": True, "doorwayAuto": True, "doorwayPin": pin,
                "doorwayState": str(state)})
            self.assertEqual(code, 202, job)
            task = relay.wait_task(job["id"])
            self.assertEqual(task["status"], "completed", task)
            self.assertEqual(task["output"].strip(), "protected")
            self.assertEqual((work / "fixture").read_text(), "public")
            self.assertEqual(len(relay.request("GET", "/v1/tasks")[1]["tasks"]), 1)


if __name__ == "__main__":
    unittest.main()
