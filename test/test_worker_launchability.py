"""Discovery and task admission check launch prerequisites without starting a worker."""
from __future__ import annotations

import json
import os
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from relay_helpers import FAKE_ADAPTER, McpClient, PYTHON, Relay


@unittest.skipUnless(os.name == "posix", "local launch inspection is POSIX-only")
class WorkerLaunchabilityTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()

    def start(self, agents, **env):
        relay = Relay(agents, env=env)
        self.addCleanup(relay.close)
        return relay

    def make_worker(self, command):
        command.parent.mkdir(parents=True, exist_ok=True)
        command.write_text("#!/bin/sh\nprintf 'worker ran\\n'\n", encoding="utf-8")
        command.chmod(0o755)

    def listing(self, relay):
        status, payload = relay.request("GET", "/v1/agents")
        self.assertEqual(status, 200)
        return {agent["id"]: agent["launchability"] for agent in payload["agents"]}

    def test_missing_cli_is_discovered_and_refused_then_runs_without_restart(self):
        relay = self.start({"id": "local", "command": "toy-worker", "cwd": str(self.root),
                            "env": {"PATH": "tools"}})
        launch = self.listing(relay)["local"]
        self.assertEqual(launch["status"], "blocked")
        self.assertEqual(launch["reason"], "worker_command_unavailable")
        mcp = McpClient(relay.base)
        self.addCleanup(mcp.close)
        listed = mcp.call_tool("list_agents", {})
        payload = json.loads(listed["content"][0]["text"])
        self.assertEqual(payload["agents"][0]["launchability"], launch)

        request = dict(agentId="local", input="test", requestId="same")
        status, body = relay.submit(**request)
        self.assertEqual((status, body["error"]), (503, "agent_not_launchable"))
        self.assertNotIn("id", body)
        self.assertEqual(relay.request("GET", "/healthz")[1]["tasks"], 0)

        worker = self.root / "tools" / "toy-worker"
        self.make_worker(worker)
        self.assertEqual(self.listing(relay)["local"], {"status": "launchable"})
        task = relay.run_task(**request)
        self.assertEqual((task["status"], task["output"]), ("completed", "worker ran"))
        worker.unlink()
        status, replay = relay.submit(**request)
        self.assertEqual((status, replay["id"]), (200, task["id"]))

    def test_task_cwd_can_override_a_blocked_default(self):
        good = self.root / "good"
        self.make_worker(good / "toy-worker")
        relay = self.start({"id": "local", "command": "./toy-worker",
                            "cwd": str(self.root / "missing"), "allowedRoots": [str(self.root)]})
        self.assertEqual(self.listing(relay)["local"]["reason"], "invalid_worker_cwd")
        self.assertEqual(relay.run_task(agentId="local", input="test", cwd=str(good))["status"],
                         "completed")

    def test_stdio_and_http_listing_do_not_execute_or_probe(self):
        marker = self.root / "started"
        agents = [{"id": "stdio", "type": "stdio", "command": PYTHON,
                   "args": ["-c", f"open({str(marker)!r}, 'w').close()"]},
                  {"id": "http", "type": "http", "url": "http://127.0.0.1:1"}]
        relay = self.start(agents)
        listing = self.listing(relay)
        self.assertEqual(listing["stdio"], {"status": "launchable"})
        self.assertEqual(listing["http"], {"status": "unverified", "reason": "http_not_probed"})
        self.assertFalse(marker.exists())
        relay.write_registry([{"id": "stdio", "type": "stdio", "command": PYTHON,
                               "args": [FAKE_ADAPTER]}])
        self.assertEqual(relay.reload()[0], 200)
        self.assertEqual(relay.run_task(agentId="stdio", input="test")["status"], "completed")

    def test_queued_task_rechecks_executable_and_keeps_actionable_reason(self):
        command = self.root / "toy-worker"
        self.make_worker(command)
        relay = self.start([
            {"id": "hold", "command": PYTHON, "args": ["-c", "import time; time.sleep(30)"]},
            {"id": "next", "command": str(command)},
        ], AGENT_RELAY_MAX_ACTIVE="1")
        status, held = relay.submit(agentId="hold", input="hold slot")
        self.assertEqual(status, 202)
        status, queued = relay.submit(agentId="next", input="queued")
        self.assertEqual(status, 202)
        self.assertEqual(queued["status"], "queued")
        command.chmod(0o644)
        self.assertEqual(relay.request("DELETE", f"/v1/tasks/{held['id']}")[0], 200)
        outcome = relay.wait_task(queued["id"])
        self.assertEqual(outcome["status"], "failed")
        self.assertEqual(outcome["launchability"]["reason"], "worker_command_unavailable")
        self.assertNotIn("startedAt", outcome)


if __name__ == "__main__":
    unittest.main()
