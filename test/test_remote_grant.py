"""The remote grant: approval for writable work, and a reply that continues a session."""
from __future__ import annotations

import json
import os
import shutil
import sys
import tempfile
import threading
import unittest
from http.server import ThreadingHTTPServer
from pathlib import Path
from urllib import error as urlerror
from urllib import request as urlrequest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))
import principals as principals_config  # noqa: E402
import server  # noqa: E402

TOKEN = "relay-test-token"
KEY = "key-writable"


def _stdio_agent(script):
    """A stdio agent that answers with the adapter protocol, so it can ask a question."""
    return {"id": "asker", "type": "stdio", "command": sys.executable, "args": [script],
            "capabilities": {}, "readOnly": {"args": ["--read-only"]}}


class RemoteGrantTests(unittest.TestCase):
    def setUp(self):
        self.saved = {name: getattr(server, name)
                      for name in ("AGENTS", "TOKEN", "TASKS", "QUEUE", "REQUEST_IDS", "ACTIVE",
                                   "PRINCIPALS", "APPROVALS", "STATE_DIR")}
        self.saved_env = {name: os.environ.get(name)
                          for name in ("AGENT_RELAY_TOKEN", "AGENT_RELAY_APPROVALS_FILE")}
        self.directory = tempfile.mkdtemp(prefix="remote-grant-")
        self.addCleanup(shutil.rmtree, self.directory, True)
        self.addCleanup(self.restore)
        server.STATE_DIR = Path(self.directory)
        script = Path(self.directory) / "asker.py"
        script.write_text(
            "import json, sys\n"
            "json.loads(sys.stdin.readline())\n"
            "print(json.dumps({'protocolVersion': 'relay.adapter/v1', 'status': 'needs_input',\n"
            "                  'output': 'read the file first', 'question': 'which file?'}))\n",
            encoding="utf-8")
        self.script = str(script)
        server.AGENTS = {
            "writer": {"id": "writer", "type": "command", "command": sys.executable,
                       "args": ["-c", "print('wrote')"], "capabilities": {},
                       "resume": {"args": ["-c", "import sys; print('RESUMED|' + '|'.join(sys.argv[1:]))",
                                           "--session", "{sessionId}"]}},
            "reader": {"id": "reader", "type": "command", "command": sys.executable,
                       "args": ["-c", "print('read')"], "capabilities": {},
                       "readOnly": {"args": ["--read-only"]}},
            "asker": _stdio_agent(self.script),
        }
        server.TOKEN = TOKEN
        server.TASKS, server.QUEUE, server.REQUEST_IDS, server.ACTIVE = {}, [], {}, 0
        server.APPROVALS = {}
        os.environ["AGENT_RELAY_TOKEN"] = TOKEN
        principals = Path(self.directory) / "principals.json"
        principals.write_text(json.dumps({"principals": [
            {"id": "remote", "tokenSha256": principals_config.token_hash(KEY),
             "agents": ["writer", "reader", "asker"],
             "tools": ["list_agents", "delegate", "get_task"], "maxConcurrent": 2}]}),
            encoding="utf-8")
        server.load_principals(principals)
        server.MCP_HANDLERS.clear()
        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), server.Handler)
        self.httpd.daemon_threads = True
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()
        self.base = "http://127.0.0.1:%d" % self.httpd.server_address[1]

    def restore(self):
        self.httpd.shutdown()
        self.httpd.server_close()
        server.MCP_HANDLERS.clear()
        for name, value in self.saved.items():
            setattr(server, name, value)
        for name, value in self.saved_env.items():
            if value is None:
                os.environ.pop(name, None)
            else:
                os.environ[name] = value

    def submit(self, body, token=KEY, wait=False):
        payload = dict(body)
        if wait:
            payload["waitMs"] = 10000
        request = urlrequest.Request(
            self.base + "/v1/tasks", data=json.dumps(payload).encode("utf-8"), method="POST",
            headers={"content-type": "application/json", "authorization": f"Bearer {token}"})
        try:
            with urlrequest.urlopen(request, timeout=25) as response:
                return response.status, json.loads(response.read().decode("utf-8"))
        except urlerror.HTTPError as exc:
            return exc.code, json.loads(exc.read().decode("utf-8"))

    def decide(self, task_id, decision, reason=None, token=TOKEN):
        body = {"taskId": task_id, "decision": decision}
        if reason:
            body["reason"] = reason
        request = urlrequest.Request(
            self.base + "/v1/admin/approvals", data=json.dumps(body).encode("utf-8"), method="POST",
            headers={"content-type": "application/json", "authorization": f"Bearer {token}"})
        try:
            with urlrequest.urlopen(request, timeout=25) as response:
                return response.status, json.loads(response.read().decode("utf-8"))
        except urlerror.HTTPError as exc:
            return exc.code, json.loads(exc.read().decode("utf-8"))

    def test_a_writable_agent_waits_for_one_decision_and_starts_nothing(self):
        status, task = self.submit({"agentId": "writer", "input": "edit it"})
        self.assertEqual(status, 202)
        self.assertEqual(task["status"], "pending_approval")
        self.assertEqual(task["approval"], "pending")
        self.assertEqual(server.QUEUE, [])
        self.assertEqual(server.ACTIVE, 0)

    def test_approving_runs_it_and_the_grant_then_stands(self):
        _, pending = self.submit({"agentId": "writer", "input": "edit it"})
        status, decided = self.decide(pending["id"], "approve")
        self.assertEqual(status, 200)
        self.assertEqual(decided["status"], "queued")
        for _ in range(200):
            if server.TASKS[pending["id"]]["status"] in ("completed", "failed", "timed_out"):
                break
            threading.Event().wait(0.05)
        self.assertEqual(server.TASKS[pending["id"]]["status"], "completed")
        journal = (Path(self.directory) / "remote" / "approvals.jsonl").read_text(encoding="utf-8")
        self.assertIn('"decision": "approve"', journal)
        _, second = self.submit({"agentId": "writer", "input": "edit again"})
        self.assertEqual(second["status"], "queued")

    def test_denying_names_the_reason_and_runs_nothing(self):
        _, pending = self.submit({"agentId": "writer", "input": "edit it"})
        status, decided = self.decide(pending["id"], "deny", reason="not this checkout")
        self.assertEqual(status, 200)
        self.assertEqual(decided["status"], "denied")
        self.assertEqual(decided["error"], "not this checkout")
        self.assertEqual(server.ACTIVE, 0)

    def test_a_read_only_agent_needs_no_decision(self):
        status, task = self.submit({"agentId": "reader", "input": "look"})
        self.assertEqual(status, 202)
        self.assertNotEqual(task["status"], "pending_approval")

    def test_a_decision_needs_the_owner_and_a_pending_task(self):
        _, pending = self.submit({"agentId": "writer", "input": "edit it"})
        self.assertEqual(self.decide(pending["id"], "approve", token=KEY)[0], 403)
        self.assertEqual(self.decide("no-such-task", "approve")[0], 404)
        server.TASKS[pending["id"]]["status"] = "completed"
        status, payload = self.decide(pending["id"], "approve")
        self.assertEqual(status, 409)
        self.assertEqual(payload["error"], "not_pending_approval")

    def test_an_agent_that_asks_a_question_ends_in_needs_input(self):
        status, task = self.submit({"agentId": "asker", "input": "start"}, wait=True)
        self.assertEqual(status, 200)
        self.assertEqual(task["status"], "needs_input")
        self.assertEqual(task["question"], "which file?")
        self.assertEqual(task["output"], "read the file first")

    def test_a_reply_continues_the_session_with_the_resume_args(self):
        _, first = self.submit({"agentId": "writer", "input": "setup"})
        self.decide(first["id"], "approve")  # establish the grant, so the reply is not gated
        _, asked = self.submit({"agentId": "asker", "input": "start"}, wait=True)
        session = server.TASKS[asked["id"]]["sessionId"]
        status, reply = self.submit({"agentId": "writer", "input": "notes.md",
                                     "replyTo": asked["id"]}, wait=True)
        self.assertEqual(status, 200)
        self.assertEqual(reply["status"], "completed")
        self.assertIn("RESUMED|", reply["output"])
        self.assertIn("--session", reply["output"])
        self.assertIn(session, reply["output"])
        self.assertEqual(server.TASKS[reply["id"]]["sessionId"], session)

    def test_a_reply_to_a_task_that_is_not_waiting_is_refused(self):
        _, done = self.submit({"agentId": "reader", "input": "look"}, wait=True)
        status, payload = self.submit({"agentId": "reader", "input": "more",
                                       "replyTo": done["id"]})
        self.assertEqual(status, 409)
        self.assertEqual(payload["error"], "parent_not_waiting_for_input")

    def test_a_reply_to_an_unknown_task_is_refused(self):
        status, payload = self.submit({"agentId": "reader", "input": "x", "replyTo": "nope"})
        self.assertEqual(status, 404)
        self.assertEqual(payload["error"], "unknown_task")


