"""End-to-end: MCP client -> relay HTTP API -> hosted HTTP harness."""
from __future__ import annotations

import json
import os
import sys
import time
import unittest
from urllib import error as urlerror
from urllib import request as urlrequest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from relay_helpers import (PYTHON, McpClient, Relay, send_json, start_http_server,
                           stop_http_server)


class EndToEndTests(unittest.TestCase):
    def test_delegates_through_mcp_and_the_relay_to_a_harness_on_its_own_http_port(self):
        received = {}

        def handler(request):
            length = int(request.headers.get("content-length", 0))
            received.update(json.loads(request.rfile.read(length).decode("utf-8")))
            send_json(request, 200, {
                "protocolVersion": "relay.adapter/v1",
                "status": "completed",
                "output": f"fake harness completed: {received['task']['input']}",
            })

        server, port = start_http_server(handler)
        relay = Relay({"id": "portable-harness", "name": "Portable fake harness",
                       "type": "http", "url": f"http://127.0.0.1:{port}/tasks"})
        client = McpClient(relay.base)
        try:
            initialized = client.call("initialize", {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "e2e-test", "version": "1"},
            })
            self.assertEqual(initialized["result"]["protocolVersion"], "2025-06-18")

            agents = client.call_tool("list_agents", {})["structuredContent"]
            self.assertEqual(agents["agents"][0]["id"], "portable-harness")
            self.assertEqual(agents["agents"][0]["adapter"], "http")

            delegated = client.call_tool("delegate", {
                "agentId": "portable-harness", "input": "review this change", "requestId": "e2e-request-1",
            })["structuredContent"]
            task_id = delegated["id"]
            self.assertTrue(task_id)

            task = client.call_tool("wait_task", {"taskId": task_id, "maxWaitMs": 5000})["structuredContent"]

            self.assertEqual(task["status"], "completed")
            self.assertEqual(task["output"], "fake harness completed: review this change")
            self.assertEqual(received["protocolVersion"], "relay.adapter/v1")
            self.assertEqual(received["task"]["input"], "review this change")
            self.assertEqual(received["task"]["id"], task_id)
            self.assertEqual(received["task"]["sessionId"], task["sessionId"])
            self.assertEqual(received["task"]["timeoutMs"], task["timeoutMs"])
        finally:
            client.close()
            relay.close()
            stop_http_server(server)

    def test_wait_task_above_the_relay_limit_waits_the_limit_and_reports_the_expired_wait(self):
        relay = Relay({"id": "slow", "command": PYTHON, "args": ["-c", "import time; time.sleep(30)"]},
                      env={"A2A_RELAY_MAX_WAIT_MS": "500"})
        client = McpClient(relay.base)
        try:
            task_id = client.call_tool("delegate", {"agentId": "slow", "input": "x"})["structuredContent"]["id"]
            started = time.monotonic()
            result = client.call_tool("wait_task", {"taskId": task_id, "maxWaitMs": 900000})
            elapsed = time.monotonic() - started
            self.assertNotIn("isError", result)
            task = result["structuredContent"]
            self.assertIn(task["status"], ("queued", "running"))
            self.assertIs(task["waitExpired"], True)
            self.assertEqual(task["waitedMs"], 500)
            self.assertEqual(task["waitMs"], 500)
            self.assertIs(task["waitClamped"], True)
            self.assertIn("wait_task again with the same taskId", task["hint"])
            self.assertGreaterEqual(elapsed, 0.4)

            client.call_tool("cancel_task", {"taskId": task_id})
            done = client.call_tool("wait_task", {"taskId": task_id, "maxWaitMs": 500})["structuredContent"]
            self.assertEqual(done["status"], "cancelled")
            self.assertNotIn("waitExpired", done)
        finally:
            client.close()
            relay.close()

    def test_delegate_with_a_wait_above_the_relay_limit_creates_exactly_one_task(self):
        relay = Relay({"id": "slow", "command": PYTHON, "args": ["-c", "import time; time.sleep(30)"]},
                      env={"A2A_RELAY_MAX_WAIT_MS": "500"})
        client = McpClient(relay.base)
        try:
            arguments = {"agentId": "slow", "input": "x", "requestId": "once", "waitMs": 900000}
            result = client.call_tool("delegate", arguments)
            self.assertNotIn("isError", result)
            task = result["structuredContent"]
            self.assertTrue(task["id"])
            self.assertEqual(task["waitMs"], 500)
            self.assertIs(task["waitClamped"], True)
            self.assertIs(task["waitExpired"], True)
            self.assertEqual(task["waitedMs"], 500)

            # The refused first attempt created nothing, so one task exists, and a retry finds it.
            listed = client.call_tool("list_tasks", {})["structuredContent"]["tasks"]
            self.assertEqual([item["id"] for item in listed], [task["id"]])
            # The replay returns 200 without re-checking the wait, but the follow-up long poll
            # still refuses it and must still clamp to the relay's limit, not report waitFailed.
            again = client.call_tool("delegate", arguments)["structuredContent"]
            self.assertEqual(again["id"], task["id"])
            self.assertEqual(again["waitMs"], 500)
            self.assertIs(again["waitClamped"], True)
            self.assertIs(again["waitExpired"], True)
            self.assertNotIn("waitFailed", again)
            listed = client.call_tool("list_tasks", {})["structuredContent"]["tasks"]
            self.assertEqual(len(listed), 1)
            client.call_tool("cancel_task", {"taskId": task["id"]})
        finally:
            client.close()
            relay.close()


    def test_mcp_omits_snapshot_input_except_get_task_opt_in_and_reports_running_cancellation(self):
        text = "review this change"
        relay = Relay([
            {"id": "echo", "command": PYTHON, "args": ["-c", "print('done')"]},
            {"id": "slow", "command": PYTHON, "args": ["-c", "import time; time.sleep(30)"]},
        ])
        client = McpClient(relay.base)
        try:
            delegated = client.call_tool("delegate", {
                "agentId": "echo", "input": text, "waitMs": 5000})["structuredContent"]
            task_id = delegated["id"]
            waited = client.call_tool("wait_task", {"taskId": task_id})["structuredContent"]
            fetched = client.call_tool("get_task", {"taskId": task_id})["structuredContent"]
            listed = client.call_tool("list_tasks", {})["structuredContent"]["tasks"][0]
            self.assertEqual(delegated["status"], "completed")
            for snapshot in (delegated, waited, fetched, listed):
                self.assertNotIn("input", snapshot)
                self.assertEqual(snapshot["inputChars"], len(text))
            slow_text = "cancel this still-running command"
            running = client.call_tool("delegate", {
                "agentId": "slow", "input": slow_text})["structuredContent"]
            deadline = time.monotonic() + 5
            while running["status"] == "queued" and time.monotonic() < deadline:
                time.sleep(0.01)
                running = client.call_tool("get_task", {"taskId": running["id"]})["structuredContent"]
            self.assertEqual(running["status"], "running")
            cancelled = client.call_tool("cancel_task", {"taskId": running["id"]})["structuredContent"]
            self.assertEqual(cancelled["id"], running["id"])
            self.assertEqual(cancelled["status"], "cancelled")
            self.assertEqual(cancelled["cancellation"], "process_signal")
            self.assertNotIn("input", cancelled)
            self.assertEqual(cancelled["inputChars"], len(slow_text))
            opted_in = client.call_tool("get_task", {"taskId": task_id, "includeInput": True})
            self.assertEqual(opted_in["structuredContent"]["input"], text)
        finally:
            client.close()
            relay.close()


    def test_delegate_that_waited_on_the_submission_does_not_long_poll_a_second_time(self):
        """A submission that already blocked for its clamped wait answers with waitExpired:
        delegate returns that at once instead of long-polling the same wait again, so the
        call costs one wait, not two, and no follow-up GET ?waitMs= is issued."""
        relay = Relay({"id": "slow", "command": PYTHON, "args": ["-c", "import time; time.sleep(30)"]},
                      env={"A2A_RELAY_MAX_WAIT_MS": "500"})
        seen = []

        def proxy(request):
            length = int(request.headers.get("content-length", 0))
            body = request.rfile.read(length) if length else None
            payload = json.loads(body.decode("utf-8")) if body else None
            headers = {"content-type": "application/json"}
            auth = request.headers.get("authorization")
            if auth:
                headers["authorization"] = auth
            forwarded = urlrequest.Request(relay.base + request.path, data=body,
                                           method=request.command, headers=headers)
            try:
                with urlrequest.urlopen(forwarded, timeout=15) as response:
                    result = json.loads(response.read().decode("utf-8") or "null")
                    seen.append((request.command, request.path, payload, result))
                    send_json(request, response.status, result)
            except urlerror.HTTPError as exc:
                result = json.loads(exc.read().decode("utf-8") or "null")
                seen.append((request.command, request.path, payload, result))
                send_json(request, exc.code, result)

        server, port = start_http_server(proxy)
        client = McpClient(f"http://127.0.0.1:{port}")
        try:
            result = client.call_tool(
                "delegate", {"agentId": "slow", "input": "x", "waitMs": 900000}, timeout=15)
            self.assertNotIn("isError", result)
            task = result["structuredContent"]
            self.assertTrue(task["id"])
            self.assertEqual(task["waitMs"], 500)
            self.assertIs(task["waitClamped"], True)
            self.assertIs(task["waitExpired"], True)
            wait_posts = [(path, payload, response) for method, path, payload, response in seen
                          if method == "POST" and payload and payload.get("waitMs") == 500]
            self.assertEqual(len(wait_posts), 1, seen)
            path, payload, response = wait_posts[0]
            self.assertEqual(path, "/v1/tasks")
            self.assertEqual(payload["waitMs"], 500)
            self.assertEqual(response["id"], task["id"])
            self.assertIn(response["status"], ("queued", "running"))
            self.assertEqual([(method, path) for method, path, _, _ in seen
                              if method == "GET" and "waitMs=" in path], [])
            client.call_tool("cancel_task", {"taskId": task["id"]})
        finally:
            client.close()
            relay.close()
            stop_http_server(server)

    def test_clamped_retry_submission_asks_for_the_wait_in_its_timeout_budget(self):
        """The retry POST after an invalid_wait refusal carries the clamped wait, so the relay
        blocks it for that wait: it needs the same budget as the first attempt, not the plain
        request timeout, or the client gives up mid-wait and the caller sees an ID-less error
        while the task runs on."""
        relay = Relay({"id": "slow", "command": PYTHON, "args": ["-c", "import time; time.sleep(30)"]},
                      env={"A2A_RELAY_MAX_WAIT_MS": "3000"})
        # The client socket budget is below the relay's limit, so the blocking retry POST
        # outlives it unless the retry borrows the wait for its timeout.
        client = McpClient(relay.base, env={"AGENT_RELAY_HTTP_TIMEOUT_MS": "1500"})
        try:
            result = client.call_tool(
                "delegate", {"agentId": "slow", "input": "x", "waitMs": 900000}, timeout=20)
            self.assertNotIn("isError", result)
            task = result["structuredContent"]
            self.assertTrue(task["id"])
            self.assertEqual(task["waitMs"], 3000)
            self.assertIs(task["waitClamped"], True)
            self.assertIs(task["waitExpired"], True)
            client.call_tool("cancel_task", {"taskId": task["id"]}, timeout=20)
        finally:
            client.close()
            relay.close()


if __name__ == "__main__":
    unittest.main()
