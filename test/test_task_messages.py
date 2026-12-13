"""A task's lifecycle is recorded in the shared message store, not on the task API."""
from __future__ import annotations

import os
import shutil
import sqlite3
import sys
import tempfile
import time
import unittest
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))

import messages
from relay_helpers import PYTHON, Relay

PROMPT = "PROMPT-TOKEN-554"
OUTPUT = "OUTPUT-TOKEN-554"
ECHO = "import sys; sys.stdout.write(sys.argv[1])"
SLEEP = "import time; time.sleep(30)"
DATA_KEYS = {"status", "parentTaskId", "rootTaskId", "sessionId", "depth"}


class TaskMessageTests(unittest.TestCase):
    def setUp(self):
        self.state = str(Path(tempfile.mkdtemp(prefix="a2a-task-messages-")).resolve())
        self.addCleanup(shutil.rmtree, self.state, True)

    def relay(self, agent):
        relay = Relay(agent, env={"AGENT_RELAY_STATE_DIR": self.state})
        self.addCleanup(relay.close)
        return relay

    def recorded(self, task_id, kinds, timeout=10):
        path = os.path.join(self.state, "messages.sqlite3")
        deadline = time.monotonic() + timeout
        found = []
        while time.monotonic() < deadline:
            try:
                if os.path.exists(path):
                    found = messages.MessageStore(path).list_context("task", task_id)
                    if [message["kind"] for message in found] == kinds:
                        return found
            except sqlite3.OperationalError:
                pass
            time.sleep(0.02)
        self.fail("recorded %r, expected %r" % ([message["kind"] for message in found], kinds))

    def assert_no_payload(self, recorded):
        text = repr(recorded)
        self.assertNotIn(PROMPT, text)
        self.assertNotIn(OUTPUT, text)
        for message in recorded:
            self.assertEqual(set(message["data"]) - DATA_KEYS, set())
            self.assertNotIn("input", message["data"])
            self.assertNotIn("output", message["data"])

    def test_a_completed_task_records_one_finished_message(self):
        relay = self.relay({"id": "echo", "command": PYTHON, "args": ["-c", ECHO, OUTPUT]})
        status, submitted = relay.submit(agentId="echo", input=PROMPT)
        self.assertEqual(status, 202)
        task = relay.wait_task(submitted["id"])
        self.assertEqual(task["status"], "completed", task)
        recorded = self.recorded(submitted["id"], ["finished"])
        message = recorded[0]
        self.assertEqual(message["context_kind"], "task")
        self.assertEqual(message["context_id"], submitted["id"])
        self.assertEqual(message["sender"], "echo")
        self.assertEqual(message["body"], "completed")
        self.assertEqual(message["data"]["status"], "completed")
        self.assertEqual(message["data"]["sessionId"], submitted["sessionId"])
        self.assertEqual(message["data"]["depth"], 0)
        self.assertNotIn("parentTaskId", message["data"])
        self.assertNotIn("rootTaskId", message["data"])
        self.assert_no_payload(recorded)

    def test_a_cancelled_task_records_one_cancelled_message(self):
        relay = self.relay({"id": "sleep", "command": PYTHON, "args": ["-c", SLEEP]})
        status, submitted = relay.submit(agentId="sleep", input=PROMPT)
        self.assertEqual(status, 202)
        deadline = time.monotonic() + 10
        task = None
        while time.monotonic() < deadline:
            _, task = relay.request("GET", "/v1/tasks/" + submitted["id"])
            if task["status"] == "running":
                break
            time.sleep(0.02)
        self.assertEqual(task["status"], "running", task)
        code, cancelled = relay.request("DELETE", "/v1/tasks/" + submitted["id"])
        self.assertEqual((code, cancelled["status"]), (200, "cancelled"))
        recorded = self.recorded(submitted["id"], ["cancelled"])
        message = recorded[0]
        self.assertEqual(message["context_id"], submitted["id"])
        self.assertEqual(message["sender"], "sleep")
        self.assertEqual(message["body"], "cancelled")
        self.assertEqual(message["data"]["status"], "cancelled")
        self.assert_no_payload(recorded)


if __name__ == "__main__":
    unittest.main()
