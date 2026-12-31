"""MCP interface tests: tool mapping, error mapping, validation, and stdio transport."""
from __future__ import annotations

import json
import os
import queue
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import unittest.mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))
from relay_helpers import (MCP_SERVER, PYTHON, ROOT, TOKEN, Relay, McpClient, send_json, start_http_server,
                           stop_http_server, newer_version)
from test_artifacts import PAGE, Artifacts
import mcp_server
import workflows


class WorkerBoundaryTests(unittest.TestCase):
    def test_owner_status_tool_and_participant_exclusion(self):
        with unittest.mock.patch.dict(os.environ, {}, clear=True):
            handle = mcp_server.create_http_handler("http://127.0.0.1:1", server_info={})
            tools = {t["name"]: t for t in handle({"method": "tools/list"})["tools"]}
            self.assertTrue(tools["get_relay_status"]["annotations"]["readOnlyHint"])
            import relay_status
            with unittest.mock.patch.object(relay_status, "snapshot", return_value={"relay": "running"}) as snapshot:
                result = handle({"method": "tools/call", "params": {"name": "get_relay_status"}})
                self.assertEqual(result["structuredContent"], {"relay": "running"})
                snapshot.assert_called_once_with("http://127.0.0.1:1")
        for env in ({"AGENT_RELAY_PARENT_TASK_ID": "p"}, {"AGENT_RELAY_TEAM_TOKEN": "t"}):
            with unittest.mock.patch.dict(os.environ, env, clear=True):
                self.assertNotIn("get_relay_status", {t["name"] for t in handle({"method": "tools/list"})["tools"]})
                with self.assertRaises(mcp_server.RpcError):
                    handle({"method": "tools/call", "params": {"name": "get_relay_status"}})

    def test_participant_guidance_and_missing_credentials(self):
        handle = mcp_server.create_http_handler("http://127.0.0.1:1", server_info={})
        with unittest.mock.patch.dict(os.environ, {"AGENT_RELAY_PARENT_TASK_ID": "p", "AGENT_RELAY_TEAM_TOKEN": "t"}, clear=True):
            self.assertEqual({t["name"] for t in handle({"method": "tools/list"})["tools"]}, mcp_server.TEAM_PARTICIPANT_TOOLS)
            instructions = handle({"method": "initialize"})["instructions"]
            for name in ("get_team", "get_team_inbox", "ack_team_delivery", "post_team_message"):
                self.assertIn(name, instructions)
            self.assertNotIn("delegate", instructions)
        with unittest.mock.patch.dict(os.environ, {"AGENT_RELAY_PARENT_TASK_ID": "p"}, clear=True):
            self.assertEqual(handle({"method": "tools/list"})["tools"], [])
            self.assertIn("credential is missing", handle({"method": "initialize"})["instructions"])
        with unittest.mock.patch.dict(os.environ, {"AGENT_RELAY_WORKER_TOKEN": "w"}, clear=True):
            handle({"method": "initialize"})
            for name in (None, [], {}):
                with self.assertRaises(mcp_server.RpcError):
                    handle({"method": "tools/call", "params": {"name": name}})

    def test_worker_tools_and_scope(self):
        with unittest.mock.patch.dict(os.environ, {"AGENT_RELAY_PARENT_TASK_ID": "parent",
                                                  "AGENT_RELAY_WORKER_TOKEN": "worker"}, clear=True), \
             unittest.mock.patch.object(mcp_server, "_relay_request", return_value={}) as request:
            handle = mcp_server.create_http_handler("http://127.0.0.1:1", server_info={})
            self.assertEqual({t["name"] for t in handle({"method": "tools/list"})["tools"]},
                             mcp_server.WORKER_TOOLS)
            with self.assertRaises(mcp_server.RpcError):
                handle({"method": "tools/call", "params": {"name": "publish_artifact"}})
            for name in ("get_usage", "get_delegation_policy"):
                handle({"method": "tools/call", "params": {"name": name, "arguments": {}}})
                self.assertIn("taskId=parent", request.call_args.args[1])
                with self.assertRaises(mcp_server.RpcError):
                    handle({"method": "tools/call", "params": {"name": name,
                            "arguments": {"taskId": "other"}}})
            handle({"method": "tools/call", "params": {"name": "delegate",
                    "arguments": {"agentId": "a", "input": "work"}}})
            self.assertEqual(request.call_args.kwargs["body"]["parentTaskId"], "parent")

    def test_team_participant_with_parent_keeps_team_credential_routes(self):
        with unittest.mock.patch.dict(os.environ, {"AGENT_RELAY_PARENT_TASK_ID": "parent",
                                                  "AGENT_RELAY_TEAM_TOKEN": "team",
                                                  "AGENT_RELAY_TOKEN": "owner"}, clear=True):
            self.assertFalse(mcp_server._worker_context())
            self.assertEqual(mcp_server._token_for_path("/v1/teams/abc"), "team")
            self.assertIsNone(mcp_server._token_for_path("/v1/tasks"))

    def test_missing_worker_credential_never_uses_owner_or_autostarts(self):
        with unittest.mock.patch.dict(os.environ, {"AGENT_RELAY_PARENT_TASK_ID": "parent",
                                                  "AGENT_RELAY_TOKEN": "owner"}, clear=True), \
             unittest.mock.patch.object(mcp_server, "_token", side_effect=AssertionError("owner token read")), \
             unittest.mock.patch.object(mcp_server, "_maybe_start_relay") as start:
            with self.assertRaises(mcp_server.RelayError) as error:
                mcp_server._relay_request("http://127.0.0.1:1", "/v1/agents")
            self.assertEqual(error.exception.data["error"], "worker_token_missing")
            start.assert_not_called()

    def test_worker_token_is_sent_and_rejection_never_uses_owner(self):
        class Response:
            status = 200
            def __enter__(self):
                return self
            def __exit__(self, *args):
                pass
            def read(self):
                return b"{}"

        opener = unittest.mock.Mock()
        opener.open.return_value = Response()
        with unittest.mock.patch.dict(os.environ, {"AGENT_RELAY_PARENT_TASK_ID": "parent",
                                                  "AGENT_RELAY_WORKER_TOKEN": "worker",
                                                  "AGENT_RELAY_TOKEN": "owner"}, clear=True), \
             unittest.mock.patch.object(mcp_server.urlrequest, "build_opener", return_value=opener), \
             unittest.mock.patch.object(mcp_server, "_token", side_effect=AssertionError("owner token read")):
            mcp_server._relay_request("http://127.0.0.1:1", "/v1/agents")
            self.assertEqual(opener.open.call_args.args[0].get_header("Authorization"), "Bearer worker")
            from urllib.error import HTTPError
            import io
            opener.open.side_effect = HTTPError("http://127.0.0.1:1", 401, "expired", {}, io.BytesIO(b'{}'))
            with self.assertRaises(mcp_server.RelayError) as error:
                mcp_server._relay_request("http://127.0.0.1:1", "/v1/agents")
            self.assertEqual(error.exception.status, 401)
            self.assertEqual(opener.open.call_count, 2)

    def test_worker_token_restricted_to_loopback_and_no_autostart(self):
        with unittest.mock.patch.dict(os.environ, {"AGENT_RELAY_PARENT_TASK_ID": "parent",
                                                  "AGENT_RELAY_WORKER_TOKEN": "worker"}, clear=True), \
             unittest.mock.patch.object(mcp_server, "_maybe_start_relay") as start:
            with self.assertRaises(mcp_server.RelayError):
                mcp_server._relay_request("https://relay.example", "/v1/agents")
            with unittest.mock.patch.object(mcp_server, "_http_request", side_effect=mcp_server.RelayError(
                    None, {"error": mcp_server.RELAY_UNREACHABLE}, "refused")):
                with self.assertRaises(mcp_server.RelayError):
                    mcp_server._relay_request("http://127.0.0.1:1", "/v1/agents")
            start.assert_not_called()


class FakeUpstream:
    """Record HTTP calls and return callback replies; None closes without a response."""

    def __init__(self, responder):
        self.calls = []
        self.responder = responder

        def handler(request):
            length = int(request.headers.get("content-length", 0))
            body = json.loads(request.rfile.read(length).decode("utf-8")) if length else None
            self.calls.append((request.command, request.path, body))
            response = self.responder(request.command, request.path, body)
            if response is None:
                request.close_connection = True
                return
            status, payload = response
            send_json(request, status, payload)

        self.server, self.port = start_http_server(handler)
        self.url = f"http://127.0.0.1:{self.port}"

    def close(self):
        stop_http_server(self.server)


class SilentUpstream:
    """Accept connections and never answer, so every read times out at the client."""

    def __init__(self):
        self.connections = 0
        self._accepted = []
        self._stop = threading.Event()
        self._sock = socket.socket()
        self._sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self._sock.bind(("127.0.0.1", 0))
        self._sock.listen(8)
        self._sock.settimeout(0.05)
        self.url = f"http://127.0.0.1:{self._sock.getsockname()[1]}"
        self._thread = threading.Thread(target=self._serve, daemon=True)
        self._thread.start()

    def _serve(self):
        while not self._stop.is_set():
            try:
                connection, _ = self._sock.accept()
            except OSError:
                continue
            self.connections += 1
            self._accepted.append(connection)

    def close(self):
        self._stop.set()
        self._sock.close()
        self._thread.join(2)
        for connection in self._accepted:
            connection.close()


class FakeReleaseResponse:
    def __init__(self, releases):
        self.body = json.dumps(releases).encode("utf-8")

    def __enter__(self):
        return self

    def __exit__(self, *args):
        return False

    def geturl(self):
        return mcp_server.release_discovery.API_URL

    def read(self, limit):
        return self.body[:limit]


class FakeReleaseOpener:
    def __init__(self, version, notes="release notes are data"):
        self.version, self.notes = version, notes

    def open(self, request, timeout):
        return FakeReleaseResponse([{"tag_name": self.version, "prerelease": False,
                                    "draft": False,
                                    "html_url": mcp_server.release_discovery.RELEASE_URL + self.version,
                                    "body": self.notes}])