class ResumeValidationTests(unittest.TestCase):
    """A registry that cannot resume a session says so at load, not at the first reply."""

    def registry(self, agent):
        directory = tempfile.mkdtemp(prefix="resume-")
        self.addCleanup(shutil.rmtree, directory, True)
        path = Path(directory) / "agents.json"
        path.write_text(json.dumps({"agents": [
            {"id": "w", "type": "command", "command": sys.executable,
             "args": ["-c", "print(1)"], "capabilities": {}, **agent}]}), encoding="utf-8")
        return path

    def test_args_without_the_session_placeholder_are_refused(self):
        with self.assertRaises(ValueError):
            server.load_registry(self.registry({"resume": {"args": ["--resume"]}}))

    def test_a_stdio_agent_may_not_declare_resume(self):
        with self.assertRaises(ValueError):
            server.load_registry(self.registry({"resume": {"args": ["{sessionId}"]},
                                                "type": "stdio"}))

    def test_an_unknown_resume_field_is_refused(self):
        with self.assertRaises(ValueError):
            server.load_registry(self.registry({"resume": {"args": ["{sessionId}"], "x": 1}}))

    def test_a_valid_resume_argument_list_loads(self):
        agents = server.load_registry(self.registry({"resume": {"args": ["exec", "resume",
                                                                       "{sessionId}"]}}))
        self.assertEqual(agents["w"]["resume"]["args"][-1], "{sessionId}")


if __name__ == "__main__":
    unittest.main()
