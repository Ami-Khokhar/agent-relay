"""Tests for native doorway pinning and queue drift refusal."""
from __future__ import annotations

import os
import sys
import unittest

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
        status, body = server._create_task(self.request(doorwayAuto=True), _doorway=True)
        self.assertEqual(status, 400)
        self.assertEqual(body["error"], "doorway_policy_mismatch")


if __name__ == "__main__":
    unittest.main()
