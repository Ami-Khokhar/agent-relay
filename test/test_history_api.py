"""History persists across relay processes and is available only to the owner."""
import tempfile
import unittest

from relay_helpers import PYTHON, Relay


class HistoryAPI(unittest.TestCase):
    def test_restart_and_authorization(self):
        agent = {"id": "echo", "command": PYTHON, "args": ["-c", "print('done')"]}
        with tempfile.TemporaryDirectory() as state:
            env = {"AGENT_RELAY_STATE_DIR": state}
            first = Relay(agent, env=env)
            try:
                status, submitted = first.submit(agentId="echo", sessionId="session", input="private")
                self.assertEqual(status, 202)
                self.assertEqual(first.wait_task(submitted["id"])["status"], "completed")
            finally:
                first.close()
            second = Relay(agent, env=env)
            try:
                status, result = second.request("GET", "/v1/history/tasks?agentId=echo")
                self.assertEqual(status, 200)
                self.assertEqual(result["tasks"][0]["id"], submitted["id"])
                self.assertNotIn("private", repr(result))
                self.assertEqual(second.request("GET", "/v1/history/usage")[1]["byAgent"][0]["taskCount"], 1)
                self.assertEqual(second.request("GET", "/v1/history/tasks")[0], 200)
                self.assertEqual(second.request("GET", "/v1/history/conversations")[0], 200)
                for path in ("tasks", "usage", "conversations"):
                    self.assertEqual(second.request("GET", "/v1/history/" + path, token="wrong")[0], 401)
            finally:
                second.close()
