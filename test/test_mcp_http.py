"""MCP over Streamable HTTP: /mcp serves the same tool table the stdio interface does."""
from __future__ import annotations

import json
import os
import sys
import threading
import unittest
from http.server import ThreadingHTTPServer
from urllib import error as urlerror
from urllib import request as urlrequest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))
import server  # noqa: E402

TOKEN = "relay-test-token"


class McpHttpTests(unittest.TestCase):
    """One handler in process, so the loopback hop the endpoint makes is the real one."""

    def setUp(self):
        self.saved = {name: getattr(server, name)
                      for name in ("AGENTS", "TOKEN", "TASKS", "QUEUE", "REQUEST_IDS", "ACTIVE")}
        self.saved_env = os.environ.get("AGENT_RELAY_TOKEN")
        server.AGENTS = {"echo": {"id": "echo", "type": "command", "command": sys.executable,
                                  "args": ["-c", "print('ok')"], "capabilities": {}}}
        server.TOKEN = TOKEN
        server.TASKS, server.QUEUE, server.REQUEST_IDS, server.ACTIVE = {}, [], {}, 0
        # The endpoint calls the relay it serves, so the MCP side reads the same credential.
        os.environ["AGENT_RELAY_TOKEN"] = TOKEN
        server.MCP_HANDLERS.clear()
        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), server.Handler)
        self.httpd.daemon_threads = True
        self.addCleanup(self.restore)
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()
        self.url = "http://127.0.0.1:%d/mcp" % self.httpd.server_address[1]

    def restore(self):
        self.httpd.shutdown()
        self.httpd.server_close()
        server.MCP_HANDLERS.clear()
        for name, value in self.saved.items():
            setattr(server, name, value)
        if self.saved_env is None:
            os.environ.pop("AGENT_RELAY_TOKEN", None)
        else:
            os.environ["AGENT_RELAY_TOKEN"] = self.saved_env

    def post(self, payload, token=TOKEN, method="POST", raw=None):
        body = raw if raw is not None else json.dumps(payload).encode("utf-8")
        headers = {"content-type": "application/json"}
        if token:
            headers["authorization"] = f"Bearer {token}"
        request = urlrequest.Request(self.url, data=body, headers=headers, method=method)
        try:
            with urlrequest.urlopen(request, timeout=20) as response:
                text = response.read().decode("utf-8")
                return response.status, (json.loads(text) if text else None)
        except urlerror.HTTPError as exc:
            text = exc.read().decode("utf-8")
            return exc.code, (json.loads(text) if text else None)

    def call(self, name, arguments=None, request_id=1):
        return self.post({"jsonrpc": "2.0", "id": request_id, "method": "tools/call",
                          "params": {"name": name, "arguments": arguments or {}}})

    def test_initialize_reports_the_server_and_its_instructions(self):
        status, payload = self.post({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                                     "params": {"protocolVersion": "2025-06-18"}})
        self.assertEqual(status, 200)
        result = payload["result"]
        self.assertEqual(result["serverInfo"]["name"], "agent-relay")
        self.assertEqual(result["protocolVersion"], "2025-06-18")
        self.assertIn("delegate", result["instructions"])

    def test_tools_list_is_the_stdio_table(self):
        status, payload = self.post({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
        self.assertEqual(status, 200)
        names = {tool["name"] for tool in payload["result"]["tools"]}
        self.assertTrue({"delegate", "get_task", "wait_task", "list_agents"} <= names)

    def test_a_tool_call_reaches_the_relay_and_returns_its_answer(self):
        status, payload = self.call("list_agents")
        self.assertEqual(status, 200)
        self.assertEqual([agent["id"] for agent in payload["result"]["structuredContent"]["agents"]], ["echo"])

    def test_delegate_through_http_creates_the_same_task_as_stdio(self):
        status, payload = self.call("delegate", {"agentId": "echo", "input": "hello", "waitMs": 10000})
        self.assertEqual(status, 200)
        result = payload["result"]["structuredContent"]
        self.assertEqual(result["status"], "completed")
        self.assertEqual(result["output"].strip(), "ok")
        self.assertIn(result["id"], server.TASKS)

    def test_the_endpoint_needs_the_owner_token(self):
        status, payload = self.post({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}, token=None)
        self.assertEqual(status, 401)
        self.assertEqual(payload["error"], "unauthorized")

    def test_another_token_is_refused(self):
        status, payload = self.post({"jsonrpc": "2.0", "id": 4, "method": "tools/list"}, token="wrong")
        self.assertEqual(status, 401)
        self.assertEqual(payload["error"], "unauthorized")

    def test_get_is_not_how_a_request_is_sent(self):
        status, payload = self.post(None, method="GET", raw=b"")
        self.assertEqual(status, 405)
        self.assertEqual(payload["error"], "method_not_allowed")

    def test_a_notification_is_accepted_without_a_reply(self):
        status, payload = self.post({"jsonrpc": "2.0", "method": "notifications/initialized"})
        self.assertEqual(status, 202)
        self.assertIsNone(payload)

    def test_broken_json_is_a_parse_error(self):
        status, payload = self.post(None, raw=b"{not json")
        self.assertEqual(status, 400)
        self.assertEqual(payload["error"]["code"], -32700)

    def test_an_unknown_method_is_a_json_rpc_error_not_a_crash(self):
        status, payload = self.post({"jsonrpc": "2.0", "id": 5, "method": "tools/nope"})
        self.assertEqual(status, 200)
        self.assertEqual(payload["error"]["code"], -32601)

    def test_a_body_over_the_limit_is_refused_before_it_is_read(self):
        request = urlrequest.Request(self.url, data=b"{}", method="POST",
                                     headers={"content-type": "application/json",
                                              "authorization": f"Bearer {TOKEN}",
                                              "content-length": str(server.MAX_BODY + 1)})
        try:
            with urlrequest.urlopen(request, timeout=20) as response:
                payload = json.loads(response.read().decode("utf-8"))
                status = response.status
        except urlerror.HTTPError as exc:
            status = exc.code
            payload = json.loads(exc.read().decode("utf-8"))
        self.assertEqual(status, 413)
        self.assertEqual(payload["error"], "body_too_large")


if __name__ == "__main__":
    unittest.main()


class PrincipalTests(unittest.TestCase):
    """A remote key carries its own grant: agents, tools, and the tasks it may read."""

    KEY_A = "key-aaa"
    KEY_B = "key-bbb"

    def setUp(self):
        import principals as principals_config
        import tempfile
        from pathlib import Path
        self.saved = {name: getattr(server, name)
                      for name in ("AGENTS", "TOKEN", "TASKS", "QUEUE", "REQUEST_IDS", "ACTIVE",
                                   "PRINCIPALS", "APPROVALS")}
        self.saved_env = os.environ.get("AGENT_RELAY_TOKEN")
        server.AGENTS = {
            # readOnly profiles keep these agents off the approval path: this file tests grants.
            "echo": {"id": "echo", "type": "command", "command": sys.executable,
                     "args": ["-c", "print('ok')"], "capabilities": {},
                     "readOnly": {"args": ["--read-only"]}},
            "other": {"id": "other", "type": "command", "command": sys.executable,
                      "args": ["-c", "print('other')"], "capabilities": {},
                      "readOnly": {"args": ["--read-only"]}},
            "slow": {"id": "slow", "type": "command", "command": sys.executable,
                     "args": ["-c", "import time; time.sleep(5)"], "capabilities": {},
                     "readOnly": {"args": ["--read-only"]}},
        }
        server.TOKEN = TOKEN
        server.TASKS, server.QUEUE, server.REQUEST_IDS, server.ACTIVE = {}, [], {}, 0
        os.environ["AGENT_RELAY_TOKEN"] = TOKEN
        directory = tempfile.mkdtemp(prefix="principals-")
        self.addCleanup(lambda: __import__("shutil").rmtree(directory, ignore_errors=True))
        path = Path(directory) / "principals.json"
        path.write_text(json.dumps({"principals": [
            {"id": "client-a", "tokenSha256": principals_config.token_hash(self.KEY_A),
             "agents": ["echo", "slow"], "tools": ["list_agents", "delegate", "get_task"],
             "maxConcurrent": 1},
            {"id": "client-b", "tokenSha256": principals_config.token_hash(self.KEY_B),
             "agents": ["echo"], "tools": ["list_agents", "delegate", "get_task"],
             "maxConcurrent": 2},
        ]}), encoding="utf-8")
        server.load_principals(path)
        server.APPROVALS = {}
        server.MCP_HANDLERS.clear()
        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), server.Handler)
        self.httpd.daemon_threads = True
        self.addCleanup(self.restore)
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()
        self.url = "http://127.0.0.1:%d/mcp" % self.httpd.server_address[1]

    def restore(self):
        self.httpd.shutdown()
        self.httpd.server_close()
        server.MCP_HANDLERS.clear()
        for name, value in self.saved.items():
            setattr(server, name, value)
        if self.saved_env is None:
            os.environ.pop("AGENT_RELAY_TOKEN", None)
        else:
            os.environ["AGENT_RELAY_TOKEN"] = self.saved_env

    def post(self, payload, token, request_id=1):
        request = urlrequest.Request(
            self.url, data=json.dumps(payload).encode("utf-8"), method="POST",
            headers={"content-type": "application/json", "authorization": f"Bearer {token}"})
        with urlrequest.urlopen(request, timeout=25) as response:
            return response.status, json.loads(response.read().decode("utf-8"))

    def call(self, name, token, arguments=None, request_id=1):
        return self.post({"jsonrpc": "2.0", "id": request_id, "method": "tools/call",
                          "params": {"name": name, "arguments": arguments or {}}}, token)

    def test_the_tool_list_is_the_key_s_grant(self):
        _, payload = self.post({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}, self.KEY_A)
        names = {tool["name"] for tool in payload["result"]["tools"]}
        self.assertEqual(names, {"list_agents", "delegate", "get_task"})

    def test_a_tool_outside_the_grant_is_refused_before_it_runs(self):
        _, payload = self.call("cancel_task", self.KEY_A, {"taskId": "whatever"})
        self.assertEqual(payload["error"]["code"], -32602)
        self.assertIn("tool_not_allowed", payload["error"]["message"])

    def test_the_roster_is_the_grant_too(self):
        _, payload = self.call("list_agents", self.KEY_A)
        agents = {agent["id"] for agent in payload["result"]["structuredContent"]["agents"]}
        self.assertEqual(agents, {"echo", "slow"})

    def test_an_agent_outside_the_grant_creates_nothing(self):
        status, payload = self.call("delegate", self.KEY_A, {"agentId": "other", "input": "x"})
        self.assertEqual(status, 200)
        self.assertIn("agent_not_allowed", json.dumps(payload))
        self.assertEqual(server.TASKS, {})

    def test_a_task_belongs_to_the_key_that_submitted_it(self):
        _, payload = self.call("delegate", self.KEY_A, {"agentId": "echo", "input": "mine",
                                                        "waitMs": 10000})
        task = payload["result"]["structuredContent"]
        self.assertEqual(server.TASKS[task["id"]]["principal"], "client-a")
        _, seen = self.call("get_task", self.KEY_B, {"taskId": task["id"]})
        self.assertIn("unknown_task", json.dumps(seen), "another key must not read this task")
        _, own = self.call("get_task", self.KEY_A, {"taskId": task["id"]})
        self.assertEqual(own["result"]["structuredContent"]["id"], task["id"])

    def test_one_request_id_from_two_keys_makes_two_tasks(self):
        _, first = self.call("delegate", self.KEY_A, {"agentId": "echo", "input": "a",
                                                      "requestId": "shared"})
        _, second = self.call("delegate", self.KEY_B, {"agentId": "echo", "input": "a",
                                                       "requestId": "shared"})
        self.assertNotEqual(first["result"]["structuredContent"]["id"],
                            second["result"]["structuredContent"]["id"])

    def test_the_concurrency_ceiling_is_the_key_s_own(self):
        self.call("delegate", self.KEY_A, {"agentId": "slow", "input": "hold"})
        _, payload = self.call("delegate", self.KEY_A, {"agentId": "slow", "input": "second"})
        self.assertEqual(payload["error"]["code"], -32000)
        self.assertIn("principal_budget", payload["error"]["message"])


