"""Discovery and task admission check launch prerequisites without starting a worker."""
from __future__ import annotations

import json
import os
from pathlib import Path
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from relay_helpers import FAKE_ADAPTER, McpClient, PYTHON, Relay, SERVER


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

    def test_missing_cli_is_discovered_then_runs_without_restart(self):
        relay = self.start({"id": "local", "command": "toy-worker", "cwd": str(self.root),
                            "env": {"PATH": "tools"}})
        launch = self.listing(relay)["local"]
        self.assertEqual(launch["status"], "blocked")
        self.assertEqual(launch["reason"], "worker_command_unavailable")
        with patch.dict(os.environ, {"AGENT_RELAY_URL": "http://127.0.0.1:1"}):
            mcp = McpClient(relay.base)
        self.addCleanup(mcp.close)
        listed = mcp.call_tool("list_agents", {})
        payload = json.loads(listed["content"][0]["text"])
        self.assertIn("agents", payload, payload.get("error"))
        self.assertEqual(payload["agents"][0]["launchability"], launch)

        request = dict(agentId="local", input="test", requestId="same")
        status, refused = relay.submit(**dict(request, requestId="first"))
        self.assertEqual(status, 503)
        self.assertEqual(refused["error"], "agent_not_launchable")
        self.assertEqual(refused["launchability"]["reason"], "worker_command_unavailable")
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
        self.assertEqual(self.listing(relay)["local"]["reason"], "worker_cwd_unavailable")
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

    def test_queued_task_rechecks_executable_before_spawn(self):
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
        self.assertIn("worker_start_failed:", outcome["error"])
        self.assertIn("worker_command_unavailable", outcome["error"])
        self.assertIn("effective PATH", outcome["error"])

    def test_slow_blocked_dispatch_preflight_respects_deadline(self):
        command, slow = self.root / "worker", self.root / "slow"
        self.make_worker(command)
        wrapper = self.root / "relay.py"
        wrapper.write_text(
            "import os, sys, time\nfrom pathlib import Path\n"
            f"sys.path.insert(0, {str(Path(SERVER).parent)!r})\n"
            "import server\nstat = os.stat\n"
            "def slow_stat(path, *args, **kwargs):\n"
            f"    if path == {str(command)!r} and Path({str(slow)!r}).exists(): time.sleep(.3)\n"
            "    return stat(path, *args, **kwargs)\n"
            "os.stat = slow_stat\nsys.exit(server.main())\n", encoding="utf-8")
        relay = Relay([
            {"id": "hold", "command": PYTHON, "args": ["-c", "import time; time.sleep(30)"]},
            {"id": "next", "command": str(command)},
        ], env={"AGENT_RELAY_MAX_ACTIVE": "1"}, server=str(wrapper))
        self.addCleanup(relay.close)
        status, held = relay.submit(agentId="hold", input="hold")
        self.assertEqual(status, 202)
        status, queued = relay.submit(agentId="next", input="queued", timeoutMs=100)
        self.assertEqual(status, 202)
        self.assertEqual(queued["status"], "queued")
        command.unlink()
        slow.touch()
        self.assertEqual(relay.request("DELETE", f"/v1/tasks/{held['id']}")[0], 200)
        outcome = relay.wait_task(queued["id"])
        self.assertEqual(outcome["status"], "timed_out")
        self.assertIn("Agent exceeded", outcome["error"])

    def test_malformed_config_refuses_only_direct_submission_without_creating_task(self):
        relay = self.start({"id": "malformed", "type": "command", "command": ""})
        status, result = relay.submit(agentId="malformed", input="test")
        self.assertEqual((status, result["error"]), (503, "agent_not_launchable"))
        self.assertEqual(result["launchability"]["reason"], "invalid_worker_command")
        self.assertEqual(relay.request("GET", "/healthz")[1]["tasks"], 0)

    def test_missing_executable_consumes_workflow_retry_as_a_real_attempt(self):
        relay = self.start({"id": "flaky", "command": str(self.root / "missing")})
        status, submitted = relay.request("POST", "/v1/workflows", {"steps": [
            {"id": "work", "agentId": "flaky", "input": "test", "retries": 1}
        ]})
        self.assertEqual(status, 202)
        deadline = time.monotonic() + 8
        while True:
            status, flow = relay.request("GET", f"/v1/workflows/{submitted['id']}")
            self.assertEqual(status, 200)
            if flow["status"] not in ("queued", "running"):
                break
            self.assertLess(time.monotonic(), deadline, flow)
            time.sleep(.02)
        self.assertEqual(flow["status"], "failed")
        step = flow["steps"][0]
        self.assertEqual(step["attempts"], 2)
        self.assertEqual(len(set(step["taskIds"])), 2)
        self.assertIn("worker_start_failed", step["error"])

    def test_unrelated_spawn_error_retains_its_existing_text(self):
        wrapper = self.root / "relay.py"
        wrapper.write_text(
            "import errno, sys\n"
            f"sys.path.insert(0, {str(Path(SERVER).parent)!r})\n"
            "import server\n"
            "popen = server.subprocess.Popen\n"
            "def resource_limited(argv, *args, **kwargs):\n"
            "    if argv[-1:] == ['synthetic resource failure']:\n"
            "        raise OSError(errno.EMFILE, 'synthetic descriptor limit')\n"
            "    return popen(argv, *args, **kwargs)\n"
            "server.subprocess.Popen = resource_limited\n"
            "sys.exit(server.main())\n",
            encoding="utf-8")
        relay = Relay({"id": "local", "command": PYTHON}, server=str(wrapper))
        self.addCleanup(relay.close)
        task = relay.run_task(agentId="local", input="synthetic resource failure")
        self.assertEqual((task["status"], task["error"]), ("failed", "synthetic descriptor limit"))

    def test_stalled_discovery_does_not_block_task_admission_or_dispatch(self):
        started, release = self.root / "started", self.root / "release"
        slow_worker = self.root / "slow-discovery-worker"
        self.make_worker(slow_worker)
        wrapper = self.root / "relay.py"
        wrapper.write_text(
            "import os, sys, time\nfrom pathlib import Path\n"
            f"sys.path.insert(0, {str(Path(SERVER).parent)!r})\n"
            "import server\n"
            "stat = os.stat\n"
            "def slow_stat(path, *args, **kwargs):\n"
            f"    if path == {str(slow_worker)!r}:\n"
            f"        Path({str(started)!r}).touch()\n"
            f"        while not Path({str(release)!r}).exists(): time.sleep(.02)\n"
            "    return stat(path, *args, **kwargs)\n"
            "os.stat = slow_stat\n"
            "sys.exit(server.main())\n",
            encoding="utf-8")
        relay = Relay([{"id": "slow", "command": str(slow_worker)},
                       {"id": "local", "command": PYTHON, "args": ["-c", "print(42)"]}],
                      server=str(wrapper))
        self.addCleanup(relay.close)
        results = []
        thread = threading.Thread(target=lambda: results.append(
            relay.request("GET", "/v1/agents")), daemon=True)
        thread.start()
        try:
            deadline = time.monotonic() + 5
            while not started.exists():
                self.assertLess(time.monotonic(), deadline, "discovery did not start")
                time.sleep(.02)
            task = relay.run_task(agentId="local", input="test")
            self.assertEqual((task["status"], task["output"]), ("completed", "42"))
            self.assertTrue(thread.is_alive(), "discovery must still be stalled")
        finally:
            release.touch()
            thread.join(5)
        self.assertEqual([status for status, _ in results], [200])


if __name__ == "__main__":
    unittest.main()
