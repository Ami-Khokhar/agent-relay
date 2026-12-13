import json
import os
from pathlib import Path
import subprocess
import sys
import threading
import unittest
from unittest.mock import patch

from relay_helpers import Relay, McpClient, TOKEN
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


ROOT = Path(__file__).resolve().parents[1]


class StatusTest(unittest.TestCase):
    def setUp(self):
        self.requests = []
        requests = self.requests
        status_codes = self.status_codes = {}

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                path = self.path.split("?", 1)[0]
                requests.append((path, self.headers.get("Authorization")))
                values = {
                    "/healthz": {"ok": True, "registry": "private path"},
                    "/v1/status": {"agents": 1, "tasks": 1, "sessions": 0, "teams": 0,
                                   "workflows": 0, "active": 1, "queued": 0,
                                   "extra": "private prompt and output"},
                    "/v1/delegation/policy": {"configured": True, "policy": {"profile": "medium", "concurrency": 3, "guidance": "private"}},
                    "/v1/delegation/usage": {"active": 1},
                    "/v1/artifacts": {"artifacts": [{"title": "private"}]},
                }
                body = json.dumps(values.get(path, {})).encode()
                self.send_response(status_codes.get(path, 200 if path in values else 404))
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args):
                pass

        self.http = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.http.serve_forever, daemon=True)
        self.thread.start()
        self.addCleanup(self.http.server_close)
        self.addCleanup(self.http.shutdown)
        self.url = "http://127.0.0.1:%s" % self.http.server_port

    def run_status(self, *args, extra=None):
        env = {key: value for key, value in os.environ.items()
               if not key.startswith(("AGENT_RELAY_", "A2A_", "AGENT_ARTIFACTS_"))}
        env.update({"AGENT_RELAY_URL": self.url, "AGENT_ARTIFACTS_URL": self.url,
                    "AGENT_RELAY_TOKEN": "owner-secret"})
        env.update(extra or {})
        return subprocess.run([sys.executable, str(ROOT / "src/cli.py"), "status", *args],
                              env=env, text=True, capture_output=True, timeout=10)

    def test_status_reports_counts_without_private_content(self):
        proc = self.run_status("--json")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        result = json.loads(proc.stdout)
        self.assertEqual((result["relay"], result["agents"], result["tasks"], result["artifacts"]),
                         ("running", 1, 1, 1))
        self.assertEqual(result["delegation"]["active"], 1)
        for private in ("private", "secret", "owner-secret"):
            self.assertNotIn(private, proc.stdout)
        self.assertIn(("/v1/status", "Bearer owner-secret"), self.requests)
        self.assertFalse(any(path == "/v1/teams" for path, _ in self.requests))
        self.assertIn(("/v1/artifacts", None), self.requests)

    def test_older_or_unauthorized_relay_does_not_claim_owner_overview(self):
        for code, guidance in ((404, "Restart"), (401, "credentials")):
            self.requests.clear()
            self.status_codes["/v1/status"] = code
            data = json.loads(self.run_status("--json").stdout)
            self.assertEqual(data["relay"], "owner overview unavailable")
            self.assertIsNone(data["teams"])
            self.assertIn(guidance, " ".join(data["next_steps"]))
            self.assertFalse(any(path == "/v1/teams" for path, _ in self.requests))

    def test_worker_and_participant_never_use_owner_credentials(self):
        for context in ({"AGENT_RELAY_PARENT_TASK_ID": "task"}, {"AGENT_RELAY_TEAM_TOKEN": "participant"}):
            self.requests.clear()
            proc = self.run_status("--json", extra=context)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(json.loads(proc.stdout)["agents"], None)
            self.assertEqual(self.requests, [("/healthz", None)])

    def test_nonlocal_url_is_not_contacted_and_invalid_arguments_fail(self):
        result = self.run_status("--json", extra={"AGENT_RELAY_URL": "https://example.com"})
        self.assertEqual(json.loads(result.stdout)["relay"], "non-local")
        self.assertFalse(any(path == "/healthz" for path, _ in self.requests))
        self.assertEqual(self.run_status("--bad").returncode, 2)

    def test_offline_returns_useful_status_without_starting_service(self):
        self.http.shutdown()
        self.http.server_close()
        result = self.run_status("--json")
        data = json.loads(result.stdout)
        self.assertEqual(data["relay"], "unavailable")
        self.assertTrue(data["next_steps"])


class RealRelayStatusTest(unittest.TestCase):
    def test_cli_and_mcp_report_real_relay_without_starting_artifacts(self):
        relay = Relay([])
        self.addCleanup(relay.close)
        artifact_url = "http://127.0.0.1:1"
        env = {key: value for key, value in os.environ.items()
               if not key.startswith(("AGENT_RELAY_", "A2A_", "AGENT_ARTIFACTS_"))}
        env.update({"AGENT_RELAY_URL": relay.base, "AGENT_RELAY_TOKEN": TOKEN,
                    "AGENT_ARTIFACTS_URL": artifact_url})
        proc = subprocess.run([sys.executable, str(ROOT / "src/cli.py"), "status", "--json"],
                              env=env, text=True, capture_output=True, timeout=10)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        cli = json.loads(proc.stdout)
        self.assertEqual((cli["relay"], cli["agents"], cli["tasks"], cli["teams"]),
                         ("running", 0, 0, 0))
        self.assertIsNone(cli["artifacts"])
        with patch.dict(os.environ, env, clear=True):
            client = McpClient(relay.base, env={"AGENT_ARTIFACTS_URL": artifact_url})
            self.addCleanup(client.close)
            mcp = client.call_tool("get_relay_status", {})["structuredContent"]
        self.assertEqual(mcp, cli)
        self.assertIsNone(mcp["artifacts"])


if __name__ == "__main__":
    unittest.main()