class PrincipalFileTests(unittest.TestCase):
    """A file the relay cannot trust refuses every key instead of granting the owner's."""

    def load(self, document):
        import tempfile
        from pathlib import Path
        import principals as principals_config
        directory = tempfile.mkdtemp(prefix="principals-bad-")
        self.addCleanup(lambda: __import__("shutil").rmtree(directory, ignore_errors=True))
        path = Path(directory) / "principals.json"
        path.write_text(json.dumps(document), encoding="utf-8")
        return principals_config.load(path)

    def entry(self, **overrides):
        base = {"id": "client", "tokenSha256": "a" * 64, "agents": ["echo"],
                "tools": ["delegate"], "maxConcurrent": 1}
        base.update(overrides)
        return {"principals": [base]}

    def test_a_missing_file_means_no_remote_keys(self):
        import principals as principals_config
        from pathlib import Path
        self.assertEqual(principals_config.load(Path("/nonexistent/principals.json")), {})

    def test_an_unknown_field_is_refused(self):
        with self.assertRaises(ValueError):
            self.load(self.entry(surprise=1))

    def test_a_tool_outside_the_remote_list_is_refused(self):
        with self.assertRaises(ValueError):
            self.load(self.entry(tools=["run_workflow"]))

    def test_a_digest_that_is_not_a_sha256_is_refused(self):
        with self.assertRaises(ValueError):
            self.load(self.entry(tokenSha256="not-a-hash"))

    def test_two_principals_may_not_share_a_key(self):
        document = self.entry()
        document["principals"].append(dict(document["principals"][0], id="other"))
        with self.assertRaises(ValueError):
            self.load(document)
