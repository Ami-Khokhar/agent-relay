"""Configured preference admission and owner-only policy endpoints."""
import os
import sys
import tempfile
import time
import unittest
from unittest import mock
from urllib.parse import quote

sys.path.insert(0, os.path.dirname(__file__))
sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(__file__)), "src"))
import delegation_preferences as prefs
from relay_helpers import PYTHON, Relay


class PreferenceAdmissionTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.path = os.path.join(self.temp.name, "preferences.json")
        patch = mock.patch.dict(os.environ, {"AGENT_RELAY_PREFERENCES_FILE": self.path})
        patch.start()
        self.addCleanup(patch.stop)
        agents = [{"id": name, "command": PYTHON, "args": ["-c", "import time; time.sleep(5)"]}
                  for name in ("a", "b", "c")]
        self.relay = Relay(agents, env={"AGENT_RELAY_PREFERENCES_FILE": self.path})
        self.addCleanup(self.relay.close)

    def test_scope_inheritance_budget_and_timeout(self):
        prefs.set_policy({"concurrency": 1, "maxTasks": 1, "maxDepth": 1, "timeoutMs": 2000}, session_id="strict")
        status, root = self.relay.submit(agentId="a", input="x", sessionId="strict")
        self.assertEqual(status, 202)
        self.assertEqual(root["timeoutMs"], 2000)
        status, child = self.relay.submit(agentId="b", input="x", parentTaskId=root["id"], sessionId="other")
        self.assertEqual(status, 202)
        self.assertEqual(child["sessionId"], "other")
        status, body = self.relay.submit(agentId="c", input="x", parentTaskId=root["id"])
        self.assertEqual((status, body["error"]), (429, "delegation_budget_exhausted"))
        status, usage = self.relay.request("GET", "/v1/delegation/usage?taskId=" + quote(root["id"]))
        self.assertEqual((status, usage["tree"]["used"], usage["tree"]["remaining"]), (200, 1, 0))
        status, other = self.relay.submit(agentId="a", input="x", sessionId="other")
        self.assertEqual(status, 202)
        self.assertEqual(other["timeoutMs"], 900000)

    def test_agent_default_workspace_and_environment_depth_cap(self):
        prefs.set_policy({"maxDepth": 2, "maxTasks": 10, "timeoutMs": 3000}, workspace=self.temp.name)
        agents = [{"id": name, "cwd": self.temp.name, "command": PYTHON,
                   "args": ["-c", "import time; time.sleep(5)"]} for name in ("a", "b", "c")]
        relay = Relay(agents, env={"AGENT_RELAY_PREFERENCES_FILE": self.path,
                                   "AGENT_RELAY_MAX_DELEGATION_DEPTH": "1",
                                   "AGENT_RELAY_MAX_DELEGATED_TASKS": "1"})
        self.addCleanup(relay.close)
        _, root = relay.submit(agentId="a", input="x")
        self.assertEqual(root["timeoutMs"], 3000)
        _, child = relay.submit(agentId="b", input="x", parentTaskId=root["id"])
        status, result = relay.submit(agentId="c", input="x", parentTaskId=child["id"])
        self.assertEqual((status, result["error"]), (409, "delegation_depth_exceeded"))
        status, result = relay.submit(agentId="c", input="x", parentTaskId=root["id"])
        self.assertEqual((status, result["error"]), (429, "delegation_budget_exhausted"))
        policy = relay.request("GET", "/v1/delegation/policy?taskId=" + root["id"])[1]["policy"]
        self.assertEqual((policy["maxDepth"], policy["maxTasks"]), (1, 1))

    def test_concurrency_and_explicit_timeout_cap(self):
        prefs.set_policy({"concurrency": 1, "timeoutMs": 2000})
        self.assertEqual(self.relay.submit(agentId="a", input="x", timeoutMs=2001)[0], 400)
        _, first = self.relay.submit(agentId="a", input="x")
        _, second = self.relay.submit(agentId="b", input="x")
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            a = self.relay.request("GET", "/v1/tasks/" + first["id"])[1]
            b = self.relay.request("GET", "/v1/tasks/" + second["id"])[1]
            if a["status"] == "running":
                break
            time.sleep(0.02)
        self.assertEqual((a["status"], b["status"]), ("running", "queued"))
        usage = self.relay.request("GET", "/v1/delegation/usage")[1]
        self.assertEqual((usage["active"], usage["max"]), (1, 1))

    def test_fifo_and_cancelling_queued_head_releases_next_task(self):
        prefs.set_policy({"concurrency": 3})
        prefs.set_policy({"concurrency": 1}, session_id="strict")
        _, first = self.relay.submit(agentId="a", input="x")
        _, blocked = self.relay.submit(agentId="b", input="x", sessionId="strict")
        _, later = self.relay.submit(agentId="c", input="x")
        self.assertEqual(self.relay.request("GET", "/v1/tasks/" + blocked["id"])[1]["status"], "queued")
        self.assertEqual(self.relay.request("GET", "/v1/tasks/" + later["id"])[1]["status"], "queued")
        self.assertEqual(self.relay.request("DELETE", "/v1/tasks/" + blocked["id"])[0], 200)
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            status = self.relay.request("GET", "/v1/tasks/" + later["id"])[1]["status"]
            if status == "running":
                break
            time.sleep(0.02)
        self.assertEqual(status, "running")
        self.assertEqual(self.relay.request("GET", "/v1/tasks/" + first["id"])[1]["status"], "running")

    def test_proposal_does_not_apply_and_endpoints_require_owner(self):
        status, before = self.relay.request("GET", "/v1/delegation/policy")
        self.assertEqual((status, before["configured"]), (200, False))
        status, proposal = self.relay.request("POST", "/v1/delegation/proposals", {"changes": {"concurrency": 1}, "reason": "test"})
        self.assertEqual((status, proposal["status"]), (201, "pending"))
        self.assertFalse(self.relay.request("GET", "/v1/delegation/policy")[1]["configured"])
        self.assertEqual(self.relay.request("GET", "/v1/delegation/history", token="wrong")[0], 401)
        self.assertEqual(self.relay.request("POST", "/v1/delegation/approve", {"id": proposal["id"]})[0], 404)
