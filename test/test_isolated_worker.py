"""Tests for the isolated doorway Docker boundary."""
from __future__ import annotations

import os
import sys
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "src"))
import isolated_worker
import server


class IsolatedWorkerTests(unittest.TestCase):
    def setUp(self):
        self.saved = {name: getattr(server, name) for name in
                      ("AGENTS", "TASKS", "QUEUE", "REQUEST_IDS", "ACTIVE")}
        server.AGENTS = {}
        server.TASKS = {}
        server.QUEUE = []
        server.REQUEST_IDS = {}
        server.ACTIVE = 0

    def tearDown(self):
        for name, value in self.saved.items():
            setattr(server, name, value)

    def test_accepts_only_lowercase_sha256_image_ids(self):
        self.assertTrue(isolated_worker.valid_image_id("sha256:" + "a" * 64))
        for value in ("sha256:" + "A" * 64, "sha256:" + "a" * 63, "repo:tag", None):
            with self.subTest(value=value):
                self.assertFalse(isolated_worker.valid_image_id(value))

    def test_docker_policy_has_no_host_resources_or_network(self):
        argv = isolated_worker.docker_argv("sha256:" + "a" * 64)
        self.assertIn("--network=none", argv)
        self.assertIn("--read-only", argv)
        self.assertIn("--workdir=/", argv)
        self.assertIn("--memory=2g", argv)
        self.assertIn("--cpus=2", argv)
        self.assertFalse(any(arg.startswith("--mount") or arg.startswith("-v") for arg in argv))

    def test_admission_binds_image_and_root_working_directory(self):
        image = "sha256:" + "a" * 64
        server.AGENTS["reader"] = {"id": "reader", "type": "command", "args": [],
                                   "command": "unused", "doorwayImage": image}
        status, body = server._create_task({"agentId": "reader", "input": "check", "cwd": "/",
                                            "doorwayImage": image, "readOnly": True})
        self.assertEqual(status, 202)
        task = server.TASKS[body["id"]]
        self.assertEqual(task["cwd"], "/")
        self.assertEqual(task["_doorway_image"], image)
        status, refusal = server._create_task({"agentId": "reader", "input": "check", "cwd": "/",
                                               "doorwayImage": "sha256:" + "b" * 64})
        self.assertEqual(status, 400)
        self.assertEqual(refusal["error"], "doorway_policy_mismatch")
        status, refusal = server._create_task({"agentId": "reader", "input": "check", "cwd": "/tmp",
                                               "doorwayImage": image})
        self.assertEqual(status, 400)
        self.assertEqual(refusal["error"], "doorway_policy_mismatch")


if __name__ == "__main__":
    unittest.main()