class McpHandlerTests(unittest.TestCase):
    def test_initialize_advertises_relay_instructions(self):
        handle = mcp_server.create_http_handler("http://127.0.0.1:1", timeout=1)
        result = handle({"method": "initialize"})
        self.assertEqual(result["protocolVersion"], "2025-06-18")
        instructions = result["instructions"]
        self.assertTrue(instructions.strip())
        # The static text stays under the bound it has always had; a stale server's notice
        # is bounded separately, in the test that actually produces one.
        self.assertLess(len(instructions), 1024)
        for keyword in ("get_relay_status", "delegate", "wait_task", "list_agents", "pi", "codex", "sessionId",
                        "orchestrat", "fan out", "shell"):
            self.assertIn(keyword, instructions)
        # Waiting is an opt-in, not the documented next step after a submission.
        self.assertNotIn("then wait_task", instructions)
        # Nothing changed under this process, so it has no restart advice to give.
        self.assertNotIn("changed on disk since this MCP server started", instructions)

    def test_tool_descriptions_name_the_harnesses_and_their_arguments(self):
        handle = mcp_server.create_http_handler("http://127.0.0.1:1", timeout=1)
        tools = {tool["name"]: tool for tool in handle({"method": "tools/list"})["tools"]}
        delegate = tools["delegate"]["description"].lower()
        for keyword in ("orchestrat", "delegat", "pi", "codex", "opencode", "claude"):
            self.assertIn(keyword, delegate)
        properties = tools["delegate"]["inputSchema"]["properties"]
        for key in ("agentId", "input", "sessionId", "requestId", "timeoutMs", "cwd", "waitMs"):
            self.assertTrue(properties[key].get("description"), f"{key} has no description")
        self.assertIn("list_agents", properties["agentId"]["description"])
        session_description = properties["sessionId"]["description"].lower()
        self.assertIn("correlation", session_description)
        self.assertNotIn("continue", session_description)

    def test_delegate_description_says_an_invalid_wait_creates_no_task(self):
        handle = mcp_server.create_http_handler("http://127.0.0.1:1", timeout=1)
        tools = {tool["name"]: tool for tool in handle({"method": "tools/list"})["tools"]}
        wait = tools["delegate"]["inputSchema"]["properties"]["waitMs"]["description"]
        for text in ("A2A_RELAY_MAX_WAIT_MS", "clamp", "waitMs", "waitClamped", "waitExpired", "no task"):
            self.assertIn(text, wait)
        self.assertNotIn("still created", wait)

    def test_wait_task_description_says_how_to_loop_on_a_short_tool_call_budget(self):
        handle = mcp_server.create_http_handler("http://127.0.0.1:1", timeout=1)
        tools = {tool["name"]: tool for tool in handle({"method": "tools/list"})["tools"]}
        description = tools["wait_task"]["description"]
        for text in ("waitExpired", "waitedMs", "same taskId", "120 s", "110000"):
            self.assertIn(text, description)
        max_wait = tools["wait_task"]["inputSchema"]["properties"]["maxWaitMs"]["description"]
        for text in ("A2A_RELAY_MAX_WAIT_MS", "clamp", "waitMs", "waitClamped"):
            self.assertIn(text, max_wait)

    def test_policy_tools_map_scope_and_proposals_to_relay(self):
        upstream = FakeUpstream(lambda method, path, body: (200, {"path": path, "body": body}))
        self.addCleanup(upstream.close)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        def call(name, arguments):
            return handle({"method": "tools/call", "params": {"name": name, "arguments": arguments}})
        with unittest.mock.patch.dict(os.environ, {}, clear=True):
            call("get_delegation_policy", {"workspace": "a b"})
            call("get_usage", {"taskId": "explicit"})
            call("list_policy_changes", {})
            call("propose_policy_change", {"sessionId": "s", "changes": {"maxTasks": 3}, "reason": "needed"})
            with self.assertRaises(mcp_server.RpcError):
                call("propose_policy_change", {"changes": {}, "reason": "needed"})
        self.assertEqual(upstream.calls, [
            ("GET", "/v1/delegation/policy?workspace=a+b", None),
            ("GET", "/v1/delegation/usage?taskId=explicit", None),
            ("GET", "/v1/delegation/history", None),
            ("POST", "/v1/delegation/proposals", {"sessionId": "s", "changes": {"maxTasks": 3}, "reason": "needed"}),
        ])

    def test_policy_defaults_to_local_workspace_only_for_loopback(self):
        with unittest.mock.patch.dict(os.environ, {}, clear=True), \
             unittest.mock.patch.object(mcp_server, "_relay_request", return_value={}) as request:
            for name, endpoint in (("get_delegation_policy", "policy"), ("get_usage", "usage")):
                for url in ("http://127.0.0.1:1", "https://relay.example"):
                    handle = mcp_server.create_http_handler(url, timeout=5)
                    handle({"method": "tools/call", "params": {"name": name, "arguments": {}}})
                self.assertEqual(request.call_args_list[-2].args[1],
                                 "/v1/delegation/" + endpoint + "?" + mcp_server.urlencode({"workspace": os.getcwd()}))
                self.assertEqual(request.call_args_list[-1].args[1], "/v1/delegation/" + endpoint)

    def test_session_tools_against_authenticated_relay(self):
        state = tempfile.TemporaryDirectory()
        self.addCleanup(state.cleanup)
        relay = Relay([], env={"AGENT_RELAY_STATE_DIR": state.name})
        self.addCleanup(relay.close)
        with unittest.mock.patch.dict(os.environ, {"AGENT_RELAY_TOKEN": TOKEN}):
            handle = mcp_server.create_http_handler(relay.base, timeout=5)
            def call(name, arguments):
                return handle({"method": "tools/call", "params": {"name": name, "arguments": arguments}})["structuredContent"]
            created = call("create_session", {"name": "first"})
            session_id = created["sessionId"]
            self.assertEqual(call("list_sessions", {"name": "first"})["sessions"][0]["sessionId"], session_id)
            self.assertEqual(call("rename_session", {"sessionId": session_id, "name": "second"})["name"], "second")
            self.assertEqual(call("list_sessions", {"name": "second"})["sessions"][0]["sessionId"], session_id)

    def test_session_tools_map_requests_and_validate_arguments(self):
        upstream = FakeUpstream(lambda method, path, body: (200, {"path": path, "body": body}))
        self.addCleanup(upstream.close)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        def call(name, arguments):
            return handle({"method": "tools/call", "params": {"name": name, "arguments": arguments}})
        self.assertEqual(call("create_session", {"name": "Alpha & Beta"})["structuredContent"]["body"], {"name": "Alpha & Beta"})
        self.assertEqual(call("list_sessions", {"name": "Alpha & Beta"})["structuredContent"]["path"], "/v1/sessions?name=Alpha+%26+Beta")
        call("list_sessions", {})
        call("rename_session", {"sessionId": "a/b", "name": "New"})
        self.assertEqual(upstream.calls, [
            ("POST", "/v1/sessions", {"name": "Alpha & Beta"}),
            ("GET", "/v1/sessions?name=Alpha+%26+Beta", None),
            ("GET", "/v1/sessions", None),
            ("POST", "/v1/sessions/a%2Fb/rename", {"name": "New"}),
        ])
        with self.assertRaises(mcp_server.RpcError):
            call("create_session", {"name": ""})
        self.assertEqual(len(upstream.calls), 4)

    def test_maps_mcp_tools_onto_the_http_task_lifecycle(self):
        def responder(method, path, body):
            if path.endswith("/v1/agents"):
                return 200, {"agents": [{"id": "fake", "adapter": "command"}]}
            if path.endswith("/v1/tasks") and method == "POST":
                return 202, {"id": "task-1", "sessionId": "session-1", "agentId": "fake", "status": "queued"}
            if method == "DELETE":
                return 200, {"id": "task-1", "status": "cancelled"}
            return 200, {"id": "task-1", "status": "completed", "output": "fake result"}

        upstream = FakeUpstream(responder)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            listed = handle({"method": "tools/list"})
            self.assertEqual([tool["name"] for tool in listed["tools"]],
                             ["get_relay_status", "check_updates", "prepare_feedback", "list_agents", "create_session", "list_sessions", "rename_session", "delegate", "wait_task", "get_task", "list_tasks",
                              "cancel_task", "run_workflow", "get_workflow",
                              "wait_workflow_events", "list_workflows", "cancel_workflow",
                              "resume_workflow", "get_pressure", "get_delegation_policy", "get_usage",
                              "propose_policy_change", "list_policy_changes", "get_task_history", "get_conversation_history", "get_usage_summary", "create_team", "list_teams",
                              "get_team", "assign_team_work", "post_team_message",
                              "get_team_requests", "get_team_thread", "conclude_team_discussion", "set_team_phase", "close_team", "reopen_team",
                              "dispatch_team_assignment", "get_team_inbox", "ack_team_delivery",
                              "get_team_attempts", "set_team_summary", "get_team_summary",
                              "get_team_questions", "ask_team_user_question", "answer_team_user_question",
                              "get_team_artifacts", "add_team_artifact", "export_team_history",
                              "publish_artifact", "list_artifacts", "get_artifact",
                              "artifact_inbox", "reply_to_comment", "resolve_comment",
                              "get_inbox", "claim_inbox", "ack_delivery", "release_delivery"])
            agents = handle({"method": "tools/call", "params": {"name": "list_agents", "arguments": {}}})
            self.assertEqual(agents["structuredContent"]["agents"][0]["id"], "fake")
            submitted = handle({"method": "tools/call", "params": {
                "name": "delegate",
                "arguments": {"agentId": "fake", "input": "do work", "sessionId": "session-1", "requestId": "request-1"},
            }})
            self.assertEqual(submitted["structuredContent"]["id"], "task-1")
            self.assertEqual(upstream.calls[1][2],
                             {"agentId": "fake", "input": "do work", "sessionId": "session-1", "requestId": "request-1"})
            completed = handle({"method": "tools/call", "params": {"name": "get_task", "arguments": {"taskId": "task-1"}}})
            self.assertEqual(completed["structuredContent"]["output"], "fake result")
            cancelled = handle({"method": "tools/call", "params": {"name": "cancel_task", "arguments": {"taskId": "task-1"}}})
            self.assertEqual(cancelled["structuredContent"]["status"], "cancelled")
            self.assertEqual(upstream.calls[3][0], "DELETE")
        finally:
            upstream.close()

    def test_returns_relay_failures_as_mcp_tool_errors(self):
        upstream = FakeUpstream(lambda method, path, body: (404, {"error": "unknown_task"}))
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            result = handle({"method": "tools/call", "params": {"name": "get_task", "arguments": {"taskId": "missing"}}})
            self.assertTrue(result["isError"])
            self.assertEqual(result["structuredContent"],
                             {"error": "unknown_task", "message": "unknown_task", "status": 404})
        finally:
            upstream.close()

        malformed = FakeUpstream(lambda method, path, body: (502, "bad gateway"))
        handle = mcp_server.create_http_handler(malformed.url, timeout=5)
        try:
            result = handle({"method": "tools/call", "params": {"name": "list_agents", "arguments": {}}})
            self.assertTrue(result["isError"])
            self.assertEqual(result["structuredContent"],
                             {"error": "invalid_relay_response", "message": "invalid_relay_response", "status": 502})
        finally:
            malformed.close()

    def test_maps_wait_task_and_list_tasks_onto_the_relay(self):
        def responder(method, path, body):
            if path.startswith("/v1/tasks?"):
                return 200, {"tasks": [{"id": "task-1", "status": "completed"}]}
            return 200, {"id": "task-1", "status": "completed", "output": "done"}

        upstream = FakeUpstream(responder)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            waited = handle({"method": "tools/call", "params": {
                "name": "wait_task", "arguments": {"taskId": "task-1", "maxWaitMs": 5000}}})
            self.assertEqual(waited["structuredContent"]["output"], "done")
            self.assertEqual(upstream.calls[0][0], "GET")
            self.assertIn("waitMs=5000", upstream.calls[0][1])

            listed = handle({"method": "tools/call", "params": {
                "name": "list_tasks",
                "arguments": {"sessionId": "s-1", "status": "completed", "limit": 5}}})
            self.assertEqual(listed["structuredContent"]["tasks"][0]["id"], "task-1")
            self.assertIn("sessionId=s-1", upstream.calls[1][1])
            self.assertIn("status=completed", upstream.calls[1][1])
            self.assertIn("limit=5", upstream.calls[1][1])
        finally:
            upstream.close()

    def test_wait_task_without_a_wait_returns_the_current_state_at_once(self):
        upstream = FakeUpstream(lambda method, path, body: (200, {"id": "task-1", "status": "running"}))
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            result = handle({"method": "tools/call", "params": {
                "name": "wait_task", "arguments": {"taskId": "task-1"}}})
            self.assertNotIn("isError", result)
            task = result["structuredContent"]
            self.assertEqual(task["status"], "running")
            self.assertNotIn("waitExpired", task)
            # The request path, not a wall-clock bound, is what proves nothing was waited on:
            # a wait would arrive as waitMs on the query string.
            self.assertEqual([call[1] for call in upstream.calls], ["/v1/tasks/task-1"])

            tools = {tool["name"]: tool for tool in handle({"method": "tools/list"})["tools"]}
            self.assertIn("never waits", tools["wait_task"]["description"])
            self.assertIn("Omit it to return the current status at once",
                          tools["wait_task"]["inputSchema"]["properties"]["maxWaitMs"]["description"])
        finally:
            upstream.close()

    def test_task_tools_describe_snapshots_and_get_task_only_requests_input_when_opted_in(self):
        upstream = FakeUpstream(lambda method, path, body: (200, {"id": "task-1", "status": "completed"}))
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            def get_task(**arguments):
                return handle({"method": "tools/call", "params": {
                    "name": "get_task", "arguments": {"taskId": "task-1", **arguments}}})

            get_task()
            get_task(includeInput=True)
            get_task(includeInput=False)
            self.assertEqual([call[1] for call in upstream.calls],
                             ["/v1/tasks/task-1", "/v1/tasks/task-1?includeInput=true", "/v1/tasks/task-1"])
            with self.assertRaises(mcp_server.RpcError) as bad:
                get_task(includeInput="yes")
            self.assertEqual(bad.exception.code, -32602)
            self.assertEqual(len(upstream.calls), 3)
            tools = {tool["name"]: tool for tool in handle({"method": "tools/list"})["tools"]}
            option = tools["get_task"]["inputSchema"]["properties"]["includeInput"]
            self.assertEqual(option["type"], "boolean")
            self.assertTrue(option["description"])
            for name in ("delegate", "wait_task", "get_task", "list_tasks", "cancel_task"):
                self.assertIn("inputChars", tools[name]["description"])
        finally:
            upstream.close()

    def test_wait_task_clamps_a_wait_above_the_relay_limit_and_says_which_wait_it_used(self):
        def responder(method, path, body):
            if path == "/healthz":
                return 200, {"ok": True, "limits": {"maxWaitMs": 600000}}
            if "waitMs=900000" in path:
                return 400, {"error": "invalid_wait", "message": "waitMs must be an integer from 1 to 600000"}
            return 200, {"id": "task-1", "status": "completed", "output": "done"}

        upstream = FakeUpstream(responder)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            result = handle({"method": "tools/call", "params": {
                "name": "wait_task", "arguments": {"taskId": "task-1", "maxWaitMs": 900000}}})
            self.assertNotIn("isError", result)
            task = result["structuredContent"]
            self.assertEqual(task["status"], "completed")
            self.assertEqual(task["waitMs"], 600000)
            self.assertIs(task["waitClamped"], True)
            self.assertEqual([call[1] for call in upstream.calls],
                             ["/v1/tasks/task-1?waitMs=900000", "/healthz",
                              "/v1/tasks/task-1?waitMs=600000"])

            # A wait inside the limit is sent as given, once, and the result is not annotated.
            upstream.calls.clear()
            result = handle({"method": "tools/call", "params": {
                "name": "wait_task", "arguments": {"taskId": "task-1", "maxWaitMs": 600000}}})
            self.assertNotIn("waitClamped", result["structuredContent"])
            self.assertNotIn("waitMs", result["structuredContent"])
            self.assertEqual([call[1] for call in upstream.calls], ["/v1/tasks/task-1?waitMs=600000"])
        finally:
            upstream.close()

    def test_run_workflow_clamps_a_wait_above_the_relay_limit(self):
        def responder(method, path, body):
            if path == "/healthz":
                return 200, {"ok": True, "limits": {"maxWaitMs": 600000}}
            if method == "POST" and path == "/v1/workflows":
                return 202, {"id": "wf-1", "status": "queued"}
            if "waitMs=900000" in path:
                return 400, {"error": "invalid_wait",
                             "message": "waitMs must be an integer from 1 to 600000"}
            return 200, {"id": "wf-1", "status": "completed", "steps": []}

        upstream = FakeUpstream(responder)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            result = handle({"method": "tools/call", "params": {
                "name": "run_workflow",
                "arguments": {"spec": {"steps": []}, "waitMs": 900000}}})
            run = result["structuredContent"]
            self.assertEqual(run["status"], "completed")
            self.assertEqual(run["waitMs"], 600000)
            self.assertIs(run["waitClamped"], True)
            self.assertEqual([call[1] for call in upstream.calls],
                             ["/v1/workflows", "/v1/workflows/wf-1?waitMs=900000", "/healthz",
                              "/v1/workflows/wf-1?waitMs=600000"])
        finally:
            upstream.close()

    def test_get_workflow_clamps_a_wait_above_the_relay_limit(self):
        def responder(method, path, body):
            if path == "/healthz":
                return 200, {"ok": True, "limits": {"maxWaitMs": 600000}}
            if "waitMs=900000" in path:
                return 400, {"error": "invalid_wait",
                             "message": "waitMs must be an integer from 1 to 600000"}
            return 200, {"id": "wf-1", "status": "completed", "steps": []}

        upstream = FakeUpstream(responder)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            result = handle({"method": "tools/call", "params": {
                "name": "get_workflow",
                "arguments": {"workflowId": "wf-1", "maxWaitMs": 900000, "view": "summary", "step": "a"}}})
            run = result["structuredContent"]
            self.assertEqual(run["waitMs"], 600000)
            self.assertIs(run["waitClamped"], True)
            self.assertEqual([call[1] for call in upstream.calls],
                             ["/v1/workflows/wf-1?waitMs=900000&view=summary&step=a", "/healthz",
                              "/v1/workflows/wf-1?waitMs=600000&view=summary&step=a"])
        finally:
            upstream.close()

    def test_the_get_workflow_description_names_the_step_timing_and_result_fields(self):
        tool = next(tool for tool in mcp_server.TOOLS if tool["name"] == "get_workflow")
        for field in ("status", "attempts", "startedAt", "finishedAt", "attemptTimes",
                      "output", "error"):
            self.assertIn(field, tool["description"])

    def test_the_step_schema_matches_the_engine(self):
        # The schema tells a client what the engine will accept; these are the engine's own limits,
        # so a constant that changes without the schema fails here instead of at a client's submit.
        tool = next(tool for tool in mcp_server.TOOLS if tool["name"] == "run_workflow")
        step = tool["inputSchema"]["properties"]["spec"]["properties"]["steps"]["items"]["properties"]
        self.assertEqual(step["id"]["pattern"], workflows.STEP_ID_RE.pattern)
        selector = next(t for t in mcp_server.TOOLS if t["name"] == "get_workflow")
        self.assertEqual(selector["inputSchema"]["properties"]["step"]["pattern"],
                         workflows.STEP_ID_RE.pattern)
        self.assertEqual(step["needs"]["items"]["pattern"], workflows.STEP_ID_RE.pattern)
        self.assertEqual(set(step["needsPolicy"]["enum"]), {"any", "all"})
        self.assertEqual(step["foreach"]["items"]["maxLength"], workflows.MAX_ITEM_CHARS)
        self.assertEqual(step["retries"]["maximum"], workflows.MAX_RETRIES)
        self.assertEqual(step["repeat"]["properties"]["max"]["maximum"], workflows.MAX_REPEAT_ROUNDS)

    def test_the_fail_pattern_description_says_each_foreach_item_is_matched_on_its_own(self):
        tool = next(tool for tool in mcp_server.TOOLS if tool["name"] == "run_workflow")
        step = tool["inputSchema"]["properties"]["spec"]["properties"]["steps"]["items"]
        description = step["properties"]["failIfOutputMatches"]["description"]
        self.assertIn("each completed task's own output", description)
        self.assertIn("never the JSON array", description)

    def test_wait_task_returns_the_relay_error_when_it_cannot_clamp_the_wait(self):
        rejected = {"error": "invalid_wait", "message": "invalid_wait"}

        def old_relay(method, path, body):
            if path == "/healthz":
                return 200, {"ok": True}
            return 400, rejected

        def odd_relay(method, path, body):
            if path == "/healthz":
                return 200, {"ok": True, "limits": {"maxWaitMs": 900000}}
            return 400, rejected

        for responder in (old_relay, odd_relay):
            upstream = FakeUpstream(responder)
            handle = mcp_server.create_http_handler(upstream.url, timeout=5)
            try:
                result = handle({"method": "tools/call", "params": {
                    "name": "wait_task", "arguments": {"taskId": "task-1", "maxWaitMs": 600000}}})
                self.assertTrue(result["isError"])
                self.assertEqual(result["structuredContent"],
                                 {"error": "invalid_wait", "message": "invalid_wait", "status": 400})
                self.assertEqual([call[1] for call in upstream.calls],
                                 ["/v1/tasks/task-1?waitMs=600000", "/healthz"])
            finally:
                upstream.close()

        upstream = FakeUpstream(lambda method, path, body: (404, {"error": "unknown_task"}))
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            result = handle({"method": "tools/call", "params": {
                "name": "wait_task", "arguments": {"taskId": "missing", "maxWaitMs": 900000}}})
            self.assertEqual(result["structuredContent"]["error"], "unknown_task")
            self.assertEqual(len(upstream.calls), 1)
        finally:
            upstream.close()

    def test_delegate_passes_cwd_and_can_wait_for_the_result(self):
        def responder(method, path, body):
            if method == "POST":
                return 202, {"id": "task-2", "status": "queued"}
            return 200, {"id": "task-2", "status": "completed", "output": "ok"}

        upstream = FakeUpstream(responder)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            result = handle({"method": "tools/call", "params": {
                "name": "delegate",
                "arguments": {"agentId": "fake", "input": "work", "cwd": "/tmp", "waitMs": 3000}}})
            self.assertEqual(result["structuredContent"]["status"], "completed")
            # The wait goes with the submission, so the relay can refuse it before it creates the task.
            self.assertEqual(upstream.calls[0][2],
                             {"agentId": "fake", "input": "work", "cwd": "/tmp", "waitMs": 3000})
            self.assertIn("waitMs=3000", upstream.calls[1][1])
            self.assertNotIn("waitClamped", result["structuredContent"])
        finally:
            upstream.close()

    def test_delegate_clamps_a_wait_above_the_relay_limit_and_says_which_wait_it_used(self):
        def responder(method, path, body):
            if path == "/healthz":
                return 200, {"ok": True, "limits": {"maxWaitMs": 600000}}
            if method == "POST":
                if body["waitMs"] > 600000:
                    return 400, {"error": "invalid_wait",
                                 "message": "waitMs must be an integer from 1 to 600000"}
                return 202, {"id": "task-3", "status": "queued"}
            return 200, {"id": "task-3", "status": "completed", "output": "ok"}

        upstream = FakeUpstream(responder)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            result = handle({"method": "tools/call", "params": {
                "name": "delegate",
                "arguments": {"agentId": "fake", "input": "work", "requestId": "req-1", "waitMs": 900000}}})
            self.assertNotIn("isError", result)
            task = result["structuredContent"]
            self.assertEqual((task["id"], task["status"]), ("task-3", "completed"))
            self.assertEqual(task["waitMs"], 600000)
            self.assertIs(task["waitClamped"], True)
            self.assertEqual([(call[0], call[1]) for call in upstream.calls],
                             [("POST", "/v1/tasks"), ("GET", "/healthz"), ("POST", "/v1/tasks"),
                              ("GET", "/v1/tasks/task-3?waitMs=600000")])
            first, second = upstream.calls[0][2], upstream.calls[2][2]
            self.assertEqual((first["waitMs"], first["requestId"]), (900000, "req-1"))
            self.assertEqual((second["waitMs"], second["requestId"]), (600000, "req-1"))
        finally:
            upstream.close()

    def test_delegate_returns_the_relay_error_when_it_cannot_clamp_the_wait(self):
        def relay_without_limits(method, path, body):
            if path == "/healthz":
                return 200, {"ok": True}
            return 400, {"error": "invalid_wait", "message": "waitMs must be an integer from 1 to 600000"}

        upstream = FakeUpstream(relay_without_limits)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            result = handle({"method": "tools/call", "params": {
                "name": "delegate", "arguments": {"agentId": "fake", "input": "work", "waitMs": 900000}}})
            self.assertTrue(result["isError"])
            self.assertEqual(result["structuredContent"]["error"], "invalid_wait")
            self.assertEqual([call[1] for call in upstream.calls], ["/v1/tasks", "/healthz"])
        finally:
            upstream.close()

    def test_delegate_still_waits_when_the_relay_predates_the_waitMs_field(self):
        def old_relay(method, path, body):
            if path == "/healthz":
                return 200, {"ok": True, "limits": {"maxWaitMs": 600000}}
            if method == "POST":
                if "waitMs" in body:
                    return 400, {"error": "unknown_field", "message": "Unknown request field: waitMs"}
                return 202, {"id": "task-4", "status": "queued"}
            return 200, {"id": "task-4", "status": "completed", "output": "ok"}

        upstream = FakeUpstream(old_relay)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            result = handle({"method": "tools/call", "params": {
                "name": "delegate", "arguments": {"agentId": "fake", "input": "work", "waitMs": 3000}}})
            self.assertNotIn("isError", result)
            self.assertEqual(result["structuredContent"]["status"], "completed")
            self.assertNotIn("waitClamped", result["structuredContent"])
            self.assertEqual([call[1] for call in upstream.calls],
                             ["/v1/tasks", "/healthz", "/v1/tasks", "/v1/tasks/task-4?waitMs=3000"])
            self.assertNotIn("waitMs", upstream.calls[2][2])
        finally:
            upstream.close()

    def test_delegate_clamps_the_wait_when_an_old_relay_has_a_lower_wait_limit(self):
        def old_relay(method, path, body):
            if path == "/healthz":
                return 200, {"ok": True, "limits": {"maxWaitMs": 600000}}
            if method == "POST":
                if "waitMs" in body:
                    return 400, {"error": "unknown_field", "message": "Unknown request field: waitMs"}
                return 202, {"id": "task-5", "status": "queued"}
            if int(path.rsplit("waitMs=", 1)[1]) > 600000:
                return 400, {"error": "invalid_wait", "message": "waitMs must be an integer from 1 to 600000"}
            return 200, {"id": "task-5", "status": "completed", "output": "ok"}

        upstream = FakeUpstream(old_relay)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            result = handle({"method": "tools/call", "params": {
                "name": "delegate", "arguments": {"agentId": "fake", "input": "work", "waitMs": 900000}}})
            self.assertNotIn("isError", result)
            task = result["structuredContent"]
            self.assertEqual((task["id"], task["status"]), ("task-5", "completed"))
            self.assertEqual(task["waitMs"], 600000)
            self.assertIs(task["waitClamped"], True)
            self.assertEqual([call[1] for call in upstream.calls],
                             ["/v1/tasks", "/healthz", "/v1/tasks", "/v1/tasks/task-5?waitMs=600000"])
            self.assertNotIn("waitMs", upstream.calls[2][2])
        finally:
            upstream.close()

    def test_delegate_keeps_the_wait_when_an_old_relay_reports_no_wait_limit(self):
        for health in ((500, {"error": "boom"}), (200, {"ok": True})):
            def old_relay(method, path, body, health=health):
                if path == "/healthz":
                    return health
                if method == "POST":
                    if "waitMs" in body:
                        return 400, {"error": "unknown_field", "message": "Unknown request field: waitMs"}
                    return 202, {"id": "task-6", "status": "queued"}
                return 200, {"id": "task-6", "status": "completed", "output": "ok"}

            upstream = FakeUpstream(old_relay)
            handle = mcp_server.create_http_handler(upstream.url, timeout=5)
            try:
                result = handle({"method": "tools/call", "params": {
                    "name": "delegate", "arguments": {"agentId": "fake", "input": "work", "waitMs": 900000}}})
                self.assertNotIn("isError", result)
                self.assertEqual(result["structuredContent"]["status"], "completed")
                self.assertNotIn("waitClamped", result["structuredContent"])
                self.assertNotIn("waitMs", result["structuredContent"])
                self.assertEqual([call[1] for call in upstream.calls],
                                 ["/v1/tasks", "/healthz", "/v1/tasks", "/v1/tasks/task-6?waitMs=900000"])
            finally:
                upstream.close()

    def test_delegate_keeps_the_task_id_when_a_legacy_relay_refuses_the_wait_after_creating(self):
        for health in ((200, {"ok": True}), (500, {"error": "boom"})):
            accepted = []

            def old_relay(method, path, body, health=health):
                if path == "/healthz":
                    return health
                if method == "POST" and body is not None and "waitMs" in body:
                    return 400, {"error": "unknown_field", "message": "Unknown request field: waitMs"}
                if method == "POST":
                    accepted.append(body)
                    return 202, {"id": "task-9", "sessionId": "s-1", "agentId": "fake", "status": "queued"}
                return 400, {"error": "invalid_wait", "message": "waitMs must be an integer from 1 to 600000"}

            upstream = FakeUpstream(old_relay)
            handle = mcp_server.create_http_handler(upstream.url, timeout=5)
            try:
                result = handle({"method": "tools/call", "params": {
                    "name": "delegate", "arguments": {"agentId": "fake", "input": "work", "waitMs": 900000}}})
                self.assertNotIn("isError", result)
                task = result["structuredContent"]
                self.assertEqual((task["id"], task["status"]), ("task-9", "queued"))
                self.assertIs(task["waitFailed"], True)
                self.assertEqual(task["waitError"]["error"], "invalid_wait")
                for text in ("task-9", "wait_task", "taskId", "Do not submit"):
                    self.assertIn(text, task["waitError"]["message"])
                self.assertEqual(len(accepted), 1)  # exactly one successful POST, never resubmitted
                self.assertEqual(upstream.calls[-1][0], "GET")
            finally:
                upstream.close()

    def test_delegate_keeps_the_task_id_when_the_wait_poll_fails_after_a_successful_submission(self):
        def flaky(method, path, body):
            if method == "POST":
                return 202, {"id": "task-7", "sessionId": "s-1", "agentId": "fake", "status": "queued"}
            return 502, {"error": "bad_gateway"}

        upstream = FakeUpstream(flaky)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            result = handle({"method": "tools/call", "params": {
                "name": "delegate", "arguments": {"agentId": "fake", "input": "work", "waitMs": 3000}}})
            self.assertNotIn("isError", result)
            task = result["structuredContent"]
            self.assertEqual((task["id"], task["status"]), ("task-7", "queued"))
            self.assertIs(task["waitFailed"], True)
            self.assertEqual(task["waitError"]["error"], "bad_gateway")
            for text in ("task-7", "wait_task", "taskId", "Do not submit"):
                self.assertIn(text, task["waitError"]["message"])
            self.assertEqual([call[0] for call in upstream.calls], ["POST", "GET"])  # no resubmission
        finally:
            upstream.close()

    def _assert_failed_wait_keeps_created_task(self, result, created, error):
        self.assertNotIn("isError", result)
        task = result["structuredContent"]
        self.assertEqual(set(task), set(created) | {"waitFailed", "waitError"})
        self.assertEqual({key: task[key] for key in created}, created)
        self.assertIs(task["waitFailed"], True)
        self.assertEqual(task["waitError"]["error"], error)
        self.assertNotIn("waitMs", task)
        self.assertNotIn("waitClamped", task)
        self.assertNotIn("waitExpired", task)
        for text in (created["id"], "wait_task", "taskId", "Do not submit"):
            self.assertIn(text, task["waitError"]["message"])

    def test_delegate_preserves_the_created_task_when_a_clamped_poll_fails_after_creation(self):
        for failure, expected_error in (((502, {"error": "clamped_gateway_failure"}),
                                         "clamped_gateway_failure"),
                                        (None, "relay_request_failed")):
            with self.subTest(error=expected_error):
                created = {"id": "task-clamped", "sessionId": "s-clamp",
                           "agentId": "fake", "status": "queued"}

                def responder(method, path, body):
                    if method == "POST":
                        return 202, created
                    if path == "/v1/tasks/task-clamped?waitMs=900000":
                        return 400, {"error": "invalid_wait"}
                    if path == "/healthz":
                        return 200, {"ok": True, "limits": {"maxWaitMs": 600000}}
                    if path == "/v1/tasks/task-clamped?waitMs=600000":
                        return failure
                    raise AssertionError(f"unexpected request: {method} {path}")

                upstream = FakeUpstream(responder)
                try:
                    with unittest.mock.patch.dict(os.environ, {
                            "A2A_RELAY_AUTOSTART": "0", "AGENT_RELAY_AUTOSTART": "0"}):
                        handle = mcp_server.create_http_handler(upstream.url, timeout=1)
                        result = handle({"method": "tools/call", "params": {
                            "name": "delegate", "arguments": {
                                "agentId": "fake", "input": "work", "waitMs": 900000}}})
                    self._assert_failed_wait_keeps_created_task(result, created, expected_error)
                    self.assertEqual([(call[0], call[1]) for call in upstream.calls], [
                        ("POST", "/v1/tasks"),
                        ("GET", "/v1/tasks/task-clamped?waitMs=900000"),
                        ("GET", "/healthz"),
                        ("GET", "/v1/tasks/task-clamped?waitMs=600000"),
                    ])
                finally:
                    upstream.close()

    def test_delegate_preserves_the_created_task_when_the_connection_drops_after_creation(self):
        created = {"id": "task-dropped", "sessionId": "s-drop",
                   "agentId": "fake", "status": "queued"}

        def responder(method, path, body):
            return (202, created) if method == "POST" else None

        upstream = FakeUpstream(responder)
        try:
            with unittest.mock.patch.dict(os.environ, {
                    "A2A_RELAY_AUTOSTART": "0", "AGENT_RELAY_AUTOSTART": "0"}):
                handle = mcp_server.create_http_handler(upstream.url, timeout=1)
                result = handle({"method": "tools/call", "params": {
                    "name": "delegate", "arguments": {
                        "agentId": "fake", "input": "work", "waitMs": 3000}}})
            self._assert_failed_wait_keeps_created_task(result, created, "relay_request_failed")
            self.assertEqual([(call[0], call[1]) for call in upstream.calls], [
                ("POST", "/v1/tasks"), ("GET", "/v1/tasks/task-dropped?waitMs=3000")])
        finally:
            upstream.close()

    def test_delegate_forwards_options_and_validates_their_shape(self):
        upstream = FakeUpstream(lambda method, path, body: (202, {"id": "task-3", "status": "queued"}))
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            handle({"method": "tools/call", "params": {
                "name": "delegate",
                "arguments": {"agentId": "fake", "input": "work", "options": {"effort": "high"}}}})
            self.assertEqual(upstream.calls[0][2],
                             {"agentId": "fake", "input": "work", "options": {"effort": "high"}})
            for bad in ("high", ["effort"], {"effort": 3}, {"effort": ["high"]}, {"": "high"}):
                with self.assertRaises(mcp_server.RpcError, msg=repr(bad)) as raised:
                    handle({"method": "tools/call", "params": {
                        "name": "delegate",
                        "arguments": {"agentId": "fake", "input": "work", "options": bad}}})
                self.assertEqual(raised.exception.code, -32602)
            self.assertEqual(len(upstream.calls), 1)
        finally:
            upstream.close()

    def test_delegate_forwards_read_only_and_requires_a_boolean(self):
        upstream = FakeUpstream(lambda method, path, body: (202, {"id": "task-4", "status": "queued"}))
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            handle({"method": "tools/call", "params": {
                "name": "delegate", "arguments": {"agentId": "fake", "input": "work", "readOnly": True}}})
            self.assertEqual(upstream.calls[0][2], {"agentId": "fake", "input": "work", "readOnly": True})
            for bad in ("true", 1, None):
                with self.assertRaises(mcp_server.RpcError, msg=repr(bad)) as raised:
                    handle({"method": "tools/call", "params": {
                        "name": "delegate",
                        "arguments": {"agentId": "fake", "input": "work", "readOnly": bad}}})
                self.assertEqual(raised.exception.code, -32602)
            self.assertEqual(len(upstream.calls), 1)
        finally:
            upstream.close()

    def test_delegate_sends_options_read_only_and_the_wait_in_one_submission(self):
        def responder(method, path, body):
            if method == "POST":
                return 202, {"id": "task-7", "status": "queued"}
            return 200, {"id": "task-7", "status": "completed", "output": "ok"}

        upstream = FakeUpstream(responder)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            result = handle({"method": "tools/call", "params": {"name": "delegate", "arguments": {
                "agentId": "fake", "input": "work", "options": {"effort": "high"}, "readOnly": True,
                "waitMs": 3000}}})
            self.assertEqual(result["structuredContent"]["status"], "completed")
            self.assertEqual(upstream.calls[0][2],
                             {"agentId": "fake", "input": "work", "options": {"effort": "high"},
                              "readOnly": True, "waitMs": 3000})
            self.assertIn("waitMs=3000", upstream.calls[1][1])
        finally:
            upstream.close()

    def test_old_relay_fallback_drops_only_the_wait_and_keeps_options_and_read_only(self):
        def relay_before_waitms(method, path, body):
            if path == "/healthz":
                return 200, {"ok": True, "limits": {"maxWaitMs": 600000}}
            if method == "POST":
                if "waitMs" in body:
                    return 400, {"error": "unknown_field", "message": "Unknown request field: waitMs"}
                return 202, {"id": "task-8", "status": "queued"}
            return 200, {"id": "task-8", "status": "completed", "output": "ok"}

        upstream = FakeUpstream(relay_before_waitms)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            result = handle({"method": "tools/call", "params": {"name": "delegate", "arguments": {
                "agentId": "fake", "input": "work", "options": {"effort": "high"}, "readOnly": True,
                "waitMs": 3000}}})
            self.assertNotIn("isError", result)
            self.assertEqual(result["structuredContent"]["status"], "completed")
            retry = upstream.calls[2][2]
            self.assertNotIn("waitMs", retry)
            self.assertEqual((retry["options"], retry["readOnly"]), ({"effort": "high"}, True))
        finally:
            upstream.close()

    def test_a_relay_that_refuses_read_only_or_options_is_not_retried_without_them(self):
        # A relay that predates a field names the first unknown one, in sorted order, so options and
        # readOnly come before waitMs. The error must reach the caller: dropping the field would run
        # a task that was meant to be read-only, or to use other options, without them.
        for field, value in (("readOnly", True), ("options", {"effort": "high"})):
            def old_relay(method, path, body):
                unknown = sorted(set(body) - {"agentId", "input", "waitMs"})
                if unknown:
                    return 400, {"error": "unknown_field", "message": f"Unknown request field: {unknown[0]}"}
                return 202, {"id": "task-9", "status": "queued"}

            upstream = FakeUpstream(old_relay)
            handle = mcp_server.create_http_handler(upstream.url, timeout=5)
            try:
                result = handle({"method": "tools/call", "params": {"name": "delegate", "arguments": {
                    "agentId": "fake", "input": "work", field: value, "waitMs": 3000}}})
                self.assertTrue(result["isError"], field)
                self.assertEqual(result["structuredContent"]["error"], "unknown_field", field)
                self.assertIn(field, result["structuredContent"]["message"])
                self.assertEqual([call[1] for call in upstream.calls], ["/v1/tasks"], field)
            finally:
                upstream.close()

    def test_delegate_and_list_agents_describe_read_only(self):
        handle = mcp_server.create_http_handler("http://127.0.0.1:1", timeout=1)
        tools = {tool["name"]: tool for tool in handle({"method": "tools/list"})["tools"]}
        read_only = tools["delegate"]["inputSchema"]["properties"]["readOnly"]
        self.assertEqual(read_only["type"], "boolean")
        self.assertIn("list_agents", read_only["description"])
        self.assertIn("readOnly", tools["list_agents"]["description"])

    def test_delegate_and_list_agents_describe_options(self):
        handle = mcp_server.create_http_handler("http://127.0.0.1:1", timeout=1)
        tools = {tool["name"]: tool for tool in handle({"method": "tools/list"})["tools"]}
        options = tools["delegate"]["inputSchema"]["properties"]["options"]
        self.assertEqual(options["type"], "object")
        self.assertEqual(options["additionalProperties"], {"type": "string"})
        self.assertIn("list_agents", options["description"])
        self.assertIn("options", tools["list_agents"]["description"])

    def test_retries_a_refused_request_after_starting_the_relay(self):
        for verb in ("GET", "POST"):
            with self.subTest(verb=verb):
                calls = []

                def fake_request(base_url, path, method="GET", body=None, timeout=10.0):
                    calls.append((method, path))
                    if len(calls) == 1:
                        raise mcp_server.RelayError(None, {"error": "relay_unreachable"}, "refused")
                    return {"ok": True}

                original_request = mcp_server._http_request
                original_start = mcp_server._maybe_start_relay
                mcp_server._http_request = fake_request
                mcp_server._maybe_start_relay = lambda base_url: True
                try:
                    value = mcp_server._relay_request("http://127.0.0.1:1", "/healthz", method=verb)
                    self.assertEqual(value, {"ok": True})
                    self.assertEqual(calls, [(verb, "/healthz"), (verb, "/healthz")])
                finally:
                    mcp_server._http_request = original_request
                    mcp_server._maybe_start_relay = original_start

    def test_a_failure_that_may_have_reached_the_relay_is_not_retried(self):
        for error in ("relay_timeout", "relay_request_failed"):
            with self.subTest(error=error):
                calls, starts = [], []

                def fake_request(base_url, path, method="GET", body=None, timeout=10.0):
                    calls.append((method, path))
                    raise mcp_server.RelayError(None, {"error": error}, error)

                original_request = mcp_server._http_request
                original_start = mcp_server._maybe_start_relay
                mcp_server._http_request = fake_request
                mcp_server._maybe_start_relay = lambda base_url: starts.append(base_url) or True
                try:
                    with self.assertRaises(mcp_server.RelayError):
                        mcp_server._relay_request("http://127.0.0.1:1",
                                                  "/v1/tasks/task-1?waitMs=500", method="POST")
                finally:
                    mcp_server._http_request = original_request
                    mcp_server._maybe_start_relay = original_start
                self.assertEqual(calls, [("POST", "/v1/tasks/task-1?waitMs=500")])
                self.assertEqual(starts, [])

    def test_a_timed_out_wait_is_reported_at_once_and_never_reissued(self):
        silent = SilentUpstream()
        starts = []
        original_start = mcp_server._maybe_start_relay
        mcp_server._maybe_start_relay = lambda base_url: starts.append(base_url) or True
        try:
            handle = mcp_server.create_http_handler(silent.url, timeout=0.2)
            started = time.monotonic()
            result = handle({"method": "tools/call", "params": {
                "name": "wait_task", "arguments": {"taskId": "task-slow", "maxWaitMs": 200}}})
            elapsed = time.monotonic() - started
        finally:
            mcp_server._maybe_start_relay = original_start
            silent.close()
        # A second attempt would open a second connection and spend a second full wait.
        self.assertEqual(silent.connections, 1)
        self.assertEqual(starts, [])
        self.assertLess(elapsed, 0.2 + 5 + 1.5)
        self.assertTrue(result["isError"])
        self.assertEqual(result["structuredContent"]["error"], "relay_timeout")
        self.assertIn("no response from the relay", result["structuredContent"]["message"])
        self.assertIn("not re-issued", result["structuredContent"]["message"])

    def test_a_delegate_submission_that_times_out_warns_against_resubmitting(self):
        # The POST may already have created a task, and an ID-less error would invite a
        # duplicate submit. The message must name the lookup and its selectors.
        silent = SilentUpstream()
        try:
            with unittest.mock.patch.dict(os.environ, {
                    "A2A_RELAY_AUTOSTART": "0", "AGENT_RELAY_AUTOSTART": "0"}):
                handle = mcp_server.create_http_handler(silent.url, timeout=0.2)
                result = handle({"method": "tools/call", "params": {
                    "name": "delegate", "arguments": {
                        "agentId": "fake", "input": "work",
                        "sessionId": "s-timeout", "requestId": "r-timeout"}}})
        finally:
            silent.close()
        self.assertTrue(result["isError"])
        self.assertEqual(result["structuredContent"]["error"], "relay_timeout")
        message = result["structuredContent"]["message"]
        for text in ("may already have accepted", "list_tasks", "requestId", "sessionId"):
            self.assertIn(text, message)

    def test_a_refused_connection_still_starts_the_relay_once(self):
        probe = socket.socket()
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
        probe.close()
        base_url = f"http://127.0.0.1:{port}"
        starts = []
        original_start = mcp_server._maybe_start_relay
        mcp_server._maybe_start_relay = lambda url: starts.append(url) or False
        try:
            with self.assertRaises(mcp_server.RelayError) as raised:
                mcp_server._relay_request(base_url, "/v1/pressure", timeout=1)
        finally:
            mcp_server._maybe_start_relay = original_start
        self.assertIsNone(raised.exception.status)
        self.assertEqual(raised.exception.data["error"], "relay_unreachable")
        self.assertEqual(starts, [base_url])

    def test_validates_tool_arguments_before_calling_the_relay(self):
        upstream = FakeUpstream(lambda method, path, body: (200, {}))
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            with self.assertRaises(mcp_server.RpcError) as first:
                handle({"method": "tools/call", "params": {
                    "name": "delegate", "arguments": {"agentId": "fake", "input": "", "extra": True}}})
            self.assertEqual(first.exception.code, -32602)
            with self.assertRaises(mcp_server.RpcError) as second:
                handle({"method": "tools/call", "params": {
                    "name": "delegate", "arguments": {"agentId": "fake", "input": "work", "timeoutMs": 1.5}}})
            self.assertEqual(second.exception.code, -32602)
            # The wait_task refusal is inside the branch that handles a supplied maxWaitMs,
            # so it could be lost with that branch: it must still be raised before any HTTP
            # call reaches the relay.
            for bad_wait in (0, -1, 1.5, True):
                with self.subTest(bad_wait=bad_wait):
                    with self.assertRaises(mcp_server.RpcError) as refused:
                        handle({"method": "tools/call", "params": {
                            "name": "wait_task",
                            "arguments": {"taskId": "task-1", "maxWaitMs": bad_wait}}})
                    self.assertEqual(refused.exception.code, -32602)
            self.assertEqual(len(upstream.calls), 0)
        finally:
            upstream.close()

    def test_maps_workflow_tools_onto_the_http_workflow_endpoints(self):
        def responder(method, path, body):
            route = path.split("?")[0]
            if route == "/v1/workflows":
                if method == "POST":
                    return 202, {"id": "wf-1", "status": "queued"}
                return 200, {"workflows": [{"id": "wf-1", "status": "completed"}]}
            if route == "/v1/workflows/wf-1/resume":
                return 202, {"id": "wf-1", "status": "queued"}
            if method == "DELETE":
                return 200, {"id": "wf-1", "status": "cancelled"}
            return 200, {"id": "wf-1", "status": "completed", "steps": []}

        upstream = FakeUpstream(responder)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        spec = {"steps": [{"id": "a", "agentId": "fake", "input": "x"}]}
        try:
            submitted = handle({"method": "tools/call", "params": {
                "name": "run_workflow", "arguments": {"spec": spec, "waitMs": 2000}}})
            self.assertEqual(submitted["structuredContent"]["status"], "completed")
            self.assertEqual(upstream.calls[0][:2], ("POST", "/v1/workflows"))
            self.assertEqual(upstream.calls[0][2], spec)
            self.assertEqual(upstream.calls[1][1], "/v1/workflows/wf-1?waitMs=2000")

            fetched = handle({"method": "tools/call", "params": {
                "name": "get_workflow",
                "arguments": {"workflowId": "wf-1", "maxWaitMs": 500}}})
            self.assertEqual(fetched["structuredContent"]["status"], "completed")
            self.assertEqual(upstream.calls[2][1], "/v1/workflows/wf-1?waitMs=500")

            listed = handle({"method": "tools/call", "params": {
                "name": "list_workflows", "arguments": {"status": "completed", "limit": 5}}})
            self.assertEqual(len(listed["structuredContent"]["workflows"]), 1)
            self.assertEqual(upstream.calls[3][1], "/v1/workflows?status=completed&limit=5")

            cancelled = handle({"method": "tools/call", "params": {
                "name": "cancel_workflow", "arguments": {"workflowId": "wf-1"}}})
            self.assertEqual(cancelled["structuredContent"]["status"], "cancelled")
            self.assertEqual(upstream.calls[4][0], "DELETE")

            resumed = handle({"method": "tools/call", "params": {
                "name": "resume_workflow",
                "arguments": {"workflowId": "wf-1", "waitMs": 1000}}})
            self.assertEqual(resumed["structuredContent"]["status"], "completed")
            self.assertEqual(upstream.calls[5][:2], ("POST", "/v1/workflows/wf-1/resume"))
            self.assertEqual(upstream.calls[6][1], "/v1/workflows/wf-1?waitMs=1000")
            self.assertEqual(len(upstream.calls), 7)
        finally:
            upstream.close()

    def test_maps_get_workflow_view_and_step_selectors_onto_the_relay(self):
        def responder(method, path, body):
            return 200, {"id": "wf-1", "status": "completed",
                         "steps": [{"id": "a", "outputChars": 4, "firstLine": "beta"}]}

        upstream = FakeUpstream(responder)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            handle({"method": "tools/call", "params": {
                "name": "get_workflow",
                "arguments": {"workflowId": "wf-1", "view": "summary", "step": "a"}}})
            self.assertEqual(upstream.calls[0][1], "/v1/workflows/wf-1?view=summary&step=a")
            self.assertEqual(upstream.calls[0][2], None)

            # Both selectors ride along on the long-poll path too.
            handle({"method": "tools/call", "params": {
                "name": "get_workflow",
                "arguments": {"workflowId": "wf-1", "view": "summary", "maxWaitMs": 500}}})
            self.assertEqual(upstream.calls[1][1], "/v1/workflows/wf-1?waitMs=500&view=summary")

            for arguments in ({"workflowId": "wf-1", "view": "full"},
                              {"workflowId": "wf-1", "step": "not a step"},
                              {"workflowId": "wf-1", "step": ""}):
                with self.subTest(arguments=arguments):
                    with self.assertRaises(mcp_server.RpcError) as raised:
                        handle({"method": "tools/call",
                                "params": {"name": "get_workflow", "arguments": arguments}})
                    self.assertEqual(raised.exception.code, -32602)
            self.assertEqual(len(upstream.calls), 2)
        finally:
            upstream.close()

    def test_maps_wait_workflow_events_onto_the_events_endpoint(self):
        def responder(method, path, body):
            if path.startswith("/v1/workflows/events"):
                return 200, {"events": [{"seq": 7, "workflowId": "wf-1", "stepId": "a",
                                         "oldStatus": "running", "newStatus": "completed"}]}
            return 200, {}

        upstream = FakeUpstream(responder)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            result = handle({"method": "tools/call", "params": {
                "name": "wait_workflow_events",
                "arguments": {"sessionId": "s-1", "after": 6, "maxWaitMs": 5000}}})
            events = result["structuredContent"]["events"]
            self.assertEqual(events[0]["seq"], 7)
            self.assertEqual(events[0]["newStatus"], "completed")
            self.assertEqual(upstream.calls[0][0], "GET")
            self.assertEqual(upstream.calls[0][1],
                             "/v1/workflows/events?sessionId=s-1&after=6&waitMs=5000")

            # after defaults to 0, and with no maxWaitMs no wait is asked for.
            handle({"method": "tools/call", "params": {
                "name": "wait_workflow_events", "arguments": {"sessionId": "s-1"}}})
            self.assertEqual(upstream.calls[1][1],
                             "/v1/workflows/events?sessionId=s-1&after=0")
        finally:
            upstream.close()

    def test_wait_workflow_events_clamps_a_wait_above_the_relay_limit(self):
        def responder(method, path, body):
            if path == "/healthz":
                return 200, {"ok": True, "limits": {"maxWaitMs": 600000}}
            if "waitMs=900000" in path:
                return 400, {"error": "invalid_wait",
                             "message": "waitMs must be an integer from 1 to 600000"}
            return 200, {"events": []}

        upstream = FakeUpstream(responder)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            result = handle({"method": "tools/call", "params": {
                "name": "wait_workflow_events",
                "arguments": {"sessionId": "s-1", "maxWaitMs": 900000}}})
            self.assertNotIn("isError", result)
            value = result["structuredContent"]
            self.assertEqual(value["events"], [])
            self.assertEqual(value["waitMs"], 600000)
            self.assertIs(value["waitClamped"], True)
            self.assertEqual([call[1] for call in upstream.calls],
                             ["/v1/workflows/events?sessionId=s-1&after=0&waitMs=900000",
                              "/healthz",
                              "/v1/workflows/events?sessionId=s-1&after=0&waitMs=600000"])
        finally:
            upstream.close()

    def test_validates_workflow_tool_arguments_before_calling_the_relay(self):
        upstream = FakeUpstream(lambda method, path, body: (200, {}))
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        cases = [
            ("run_workflow", {"spec": "not an object"}),
            ("run_workflow", {"spec": {"steps": []}, "waitMs": 0}),
            ("get_workflow", {"workflowId": "wf-1", "maxWaitMs": 0}),
            ("get_workflow", {"workflowId": ""}),
            ("list_workflows", {"status": "timed_out"}),
            ("cancel_workflow", {}),
            ("resume_workflow", {"workflowId": "wf-1", "waitMs": -1}),
            ("wait_workflow_events", {}),
            ("wait_workflow_events", {"sessionId": "s-1", "after": -1}),
            ("wait_workflow_events", {"sessionId": "s-1", "after": 1.5}),
            ("wait_workflow_events", {"sessionId": "s-1", "maxWaitMs": 0}),
        ]
        try:
            for name, arguments in cases:
                with self.subTest(name=name, arguments=arguments):
                    with self.assertRaises(mcp_server.RpcError) as raised:
                        handle({"method": "tools/call",
                                "params": {"name": name, "arguments": arguments}})
                    self.assertEqual(raised.exception.code, -32602)
            self.assertEqual(len(upstream.calls), 0)
        finally:
            upstream.close()

    def test_run_workflow_reads_a_spec_file_and_submits_the_document_unchanged(self):
        def responder(method, path, body):
            if method == "POST" and path == "/v1/workflows":
                return 202, {"id": "wf-1", "status": "queued"}
            return 200, {"id": "wf-1", "status": "completed", "steps": []}

        upstream = FakeUpstream(responder)
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        document = {"name": "review-loop",
                    "steps": [{"id": "a", "agentId": "fake", "input": "x"},
                              {"id": "b", "agentId": "fake", "needs": ["a"], "input": "y"}]}
        try:
            with tempfile.TemporaryDirectory() as directory:
                path = os.path.join(directory, "workflow.json")
                with open(path, "w", encoding="utf-8") as saved:
                    json.dump(document, saved)
                result = handle({"method": "tools/call", "params": {
                    "name": "run_workflow", "arguments": {"specPath": path, "waitMs": 2000}}})
            self.assertNotIn("isError", result)
            self.assertEqual(result["structuredContent"]["status"], "completed")
            self.assertEqual(upstream.calls[0][:2], ("POST", "/v1/workflows"))
            self.assertEqual(upstream.calls[0][2], document)
            self.assertEqual(upstream.calls[1][1], "/v1/workflows/wf-1?waitMs=2000")
            tools = {tool["name"]: tool for tool in handle({"method": "tools/list"})["tools"]}
            schema = tools["run_workflow"]["inputSchema"]
            spec_path = schema["properties"]["specPath"]
            self.assertEqual(spec_path["type"], "string")
            self.assertTrue(spec_path["description"])
            self.assertEqual(schema["anyOf"], [{"required": ["spec"]}, {"required": ["specPath"]}])
            self.assertNotIn("required", schema)
        finally:
            upstream.close()

    def test_run_workflow_refuses_a_bad_spec_path_before_it_calls_the_relay(self):
        upstream = FakeUpstream(lambda method, path, body: (202, {"id": "wf-1", "status": "queued"}))
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            with tempfile.TemporaryDirectory() as directory:
                saved_path = os.path.join(directory, "workflow.json")
                with open(saved_path, "w", encoding="utf-8") as saved:
                    json.dump({"steps": []}, saved)
                broken_path = os.path.join(directory, "broken.json")
                with open(broken_path, "w", encoding="utf-8") as broken:
                    broken.write("{not json")
                cases = [
                    ({"spec": {"steps": []}, "specPath": saved_path},
                     "exactly one of spec or specPath"),
                    ({"specPath": os.path.join(directory, "absent.json")}, "cannot be read"),
                    ({"specPath": broken_path}, "not valid JSON"),
                    ({"specPath": "workflow.json"}, "absolute path"),
                    ({}, "exactly one of spec or specPath"),
                ]
                for arguments, needle in cases:
                    with self.subTest(arguments=arguments):
                        with self.assertRaises(mcp_server.RpcError) as raised:
                            handle({"method": "tools/call", "params": {
                                "name": "run_workflow", "arguments": arguments}})
                        self.assertEqual(raised.exception.code, -32602)
                        self.assertIn(needle, raised.exception.message)
            self.assertEqual(upstream.calls, [])
        finally:
            upstream.close()

    def test_run_workflow_refuses_a_spec_file_that_is_not_utf8(self):
        upstream = FakeUpstream(lambda method, path, body: (202, {"id": "wf-1", "status": "queued"}))
        handle = mcp_server.create_http_handler(upstream.url, timeout=5)
        try:
            with tempfile.TemporaryDirectory() as directory:
                path = os.path.join(directory, "workflow.json")
                for payload in (b"\xff\xfe{", b'{"steps": []}\x80'):
                    with open(path, "wb") as saved:
                        saved.write(payload)
                    with self.subTest(payload=payload):
                        with self.assertRaises(mcp_server.RpcError) as raised:
                            handle({"method": "tools/call", "params": {
                                "name": "run_workflow", "arguments": {"specPath": path}}})
                        self.assertEqual(raised.exception.code, -32602)
                        self.assertIn(path, raised.exception.message)
            self.assertEqual(upstream.calls, [])
        finally:
            upstream.close()

    def test_run_workflow_spec_schema_documents_the_step_fields(self):
        handle = mcp_server.create_http_handler("http://127.0.0.1:1", timeout=1)
        tools = {tool["name"]: tool for tool in handle({"method": "tools/list"})["tools"]}
        spec = tools["run_workflow"]["inputSchema"]["properties"]["spec"]
        self.assertEqual(spec["required"], ["steps"])
        step = spec["properties"]["steps"]["items"]
        self.assertEqual(step["required"], ["id", "agentId", "input"])
        for key in ("needs", "needsPolicy", "foreach", "retries", "repeat", "timeoutMs", "cwd",
                    "failIfOutputMatches"):
            self.assertTrue(step["properties"][key].get("description"), f"{key} has no description")
        self.assertEqual(step["properties"]["failIfOutputMatches"]["type"], "string")
        policy_help = step["properties"]["needsPolicy"]["description"]
        self.assertIn("at least one needs entry", policy_help)
        self.assertIn("invalid_needs_policy", policy_help)
        self.assertIn("skipped", policy_help)
        self.assertIn("cancelled", policy_help)
        self.assertIn("With `any`", policy_help)
        self.assertIn("`all` keeps non-completed ancestors empty", policy_help)
        self.assertIn("run still fails", tools["run_workflow"]["description"])
        self.assertIn("list_agents", step["properties"]["agentId"]["description"])
        self.assertIn("{{id.output}}", step["properties"]["id"]["description"])

