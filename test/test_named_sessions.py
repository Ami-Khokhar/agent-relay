"""Named session API and persistence behavior."""
from __future__ import annotations

import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))) + "/src")
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from named_sessions import NamedSessions
from relay_helpers import PYTHON, Relay


class NamedSessionTests(unittest.TestCase):
    def test_api_create_rename_filter_and_session_name_on_tasks(self):
        with tempfile.TemporaryDirectory() as state_dir:
            relay = Relay({"id": "echo", "command": PYTHON,
                           "args": ["-c", "import sys; print(sys.argv[1])"]},
                          env={"AGENT_RELAY_STATE_DIR": state_dir})
            try:
                status, record = relay.request("POST", "/v1/sessions", {"name": "Planning"})
                self.assertEqual(status, 201)
                self.assertEqual(record["name"], "Planning")
                _, task = relay.submit(agentId="echo", input="x", sessionId=record["sessionId"])
                relay.wait_task(task["id"])
                _, listing = relay.request("GET", "/v1/tasks?sessionId=" + record["sessionId"])
                self.assertEqual(listing["tasks"][0]["sessionName"], "Planning")
                self.assertEqual(relay.request("POST", f"/v1/sessions/{record['sessionId']}/rename",
                                               {"name": "Review"})[1]["name"], "Review")
                _, filtered = relay.request("GET", "/v1/sessions?name=Review")
                self.assertEqual(len(filtered["sessions"]), 1)
                self.assertEqual(filtered["sessions"][0]["sessionId"], record["sessionId"])
                _, tasks = relay.request("GET", "/v1/tasks?sessionId=" + record["sessionId"])
                self.assertEqual(tasks["tasks"][0]["sessionName"], "Review")
                self.assertEqual(relay.request("GET", "/v1/sessions", token=None)[0], 401)
            finally:
                relay.close()

    def test_cancel_updates_active_task_count_and_activity(self):
        with tempfile.TemporaryDirectory() as state_dir:
            relay = Relay({"id": "slow", "command": PYTHON,
                           "args": ["-c", "import time; time.sleep(30)"]},
                          env={"AGENT_RELAY_STATE_DIR": state_dir})
            try:
                _, session = relay.request("POST", "/v1/sessions", {"name": "Cancel"})
                _, task = relay.submit(agentId="slow", input="x", sessionId=session["sessionId"])
                before = relay.request("GET", "/v1/sessions")[1]["sessions"][0]
                self.assertEqual(before["activeTasks"], 1)
                status, cancelled = relay.request("DELETE", f"/v1/tasks/{task['id']}")
                self.assertEqual(status, 200)
                self.assertEqual(cancelled["status"], "cancelled")
                after = relay.request("GET", "/v1/sessions")[1]["sessions"][0]
                self.assertEqual(after["activeTasks"], 0)
                self.assertGreaterEqual(after["lastActivityAt"], before["lastActivityAt"])
            finally:
                relay.close()

    def test_persisted_names_survive_store_reopen(self):
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "names.json")
            first = NamedSessions(path)
            status, record = first.create("Persist", [])
            self.assertEqual(status, 201)
            reopened = NamedSessions(path)
            self.assertEqual(reopened.list(None, [])['sessions'][0]['sessionId'], record['sessionId'])


if __name__ == "__main__":
    unittest.main()
