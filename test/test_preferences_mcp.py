"""Delegation preferences through MCP and a real loopback relay."""
import os
import tempfile
import sys
import unittest
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))
from relay_helpers import Relay, TOKEN
import mcp_server
import delegation_preferences


class PreferencesMcpTests(unittest.TestCase):
    def test_proposal_stays_pending_and_does_not_change_effective_policy(self):
        with tempfile.TemporaryDirectory() as state:
            preferences_file = os.path.join(state, "preferences.json")
            with mock.patch.dict(os.environ, {"AGENT_RELAY_PREFERENCES_FILE": preferences_file}):
                delegation_preferences.set_policy({"maxTasks": 7}, workspace=os.getcwd())
            relay = Relay([], env={"AGENT_RELAY_STATE_DIR": state,
                                   "AGENT_RELAY_PREFERENCES_FILE": preferences_file})
            self.addCleanup(relay.close)
            with mock.patch.dict(os.environ, {"AGENT_RELAY_TOKEN": TOKEN}, clear=False):
                handle = mcp_server.create_http_handler(relay.base, timeout=5)
                def call(name, args):
                    result = handle({"method": "tools/call", "params": {"name": name, "arguments": args}})
                    self.assertNotIn("isError", result, result)
                    return result["structuredContent"]
                before = call("get_delegation_policy", {})
                self.assertTrue(before["configured"])
                self.assertEqual(before["policy"]["maxTasks"], 7)
                usage = call("get_usage", {})
                self.assertEqual(usage["active"], 0)
                self.assertIsNone(usage["tree"])
                proposal = call("propose_policy_change", {"changes": {"maxTasks": 2}, "reason": "limit work"})
                self.assertEqual(proposal["status"], "pending")
                self.assertEqual(call("get_delegation_policy", {}), before)
                self.assertTrue(call("list_policy_changes", {})["history"])
