"""History client routing and owner boundaries."""
import contextlib
import io
import os
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(__file__)), "src"))
import history_cli
import mcp_server


class HistoryClientTests(unittest.TestCase):
    def test_cli_routes_filters_and_json(self):
        with patch.dict(os.environ, {}, clear=True), patch.object(mcp_server, "_relay_request", return_value={"tasks": []}) as request, contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(history_cli.main("history", ["tasks", "--agent-id", "a b", "--limit", "2", "--json"], "http://relay"), 0)
        request.assert_called_once_with("http://relay", "/v1/history/tasks?agentId=a+b&limit=2")
        self.assertIn('"tasks": []', out.getvalue())

    def test_mcp_routes_and_validates(self):
        with patch.dict(os.environ, {}, clear=True), patch.object(mcp_server, "_relay_request", return_value={"messages": []}) as request:
            handle = mcp_server.create_http_handler("http://relay", server_info={})
            result = handle({"method": "tools/call", "params": {"name": "get_conversation_history", "arguments": {"unreadOnly": True, "limit": 3}}})
            self.assertEqual(result["structuredContent"], {"messages": []})
            self.assertEqual(request.call_args.args[1], "/v1/history/conversations?unreadOnly=true&limit=3")
            with self.assertRaises(mcp_server.RpcError):
                handle({"method": "tools/call", "params": {"name": "get_task_history", "arguments": {"limit": 0}}})

    def test_human_output_escapes_controls_and_reports_missing_tokens(self):
        usage = {"totals": {"taskCount": 1, "inputTokensMissing": 1}, "byAgent": [{"agentId": "a\x1b[31m", "taskCount": 1}]}
        with patch.dict(os.environ, {}, clear=True), patch.object(mcp_server, "_relay_request", return_value=usage), contextlib.redirect_stdout(io.StringIO()) as out:
            history_cli.main("usage", [], "http://relay")
        self.assertIn("missing 1", out.getvalue())
        self.assertIn(r"a\u001b[31m", out.getvalue())
        with patch.dict(os.environ, {}, clear=True), patch.object(mcp_server, "_relay_request", return_value={"messages": [{"body": "hello\nworld"}]}), contextlib.redirect_stdout(io.StringIO()) as out:
            history_cli.main("history", ["conversations"], "http://relay")
        self.assertIn(r"hello\u000aworld", out.getvalue())

    def test_participants_cannot_use_history(self):
        for env in ({"AGENT_RELAY_PARENT_TASK_ID": "p", "AGENT_RELAY_WORKER_TOKEN": "w"}, {"AGENT_RELAY_TEAM_TOKEN": "t"}):
            with self.subTest(env=env), patch.dict(os.environ, env, clear=True), patch.object(mcp_server, "_relay_request") as request:
                handle = mcp_server.create_http_handler("http://relay", server_info={})
                names = {tool["name"] for tool in handle({"method": "tools/list"})["tools"]}
                for name in mcp_server.HISTORY_TOOLS:
                    self.assertNotIn(name, names)
                    with self.assertRaises(mcp_server.RpcError):
                        handle({"method": "tools/call", "params": {"name": name}})
                with self.assertRaises(ValueError):
                    history_cli.main("usage", [], "http://relay")
                request.assert_not_called()
