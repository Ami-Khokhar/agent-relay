"""Public HTTP integration for team task dispatch and participant capabilities."""
from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import textwrap
import unittest
from http.server import ThreadingHTTPServer
from pathlib import Path
from unittest import mock
from urllib.error import HTTPError
from urllib.request import Request, urlopen

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))
import server
import teams
from teams import TeamStore


class TeamExecutionAPI(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.old = {name: getattr(server, name) for name in
                    ("TOKEN", "STATE_DIR", "TEAM_STORE", "TEAM_EXECUTOR", "TEAM_CREDENTIALS",
                     "TEAM_WAKER", "PORT",
                     "TEAM_RECONCILER_STARTED", "TEAM_RECOVERY_DONE", "AGENTS", "REGISTRY_ROLES",
                     "ALLOWED_ORIGINS", "TASKS", "QUEUE", "REQUEST_IDS")}
        server.TOKEN = "owner-secret"
        server.STATE_DIR = __import__("pathlib").Path(self.tmp.name)
        server.TEAM_STORE = TeamStore(os.path.join(self.tmp.name, "teams.sqlite3"))
        server.TEAM_EXECUTOR = None
        server.TEAM_WAKER = None
        server.TEAM_CREDENTIALS = {}
        server.TEAM_RECONCILER_STARTED = True
        server.TEAM_RECOVERY_DONE = True
        server.TASKS, server.QUEUE, server.REQUEST_IDS = {}, [], {}
        server.AGENTS = {}
        server.REGISTRY_ROLES = {}
        server.ALLOWED_ORIGINS = set()
        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), server.Handler)
        self.thread = threading.Thread(target=self.httpd.serve_forever, args=(0.02,), daemon=True)
        self.thread.start()
        self.base = "http://127.0.0.1:%s" % self.httpd.server_port
        server.PORT = self.httpd.server_port

    def tearDown(self):
        self.httpd.shutdown()
        self.httpd.server_close()
        self.thread.join(timeout=2)
        for name, value in self.old.items():
            setattr(server, name, value)
        self.tmp.cleanup()

    def call(self, method, path, token="owner-secret", body=None):
        headers = {}
        if token is not None:
            headers["authorization"] = "Bearer " + token
        if body is not None:
            headers["content-type"] = "application/json"
        request = Request(self.base + path, data=json.dumps(body).encode() if body is not None else None,
                          method=method, headers=headers)
        try:
            response = urlopen(request, timeout=5)
        except HTTPError as error:
            return error.code, json.loads(error.read())
        raw = response.read()
        return response.status, json.loads(raw) if raw else {}

    def editing_team(self, agent):
        server.AGENTS = {"worker": {"id": "worker", "type": "stdio", "command": sys.executable,
                                     "args": ["-c", "import sys; sys.stdin.read()"],
                                     "cwd": self.tmp.name, "inheritEnv": False,
                                     "timeoutMs": 10000, **agent}}
        _, created = self.call("POST", "/v1/teams", body={
            "objective": "edit", "participants": [{"id": "worker", "agentId": "worker"}]})
        run_id = created["team"]["id"]
        self.assertEqual(self.call("POST", f"/v1/teams/{run_id}/phase", body={
            "phase": "specification", "spec": "acceptance", "approved": True})[0], 200)
        self.assertEqual(self.call("POST", f"/v1/teams/{run_id}/phase", body={
            "phase": "build"})[0], 200)
        _, assigned = self.call("POST", f"/v1/teams/{run_id}/assignments", body={
            "participantId": "worker", "assignment": "implement"})
        return run_id, assigned["team"]["assignments"][0]["id"]

    def research_team(self, worker):
        server.AGENTS = {"worker": worker}
        status, created = self.call("POST", "/v1/teams", body={
            "objective": "read", "participants": [{"id": "worker", "agentId": "worker"}]})
        self.assertEqual(status, 201, created)
        run_id = created["team"]["id"]
        status, assigned = self.call("POST", f"/v1/teams/{run_id}/assignments", body={
            "participantId": "worker", "assignment": "read", "purpose": "research"})
        self.assertEqual(status, 200, assigned)
        return run_id, assigned["team"]["assignments"][0]["id"]

    def test_history_failure_rejects_admission_without_queuing(self):
        import sqlite3
        server.AGENTS = {"worker": {"id": "worker", "type": "command", "command": sys.executable,
                                     "args": ["-c", "print('ok')"], "timeoutMs": 10000}}
        with mock.patch.object(server, "_record_history", side_effect=sqlite3.OperationalError("secret")):
            status, body = server._create_task({"agentId": "worker", "input": "x", "requestId": "once"})
        self.assertEqual((status, body["error"]), (503, "history_unavailable"))
        self.assertFalse(server.TASKS)
        self.assertFalse(server.QUEUE)
        self.assertFalse(server.REQUEST_IDS)

    def test_history_failure_does_not_block_queue_or_completion(self):
        import sqlite3
        task = {"id": "queued", "agentId": "missing", "status": "queued"}
        server.TASKS[task["id"]] = task
        server.QUEUE.append(task)
        with mock.patch.object(server, "_record_history", side_effect=sqlite3.OperationalError("secret")):
            server._drain()
            running = {"id": "running", "status": "running"}
            server._finish(running, "completed")
        self.assertEqual(task["status"], "failed")
        self.assertFalse(server.QUEUE)
        self.assertEqual(running["status"], "completed")

    def test_dispatch_runs_child_with_scoped_token_and_durable_result(self):
        import execution_history
        previous_history = server.EXECUTION_HISTORY
        server.EXECUTION_HISTORY = execution_history.ExecutionHistory(os.path.join(self.tmp.name, "executions.sqlite3"))
        self.addCleanup(setattr, server, "EXECUTION_HISTORY", previous_history)
        self.addCleanup(server.EXECUTION_HISTORY.close)
        script = textwrap.dedent("""\
            import json, os, urllib.request, urllib.error
            base = %r
            request = json.loads(input())
            run = os.environ['AGENT_RELAY_TEAM_ID']
            token = os.environ['AGENT_RELAY_TEAM_TOKEN']
            def call(method, path, body=None, bearer=token):
                headers = {'Authorization': 'Bearer ' + bearer}
                data = None
                if body is not None:
                    headers['Content-Type'] = 'application/json'
                    data = json.dumps(body).encode()
                return urllib.request.urlopen(urllib.request.Request(base + path, data=data,
                    method=method, headers=headers))
            team = json.load(call('GET', '/v1/teams/' + run + '/inbox?unreadOnly=true'))
            assignment = next(e for e in team['events'] if e['kind'] == 'assignment')
            call('POST', '/v1/teams/' + run + '/messages', {'recipientId': 'lead',
                'body': 'worker result', 'assignmentId': assignment['assignment_id']})
            try:
                call('POST', '/v1/teams/' + run + '/assignments',
                     {'participantId': 'worker', 'assignment': 'steal'})
                participant_authority = 200
            except urllib.error.HTTPError as error:
                participant_authority = error.code
            try:
                call('POST', '/v1/teams/' + run + '/assignments',
                     {'participantId': 'worker', 'assignment': 'steal'},
                     os.environ.get('AGENT_RELAY_TOKEN', 'missing-owner'))
                owner_authority = 200
            except urllib.error.HTTPError as error:
                owner_authority = error.code
            print(json.dumps({'protocolVersion': 'relay.adapter/v1', 'status': 'completed',
                              'output': str(participant_authority) + ':' + str(owner_authority)}))
        """ % self.base)
        server.AGENTS = {"worker": {"id": "worker", "type": "stdio", "command": sys.executable,
                                     "args": ["-c", script], "env": {"AGENT_RELAY_TOKEN": "owner-secret"},
                                     "inheritEnv": False, "timeoutMs": 10000,
                                     "readOnly": {"args": ["--read-only"]}}}
        code, result = self.call("POST", "/v1/teams", body={
            "objective": "integration", "participants": [{"id": "worker", "agentId": "worker"}]})
        self.assertEqual(code, 201, result)
        run_id = result["team"]["id"]
        _, assigned = self.call("POST", f"/v1/teams/{run_id}/assignments", body={
            "participantId": "worker", "assignment": "research", "purpose": "research"})
        assignment_id = assigned["team"]["assignments"][0]["id"]
        code, result = self.call("POST", f"/v1/teams/{run_id}/dispatch", body={
            "assignmentId": assignment_id, "requestId": "dispatch-once"})
        self.assertEqual(code, 202, result)
        task_id = result["attempt"]["task_id"]
        task = server._wait_for_terminal(task_id, 5000)
        self.assertEqual(task["status"], "completed", task)
        self.assertEqual(task["output"], "403:401")
        code, history = self.call("GET", f"/v1/history/tasks?teamId={run_id}")
        self.assertEqual(code, 200)
        row = next(row for row in history["tasks"] if row["id"] == task_id)
        self.assertEqual((row["teamId"], row["assignmentId"], row["participantId"]),
                         (run_id, assignment_id, "worker"))
        self.assertEqual(self.call("GET", "/v1/history/usage")[1]["byTeam"][0]["taskCount"], 1)
        self.call("GET", f"/v1/teams/{run_id}")
        attempts = server.TEAM_STORE.list_attempts(run_id)
        self.assertEqual(attempts[0]["status"], "completed")
        credential_count = len(server.TEAM_CREDENTIALS)
        replay, _ = self.call("POST", f"/v1/teams/{run_id}/dispatch", body={
            "assignmentId": assignment_id, "requestId": "dispatch-once"})
        self.assertEqual(replay, 200)
        self.assertEqual(len(server.TEAM_CREDENTIALS), credential_count)
        inbox_code, inbox = self.call("GET", f"/v1/teams/{run_id}/inbox")
        self.assertEqual(inbox_code, 200, inbox)
        event = next(event for event in inbox["events"] if event["body"] == "worker result")
        ack_code, ack = self.call("POST", f"/v1/teams/{run_id}/ack", body={"eventId": event["id"]})
        self.assertEqual(ack_code, 200, ack)
        _, unread = self.call("GET", f"/v1/teams/{run_id}/inbox?unreadOnly=true")
        self.assertNotIn(event["id"], [item["id"] for item in unread["events"]])

    def test_team_task_gets_private_mcp_config_and_read_only_message_scope(self):
        script = textwrap.dedent("""\
            import json, os, shutil, stat, subprocess, tempfile, urllib.request, urllib.error
            path = os.environ['AGENT_RELAY_MCP_CONFIG']
            mode = oct(stat.S_IMODE(os.stat(path).st_mode))
            text = open(path, encoding='utf-8').read()
            cfg = json.loads(text)['mcpServers']['agent-relay']
            env = cfg['env']
            base, token = env['AGENT_RELAY_URL'], env['AGENT_RELAY_TEAM_TOKEN']
            run, participant = env['AGENT_RELAY_TEAM_ID'], env['AGENT_RELAY_TEAM_PARTICIPANT_ID']
            cache = tempfile.mkdtemp(prefix='relay-mcp-cache-')
            try:
                requests = [
                    {'jsonrpc': '2.0', 'id': 1, 'method': 'initialize',
                     'params': {'protocolVersion': '2024-11-05', 'capabilities': {},
                                'clientInfo': {'name': 'relay-test', 'version': '1'}}},
                    {'jsonrpc': '2.0', 'method': 'notifications/initialized'},
                    {'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call',
                     'params': {'name': 'get_team_inbox',
                                'arguments': {'teamId': run, 'unreadOnly': True}}},
                ]
                proc = subprocess.run([cfg['command'], *cfg['args']],
                    input='\\n'.join(json.dumps(item) for item in requests) + '\\n',
                    text=True, capture_output=True, timeout=15,
                    env={**env, 'PATH': os.environ.get('PATH', ''),
                         'HOME': os.environ.get('HOME', ''), 'XDG_CACHE_HOME': cache})
                replies = [json.loads(line) for line in proc.stdout.splitlines() if line.strip()]
                initialized = next(item for item in replies if item.get('id') == 1)
                inbox_call = next(item for item in replies if item.get('id') == 2)
                mcp_ok = (bool(initialized.get('result'))
                          and isinstance(inbox_call.get('result', {}).get('structuredContent', {})
                                         .get('events'), list))
            finally:
                shutil.rmtree(cache, ignore_errors=True)
            def call(method, target, body=None):
                data = json.dumps(body).encode() if body is not None else None
                headers = {'Authorization': 'Bearer ' + token}
                if data is not None: headers['Content-Type'] = 'application/json'
                request = urllib.request.Request(base + target, data=data, method=method, headers=headers)
                try:
                    with urllib.request.urlopen(request, timeout=5) as response:
                        return response.status, json.load(response)
                except urllib.error.HTTPError as error:
                    return error.code, json.load(error)
            inbox_code, inbox = call('GET', '/v1/teams/' + run + '/inbox?unreadOnly=true')
            assignment = next(e for e in inbox['events'] if e['kind'] == 'assignment')
            post_code, _ = call('POST', '/v1/teams/' + run + '/messages', {
                'recipientId': 'lead', 'body': 'worker mcp result',
                'assignmentId': assignment['assignment_id']})
            team_code, team_view = call('GET', '/v1/teams/' + run)
            assign_code, _ = call('POST', '/v1/teams/' + run + '/assignments',
                                  {'participantId': participant, 'assignment': 'steal'})
            attempts_code, _ = call('GET', '/v1/teams/' + run + '/attempts')
            questions_code, _ = call('POST', '/v1/teams/' + run + '/questions',
                                     {'question': 'can I?'})
            close_code, _ = call('POST', '/v1/teams/' + run + '/close', {})
            conclusion_code, _ = call('POST', '/v1/teams/' + run + '/conclusions',
                                      {'threadId': 'x', 'summary': 's', 'rationale': 'r'})
            task_code, _ = call('GET', '/v1/tasks/not-a-task')
            print(json.dumps({'protocolVersion': 'relay.adapter/v1', 'status': 'completed',
                'output': json.dumps({'mode': mode, 'owner_token': 'owner-secret' in text,
                    'mcp_ok': mcp_ok,
                    'inbox': inbox_code, 'post': post_code, 'team': team_code,
                    'team_inbox': sorted(team_view['team']['inbox']),
                    'team_provenance': 'provenance' in team_view['team'],
                    'assign': assign_code, 'attempts': attempts_code,
                    'questions': questions_code, 'close': close_code,
                    'conclusions': conclusion_code, 'tasks': task_code})}))
        """)
        server.AGENTS = {"worker": {"id": "worker", "type": "stdio", "command": sys.executable,
                                     "args": ["-c", script],
                                     "env": {"AGENT_RELAY_TOKEN": "owner-secret"},
                                     "inheritEnv": False, "timeoutMs": 10000,
                                     "readOnly": {"args": ["--read-only"]}}}
        _, created = self.call("POST", "/v1/teams", body={
            "objective": "mcp", "participants": [{"id": "worker", "agentId": "worker"}]})
        run_id = created["team"]["id"]
        _, assigned = self.call("POST", f"/v1/teams/{run_id}/assignments", body={
            "participantId": "worker", "assignment": "research", "purpose": "research"})
        assignment_id = assigned["team"]["assignments"][0]["id"]
        _, dispatched = self.call("POST", f"/v1/teams/{run_id}/dispatch", body={
            "assignmentId": assignment_id, "requestId": "mcp-dispatch"})
        task = server._wait_for_terminal(dispatched["attempt"]["task_id"], 5000)
        self.assertEqual(task["status"], "completed", task)
        result = json.loads(task["output"])
        self.assertEqual(result["mode"], "0o600")
        self.assertFalse(result["owner_token"])
        self.assertTrue(result["mcp_ok"])
        self.assertEqual((result["inbox"], result["post"], result["team"]), (200, 200, 200))
        # The single team read is the already-filtered participant view: its own inbox only,
        # and no dispatch provenance, which carries host paths for every assignment.
        self.assertEqual(result["team_inbox"], ["worker"])
        self.assertFalse(result["team_provenance"])
        for key in ("assign", "attempts", "questions", "close", "conclusions", "tasks"):
            self.assertEqual(result[key], 403, key)
        mcp_dir = server.STATE_DIR / "mcp"
        self.assertEqual(list(mcp_dir.glob("*.json")), [])

    def test_communication_none_team_task_gets_no_mcp_config(self):
        script = textwrap.dedent("""\
            import json, os
            print(json.dumps({'protocolVersion': 'relay.adapter/v1', 'status': 'completed',
                'output': json.dumps({'config': os.environ.get('AGENT_RELAY_MCP_CONFIG'),
                    'token': os.environ.get('AGENT_RELAY_TEAM_TOKEN')})}))
        """)
        server.AGENTS = {"worker": {"id": "worker", "type": "stdio", "command": sys.executable,
                                     "args": ["-c", script], "inheritEnv": False, "timeoutMs": 10000,
                                     "communication": "none",
                                     "readOnly": {"args": ["--read-only"]}}}
        _, created = self.call("POST", "/v1/teams", body={
            "objective": "no mcp", "participants": [{"id": "worker", "agentId": "worker"}]})
        run_id = created["team"]["id"]
        _, assigned = self.call("POST", f"/v1/teams/{run_id}/assignments", body={
            "participantId": "worker", "assignment": "research", "purpose": "research"})
        assignment_id = assigned["team"]["assignments"][0]["id"]
        with mock.patch.dict(os.environ, {"AGENT_RELAY_TOKEN": "owner-secret"}):
            _, dispatched = self.call("POST", f"/v1/teams/{run_id}/dispatch", body={
                "assignmentId": assignment_id, "requestId": "none-mcp"})
        task = server._wait_for_terminal(dispatched["attempt"]["task_id"], 5000)
        self.assertEqual(task["status"], "completed", task)
        self.assertIsNone(json.loads(task["output"])["config"])
        self.assertIsNone(json.loads(task["output"])["token"])
        self.assertEqual(list((server.STATE_DIR / "mcp").glob("*.json")), [])

    def test_editing_dispatch_replay_returns_the_attempt_after_capability_turns_none(self):
        script = ("import json, sys\n"
                  "sys.stdin.read()\n"
                  "print(json.dumps({'protocolVersion': 'relay.adapter/v1', 'status': 'completed',"
                  " 'output': 'ok'}))\n")
        server.AGENTS = {"worker": {
            "id": "worker", "type": "stdio", "command": sys.executable,
            "args": ["-c", script], "cwd": self.tmp.name,
            "allowedRoots": [self.tmp.name], "inheritEnv": False,
            "timeoutMs": 10000, "communication": "poll"}}
        _, created = self.call("POST", "/v1/teams", body={
            "objective": "edit", "participants": [{"id": "worker", "agentId": "worker"}]})
        run_id = created["team"]["id"]
        self.assertEqual(self.call("POST", f"/v1/teams/{run_id}/phase", body={
            "phase": "specification", "spec": "acceptance", "approved": True})[0], 200)
        self.assertEqual(self.call("POST", f"/v1/teams/{run_id}/phase", body={
            "phase": "build"})[0], 200)
        _, assigned = self.call("POST", f"/v1/teams/{run_id}/assignments", body={
            "participantId": "worker", "assignment": "implement"})
        assignment_id = assigned["team"]["assignments"][0]["id"]
        body = {"assignmentId": assignment_id, "requestId": "replay-edit",
                "sourceRepo": self.tmp.name, "baseCommit": "a" * 40}
        with mock.patch.object(server, "provision_edit_worktree",
                               return_value={"cwd": self.tmp.name, "branch": "relay/test"}) as provision:
            status, first = self.call("POST", f"/v1/teams/{run_id}/dispatch", body=body)
            self.assertEqual(status, 202, first)
            attempt_id = first["attempt"]["id"]
            server.AGENTS["worker"]["communication"] = "none"
            status, replay = self.call("POST", f"/v1/teams/{run_id}/dispatch", body={
                "assignmentId": assignment_id, "requestId": "replay-edit"})
        self.assertIn(status, (200, 202), replay)
        self.assertEqual(replay["attempt"]["id"], attempt_id)
        self.assertEqual(provision.call_count, 1)

    def test_queued_team_edit_refuses_changed_communication_without_starting_worker(self):
        run_id, assignment_id = self.editing_team({
            "communication": "poll", "allowedRoots": [self.tmp.name]})
        body = {"assignmentId": assignment_id, "requestId": "queued-edit",
                "sourceRepo": self.tmp.name, "baseCommit": "a" * 40}
        with mock.patch.object(server, "_drain"), mock.patch.object(
                server, "provision_edit_worktree",
                return_value={"cwd": self.tmp.name, "branch": "relay/test"}):
            status, queued = self.call("POST", f"/v1/teams/{run_id}/dispatch", body=body)
        self.assertEqual(status, 202, queued)
        task = server.lookup_task(queued["attempt"]["task_id"])
        self.assertEqual((task["status"], task["_team_communication"]), ("queued", "poll"))
        self.assertTrue(server.TEAM_CREDENTIALS)
        # Simulate the atomic registry replacement published by reload.
        server.AGENTS = {"worker": {"id": "worker", "type": "http"}}
        server._drain()
        status, failed = self.call("GET", f"/v1/tasks/{task['id']}?waitMs=5000")
        self.assertEqual((status, failed["status"]), (200, "failed"), failed)
        self.assertNotIn("startedAt", failed)
        self.assertTrue(failed["error"].startswith("team_communication_changed:"))
        self.assertEqual(server.TEAM_CREDENTIALS, {})

    def test_queued_team_keeps_its_channel_across_poll_and_push_reload(self):
        script = textwrap.dedent("""\
            import json, os, pathlib, sys
            sys.stdin.read()
            config = pathlib.Path(os.environ["AGENT_RELAY_MCP_CONFIG"])
            assert config.is_file()
            assert os.environ["AGENT_RELAY_TEAM_TOKEN"]
            print(json.dumps({"protocolVersion": "relay.adapter/v1",
                              "status": "completed", "output": "scoped channel present"}))
        """)
        for before, after in (("poll", "push"), ("push", "poll")):
            with self.subTest(before=before, after=after):
                worker = {"id": "worker", "type": "stdio", "command": sys.executable,
                          "args": ["-c", script], "communication": before,
                          "readOnly": {"args": ["--read-only"]}}
                run_id, assignment_id = self.research_team(worker)
                with mock.patch.object(server, "_drain"):
                    status, queued = self.call("POST", f"/v1/teams/{run_id}/dispatch", body={
                        "assignmentId": assignment_id, "requestId": f"{before}-to-{after}"})
                self.assertEqual(status, 202, queued)
                attempt = queued["attempt"]
                self.assertEqual(attempt["communication"], before)
                code, waiting = self.call("GET", f"/v1/tasks/{attempt['task_id']}")
                self.assertEqual((code, waiting["status"]), (200, "queued"))
                # Reload publishes a new registry object; the task keeps its admitted channel.
                server.AGENTS = {"worker": {**worker, "communication": after}}
                server._drain()
                code, done = self.call("GET", f"/v1/tasks/{attempt['task_id']}?waitMs=5000")
                self.assertEqual((code, done["status"]), (200, "completed"), done)
                self.assertEqual(done["output"], "scoped channel present")
                code, durable = self.call("GET", f"/v1/teams/{run_id}/attempts")
                self.assertEqual(code, 200, durable)
                self.assertEqual(durable["attempts"][0]["communication"], before)

    def test_queued_read_only_team_preserves_admitted_communication_including_none(self):
        worker = {"id": "worker", "type": "stdio", "readOnly": {"args": []}}
        task = {"input": "fictional read", "readOnly": True, "_team_communication": "none"}
        _, _, failure = server._dispatch_plan({**worker, "communication": "poll"}, task)
        self.assertEqual(failure[0], "team_communication_changed")
        self.assertIsNone(server._dispatch_plan({**worker, "communication": "none"}, task)[2])

    def test_unavailable_sandbox_reports_unsupported_even_with_owner_token(self):
        worker = {"id": "worker", "type": "stdio", "communication": "poll",
                  "readOnly": {"sandbox": True}}
        task = {"input": "read", "readOnly": True, "_team_communication": "poll"}
        with mock.patch.object(server, "_sandbox_available", return_value=False), \
                mock.patch.object(server, "_owner_token_in_environment", return_value=True):
            _, _, error = server._dispatch_plan(worker, task)
        self.assertEqual(error[0], "read_only_unsupported")

    def test_queued_read_only_team_rechecks_sandbox_credential_guard_before_worker_start(self):
        original = {"id": "worker", "type": "stdio", "command": sys.executable,
                    "args": ["-c", "raise SystemExit(1)"], "communication": "poll",
                    "readOnly": {"args": ["--read-only"]}}
        run_id, assignment_id = self.research_team(original)
        with mock.patch.object(server, "_drain"):
            status, queued = self.call("POST", f"/v1/teams/{run_id}/dispatch", body={
                "assignmentId": assignment_id, "requestId": "sandbox-reload"})
        self.assertEqual(status, 202, queued)
        task_id = queued["attempt"]["task_id"]
        self.assertTrue(server.TEAM_CREDENTIALS)
        # The channel stays enabled, but this otherwise compatible change adds the sandbox.
        server.AGENTS = {"worker": {**original, "communication": "push",
                                    "readOnly": {"sandbox": True}}}
        with mock.patch.object(server, "_owner_token_in_environment", return_value=True), \
                mock.patch.object(server, "_sandbox_available", return_value=True):
            server._drain()
        status, failed = self.call("GET", f"/v1/tasks/{task_id}?waitMs=5000")
        self.assertEqual((status, failed["status"]), (200, "failed"), failed)
        self.assertNotIn("startedAt", failed)
        self.assertTrue(failed["error"].startswith("team_owner_token_exposed:"))
        self.assertEqual(server.TEAM_CREDENTIALS, {})

    def test_fresh_editing_dispatch_requires_worktree_after_admission(self):
        run_id, assignment_id = self.editing_team({"communication": "poll"})
        status, refused = self.call("POST", f"/v1/teams/{run_id}/dispatch", body={
            "assignmentId": assignment_id, "requestId": "missing-worktree"})
        self.assertEqual((status, refused["error"]), (400, "worktree_required"))
        self.assertEqual(server.TEAM_STORE.list_attempts(run_id), [])

    def test_resume_refuses_an_empty_or_secret_checkpoint_before_a_new_attempt(self):
        for commit, secret, code in ((False, False, "checkpoint_missing"),
                                     (True, True, "checkpoint_unsafe")):
            with self.subTest(code=code):
                run_id, assignment_id, _ = self.resumable_edit(commit=commit, secret=secret)
                with self.assertRaises(server.TeamExecutionError) as err:
                    server._team_resume(server.TEAM_STORE, run_id, assignment_id)
                self.assertEqual(err.exception.code, code)
                self.assertEqual(len(server.TEAM_STORE.list_attempts(run_id)), 1)
                self.assertEqual(server.TEAM_STORE.get_run(run_id)["assignments"][0]["revision"], 1)

    def resumable_edit(self, commit=True, secret=False):
        run_id, assignment_id = self.editing_team({"communication": "poll"})
        self._source_seq = getattr(self, "_source_seq", 0) + 1
        source = os.path.join(self.tmp.name, "source-{}".format(self._source_seq))
        os.makedirs(source)
        git = shutil.which("git")
        if not git:
            self.skipTest("git is required")

        def run(*args):
            return subprocess.check_output([git, "-C", source, *args], text=True).strip()

        run("init", "--quiet")
        with open(os.path.join(source, "base.txt"), "w", encoding="utf-8") as handle:
            handle.write("base\n")
        run("add", "base.txt")
        run("-c", "user.name=Test", "-c", "user.email=test@localhost", "commit", "--quiet",
            "-m", "base")
        base = run("rev-parse", "HEAD")
        run("branch", "relay/test", base)
        attempt = server.TEAM_STORE.prepare_attempt(
            run_id, assignment_id, "first", "prompt", assignment_revision=1,
            purpose="implementation")
        server.TEAM_STORE.record_attempt_submission(run_id, attempt["id"], "task-1", "queued")
        server.TEAM_STORE.record_dispatch_provenance(
            run_id, assignment_id, 1, source, base, branch="relay/test", worktree=source,
            after_seq=0)
        server.TEAM_STORE.mark_interrupted(run_id, attempt["id"], {"reason": "restart"})
        if commit:
            run("checkout", "--quiet", "relay/test")
            name = ".env" if secret else "work.txt"
            with open(os.path.join(source, name), "w", encoding="utf-8") as handle:
                handle.write("SECRET=1\n" if secret else "checkpoint\n")
            run("add", name)
            run("-c", "user.name=Test", "-c", "user.email=test@localhost", "commit", "--quiet",
                "-m", "checkpoint")
        return run_id, assignment_id, run("rev-parse", "HEAD")

    def test_resume_route_returns_the_new_attempt_and_checkpoint(self):
        run_id, assignment_id, checkpoint = self.resumable_edit()
        status, result = self.call("POST", f"/v1/teams/{run_id}/resume",
                                   body={"assignmentId": assignment_id})
        self.assertEqual(status, 202, result)
        self.assertEqual(result["revision"], 2)
        self.assertEqual(result["checkpoint"], checkpoint)
        self.assertIn(result["attempt"]["status"], ("preparing", "queued", "running"))
        self.assertIn(checkpoint, result["attempt"]["prompt"])
        provenance = server.TEAM_STORE.get_dispatch_provenance(run_id, assignment_id, 2)
        self.assertIsNotNone(provenance)
        self.assertTrue(provenance["worktree"].endswith("-r2"))
        task_id = result["attempt"].get("task_id")
        if task_id:
            server._wait_for_terminal(task_id, 5000)

    def test_a_worktree_failure_restores_the_revision_and_allows_a_retry(self):
        run_id, assignment_id, _ = self.resumable_edit()
        run_key = hashlib.sha256(run_id.encode()).hexdigest()[:20]
        worker_key = hashlib.sha256(b"worker").hexdigest()[:20]
        target = Path(server.STATE_DIR) / "worktrees" / run_key / (worker_key + "-r2")
        target.mkdir(parents=True)
        (target / "keep.txt").write_text("not a worktree")
        with self.assertRaises(server.TeamExecutionError) as err:
            server._team_resume(server.TEAM_STORE, run_id, assignment_id)
        self.assertEqual(err.exception.code, "worktree_failed")
        view = server.TEAM_STORE.get_run(run_id)
        self.assertEqual(view["assignments"][0]["revision"], 1)
        self.assertFalse([event for event in view["events"] if event["kind"] == "resumed"])
        shutil.rmtree(target)
        status, result = self.call("POST", f"/v1/teams/{run_id}/resume",
                                   body={"assignmentId": assignment_id})
        self.assertEqual(status, 202, result)
        self.assertEqual(result["revision"], 2)
        task_id = result["attempt"].get("task_id")
        if task_id:
            server._wait_for_terminal(task_id, 5000)

    def interrupted_edit(self, auto_resume, commit, limits=None):
        script = ("import json, sys\n"
                  "sys.stdin.read()\n"
                  "print(json.dumps({'protocolVersion': 'relay.adapter/v1', 'status': 'completed',"
                  " 'output': 'ok'}))\n")
        server.AGENTS = {"worker": {
            "id": "worker", "type": "stdio", "command": sys.executable,
            "args": ["-c", script], "cwd": self.tmp.name,
            "allowedRoots": [self.tmp.name], "inheritEnv": False,
            "timeoutMs": 10000, "communication": "poll"}}
        _, created = self.call("POST", "/v1/teams", body={
            "objective": "auto", "participants": [{"id": "worker", "agentId": "worker"}],
            "limits": {"auto_resume": auto_resume, **(limits or {})}})
        run_id = created["team"]["id"]
        self.assertEqual(self.call("POST", f"/v1/teams/{run_id}/phase", body={
            "phase": "specification", "spec": "acceptance", "approved": True})[0], 200)
        self.assertEqual(self.call("POST", f"/v1/teams/{run_id}/phase", body={
            "phase": "build"})[0], 200)
        _, assigned = self.call("POST", f"/v1/teams/{run_id}/assignments", body={
            "participantId": "worker", "assignment": "implement"})
        assignment_id = assigned["team"]["assignments"][0]["id"]
        source = os.path.join(self.tmp.name, "source")
        os.makedirs(source)
        git = shutil.which("git")
        if not git:
            self.skipTest("git is required")

        def run(*args):
            return subprocess.check_output([git, "-C", source, *args], text=True).strip()

        run("init", "--quiet")
        with open(os.path.join(source, "base.txt"), "w", encoding="utf-8") as handle:
            handle.write("base\n")
        run("add", "base.txt")
        run("-c", "user.name=Test", "-c", "user.email=test@localhost", "commit", "--quiet",
            "-m", "base")
        base = run("rev-parse", "HEAD")
        run("branch", "relay/test", base)
        attempt = server.TEAM_STORE.prepare_attempt(
            run_id, assignment_id, "first", "prompt", assignment_revision=1,
            purpose="implementation")
        server.TEAM_STORE.record_attempt_submission(run_id, attempt["id"], "task-1", "queued")
        server.TEAM_STORE.record_dispatch_provenance(
            run_id, assignment_id, 1, source, base, branch="relay/test", worktree=source,
            after_seq=0)
        server.TEAM_STORE.mark_interrupted(run_id, attempt["id"], {"reason": "restart"})
        if commit:
            run("checkout", "--quiet", "relay/test")
            with open(os.path.join(source, "work.txt"), "w", encoding="utf-8") as handle:
                handle.write("checkpoint\n")
            run("add", "work.txt")
            run("-c", "user.name=Test", "-c", "user.email=test@localhost", "commit", "--quiet",
                "-m", "checkpoint")
        return run_id, assignment_id, attempt["id"]

    def test_dispatch_and_resume_use_canonical_source_policy(self):
        import delegation_preferences as prefs
        preference_file = os.path.join(self.tmp.name, "preferences.json")
        with mock.patch.dict(os.environ, {"AGENT_RELAY_PREFERENCES_FILE": preference_file}):
            run_id, assignment_id, _ = self.interrupted_edit(False, commit=True)
            source = os.path.realpath(os.path.join(self.tmp.name, "source"))
            prefs.set_policy({"timeoutMs": 2300, "maxTasks": 1}, workspace=source)
            resumed = server._team_resume(server.TEAM_STORE, run_id, assignment_id)
            task = server.lookup_task(resumed["attempt"]["task_id"])
            self.assertEqual(task["_scope_workspace"], source)
            self.assertEqual(task["timeoutMs"], 2300)
            self.assertNotEqual(task["cwd"], source)
            self.assertEqual(task["_policy"]["maxTasks"], 1)
            server._wait_for_terminal(task["id"], 5000)

            run_id, assignment_id = self.editing_team({"allowedRoots": [self.tmp.name]})
            alias = os.path.join(self.tmp.name, "source-alias")
            os.symlink(source, alias)
            commit = subprocess.check_output(["git", "-C", source, "rev-parse", "HEAD"], text=True).strip()
            status, result = self.call("POST", f"/v1/teams/{run_id}/dispatch", body={
                "assignmentId": assignment_id, "requestId": "initial",
                "sourceRepo": alias, "baseCommit": commit})
            self.assertEqual(status, 202, result)
            task = server.lookup_task(result["attempt"]["task_id"])
            self.assertEqual(task["_scope_workspace"], source)
            self.assertEqual(task["timeoutMs"], 2300)
            self.assertEqual(task["_policy"]["maxTasks"], 1)
            self.assertNotEqual(task["cwd"], source)
            server._wait_for_terminal(task["id"], 5000)
            status, body = server._create_task({"agentId": "worker", "input": "x", "workspace": source})
            self.assertEqual((status, body["error"]), (400, "unknown_field"))

    def test_auto_resume_continues_an_interrupted_edit(self):
        run_id, _, _ = self.interrupted_edit(True, commit=True)
        outcomes = server._auto_resume(server.TEAM_STORE, server.TEAM_STORE.get_run(run_id))
        self.assertEqual(len(outcomes), 1)
        self.assertEqual(outcomes[0]["revision"], 2)
        self.assertEqual(server.TEAM_STORE.get_run(run_id)["assignments"][0]["revision"], 2)
        self.assertIn(outcomes[0]["attempt"]["status"], ("preparing", "queued", "running"))
        task_id = outcomes[0]["attempt"].get("task_id")
        if task_id:
            server._wait_for_terminal(task_id, 5000)

    def test_auto_resume_records_one_blocked_event_without_a_checkpoint(self):
        run_id, _, _ = self.interrupted_edit(True, commit=False)
        view = server.TEAM_STORE.get_run(run_id)
        self.assertEqual(server._auto_resume(server.TEAM_STORE, view), [])
        self.assertEqual(server._auto_resume(server.TEAM_STORE, view), [])
        events = [event for event in server.TEAM_STORE.get_run(run_id)["events"]
                  if event["kind"] == "resume_blocked"]
        self.assertEqual(len(events), 1)
        self.assertEqual(json.loads(events[0]["body"])["reason"], "checkpoint_missing")
        self.assertEqual(server.TEAM_STORE.get_run(run_id)["assignments"][0]["revision"], 1)

    def test_auto_resume_is_off_without_the_run_flag(self):
        run_id, _, _ = self.interrupted_edit(False, commit=True)
        self.assertEqual(server._auto_resume(server.TEAM_STORE, server.TEAM_STORE.get_run(run_id)), [])
        self.assertEqual(server.TEAM_STORE.get_run(run_id)["assignments"][0]["revision"], 1)

    def test_auto_resume_leaves_a_closed_run_alone(self):
        run_id, _, _ = self.interrupted_edit(True, commit=True)
        server.TEAM_STORE.close_run(run_id, "lead")
        # A closed run cannot record a block, so any checkpoint read here would
        # repeat on every reconcile pass.
        with mock.patch.object(server, "checkpoint_for") as checkpoint:
            self.assertEqual(
                server._auto_resume(server.TEAM_STORE, server.TEAM_STORE.get_run(run_id)), [])
        checkpoint.assert_not_called()

    def test_auto_resume_records_one_time_limit_block(self):
        run_id, _, _ = self.interrupted_edit(True, commit=True)
        # Setup must finish before the limit; expire the window only for resume.
        expired = time.time() + 3601
        with mock.patch.object(teams, "_now", return_value=expired):
            view = server.TEAM_STORE.get_run(run_id)
            self.assertEqual(server._auto_resume(server.TEAM_STORE, view), [])
            self.assertEqual(server._auto_resume(server.TEAM_STORE, view), [])
            events = [event for event in server.TEAM_STORE.get_run(run_id)["events"]
                      if event["kind"] == "resume_blocked"]
        self.assertEqual(len(events), 1)
        self.assertEqual(json.loads(events[0]["body"])["reason"], "time_limit")

    def test_none_editing_refusal_precedes_the_worktree_requirement(self):
        run_id, assignment_id = self.editing_team({"communication": "none"})
        status, refused = self.call("POST", f"/v1/teams/{run_id}/dispatch", body={
            "assignmentId": assignment_id, "requestId": "none-no-worktree"})
        self.assertEqual((status, refused["error"]), (409, "communication_none"))
        self.assertEqual(server.TEAM_STORE.list_attempts(run_id), [])

    def test_fresh_editing_dispatch_refuses_malformed_worktree_fields(self):
        run_id, assignment_id = self.editing_team({"communication": "poll"})
        for label, provenance in (
                ("relative sourceRepo", {"sourceRepo": "relative/dir", "baseCommit": "a" * 40}),
                ("non-string baseCommit", {"sourceRepo": self.tmp.name, "baseCommit": 40})):
            with self.subTest(label):
                status, refused = self.call("POST", f"/v1/teams/{run_id}/dispatch", body={
                    "assignmentId": assignment_id, "requestId": "malformed-" + label.replace(" ", "-"),
                    **provenance})
                self.assertEqual((status, refused["error"]), (400, "invalid_worktree"))
                self.assertEqual(server.TEAM_STORE.list_attempts(run_id), [])

    def test_none_editing_refusal_precedes_invalid_worktree_fields(self):
        run_id, assignment_id = self.editing_team({"communication": "none"})
        status, refused = self.call("POST", f"/v1/teams/{run_id}/dispatch", body={
            "assignmentId": assignment_id, "requestId": "none-source-only",
            "sourceRepo": self.tmp.name})
        self.assertEqual((status, refused["error"]), (409, "communication_none"))
        self.assertEqual(server.TEAM_STORE.list_attempts(run_id), [])

    def test_role_refusal_precedes_the_worktree_requirement(self):
        run_id, assignment_id = self.editing_team({"communication": "poll"})
        reviewer = {"id": "reviewer", "description": "Reviews.", "instructions": "Review.",
                    "delivery": "prepend", "inputHeader": None}
        server.AGENTS["worker"].update({"roles": ["reviewer"], "_roles": [reviewer],
                                        "_role": reviewer})
        server.REGISTRY_ROLES = {"reviewer": reviewer}
        status, refused = self.call("POST", f"/v1/teams/{run_id}/dispatch", body={
            "assignmentId": assignment_id, "requestId": "role-no-worktree",
            "sourceRepo": self.tmp.name})
        self.assertEqual((status, refused["error"]), (409, "role_not_supported"))
        self.assertEqual(server.TEAM_STORE.list_attempts(run_id), [])

    def test_owner_summary_question_artifact_and_history_routes(self):
        code, created = self.call("POST", "/v1/teams", body={"objective": "x", "participants": []})
        run_id = created["team"]["id"]
        self.assertEqual(self.call("POST", f"/v1/teams/{run_id}/summary", body={"summary": "Done"})[0], 200)
        _, question = self.call("POST", f"/v1/teams/{run_id}/questions", body={"question": "Which option?"})
        qid = question["team"]["questions"][0]["id"]
        self.assertEqual(self.call("POST", f"/v1/teams/{run_id}/questions/{qid}", body={"answer": "A"})[0], 200)
        self.assertEqual(self.call("POST", f"/v1/teams/{run_id}/artifacts", body={
            "kind": "report", "title": "Result", "uri": "runs/result.md"})[0], 200)
        _, view = self.call("GET", f"/v1/teams/{run_id}")
        self.assertEqual(view["team"]["summary"]["text"], "Done")
        self.assertEqual(view["team"]["questions"], [])
        self.assertEqual(len(view["team"]["artifacts"]), 1)
        self.assertEqual(self.call("POST", f"/v1/teams/{run_id}/history", body={})[0], 200)

    def test_addressed_tag_wakes_only_assigned_workers_after_prior_attempts_finish(self):
        script = textwrap.dedent("""\
            import json, os, sys, urllib.request
            base = %r
            request = json.loads(sys.stdin.readline())
            task = request['task']
            run = os.environ['AGENT_RELAY_TEAM_ID']
            participant = os.environ['AGENT_RELAY_TEAM_PARTICIPANT_ID']
            token = os.environ['AGENT_RELAY_TEAM_TOKEN']
            def post(path, body):
                data = json.dumps(body).encode()
                return urllib.request.urlopen(urllib.request.Request(base + path, data=data, method='POST',
                    headers={'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'}))
            def inbox():
                return json.load(urllib.request.urlopen(urllib.request.Request(
                    base + '/v1/teams/' + run + '/inbox?unreadOnly=true',
                    headers={'Authorization': 'Bearer ' + token})))['events']
            assignment = next(e for e in inbox() if e['kind'] == 'assignment')
            if participant == 'b' and 'tag b after completion' in task['input']:
                response = post('/v1/teams/' + run + '/messages', {'recipientId': 'a', 'body': 'peer reply',
                    'assignmentId': assignment['assignment_id']})
                payload = json.load(response)
                assert all('attempt' not in item for item in payload.get('wake', [])), \
                    'a participant wake leaked an attempt'
            if participant == 'a' and 'peer reply' in task['input']:
                post('/v1/teams/' + run + '/messages', {'recipientId': 'lead', 'body': 'peer result integrated',
                    'assignmentId': assignment['assignment_id']})
            print(json.dumps({'protocolVersion': 'relay.adapter/v1', 'status': 'completed',
                              'output': participant + ' completed'}))
        """ % self.base)
        server.AGENTS = {name: {"id": name, "type": "stdio", "command": sys.executable,
                                "args": ["-c", script], "inheritEnv": False,
                                "readOnly": {"args": ["--read-only"]}, "timeoutMs": 10000}
                         for name in ("agent-a", "agent-b")}
        _, created = self.call("POST", "/v1/teams", body={"objective": "peer flow", "participants": [
            {"id": "a", "agentId": "agent-a"}, {"id": "b", "agentId": "agent-b"}]})
        run_id = created["team"]["id"]
        assignments = {}
        for participant in ("a", "b"):
            _, result = self.call("POST", f"/v1/teams/{run_id}/assignments", body={
                "participantId": participant, "assignment": "research", "purpose": "research"})
            assignments[participant] = next(a["id"] for a in result["team"]["assignments"]
                                             if a["participant_id"] == participant)
        initial = {}
        for participant in ("a", "b"):
            code, result = self.call("POST", f"/v1/teams/{run_id}/dispatch", body={
                "assignmentId": assignments[participant], "requestId": "initial-" + participant})
            self.assertEqual(code, 202, result)
            initial[participant] = result["attempt"]["task_id"]
        for task_id in initial.values():
            self.assertEqual(server._wait_for_terminal(task_id, 5000)["status"], "completed")
        self.call("GET", f"/v1/teams/{run_id}")

        _, addressed = self.call("POST", f"/v1/teams/{run_id}/messages", body={
            "recipientId": "b", "body": "tag b after completion"})
        self.assertTrue(any(item.get("status") == "dispatched" for item in addressed["wake"]), addressed)
        deadline = time.monotonic() + 8
        attempts = []
        while time.monotonic() < deadline:
            attempts = server.TEAM_STORE.list_attempts(run_id)
            if len(attempts) >= 4 and all(item["status"] in ("completed", "failed", "cancelled", "timed_out")
                                          for item in attempts):
                break
            for item in attempts:
                if item.get("task_id"):
                    server._wait_for_terminal(item["task_id"], 200)
            self.call("GET", f"/v1/teams/{run_id}")
            time.sleep(0.05)
        self.assertEqual(len(attempts), 4, attempts)
        self.assertTrue(all(item["status"] == "completed" for item in attempts), attempts)
        run = server.TEAM_STORE.get_run(run_id)
        self.assertIn("peer reply", [event["body"] for event in run["events"]])
        self.assertIn("peer result integrated", [event["body"] for event in run["events"]])
        self.assertFalse([event for event in run["events"] if event["kind"] == "conclusion"])
        self.assertEqual(len([item for item in attempts if item["request_id"].startswith("wake:")]), 2)


    def test_command_and_stdio_workers_clarify_over_mcp_without_owner_relay(self):
        """Exercise two adapter contracts, a threaded reply, and automatic resumption."""
        fixture = textwrap.dedent(r"""
            import json, os, subprocess, sys

            adapter = sys.argv[1]
            if adapter == 'stdio':
                request = json.loads(sys.stdin.readline())
                assert request['protocolVersion'] == 'relay.adapter/v1'

            path = os.environ['AGENT_RELAY_MCP_CONFIG']
            with open(path, encoding='utf-8') as handle:
                config = json.load(handle)['mcpServers']['agent-relay']
            env = config['env']
            run = env['AGENT_RELAY_TEAM_ID']
            participant = env['AGENT_RELAY_TEAM_PARTICIPANT_ID']
            assert 'AGENT_RELAY_TOKEN' not in env
            assert 'AGENT_RELAY_TOKEN' not in os.environ

            def mcp(name, **arguments):
                requests = [
                    {'jsonrpc': '2.0', 'id': 1, 'method': 'initialize',
                     'params': {'protocolVersion': '2024-11-05', 'capabilities': {},
                                'clientInfo': {'name': adapter + '-fixture', 'version': '1'}}},
                    {'jsonrpc': '2.0', 'method': 'notifications/initialized'},
                    {'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call',
                     'params': {'name': name, 'arguments': arguments}},
                ]
                child = subprocess.run([config['command'], *config['args']],
                    input='\n'.join(map(json.dumps, requests)) + '\n', text=True,
                    capture_output=True, env={**os.environ, **env}, check=True, timeout=6)
                responses = [json.loads(line) for line in child.stdout.splitlines() if line.strip()]
                assert next(x for x in responses if x.get('id') == 1)['result']
                result = next(x for x in responses if x.get('id') == 2)
                assert 'error' not in result, result
                assert not result['result'].get('isError'), result
                return result['result']['structuredContent']

            events = mcp('get_team_inbox', teamId=run, unreadOnly=True)['events']
            assignment = next(event['assignment_id'] for event in events if event['kind'] == 'assignment')
            messages = [event for event in events if event['kind'] in ('question', 'advice')]
            if participant == 'builder':
                assert adapter == 'command'
                if not messages:
                    output = 'builder available'
                else:
                    assert len(messages) == 1, messages
                    question = messages[0]
                    assert (question['actor'], question['kind'], question['body']) == (
                        'reviewer', 'question', 'Which fictional retry limit?'), question
                    mcp('ack_team_delivery', teamId=run, eventId=question['id'])
                    mcp('post_team_message', teamId=run, recipientId='reviewer',
                        threadId=question['thread_id'], kind='advice', body='Two retries')
                    output = 'builder answered'
            else:
                assert participant == 'reviewer' and adapter == 'stdio'
                if not messages:
                    mcp('post_team_message', teamId=run, recipientId='builder',
                        kind='question', body='Which fictional retry limit?', assignmentId=assignment)
                    output = 'reviewer requested clarification'
                else:
                    assert len(messages) == 1, messages
                    advice = messages[0]
                    assert (advice['actor'], advice['kind'], advice['body']) == (
                        'builder', 'advice', 'Two retries'), advice
                    mcp('ack_team_delivery', teamId=run, eventId=advice['id'])
                    output = 'review completed using two retries'

            if adapter == 'stdio':
                print(json.dumps({'protocolVersion': 'relay.adapter/v1', 'status': 'completed',
                                  'output': output}))
            else:
                print(output)
        """)
        server.AGENTS = {
            participant: {"id": participant, "type": adapter, "command": sys.executable,
                          "args": ["-c", fixture, adapter], "inheritEnv": False,
                          "communication": "poll", "readOnly": {"args": ["--read-only"]},
                          "timeoutMs": 30000}
            for participant, adapter in (("builder", "command"), ("reviewer", "stdio"))
        }
        status, created = self.call("POST", "/v1/teams", body={
            "objective": "review a toy retry policy",
            "participants": [{"id": participant, "agentId": participant} for participant in server.AGENTS],
        })
        self.assertEqual(status, 201, created)
        run_id = created["team"]["id"]
        prefix = f"/v1/teams/{run_id}"
        assignments = {}
        for participant in server.AGENTS:
            _, assigned = self.call("POST", prefix + "/assignments", body={
                "participantId": participant, "assignment": "review a toy retry policy", "purpose": "research"})
            assignments[participant] = next(item["id"] for item in assigned["team"]["assignments"]
                                             if item["participant_id"] == participant)

        stop = threading.Event()
        with mock.patch.object(server, "TEAM_RECONCILER_STOP", stop):
            reconciler = threading.Thread(target=server._team_reconcile_loop, daemon=True)
            reconciler.start()
            try:
                for participant in ("builder", "reviewer"):
                    code, result = self.call("POST", prefix + "/dispatch", body={
                        "assignmentId": assignments[participant], "requestId": "start-" + participant})
                    self.assertEqual(code, 202, result)
                    task = server._wait_for_terminal(result["attempt"]["task_id"], 10000)
                    self.assertEqual(task["status"], "completed", task.get("error"))
                # The owner does not post, poll HTTP, forward a message, or dispatch again.
                # Inspecting SQLite below does not refresh/advance the run.
                deadline = time.monotonic() + 15
                while time.monotonic() < deadline:
                    attempts = server.TEAM_STORE.list_attempts(run_id)
                    if len(attempts) == 4 and all(row["status"] == "completed" for row in attempts):
                        break
                    time.sleep(0.05)
                self.assertEqual(len(attempts), 4, attempts)
                self.assertTrue(all(row["status"] == "completed" for row in attempts),
                                [(row["status"], server.lookup_task(row["task_id"]).get("error")) for row in attempts])
                self.assertEqual(sum(row["request_id"].startswith("wake:") for row in attempts), 2)
                events = server.TEAM_STORE.get_run(run_id)["events"]
                question, reply = [event for event in events if event["kind"] in ("question", "advice")]
                self.assertEqual(question["thread_id"], reply["thread_id"])
                self.assertEqual((question["actor"], question["recipient"]), ("reviewer", "builder"))
                self.assertEqual((reply["actor"], reply["recipient"]), ("builder", "reviewer"))
                self.assertEqual(
                    [server.lookup_task(row["task_id"])["output"] for row in attempts
                     if row["request_id"].startswith("wake:") and row["assignment_id"] == assignments["reviewer"]],
                    ["review completed using two retries"],
                )
                for participant in ("builder", "reviewer"):
                    inbox = server.TEAM_STORE.list_inbox(run_id, participant, unread_only=True)
                    self.assertFalse([event for event in inbox if event["kind"] in ("question", "advice")])
            finally:
                stop.set()
                reconciler.join(timeout=3)



if __name__ == "__main__":
    unittest.main()
