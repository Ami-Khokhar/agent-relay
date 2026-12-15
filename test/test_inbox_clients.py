"""Owner inbox command routing and credential boundaries."""
import contextlib
import io
import os
import sys
import unittest
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(__file__)), "src"))
import inbox_cli


class InboxCliTests(unittest.TestCase):
    def test_routes_and_receipt_stdin(self):
        with mock.patch.dict(os.environ, {}, clear=True), mock.patch.object(inbox_cli.mcp_server, "_relay_request", return_value={"ok": True}) as request, contextlib.redirect_stdout(io.StringIO()):
            inbox_cli.main(["claim", "--as", "codex", "--lease", "30", "--json"], "relay")
            self.assertEqual(request.call_args.kwargs["body"], {"recipient": "codex", "lease": 30})
            with mock.patch("sys.stdin", io.StringIO("private-receipt\n")):
                inbox_cli.main(["ack", "--as", "codex", "--surface", "team", "--source-id", "team1", "--id", "event1", "--receipt-stdin"], "relay")
            self.assertEqual(request.call_args.kwargs["body"]["receipt"], "private-receipt")
            self.assertEqual(request.call_args.args[1], "/v1/inbox/ack")

    def test_rejects_invalid_lease_and_non_owner(self):
        with mock.patch.dict(os.environ, {}, clear=True), mock.patch.object(inbox_cli.mcp_server, "_relay_request") as request, contextlib.redirect_stderr(io.StringIO()):
            for lease in ("1", "301"):
                with self.assertRaises(SystemExit):
                    inbox_cli.main(["claim", "--as", "codex", "--lease", lease], "relay")
            request.assert_not_called()
        for env in ({"AGENT_RELAY_TEAM_TOKEN": "x"}, {"AGENT_RELAY_WORKER_TOKEN": "x"}):
            with mock.patch.dict(os.environ, env, clear=True), self.assertRaises(ValueError):
                inbox_cli.main(["peek", "--as", "codex"], "relay")