class ArtifactToolTests(unittest.TestCase):
    """The artifact tools against a real, throwaway artifact service."""

    def setUp(self):
        self.service = Artifacts()
        self.handle = mcp_server.create_http_handler(
            "http://127.0.0.1:1", timeout=5, artifacts_url=self.service.base)

    def tearDown(self):
        self.service.stop()

    def call(self, name, **arguments):
        return self.handle({"method": "tools/call", "params": {
            "name": name, "arguments": arguments}})["structuredContent"]

    def publish(self, **arguments):
        result = self.call("publish_artifact", **arguments)
        self.assertEqual(result["version"], 1)
        return result

    def comment(self, slug, body="The number on line 3 is stale.", to=("@codex",)):
        payload = {"body": body, "author": "owner", "to": list(to)}
        status, comment = self.service.json(
            "POST", f"/v1/artifacts/{slug}/comments", payload)
        self.assertEqual(status, 201, comment)
        return comment

    def test_tools_list_includes_each_artifact_tool_with_a_typed_schema(self):
        tools = {tool["name"]: tool for tool in self.handle({"method": "tools/list"})["tools"]}
        for name in ("publish_artifact", "list_artifacts", "get_artifact",
                     "artifact_inbox", "reply_to_comment", "resolve_comment"):
            self.assertIn(name, tools)
            schema = tools[name]["inputSchema"]
            self.assertEqual(schema["type"], "object")
            self.assertIn("properties", schema)
        self.assertEqual(tools["artifact_inbox"]["inputSchema"]["properties"]["waitMs"]["type"],
                         "integer")
        self.assertEqual(tools["get_artifact"]["inputSchema"]["properties"]["view"]["enum"],
                         ["summary"])

    def test_round_trip_from_mcp_only(self):
        published = self.publish(html=PAGE, title="Quarterly review", slug="q4-review",
                                 note="first draft")
        self.assertEqual(published["slug"], "q4-review")

        listed = self.call("list_artifacts")
        self.assertEqual([item["slug"] for item in listed["artifacts"]], ["q4-review"])

        comment = self.comment("q4-review")

        full = self.call("get_artifact", slug="q4-review")
        self.assertEqual(full["commentCount"], 1)
        self.assertEqual(full["comments"][0]["body"], "The number on line 3 is stale.")
        self.assertEqual(full["comments"][0]["id"], comment["id"])

        summary = self.call("get_artifact", slug="q4-review", view="summary")
        self.assertEqual(summary["commentCount"], 1)
        self.assertNotIn("body", summary["comments"][0])
        self.assertEqual(summary["comments"][0]["id"], comment["id"])

        with unittest.mock.patch.dict(os.environ, {"AGENT_ARTIFACTS_AS": "@codex"}):
            inbox = self.call("artifact_inbox", slug="q4-review")
            self.assertEqual([item["id"] for item in inbox["comments"]], [comment["id"]])
            self.assertEqual(inbox["handle"], "@codex")

            replied = self.call("reply_to_comment", commentId=comment["id"],
                                body="Fixed in the next version.")
            self.assertEqual(replied["body"], "Fixed in the next version.")
            self.assertEqual(replied["author"], "@codex")

        resolved = self.call("resolve_comment", commentId=comment["id"])
        self.assertEqual(resolved["status"], "resolved")

        after = self.call("artifact_inbox", slug="q4-review", handle="@codex")
        self.assertEqual(after["comments"], [])

    def test_publish_file_reads_html_from_disk(self):
        with tempfile.TemporaryDirectory() as directory:
            path = os.path.join(directory, "page.html")
            with open(path, "w", encoding="utf-8") as saved:
                saved.write(PAGE)
            result = self.publish(file=path, slug="from-file")
        self.assertEqual(result["slug"], "from-file")
        self.assertEqual(result["bytes"], len(PAGE.encode("utf-8")))

    def test_publish_refuses_both_or_neither_source(self):
        for arguments in ({}, {"html": PAGE, "file": "/tmp/page.html"}):
            with self.subTest(arguments=arguments):
                with self.assertRaises(mcp_server.RpcError) as raised:
                    self.call("publish_artifact", **arguments)
                self.assertEqual(raised.exception.code, -32602)
                self.assertIn("exactly one of file or html", raised.exception.message)

    def test_artifact_inbox_clamps_a_wait_above_the_server_limit(self):
        self.publish(html=PAGE, slug="clamped")
        comment = self.comment("clamped")
        # The comment is already there, so the clamped wait returns immediately.
        result = self.call("artifact_inbox", slug="clamped", handle="@codex", waitMs=900_001)
        self.assertEqual(result["waitMs"], 600_000)
        self.assertIs(result["waitClamped"], True)
        self.assertEqual([item["id"] for item in result["comments"]], [comment["id"]])

    def test_artifact_requests_never_carry_the_relay_owner_token(self):
        seen = []

        def handler(request):
            seen.append(request.headers.get("authorization"))
            send_json(request, 200, {"artifacts": []})

        server, port = start_http_server(handler)
        try:
            token_patch = unittest.mock.patch.dict(os.environ, {"AGENT_RELAY_TOKEN": "owner-secret"})
            token_patch.start()
            try:
                handle = mcp_server.create_http_handler(
                    "http://127.0.0.1:1", timeout=5, artifacts_url=f"http://127.0.0.1:{port}")
                handle({"method": "tools/call", "params": {
                    "name": "list_artifacts", "arguments": {}}})
            finally:
                token_patch.stop()
        finally:
            stop_http_server(server)
        self.assertEqual(seen, [None])


def _make_checkout(tmp, *, worktree=False, object_format="sha1"):
    repo = os.path.join(tmp, "checkout")
    copied = os.path.join(repo, "src")
    os.makedirs(copied)
    for name in sorted(os.listdir(os.path.join(ROOT, "src"))):
        if name.endswith(".py"):
            shutil.copy(os.path.join(ROOT, "src", name), os.path.join(copied, name))
    git_env = {**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.com",
               "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.com"}

    def git(*args):
        subprocess.run(["git", *args], cwd=repo, env=git_env, check=True,
                       capture_output=True, text=True)

    def head():
        return subprocess.run(["git", "rev-parse", "--short", "HEAD"], cwd=repo,
                              env=git_env, check=True, capture_output=True,
                              text=True).stdout.strip()

    git("init", "-q", "-b", "main", "--object-format=" + object_format)
    git("add", ".")
    git("commit", "-qm", "first")
    if worktree:
        linked = os.path.join(tmp, "linked")
        git("worktree", "add", "-q", "-b", "linked", linked)
        repo = linked
    return repo, git, head


def _make_stale(repo):
    mine = os.path.join(repo, "src", "mcp_server.py")
    with open(mine, "a", encoding="utf-8") as handle:
        handle.write("\n# already in this process's memory\n")
    # Move strictly beyond the previous stamp even on coarse filesystems.
    stamp = max(time.time(), os.stat(mine).st_mtime) + 5
    os.utime(mine, (stamp, stamp))


class McpServeTests(unittest.TestCase):
    def test_a_cached_release_offer_never_reaches_mcp_initialize(self):
        # The offer must outrank whatever pyproject currently declares, so it is derived
        # from the installed version instead of a hardcoded tag.
        installed = mcp_server.release_discovery.installed_version()
        offer_version = newer_version(installed)
        with tempfile.TemporaryDirectory() as cache_home:
            cache_dir = os.path.join(cache_home, "agent-relay")
            os.mkdir(cache_dir, 0o700)
            cache_file = os.path.join(cache_dir, "release-notices.json")
            with open(cache_file, "w", encoding="utf-8") as handle:
                json.dump({"offer": {"version": offer_version,
                                      "url": mcp_server.release_discovery.RELEASE_URL + offer_version,
                                      "notes": "UNTRUSTED RELEASE NOTES",
                                      "checkedAt": time.time()},
                           "notifiedVersion": None}, handle)
            os.chmod(cache_file, 0o600)
            with open(cache_file, "rb") as handle:
                seeded = handle.read()
            proxy = FakeUpstream(lambda method, path, body: (200, {}))
            env = {**os.environ, "XDG_CACHE_HOME": cache_home,
                   "A2A_RELAY_URL": proxy.url, "A2A_RELAY_AUTOSTART": "0",
                   "HTTPS_PROXY": proxy.url, "https_proxy": proxy.url,
                   "HTTP_PROXY": proxy.url, "http_proxy": proxy.url,
                   "NO_PROXY": "", "no_proxy": ""}

            def initialize():
                proc = subprocess.Popen([PYTHON, MCP_SERVER], cwd=ROOT, env=env,
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=subprocess.PIPE)
                request = {"jsonrpc": "2.0", "id": 1, "method": "initialize",
                           "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                                      "clientInfo": {"name": "cached-notice-test", "version": "1"}}}
                proc.stdin.write((json.dumps(request) + "\n").encode("utf-8"))
                proc.stdin.flush()
                response = json.loads(proc.stdout.readline())
                proc.terminate()
                proc.wait(timeout=5)
                proc.stdin.close()
                proc.stdout.close()
                proc.stderr.close()
                return response["result"]["instructions"]

            try:
                instructions = initialize()
                self.assertNotIn("release", instructions.lower())
                self.assertNotIn(offer_version, instructions)
                self.assertEqual(proxy.calls, [])
                with open(cache_file, "rb") as handle:
                    self.assertEqual(handle.read(), seeded)
            finally:
                proxy.close()

    def test_check_updates_tool_returns_notes_as_data_only_on_explicit_call(self):
        installed = mcp_server.release_discovery.installed_version()
        offer_version = newer_version(installed)
        upstream = FakeUpstream(lambda method, path, body: (200, {}))
        handle = mcp_server.create_http_handler(upstream.url, timeout=1)
        try:
            with unittest.mock.patch.object(mcp_server.release_discovery, "build_opener",
                                            return_value=FakeReleaseOpener(offer_version)):
                result = handle({"method": "tools/call", "params": {
                    "name": "check_updates", "arguments": {}}})
            content = result["structuredContent"]
            self.assertEqual(content["installedVersion"], installed)
            self.assertEqual(content["runningMcpVersion"], mcp_server.RUNNING_VERSION)
            self.assertIs(content["mcpRestartRequired"], False)
            self.assertIs(content["updateAvailable"], True)
            self.assertEqual(content["availableVersion"], offer_version)
            self.assertEqual(content["releaseNotes"], "release notes are data")
            self.assertIs(content["releaseNotesTruncated"], False)
            self.assertEqual(upstream.calls, [])
            tools = {tool["name"]: tool for tool in handle({"method": "tools/list"})["tools"]}
            self.assertIn("untrusted data", tools["check_updates"]["description"])
            self.assertNotIn("update_now", tools)
        finally:
            upstream.close()

    def test_check_updates_reports_when_notes_were_truncated(self):
        offer_version = newer_version(mcp_server.release_discovery.installed_version())
        upstream = FakeUpstream(lambda method, path, body: (200, {}))
        handle = mcp_server.create_http_handler(upstream.url, timeout=1)
        try:
            with unittest.mock.patch.object(
                    mcp_server.release_discovery, "build_opener",
                    return_value=FakeReleaseOpener(
                        offer_version,
                        "x" * (mcp_server.release_discovery.MAX_NOTES + 1))):
                result = handle({"method": "tools/call", "params": {
                    "name": "check_updates", "arguments": {}}})
            content = result["structuredContent"]
            self.assertEqual(content["installedVersion"], mcp_server.release_discovery.installed_version())
            self.assertEqual(content["runningMcpVersion"], mcp_server.RUNNING_VERSION)
            self.assertIs(content["mcpRestartRequired"], False)
            self.assertEqual(len(content["releaseNotes"]), mcp_server.release_discovery.MAX_NOTES)
            self.assertIs(content["releaseNotesTruncated"], True)
            self.assertEqual(upstream.calls, [])
        finally:
            upstream.close()

    def test_check_updates_keeps_disk_running_and_offer_fields_independent(self):
        loaded = mcp_server.RUNNING_VERSION
        disk = newer_version(loaded)
        upstream = FakeUpstream(lambda method, path, body: (200, {}))
        handle = mcp_server.create_http_handler(upstream.url, timeout=1)
        try:
            # Disk matches the running MCP, but a newer release exists.
            with unittest.mock.patch.object(mcp_server.release_discovery, "installed_version",
                                            return_value=loaded), \
                 unittest.mock.patch.object(mcp_server.release_discovery, "build_opener",
                                            return_value=FakeReleaseOpener(disk)):
                result = handle({"method": "tools/call", "params": {
                    "name": "check_updates", "arguments": {}}})
            content = result["structuredContent"]
            self.assertEqual(content["installedVersion"], loaded)
            self.assertEqual(content["runningMcpVersion"], loaded)
            self.assertIs(content["mcpRestartRequired"], False)
            self.assertIs(content["updateAvailable"], True)

            # The disk moved ahead while this MCP process kept its loaded version.
            # The newest release is the disk version, so there is nothing to update
            # but the MCP still needs reconnecting.
            with unittest.mock.patch.object(mcp_server.release_discovery, "installed_version",
                                            return_value=disk), \
                 unittest.mock.patch.object(mcp_server.release_discovery, "build_opener",
                                            return_value=FakeReleaseOpener(disk)):
                result = handle({"method": "tools/call", "params": {
                    "name": "check_updates", "arguments": {}}})
            content = result["structuredContent"]
            self.assertEqual(content["installedVersion"], disk)
            self.assertEqual(content["runningMcpVersion"], loaded)
            self.assertIs(content["mcpRestartRequired"], True)
            self.assertIs(content["updateAvailable"], False)

            # A loaded source file changed while the versions are equal: still stale.
            current = {path: stamp + 1 for path, stamp in mcp_server.LOADED_SOURCES.items()}
            self.assertTrue(current)
            with unittest.mock.patch.object(mcp_server, "_loaded_sources", return_value=current), \
                 unittest.mock.patch.object(mcp_server.release_discovery, "installed_version",
                                            return_value=loaded), \
                 unittest.mock.patch.object(mcp_server.release_discovery, "build_opener",
                                            return_value=FakeReleaseOpener(disk)):
                result = handle({"method": "tools/call", "params": {
                    "name": "check_updates", "arguments": {}}})
            content = result["structuredContent"]
            self.assertEqual(content["installedVersion"], loaded)
            self.assertEqual(content["runningMcpVersion"], loaded)
            self.assertIs(content["mcpRestartRequired"], True)
        finally:
            upstream.close()

    def test_check_updates_reports_the_startup_version_when_the_disk_version_changes(self):
        release_url = "https://github.com/Ami-Khokhar/agent-relay/releases/tag/"
        with tempfile.TemporaryDirectory() as tmp:
            checkout = os.path.join(tmp, "checkout")
            shutil.copytree(os.path.join(ROOT, "src"), os.path.join(checkout, "src"))
            pyproject = os.path.join(checkout, "pyproject.toml")
            with open(pyproject, "w", encoding="utf-8") as handle:
                handle.write('[project]\nname = "agent-relay"\nversion = "0.4.0"\n')
            feed = os.path.join(tmp, "feed")
            os.mkdir(feed)
            releases = os.path.join(feed, "releases.json")
            with open(releases, "w", encoding="utf-8") as handle:
                json.dump([{"tag_name": "0.5.0", "draft": False, "prerelease": False,
                            "html_url": release_url + "0.5.0", "body": "notes"}], handle)
            wrapper = os.path.join(tmp, "mcp_with_feed.py")
            source = os.path.join(checkout, "src", "mcp_server.py")
            with open(wrapper, "w", encoding="utf-8") as handle:
                handle.write(
                    "import json, os, runpy, sys\n"
                    f"sys.path.insert(0, {os.path.join(checkout, 'src')!r})\n"
                    "import release_discovery\n"
                    "def fetch():\n"
                    "    return json.load(open(os.environ['AGENT_RELAY_RELEASE_FEED_DIR'] + '/releases.json'))\n"
                    "release_discovery.fetch_releases = fetch\n"
                    f"runpy.run_path({source!r}, run_name='__main__')\n")
            env = {"A2A_RELAY_AUTOSTART": "0", "AGENT_RELAY_RELEASE_FEED_DIR": feed}
            client = McpClient("http://127.0.0.1:1", env=env, server=wrapper)
            try:
                client.call("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                           "clientInfo": {"name": "stale-version-test", "version": "1"}})
                with open(pyproject, "w", encoding="utf-8") as handle:
                    handle.write('[project]\nname = "agent-relay"\nversion = "0.5.0"\n')
                result = client.call("tools/call", {"name": "check_updates", "arguments": {}})
                content = result["result"]["structuredContent"]
                self.assertEqual(content["installedVersion"], "0.5.0")
                self.assertEqual(content["runningMcpVersion"], "0.4.0")
                self.assertIs(content["mcpRestartRequired"], True)
                self.assertIs(content["updateAvailable"], False)

                with open(releases, "w", encoding="utf-8") as handle:
                    json.dump([{"tag_name": "0.6.0", "draft": False, "prerelease": False,
                                "html_url": release_url + "0.6.0", "body": "notes"}], handle)
                result = client.call("tools/call", {"name": "check_updates", "arguments": {}})
                content = result["result"]["structuredContent"]
                self.assertEqual(content["installedVersion"], "0.5.0")
                self.assertEqual(content["runningMcpVersion"], "0.4.0")
                self.assertIs(content["mcpRestartRequired"], True)
                self.assertIs(content["updateAvailable"], True)
            finally:
                client.close()

    def test_stdio_reports_malformed_requests_and_does_not_serialize_independent_calls(self):
        class QueueInput:
            def __init__(self):
                self.items = queue.Queue()

            def feed(self, line):
                self.items.put(line)

            def close(self):
                self.items.put(None)

            def __iter__(self):
                return self

            def __next__(self):
                item = self.items.get()
                if item is None:
                    raise StopIteration
                return item

        class ListOutput:
            def __init__(self):
                self.lines = []

            def write(self, text):
                self.lines.append(text)

            def flush(self):
                pass

            def parsed(self):
                return [json.loads(line) for line in "".join(self.lines).splitlines() if line.strip()]

        slow_started = threading.Event()
        slow_release = threading.Event()

        def handle(rpc):
            if rpc["method"] == "slow":
                slow_started.set()
                slow_release.wait(5)
                return {"done": True}
            return {"pong": True}

        input_stream, output_stream = QueueInput(), ListOutput()
        runner = threading.Thread(target=mcp_server.serve, args=(input_stream, output_stream, handle), daemon=True)
        runner.start()
        input_stream.feed("null\n")
        input_stream.feed("{bad json\n")
        input_stream.feed(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "slow"}) + "\n")
        self.assertTrue(slow_started.wait(5))
        input_stream.feed(json.dumps({"jsonrpc": "2.0", "id": 2, "method": "ping"}) + "\n")
        deadline = time.time() + 5
        while time.time() < deadline and not any(m.get("id") == 2 for m in output_stream.parsed()):
            time.sleep(0.01)
        early = output_stream.parsed()
        self.assertTrue(any(m.get("id") == 2 for m in early))
        self.assertFalse(any(m.get("id") == 1 for m in early))
        self.assertEqual(early[0]["error"]["code"], -32600)
        self.assertEqual(early[1]["error"]["code"], -32700)
        slow_release.set()
        input_stream.close()
        runner.join(5)
        self.assertTrue(any(m.get("id") == 1 for m in output_stream.parsed()))

    def test_executable_entry_point_serves_stdio(self):
        # The real initialize reads the notice cache, so the subprocess gets a private
        # one instead of inheriting the developer's cache through the environment.
        with tempfile.TemporaryDirectory() as cache_home:
            proc = subprocess.Popen([PYTHON, MCP_SERVER], cwd=ROOT,
                                    env={**os.environ, "XDG_CACHE_HOME": cache_home},
                                    stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                    stderr=subprocess.PIPE)
            try:
                request = {"jsonrpc": "2.0", "id": 7, "method": "initialize",
                           "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                                      "clientInfo": {"name": "fake", "version": "1"}}}
                proc.stdin.write((json.dumps(request) + "\n").encode("utf-8"))
                proc.stdin.flush()
                response = json.loads(proc.stdout.readline())
                self.assertEqual(response["id"], 7)
                self.assertEqual(response["result"]["protocolVersion"], "2025-06-18")
            finally:
                proc.terminate()
                proc.wait(timeout=5)
                for stream in (proc.stdin, proc.stdout, proc.stderr):
                    if stream is not None:
                        stream.close()

    def test_initialize_reports_an_install_that_changed_under_a_running_server(self):
        """A client holds this process for a whole session, so the one signal it can act on
        is initialize saying the checkout moved on. Only the files this process imported are
        watched: a change to a file it never loaded must not nag."""
        marker = "changed on disk since this MCP server started"
        params = {"protocolVersion": "2025-06-18", "capabilities": {},
                  "clientInfo": {"name": "stale-test", "version": "1"}}
        with tempfile.TemporaryDirectory() as tmp:
            repo, git, head = _make_checkout(tmp)
            copied = os.path.join(repo, "src")
            loaded_commit = head()

            client = McpClient("http://127.0.0.1:1", env={"A2A_RELAY_AUTOSTART": "0"},
                               server=os.path.join(copied, "mcp_server.py"))
            try:
                fresh = client.call("initialize", params)["result"]["instructions"]
                self.assertNotIn(marker, fresh)

                # server.py is never imported by this process, so its change is not its business.
                with open(os.path.join(copied, "server.py"), "a", encoding="utf-8") as handle:
                    handle.write("\n# a change the MCP server does not import\n")
                self.assertNotIn(marker,
                                 client.call("initialize", params)["result"]["instructions"])

                # A file it did import: the notice appears once, word for word, with both
                # commits, and it says to restart rather than claiming one happened.
                _make_stale(repo)
                git("add", ".")
                git("commit", "-qm", "second")
                current = head()
                self.assertNotEqual(current, loaded_commit)

                stale = client.call("initialize", params)["result"]["instructions"]
                self.assertEqual(stale, fresh + (
                    " The install has already changed on disk since this MCP server started"
                    f" (checkout now {current}, this server loaded {loaded_commit})."
                    " Restart this MCP server — a new session or an MCP reconnect —"
                    " to serve the new code; the relay picks it up on its next restart."))
                self.assertEqual(stale.count(marker), 1)
                self.assertLess(len(stale), 1536)
            finally:
                client.close()

    def test_the_stale_notice_names_real_commits_from_a_linked_worktree(self):
        """A linked worktree keeps HEAD in its own git directory and the ref it names in
        the common one, so both commits must come back real rather than `unknown`."""
        marker = "changed on disk since this MCP server started"
        params = {"protocolVersion": "2025-06-18", "capabilities": {},
                  "clientInfo": {"name": "worktree-test", "version": "1"}}
        with tempfile.TemporaryDirectory() as tmp:
            linked, git, head = _make_checkout(tmp, worktree=True)
            self.assertTrue(os.path.isfile(os.path.join(linked, ".git")))
            loaded_commit = head()

            client = McpClient("http://127.0.0.1:1", env={"A2A_RELAY_AUTOSTART": "0"},
                               server=os.path.join(linked, "src", "mcp_server.py"))
            try:
                fresh = client.call("initialize", params)["result"]["instructions"]
                self.assertNotIn(marker, fresh)

                _make_stale(linked)
                git("add", ".")
                git("commit", "-qm", "second")
                current = head()
                self.assertNotEqual(current, loaded_commit)

                stale = client.call("initialize", params)["result"]["instructions"]
                self.assertIn(marker, stale)
                self.assertIn(f"checkout now {current}", stale)
                self.assertIn(f"this server loaded {loaded_commit}", stale)
                self.assertNotIn("unknown", stale)
            finally:
                client.close()

    def test_initialize_reports_real_sha256_commits_in_loose_packed_and_detached_layouts(self):
        params = {"protocolVersion": "2025-06-18", "capabilities": {},
                  "clientInfo": {"name": "sha256-test", "version": "1"}}
        with tempfile.TemporaryDirectory() as tmp:
            repo, git, _head = _make_checkout(tmp, object_format="sha256")
            with open(os.path.join(repo, ".git", "refs", "heads", "main")) as handle:
                commit = handle.read().strip()
            self.assertEqual(len(commit), 64)
            for layout in ("loose", "packed", "detached"):
                with self.subTest(layout=layout):
                    if layout == "packed":
                        git("pack-refs", "--all", "--prune")
                    elif layout == "detached":
                        git("checkout", "--detach", commit)
                    client = McpClient("http://127.0.0.1:1", env={"A2A_RELAY_AUTOSTART": "0"},
                                       server=os.path.join(repo, "src", "mcp_server.py"))
                    try:
                        client.call("initialize", params)
                        _make_stale(repo)
                        notice = client.call("initialize", params)["result"]["instructions"]
                        self.assertIn("checkout now " + commit[:7], notice)
                        self.assertIn("this server loaded " + commit[:7], notice)
                    finally:
                        client.close()

    def test_initialize_names_unknown_for_short_or_malformed_commit_metadata(self):
        params = {"protocolVersion": "2025-06-18", "capabilities": {},
                  "clientInfo": {"name": "invalid-commit-test", "version": "1"}}
        with tempfile.TemporaryDirectory() as tmp:
            repo, _git, _head = _make_checkout(tmp)
            git_dir = os.path.join(repo, ".git")
            ref = os.path.join(git_dir, "refs", "heads", "main")
            packed = os.path.join(git_dir, "packed-refs")
            for layout in ("detached", "loose", "packed"):
                for value, expected in (("", "unknown"), ("abc", "unknown"),
                                        ("not-a-commit", "unknown"), ("a" * 41, "unknown"), ("a" * 63, "unknown"),
                                        ("ref:refs/heads/main", "unknown"),
                                        ("abcdef0", "abcdef0"), ("a" * 40, "a" * 7)):
                    with self.subTest(layout=layout, value=value):
                        with open(os.path.join(git_dir, "HEAD"), "w") as handle:
                            handle.write(value if layout == "detached" else "ref: refs/heads/main")
                        if os.path.exists(ref):
                            os.unlink(ref)
                        if os.path.exists(packed):
                            os.unlink(packed)
                        if layout == "loose":
                            with open(ref, "w") as handle:
                                handle.write(value)
                        elif layout == "packed":
                            with open(packed, "w") as handle:
                                handle.write(value + " refs/heads/main\n")
                        client = McpClient("http://127.0.0.1:1", env={"A2A_RELAY_AUTOSTART": "0"},
                                           server=os.path.join(repo, "src", "mcp_server.py"))
                        try:
                            client.call("initialize", params)
                            _make_stale(repo)
                            notice = client.call("initialize", params)["result"]["instructions"]
                            self.assertIn("checkout now " + expected, notice)
                            self.assertIn("this server loaded " + expected, notice)
                        finally:
                            client.close()


if __name__ == "__main__":
    unittest.main()

class OwnerInboxClientTests(unittest.TestCase):
    def test_routes_and_scope(self):
        handle = mcp_server.create_http_handler("http://127.0.0.1:1", server_info={})
        with unittest.mock.patch.dict(os.environ, {}, clear=True), unittest.mock.patch.object(mcp_server, "_relay_request", return_value={"items": []}) as request:
            names = {t["name"] for t in handle({"method": "tools/list"})["tools"]}
            self.assertTrue(set(mcp_server.INBOX_TOOLS) <= names)
            for name, action in mcp_server.INBOX_TOOLS.items():
                args = {"recipient": "codex"}
                if action in ("ack", "release"):
                    args.update(surface="team", sourceId="team1", id="event1", receipt="secret")
                handle({"method": "tools/call", "params": {"name": name, "arguments": args}})
                self.assertEqual(request.call_args.args[1], "/v1/inbox/" + action)
                self.assertEqual(request.call_args.kwargs["body"], args)
            request.reset_mock()
            for lease in (1, 301):
                with self.assertRaises(mcp_server.RpcError):
                    handle({"method": "tools/call", "params": {"name": "claim_inbox", "arguments": {"recipient": "codex", "lease": lease}}})
            request.assert_not_called()
        for env in ({"AGENT_RELAY_TEAM_TOKEN": "x"}, {"AGENT_RELAY_WORKER_TOKEN": "x"}):
            with unittest.mock.patch.dict(os.environ, env, clear=True):
                names = {t["name"] for t in handle({"method": "tools/list"})["tools"]}
                self.assertFalse(set(mcp_server.INBOX_TOOLS) & names)
                with self.assertRaises(mcp_server.RpcError):
                    handle({"method": "tools/call", "params": {"name": "claim_inbox", "arguments": {"recipient": "codex"}}})
