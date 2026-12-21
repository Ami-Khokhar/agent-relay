#!/usr/bin/env python3
"""Integration tests for the native relay service (build agent-relay first)."""
import json
import sqlite3
import hashlib
from unittest.mock import patch
import http.server
import threading
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'src'))
sys.path.insert(0, str(ROOT / 'test'))
from relay_helpers import Relay, PYTHON
import artifact_store
import delivery
import team_history
from teams import TeamStore
from mcp_skills import PREFIX, VERSION, EXTENSION, URI_ROOT, FILES

BIN = Path(__file__).resolve().parents[1] / 'target/debug/agent-relay'
TOKEN = 'integration-test-token'


class ServiceTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            self.port = sock.getsockname()[1]
        agents = Path(self.tmp.name) / 'agents.json'
        source_repo = Path(self.tmp.name) / 'source-repo'
        self.source_repo = source_repo
        self.source_commit = None
        worker = Path(self.tmp.name) / 'worker.py'
        team_worker = Path(self.tmp.name) / 'team-worker.py'
        team_worker.write_text('''import json, os, sys, urllib.request, urllib.error
request = json.load(sys.stdin)
token = os.environ["AGENT_RELAY_TEAM_TOKEN"]
assert not any(os.environ.get(name) for name in ("AGENT_RELAY_TOKEN", "A2A_RELAY_TOKEN", "AGENT_RELAY_WORKER_TOKEN"))
url = os.environ["AGENT_RELAY_URL"]
team = os.environ["AGENT_RELAY_TEAM_ID"]
participant = os.environ["AGENT_RELAY_TEAM_PARTICIPANT_ID"]
headers = {"Authorization": "Bearer " + token}
with urllib.request.urlopen(urllib.request.Request(url + "/v1/teams/" + team, headers=headers)) as response:
    own_team_status = response.status
    own_team = json.load(response)
denied_req = urllib.request.Request(url + "/v1/tasks", data=json.dumps({"agentId":"echo","input":"forbidden"}).encode(), headers={**headers, "Content-Type":"application/json"})
try:
    urllib.request.urlopen(denied_req).close()
    task_submit_status = 200
except urllib.error.HTTPError as exc:
    task_submit_status = exc.code
print(json.dumps({"protocolVersion":"relay.adapter/v1", "status":"completed", "output":json.dumps({"ownTeamStatus":own_team_status,"participantMatches":any(p["id"] == participant for p in own_team["team"]["participants"]),"taskSubmitStatus":task_submit_status,"cwd":os.getcwd()})}))
''')
        worker.write_text('''import json, os, sys, time, urllib.request, urllib.error
request = json.load(sys.stdin)
token = os.environ["AGENT_RELAY_WORKER_TOKEN"]
parent = os.environ["AGENT_RELAY_PARENT_TASK_ID"]
body = json.dumps({"agentId": "echo", "input": "child"}).encode()
req = urllib.request.Request(os.environ["RELAY_URL"] + "/v1/tasks", data=body, headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"})
try:
    with urllib.request.urlopen(req) as response:
        child = json.load(response)
except urllib.error.HTTPError as exc:
    if request["task"]["input"] != "expect-depth-rejection":
        raise
    child = {"status": exc.code, "body": json.load(exc)}
    checks = {}
    for method, path, data in [("GET", "/v1/delegation/history", None),
                               ("POST", "/v1/delegation/proposals", b'{}')]:
        restricted = urllib.request.Request(os.environ["RELAY_URL"] + path, data=data,
                    headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"}, method=method)
        try:
            urllib.request.urlopen(restricted).close()
            checks[path] = 200
        except urllib.error.HTTPError as denied:
            checks[path] = denied.code
    for suffix in ["?taskId=" + parent, "?taskId=wrong", "?sessionId=other"]:
        query = urllib.request.Request(os.environ["RELAY_URL"] + "/v1/delegation/policy" + suffix,
                    headers={"Authorization": "Bearer " + token})
        try:
            with urllib.request.urlopen(query) as response:
                checks[suffix] = response.status
        except urllib.error.HTTPError as denied:
            checks[suffix] = denied.code
    child["restricted"] = checks
with open(os.environ["RESULT_FILE"], "w") as f:
    json.dump({"token": token, "parent": parent, "child": child}, f)
print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": request["task"]["input"]}))
''')
        self.team_token_file = Path(self.tmp.name) / 'team-token'
        slow_team_worker = Path(self.tmp.name) / 'slow-team-worker.py'
        slow_team_worker.write_text('''import json, os, sys, time
json.load(sys.stdin)
with open(os.environ['TEAM_TOKEN_FILE'], 'w') as f:
    f.write(os.environ['AGENT_RELAY_TEAM_TOKEN'])
time.sleep(30)
print(json.dumps({"protocolVersion":"relay.adapter/v1","status":"completed","output":"late"}))
''')
        readonly_worker = Path(self.tmp.name) / 'readonly-worker.py'
        readonly_worker.write_text('''import json, sys
json.load(sys.stdin)
print(json.dumps({"protocolVersion":"relay.adapter/v1","status":"completed","output":json.dumps(sys.argv[1:])}))
''')
        self.worker_result = Path(self.tmp.name) / 'worker-result.json'
        self.received = []
        received = self.received
        class Handler(http.server.BaseHTTPRequestHandler):
            def do_POST(self):
                received.append((json.loads(self.rfile.read(int(self.headers['Content-Length']))), dict(self.headers)))
                body = json.dumps({'protocolVersion': 'relay.adapter/v1', 'status': 'completed', 'output': 'http success'}).encode()
                self.send_response(200)
                self.send_header('Content-Type', 'application/json')
                self.send_header('Content-Length', str(len(body)))
                self.end_headers()
                self.wfile.write(body)
            def log_message(self, *args):
                pass
        server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        agents.write_text(json.dumps({'agents': [
            {'id': 'lead', 'type': 'stdio', 'command': sys.executable,
             'args': [str(worker)], 'delegateTo': ['echo'],
             'env': {'RELAY_URL': 'http://127.0.0.1:%d' % self.port,
                     'RESULT_FILE': str(self.worker_result)}},
            {'id': 'http', 'type': 'http', 'url': 'http://127.0.0.1:%d/' % server.server_port},
            {'id': 'readonly-command', 'type': 'command', 'command': '/bin/echo',
             'readOnly': {'args': ['--read-only'], 'inputSeparator': '--'}},
            {'id': 'readonly', 'type': 'stdio', 'command': sys.executable,
             'args': [str(readonly_worker)], 'readOnly': {'args': ['--read-only']}},
            {'id': 'sandboxed', 'type': 'stdio', 'command': sys.executable,
             'args': [str(readonly_worker)], 'readOnly': {'args': ['--read-only'], 'sandbox': True}},
            {'id': 'echo', 'type': 'command', 'command': '/bin/echo'},
            {'id': 'fail', 'type': 'command', 'command': '/bin/false'},
            {'id': 'slow', 'type': 'command', 'command': '/bin/sh',
             'args': ['-c', 'sleep 2; echo "$0"']},
            {'id': 'team-worker', 'type': 'stdio', 'command': sys.executable,
             'args': [str(team_worker)], 'allowedRoots': [str(source_repo)]},
            {'id': 'slow-team-worker', 'type': 'stdio', 'command': sys.executable,
             'args': [str(slow_team_worker)], 'allowedRoots': [str(source_repo)],
             'env': {'TEAM_TOKEN_FILE': str(self.team_token_file)}},
        ]}))
        self.env = dict(os.environ, AGENT_RELAY_STATE_DIR=self.tmp.name,
                        AGENT_RELAY_TOKEN=TOKEN, AGENT_RELAY_PORT=str(self.port),
                        AGENT_ARTIFACTS_DIR=str(Path(self.tmp.name) / 'artifacts'),
                        AGENT_RELAY_AGENTS_FILE=str(agents), A2A_AGENTS_FILE=str(agents),
                        AGENT_RELAY_MAX_ACTIVE='1',
                        AGENT_RELAY_PREFERENCES_FILE=str(Path(self.tmp.name) / 'preferences.json'))
        self.proc = None
        self.addCleanup(self.stop)
        self.start()

    def start(self):
        self.proc = subprocess.Popen([str(BIN), 'serve'], env=self.env,
                                     stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                self.fail('daemon exited: ' + self.proc.stderr.read().decode())
            try:
                self.request('GET', '/v1/status')
                return
            except (OSError, urllib.error.URLError):
                time.sleep(.05)
        self.fail('daemon did not start')

    def stop(self):
        if self.proc:
            if self.proc.poll() is None:
                self.proc.terminate()
                try:
                    self.proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    self.proc.kill()
                    self.proc.wait()
            self.proc.stderr.close()
            self.proc = None

    def request(self, method, path, body=None, token=TOKEN):
        headers = {'Content-Type': 'application/json'}
        if token is not None:
            headers['Authorization'] = 'Bearer ' + token
        req = urllib.request.Request('http://127.0.0.1:%d%s' % (self.port, path),
                                     data=None if body is None else json.dumps(body).encode(),
                                     headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=5) as response:
                return response.status, json.load(response)
        except urllib.error.HTTPError as e:
            return e.code, json.loads(e.read())

    def submit(self, agent='echo', text='hello', **extra):
        status, task = self.request('POST', '/v1/tasks', dict(agentId=agent, input=text, **extra))
        self.assertIn(status, (200, 202))
        return task

    def wait(self, task, statuses=('completed', 'failed', 'cancelled', 'timed_out')):
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            _, value = self.request('GET', '/v1/tasks/' + task['id'])
            if value['status'] in statuses:
                return value
            time.sleep(.05)
        self.fail('task did not reach %s: %s' % (statuses, value))

    def set_python_policy(self, changes):
        script = "import delegation_preferences as p; p.set_policy(" + repr(changes) + ")"
        env = dict(self.env, PYTHONPATH=str(Path(__file__).resolve().parents[3] / 'src'))
        subprocess.run([sys.executable, '-c', script], env=env, check=True)

    def init_dispatch_repo(self):
        self.source_repo.mkdir(exist_ok=True)
        subprocess.run(['git', 'init', '-q', str(self.source_repo)], check=True)
        subprocess.run(['git', '-C', str(self.source_repo), 'config', 'user.email', 'test@example.invalid'], check=True)
        subprocess.run(['git', '-C', str(self.source_repo), 'config', 'user.name', 'Integration Test'], check=True)
        (self.source_repo / 'README').write_text('dispatch fixture\n')
        subprocess.run(['git', '-C', str(self.source_repo), 'add', 'README'], check=True)
        subprocess.run(['git', '-C', str(self.source_repo), 'commit', '-qm', 'initial'], check=True)
        self.source_commit = subprocess.check_output(['git', '-C', str(self.source_repo), 'rev-parse', 'HEAD'], text=True).strip()

    def wait_workflow(self, workflow_id):
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            status, value = self.request('GET', '/v1/workflows/' + workflow_id)
            self.assertEqual(status, 200)
            if value['status'] in ('completed', 'failed', 'cancelled'):
                return value
            time.sleep(.05)
        self.fail('workflow did not finish: %s' % value)

    def test_imports_python_workflow_history_without_replaying(self):
        self.stop()
        python = Relay({'id': 'echo', 'command': PYTHON, 'args': ['-c', 'import sys; print(sys.argv[1])']},
                       env={'AGENT_RELAY_STATE_DIR': self.tmp.name})
        self.addCleanup(python.close)
        status, submitted = python.request('POST', '/v1/workflows', {'name': 'legacy', 'steps': [
            {'id': 'first', 'agentId': 'echo', 'input': 'original'},
            {'id': 'second', 'agentId': 'echo', 'needs': ['first'], 'input': '{{first.output}}'},
        ]})
        self.assertEqual(status, 202)
        deadline = time.time() + 15
        while time.time() < deadline:
            _, original = python.request('GET', '/v1/workflows/' + submitted['id'])
            if original['status'] == 'completed':
                break
            time.sleep(.02)
        self.assertEqual(original['status'], 'completed')
        python.close()
        self.start()
        path = Path(self.tmp.name) / 'workflows' / (submitted['id'] + '.jsonl')
        journal = path.read_bytes()
        before = self.request('GET', '/v1/history/tasks?workflowId=' + submitted['id'])[1]['tasks']
        status, imported = self.request('GET', '/v1/workflows/' + submitted['id'])
        self.assertEqual(status, 200, imported)
        self.assertEqual(imported['status'], 'completed')
        self.assertEqual([s['output'] for s in imported['steps']], [s['output'] for s in original['steps']])
        self.assertEqual(self.request('GET', '/v1/workflows/' + submitted['id'])[1], imported)
        self.assertIn(submitted['id'], [v['id'] for v in self.request('GET', '/v1/workflows')[1]['workflows']])
        self.assertEqual(self.request('POST', '/v1/workflows/' + submitted['id'] + '/resume')[0], 409)
        self.assertEqual(self.request('DELETE', '/v1/workflows/' + submitted['id'])[0], 409)
        self.assertEqual(path.read_bytes(), journal)
        self.assertFalse((Path(self.tmp.name) / 'workflows-native' / (submitted['id'] + '.json')).exists())
        self.assertEqual(self.request('GET', '/v1/history/tasks?workflowId=' + submitted['id'])[1]['tasks'], before)

        bad_id = 'wf-' + 'f' * 32
        bad = path.parent / (bad_id + '.jsonl')
        bad.write_bytes(journal + b'{broken')
        status, result = self.request('GET', '/v1/workflows/' + bad_id)
        self.assertEqual((status, result['error']), (500, 'python_workflow_import_error'))
        self.assertEqual(self.request('GET', '/v1/workflows')[0], 500)
        self.assertEqual(bad.read_bytes(), journal + b'{broken')
        bad.unlink()
        for kind in ('symlink', 'fifo', 'oversized'):
            if kind == 'symlink':
                bad.symlink_to(path)
            elif kind == 'fifo':
                os.mkfifo(bad)
            else:
                with bad.open('wb') as handle:
                    handle.truncate(16 * 1024 * 1024 + 1)
            with self.subTest(kind=kind):
                status, result = self.request('GET', '/v1/workflows/' + bad_id)
                self.assertEqual((status, result['error']), (500, 'python_workflow_import_error'))
            bad.unlink()

    def test_workflow_interpolation_replay_and_cycle(self):
        spec = {'requestId': 'workflow-replay', 'steps': [
            {'id': 'first', 'agentId': 'echo', 'input': 'hello'},
            {'id': 'second', 'agentId': 'echo', 'needs': ['first'],
             'input': 'result: {{first.output}}'}]}
        self.assertEqual(self.request('POST', '/v1/workflows', spec, token=None)[0], 401)
        status, run = self.request('POST', '/v1/workflows', spec)
        self.assertIn(status, (200, 202))
        status, replay = self.request('POST', '/v1/workflows', spec)
        self.assertIn(status, (200, 202))
        self.assertEqual(replay['id'], run['id'])
        conflict = dict(spec, name='different')
        self.assertEqual(self.request('POST', '/v1/workflows', conflict)[0], 409)
        result = self.wait_workflow(run['id'])
        self.assertEqual(result['status'], 'completed')
        self.assertIn('hello', result['steps'][1]['output'])
        self.assertIn('result:', result['steps'][1]['output'])
        _, before = self.request('GET', '/v1/tasks')
        cycle = {'steps': [{'id': 'self', 'agentId': 'echo', 'input': 'x', 'needs': ['self']}]}
        self.assertEqual(self.request('POST', '/v1/workflows', cycle)[0], 400)
        _, after = self.request('GET', '/v1/tasks')
        self.assertEqual(before, after)

    def test_workflow_cancel_child(self):
        status, run = self.request('POST', '/v1/workflows', {'steps': [
            {'id': 'slow', 'agentId': 'slow', 'input': 'wait'}]})
        self.assertIn(status, (200, 202))
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            _, current = self.request('GET', '/v1/workflows/' + run['id'])
            if current['steps'][0]['taskIds']:
                break
            time.sleep(.05)
        task_id = current['steps'][0]['taskIds'][0]
        status, cancelled = self.request('DELETE', '/v1/workflows/' + run['id'])
        self.assertEqual(status, 200)
        self.assertEqual(cancelled['status'], 'cancelled')
        self.assertEqual(self.wait({'id': task_id})['status'], 'cancelled')

    def test_workflow_usage_and_spoof_rejection(self):
        for field in ('workflowId', 'stepId'):
            status, _ = self.request('POST', '/v1/tasks',
                                     {'agentId': 'echo', 'input': 'x', field: 'spoof'})
            self.assertEqual(status, 400)
        status, run = self.request('POST', '/v1/workflows', {'steps': [
            {'id': 'work', 'agentId': 'echo', 'input': 'hello'}]})
        self.assertIn(status, (200, 202))
        result = self.wait_workflow(run['id'])
        self.assertEqual(result['status'], 'completed')
        status, usage = self.request('GET', '/v1/history/usage?workflowId=' + run['id'])
        self.assertEqual(status, 200)
        self.assertEqual(usage['totals']['taskCount'], 1)
        self.assertEqual(usage['byWorkflow'][0]['workflowId'], run['id'])

    def test_workflow_resume_completed_after_restart(self):
        status, run = self.request('POST', '/v1/workflows', {'steps': [
            {'id': 'work', 'agentId': 'echo', 'input': 'persisted'}]})
        self.assertIn(status, (200, 202))
        completed = self.wait_workflow(run['id'])
        self.assertEqual(completed['status'], 'completed')
        self.stop()
        self.start()
        status, _ = self.request('POST', '/v1/workflows/' + run['id'] + '/resume')
        self.assertIn(status, (200, 202))
        restored = self.wait_workflow(run['id'])
        self.assertEqual(restored['status'], 'completed')
        self.assertEqual(restored['steps'][0]['output'], completed['steps'][0]['output'])
        self.assertEqual(restored['steps'][0]['taskIds'], completed['steps'][0]['taskIds'])

    def test_workflow_foreach_retry_and_failed_predecessor(self):
        spec = {'steps': [
            {'id': 'fan', 'agentId': 'echo', 'input': '{{index}}:{{item}}',
             'foreach': ['alpha', 'beta']},
            {'id': 'failure', 'agentId': 'fail', 'input': 'fail', 'retries': 1},
            {'id': 'dependent', 'agentId': 'echo', 'input': 'never', 'needs': ['failure']}]}
        status, run = self.request('POST', '/v1/workflows', spec)
        self.assertIn(status, (200, 202))
        result = self.wait_workflow(run['id'])
        self.assertEqual(result['status'], 'failed')
        steps = {step['id']: step for step in result['steps']}
        self.assertEqual(steps['fan']['status'], 'completed')
        outputs = json.loads(steps['fan']['output'])
        self.assertIn('0:alpha', outputs[0])
        self.assertIn('1:beta', outputs[1])
        self.assertEqual(steps['failure']['status'], 'failed')
        self.assertEqual(steps['failure']['attempts'], 2)
        self.assertEqual(steps['dependent']['status'], 'skipped')
        self.assertEqual(steps['dependent']['taskIds'], [])

    def test_python_preferences_enforce_timeout_and_concurrency(self):
        self.set_python_policy({'concurrency': 1, 'timeoutMs': 500})
        self.assertEqual(self.request('POST', '/v1/tasks',
                                     {'agentId': 'slow', 'input': 'x', 'timeoutMs': 501})[0], 400)
        first = self.submit('slow')
        self.wait(first, ('running',))
        second = self.submit('slow')
        self.assertEqual(self.request('GET', '/v1/tasks/' + second['id'])[1]['status'], 'queued')
        self.assertEqual(self.wait(first)['status'], 'timed_out')
        self.assertEqual(self.wait(second)['status'], 'timed_out')

    def test_python_depth_policy_and_worker_owner_restrictions(self):
        self.set_python_policy({'maxDepth': 0})
        root = self.submit('lead', 'expect-depth-rejection')
        self.assertEqual(self.wait(root)['status'], 'completed')
        info = json.loads(self.worker_result.read_text())
        child = info['child']
        self.assertEqual(child['status'], 409)
        self.assertEqual(child['body']['error'], 'delegation_depth_exceeded')
        self.assertEqual(child['restricted'], {'/v1/delegation/history': 403,
                                               '/v1/delegation/proposals': 403,
                                               '?taskId=' + info['parent']: 200,
                                               '?taskId=wrong': 403, '?sessionId=other': 403})

    def test_proposal_round_trip_with_python(self):
        self.set_python_policy({'concurrency': 1})
        status, proposal = self.request('POST', '/v1/delegation/proposals',
                                        {'changes': {'timeoutMs': 250}, 'reason': 'test'})
        self.assertEqual(status, 201)
        status, history = self.request('GET', '/v1/delegation/history')
        self.assertEqual(status, 200)
        self.assertIn(proposal['id'], json.dumps(history))
        self.assertIn(self.request('POST', '/v1/delegation/approve',
                                   {'proposalId': proposal['id']})[0], (404, 405))
        env = dict(self.env, PYTHONPATH=str(Path(__file__).resolve().parents[3] / 'src'))
        script = ("import delegation_preferences as p; "
                  "assert p.proposals()[-1]['id'] == " + repr(proposal['id']) + "; "
                  "p.approve(" + repr(proposal['id']) + ")")
        subprocess.run([sys.executable, '-c', script], env=env, check=True)
        self.assertEqual(self.wait(self.submit('slow'))['status'], 'timed_out')

    def test_replay_after_timeout_cap_tightens(self):
        self.set_python_policy({'timeoutMs': 2000})
        original = self.submit('slow', requestId='policy-replay', timeoutMs=1500)
        self.set_python_policy({'timeoutMs': 100})
        replay = self.submit('slow', requestId='policy-replay', timeoutMs=1500)
        self.assertEqual(replay['id'], original['id'])

    def test_workspace_and_session_policy_overrides(self):
        env = dict(self.env, PYTHONPATH=str(Path(__file__).resolve().parents[3] / 'src'))
        script = ("import delegation_preferences as p; "
                  "p.set_policy({'timeoutMs': 900}); "
                  "p.set_policy({'timeoutMs': 600}, workspace=" + repr(self.tmp.name) + "); "
                  "p.set_policy({'timeoutMs': 300}, session_id='scope-test')")
        subprocess.run([sys.executable, '-c', script], env=env, check=True)
        from urllib.parse import urlencode
        path = '/v1/delegation/policy?'
        status, value = self.request('GET', path + urlencode({'workspace': self.tmp.name}))
        self.assertEqual(status, 200)
        self.assertEqual(value['policy']['timeoutMs'], 600)
        status, value = self.request('GET', path + urlencode({'workspace': self.tmp.name, 'sessionId': 'scope-test'}))
        self.assertEqual(status, 200)
        self.assertEqual(value['policy']['timeoutMs'], 300)
        self.assertEqual(self.request('POST', '/v1/tasks', {'agentId': 'slow', 'input': 'x',
                         'sessionId': 'scope-test', 'timeoutMs': 301})[0], 400)

    def test_named_sessions(self):
        status, session = self.request('POST', '/v1/sessions', {'name': ' First '})
        self.assertEqual(status, 201)
        session_id = session['sessionId']
        self.assertEqual(session['name'], 'First')
        task = self.submit('slow', sessionId=session_id)
        _, listing = self.request('GET', '/v1/sessions')
        self.assertEqual(listing['sessions'][0]['activeTasks'], 1)
        status, renamed = self.request('POST', '/v1/sessions/' + session_id + '/rename', {'name': 'Second'})
        self.assertEqual(status, 200)
        self.assertEqual(renamed['name'], 'Second')
        self.wait(task)
        _, listing = self.request('GET', '/v1/sessions')
        self.assertEqual(listing['sessions'][0]['activeTasks'], 0)
        self.stop()
        self.start()
        _, listing = self.request('GET', '/v1/sessions')
        self.assertEqual(listing['sessions'][0]['sessionId'], session_id)
        self.assertEqual(listing['sessions'][0]['name'], 'Second')

    def test_http_adapter(self):
        task = self.submit('http', 'http input')
        result = self.wait(task)
        self.assertEqual(result['status'], 'completed', result)
        self.assertEqual(result['output'], 'http success')
        body, headers = self.received[0]
        self.assertEqual(body['protocolVersion'], 'relay.adapter/v1')
        self.assertEqual(body['task']['input'], 'http input')
        self.assertEqual(body['task']['id'], task['id'])
        self.assertNotIn('Authorization', headers)

    def test_auth_and_public_status(self):
        self.assertEqual(self.request('GET', '/v1/status', token=None)[0], 401)
        self.assertEqual(self.request('GET', '/v1/status', token='wrong')[0], 401)
        task = self.submit(text='private prompt')
        self.assertNotIn('input', task)
        self.assertNotIn('private prompt', json.dumps(self.request('GET', '/v1/tasks')[1]))
        self.assertNotIn('input', self.wait(task))

    def test_owner_routes_require_owner_before_method_validation(self):
        for path in ('/v1/inbox/peek', '/v1/history/conversations',
                     '/v1/delegation/proposals', '/v1/history/tasks',
                     '/v1/sessions', '/v1/workflows', '/v1/teams'):
            with self.subTest(path=path):
                self.assertEqual(self.request('DELETE', path, token=None)[0], 401)
                self.assertEqual(self.request('DELETE', path, token='wrong')[0], 403)
        for path in ('/v1/inbox/peek', '/v1/history/conversations',
                     '/v1/delegation/proposals', '/v1/history/tasks'):
            with self.subTest(owner_path=path):
                self.assertEqual(self.request('DELETE', path)[0], 405)

    def test_echo_and_idempotency(self):
        task = self.submit(text='hello relay', requestId='stable-id')
        self.assertEqual(self.submit(text='hello relay', requestId='stable-id')['id'], task['id'])
        result = self.wait(task)
        self.assertEqual(result['status'], 'completed')
        self.assertEqual(result['output'], 'hello relay')

    def test_fifo_and_cancel_running(self):
        first = self.submit('slow', 'first')
        self.wait(first, ('running',))
        second = self.submit('slow', 'second')
        third = self.submit('echo', 'third')
        self.assertEqual(self.request('GET', '/v1/tasks/' + second['id'])[1]['status'], 'queued')
        self.assertEqual(self.request('GET', '/v1/tasks/' + third['id'])[1]['status'], 'queued')
        self.assertEqual(self.request('DELETE', '/v1/tasks/' + first['id'])[1]['status'], 'cancelled')
        self.wait(second, ('running',))
        self.assertEqual(self.request('GET', '/v1/tasks/' + third['id'])[1]['status'], 'queued')
        self.assertEqual(self.wait(second)['status'], 'completed')
        self.assertEqual(self.wait(third)['status'], 'completed')

    def test_timeout(self):
        task = self.submit('slow', 'timeout', timeoutMs=100)
        self.assertEqual(self.wait(task)['status'], 'timed_out')

    def test_restart_history(self):
        task = self.submit(text='persisted', requestId='persisted-id')
        self.assertEqual(self.wait(task)['status'], 'completed')
        self.stop()
        self.start()
        status, history = self.request('GET', '/v1/history/tasks')
        self.assertEqual(status, 200)
        self.assertIn(task['id'], json.dumps(history))

    def test_stdio_worker_delegation_and_revocation(self):
        root = self.submit('lead', 'stdio input')
        result = self.wait(root)
        self.assertEqual(result['status'], 'completed', result)
        self.assertEqual(result['output'], 'stdio input')
        info = json.loads(self.worker_result.read_text())
        self.assertEqual(info['parent'], root['id'])
        child = info['child']
        self.assertEqual(child['parentTaskId'], root['id'])
        self.assertEqual(child['rootTaskId'], root['id'])
        self.assertEqual(self.wait(child)['status'], 'completed')
        status, _ = self.request('POST', '/v1/tasks',
                                 {'agentId': 'echo', 'input': 'late'}, token=info['token'])
        self.assertIn(status, (401, 403))

    def test_restart_interrupts_running_and_queued(self):
        running = self.submit('slow', 'running')
        self.wait(running, ('running',))
        queued = self.submit('slow', 'queued')
        self.assertEqual(self.request('GET', '/v1/tasks/' + queued['id'])[1]['status'], 'queued')
        self.stop()
        self.start()
        status, history = self.request('GET', '/v1/history/tasks')
        self.assertEqual(status, 200)
        rows = history['tasks']
        by_id = {row['id']: row for row in rows}
        self.assertEqual(by_id[running['id']]['status'], 'interrupted')
        self.assertEqual(by_id[queued['id']]['status'], 'interrupted')

    def test_cross_runtime_delivery(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        with patch.object(artifact_store, 'state_dir', return_value=Path(self.env['AGENT_ARTIFACTS_DIR'])):
            artifact_store.publish('<p>review</p>', slug='review')
            comment = artifact_store.add_comment('review', 'Artifact feedback', to=['codex'])
            run = store.create_run('Review', 'lead', [{'id': 'codex'}])
            store.post_message(run['id'], 'lead', 'codex', 'Team feedback')
            def call(action, body):
                return self.request('POST', '/v1/inbox/' + action, body)
            def receipt(item):
                return {'recipient': 'codex', **{k: item[k] for k in ('surface', 'sourceId', 'id', 'receipt')}}
            status, peek = call('peek', {'recipient': 'codex'})
            self.assertEqual(status, 200)
            self.assertEqual({i['surface'] for i in peek['items']}, {'artifact', 'team'})
            self.assertEqual(peek, delivery.request(store, 'peek', {'recipient': 'codex'}))
            for invalid in ({'recipient': '-abc'}, {'recipient': 'a.'},
                            {'recipient': 'a' * 41}, {'recipient': 'codex', 'limit': 0}):
                with self.assertRaises(ValueError) as error:
                    delivery.request(store, 'peek', invalid)
                status, response = call('peek', invalid)
                self.assertEqual(status, 400)
                self.assertEqual(response['error'], 'invalid_request')
                if 'limit' in invalid:
                    self.assertEqual(response['message'], str(error.exception))
            stale = {'recipient': 'codex', 'surface': 'team', 'sourceId': run['id'],
                     'id': 'missing', 'receipt': 'bad'}
            self.assertEqual(delivery.request(store, 'ack', stale), {'ok': False})
            self.assertEqual(call('ack', stale), (409, {'error': 'stale_receipt'}))
            with sqlite3.connect(Path(self.tmp.name) / 'teams.sqlite3') as connection:
                connection.execute('BEGIN IMMEDIATE')
                self.assertEqual(call('peek', {'recipient': 'codex'}), (200, peek))
                connection.rollback()
            status, claimed = call('claim', {'recipient': 'codex', 'limit': 2, 'lease': 2})
            self.assertEqual(status, 200)
            first, second = claimed['items']
            self.assertEqual(call('release', receipt(first))[0], 200)
            self.assertEqual(call('ack', receipt(first))[0], 409)
            self.assertEqual(call('ack', receipt(second))[0], 200)
            replacement = call('claim', {'recipient': 'codex', 'lease': 2})[1]['items'][0]
            self.assertNotEqual(first['receipt'], replacement['receipt'])
            time.sleep(2.2)
            self.assertEqual(call('ack', receipt(replacement))[0], 409)
            fresh = call('claim', {'recipient': 'codex'})[1]['items'][0]
            self.assertEqual(call('ack', receipt(fresh))[0], 200)
            self.assertEqual(store.list_inbox(run['id'], 'codex', unread_only=True), [])
            reply = artifact_store.reply(comment['id'], 'New feedback', author='owner')
            self.assertEqual(call('peek', {'recipient': 'codex'})[1]['items'][0]['id'], reply['id'])

    def test_delivery_relative_artifact_root(self):
        self.stop()
        relative = os.path.relpath(Path(self.tmp.name) / 'relative-artifacts', os.getcwd())
        self.env['AGENT_ARTIFACTS_DIR'] = relative
        self.start()
        with patch.object(artifact_store, 'state_dir', return_value=Path(relative)):
            artifact_store.publish('<p>review</p>', slug='review')
            artifact_store.add_comment('review', 'Feedback', to=['codex'])
            status, result = self.request('POST', '/v1/inbox/peek', {'recipient': 'codex'})
            self.assertEqual(status, 200, result)
            self.assertEqual(len(result['items']), 1)

    def test_owner_team_list_and_persisted_snapshot(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        status, empty = self.request('GET', '/v1/teams')
        self.assertEqual(status, 200)
        self.assertEqual(empty, {'teams': []})

        run = store.create_run('Persisted objective', 'lead', [
            {'id': 'codex', 'agentId': 'echo', 'role': 'worker',
             'harness': 'command', 'model': 'test-model'}])
        store.assign(run['id'], 'lead', 'codex', 'Implement the persisted feature')
        store.post_message(run['id'], 'lead', 'codex', 'Persisted message')
        # Reopen the fixture store to ensure the route reads its durable snapshot.
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        status, listing = self.request('GET', '/v1/teams')
        self.assertEqual(status, 200)
        self.assertEqual(len(listing['teams']), 1)
        self.assertEqual(listing['teams'][0]['id'], run['id'])
        self.assertEqual(listing['teams'][0]['objective'], 'Persisted objective')

        status, response = self.request('GET', '/v1/teams/' + run['id'])
        self.assertEqual(status, 200)
        snapshot = response['team']
        expected = store.main_view(run['id'])
        self.assertEqual({key: snapshot[key] for key in expected}, expected)
        self.assertEqual(self.request('GET', '/v1/teams/not-a-team')[0], 404)

    def test_owner_create_team_persists_and_rejects_invalid_input(self):
        store_path = Path(self.tmp.name) / 'teams.sqlite3'
        self.assertFalse(store_path.exists())
        body = {
            'objective': 'Create through Rust',
            'participants': [{'id': 'codex', 'agentId': 'echo'}],
            'limits': {'max_messages': 12, 'max_concurrency': 2},
        }
        status, response = self.request('POST', '/v1/teams', body)
        self.assertEqual(status, 201, response)
        store = TeamStore(store_path)
        run_id = response['team']['id']
        self.assertEqual(response['team'], store.get_run(run_id))

        assignment = store.assign(run_id, 'lead', 'codex', 'Persisted from Python fixture')
        status, snapshot = self.request('GET', '/v1/teams/' + run_id)
        self.assertEqual(status, 200)
        self.assertEqual(snapshot['team']['assignments'][0]['id'], assignment)
        self.assertEqual(snapshot['team']['assignments'][0]['text'], 'Persisted from Python fixture')

        count_before = len(store.list_runs())
        invalid_agent = dict(body, participants=[{'id': 'bad-agent', 'agentId': 'missing'}])
        self.assertEqual(self.request('POST', '/v1/teams', invalid_agent)[0], 400)
        invalid_limits = dict(body, limits={'max_messages': 0})
        self.assertEqual(self.request('POST', '/v1/teams', invalid_limits)[0], 400)
        self.assertEqual(len(store.list_runs()), count_before)

    def test_owner_team_message_inbox_ack_round_trip(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Message round trip', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        run_id = run['id']
        status, sent = self.request('POST', '/v1/teams/' + run_id + '/messages', {
            'recipientId': 'codex', 'body': 'Owner to worker',
        })
        self.assertEqual(status, 200, sent)
        worker_inbox = store.list_inbox(run_id, 'codex', unread_only=True)
        self.assertEqual(len(worker_inbox), 1)
        self.assertEqual(worker_inbox[0]['body'], 'Owner to worker')
        owner_event_id = worker_inbox[0]['id']

        reply_id = store.post_message(run_id, 'codex', 'lead', 'Worker to owner',
                                      thread_id=owner_event_id)
        self.assertEqual(store.list_inbox(run_id, 'lead', unread_only=True)[0]['id'], reply_id)
        status, inbox = self.request('GET', '/v1/teams/' + run_id + '/inbox?unreadOnly=true')
        self.assertEqual(status, 200)
        self.assertEqual([event['id'] for event in inbox['events']], [reply_id])

        status, ack = self.request('POST', '/v1/teams/' + run_id + '/ack', {'eventId': reply_id})
        self.assertEqual(status, 200)
        self.assertEqual(ack['eventId'], reply_id)
        self.assertIsNotNone(ack['acknowledged'])
        self.assertEqual(self.request('GET', '/v1/teams/' + run_id + '/inbox?unreadOnly=true'),
                         (200, {'events': []}))

        status, _ = self.request('POST', '/v1/teams/' + run_id + '/messages', {
            'recipientId': 'codex', 'body': 'Invalid thread', 'threadId': 'missing-thread',
        })
        self.assertEqual(status, 404)
        self.assertEqual(self.request('POST', '/v1/teams/' + run_id + '/messages', {
            'recipientId': 'missing-worker', 'body': 'Invalid recipient',
        })[0], 400)
        self.assertEqual(self.request('POST', '/v1/teams/' + run_id + '/ack', {
            'eventId': 'missing-event',
        })[0], 404)

    def test_owner_assignment_persists_and_dependency_cycle_is_atomic(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Assignment route', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        run_id = run['id']
        status, created = self.request('POST', '/v1/teams/' + run_id + '/assignments', {
            'participantId': 'codex', 'assignment': 'First assignment',
        })
        self.assertEqual(status, 200, created)
        persisted = store.get_run(run_id)['assignments'][0]
        self.assertEqual(persisted['text'], 'First assignment')
        self.assertEqual(persisted['revision'], 1)
        assignment_id = persisted['id']
        self.assertEqual(created['team']['assignments'][0]['id'], assignment_id)

        status, failed = self.request('POST', '/v1/teams/' + run_id + '/assignments', {
            'participantId': 'codex', 'assignment': 'Should not replace',
            'dependencies': [assignment_id],
        })
        self.assertEqual(status, 400)
        self.assertEqual(failed['error'], 'invalid_dependencies')
        unchanged = store.get_run(run_id)['assignments'][0]
        self.assertEqual(unchanged['id'], assignment_id)
        self.assertEqual(unchanged['revision'], 1)
        self.assertEqual(unchanged['text'], 'First assignment')

    def test_owner_team_phase_approval_close_and_reopen(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Phase transitions', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        run_id = run['id']
        phase_url = '/v1/teams/' + run_id + '/phase'
        status, _ = self.request('POST', phase_url, {'phase': 'build'})
        self.assertEqual(status, 409)
        current = store.get_run(run_id)
        self.assertEqual(current['phase'], 'exploration')
        self.assertFalse(current['approved'])

        status, _ = self.request('POST', phase_url, {
            'phase': 'specification', 'spec': 'Approved specification', 'approved': True,
        })
        self.assertEqual(status, 200)
        current = store.get_run(run_id)
        self.assertEqual(current['phase'], 'specification')
        self.assertEqual(current['spec'], 'Approved specification')
        self.assertTrue(current['approved'])

        self.assertEqual(self.request('POST', phase_url, {'phase': 'build'})[0], 200)
        self.assertEqual(store.get_run(run_id)['phase'], 'build')
        self.assertEqual(self.request('POST', '/v1/teams/' + run_id + '/close', {
            'summary': 'Build complete',
        })[0], 200)
        closed = store.get_run(run_id)
        self.assertEqual(closed['phase'], 'complete')
        self.assertTrue(closed['closed'])

        self.assertEqual(self.request('POST', '/v1/teams/' + run_id + '/reopen', {
            'phase': 'review', 'summary': 'Follow-up review',
        })[0], 200)
        reopened = store.get_run(run_id)
        self.assertEqual(reopened['phase'], 'review')
        self.assertFalse(reopened['closed'])

    def test_team_research_and_review_require_and_apply_readonly_profile(self):
        self.assertEqual(self.request('POST', '/v1/tasks', {'agentId': 'readonly', 'input': 'x', 'readOnly': True})[0], 400)
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        for purpose in ('research', 'review'):
            for agent in ('echo', 'http', 'sandboxed', 'readonly', 'readonly-command'):
                with self.subTest(purpose=purpose, agent=agent):
                    run = store.create_run('Read-only dispatch', 'lead', [{'id': 'worker', 'agentId': agent}])
                    run_id = run['id']
                    if purpose == 'review':
                        store.set_phase(run_id, 'lead', 'review')
                    assignment = store.assign(run_id, 'lead', 'worker', 'Inspect', purpose=purpose)
                    status, result = self.request('POST', '/v1/teams/' + run_id + '/dispatch',
                                                  {'assignmentId': assignment, 'requestId': 'request'})
                    if agent not in ('readonly', 'readonly-command'):
                        self.assertEqual(status, 400, result)
                        self.assertEqual(result['error'], 'read_only_unsupported')
                        self.assertEqual(store.list_attempts(run_id), [])
                        continue
                    self.assertEqual(status, 202, result)
                    task_id = result['attempt']['task_id']
                    task = self.wait({'id': task_id})
                    self.assertEqual(task['status'], 'completed', task)
                    self.assertEqual(task['readOnly'], True)
                    if agent == 'readonly':
                        self.assertEqual(json.loads(task['output']), ['--read-only'])
                    else:
                        self.assertTrue(task['output'].startswith('--read-only -- '), task)

    def test_native_team_dispatch_approval_and_request_replay(self):
        self.init_dispatch_repo()
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Dispatch', 'lead', [{'id': 'codex', 'agentId': 'team-worker'}])
        run_id = run['id']
        base = '/v1/teams/' + run_id
        assignment_id = store.assign(run_id, 'lead', 'codex', 'echo this assignment')

        status, blocked = self.request('POST', base + '/dispatch', {
            'assignmentId': assignment_id, 'requestId': 'dispatch-replay'})
        self.assertEqual(status, 409, blocked)
        self.assertEqual(blocked['error'], 'phase_gate')
        self.assertEqual(store.list_attempts(run_id), [])
        worktrees = Path(self.env['AGENT_RELAY_STATE_DIR']) / 'worktrees'
        self.assertFalse(worktrees.exists() and any(worktrees.iterdir()))

        store.set_phase(run_id, 'lead', 'specification', 'Approved spec', approved=True)
        store.set_phase(run_id, 'lead', 'build')
        no_provenance = self.request('POST', base + '/dispatch', {
            'assignmentId': assignment_id, 'requestId': 'dispatch-missing-provenance'})
        self.assertEqual(no_provenance[0], 400, no_provenance)
        self.assertEqual(no_provenance[1]['error'], 'worktree_required')
        outside = Path(self.tmp.name) / 'outside-repo'
        subprocess.run(['git', 'clone', '--quiet', '--local', str(self.source_repo), str(outside)], check=True)
        branch_before = subprocess.check_output(['git', '-C', str(outside), 'branch', '--list'], text=True)
        worktrees_before = subprocess.check_output(['git', '-C', str(outside), 'worktree', 'list', '--porcelain'], text=True)
        disallowed = self.request('POST', base + '/dispatch', {
            'assignmentId': assignment_id, 'requestId': 'dispatch-disallowed-root',
            'sourceRepo': str(outside), 'baseCommit': self.source_commit})
        self.assertEqual(disallowed[0], 403, disallowed)
        self.assertEqual(disallowed[1]['error'], 'source_repo_not_allowed')
        self.assertEqual(subprocess.check_output(['git', '-C', str(outside), 'branch', '--list'], text=True), branch_before)
        self.assertEqual(subprocess.check_output(['git', '-C', str(outside), 'worktree', 'list', '--porcelain'], text=True), worktrees_before)
        self.assertEqual(store.list_attempts(run_id), [])
        body = {'assignmentId': assignment_id, 'requestId': 'dispatch-replay',
                'sourceRepo': str(self.source_repo), 'baseCommit': self.source_commit}
        status, dispatched = self.request('POST', base + '/dispatch', body)
        self.assertIn(status, (200, 202), dispatched)
        attempt_id = dispatched['attempt']['id']
        status, replay = self.request('POST', base + '/dispatch', body)
        self.assertIn(status, (200, 202), replay)
        self.assertEqual(replay['attempt']['id'], attempt_id)

        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            status, attempts = self.request('GET', base + '/attempts')
            self.assertEqual(status, 200)
            matching = [item for item in attempts['attempts'] if item['id'] == attempt_id]
            if matching and matching[0]['status'] in ('completed', 'failed', 'cancelled', 'timed_out'):
                break
            time.sleep(.05)
        self.assertEqual(len(matching), 1, attempts)
        self.assertEqual(matching[0]['status'], 'completed', matching[0].get('result'))
        result = matching[0]['result']
        output = json.loads(result['output'])
        self.assertEqual(output['ownTeamStatus'], 200)
        self.assertTrue(output['participantMatches'])
        self.assertIn(output['taskSubmitStatus'], (401, 403))
        from team_worktrees import _owned_path
        expected_cwd = _owned_path(Path(self.env['AGENT_RELAY_STATE_DIR']), run_id, 'codex').resolve()
        worker_cwd = Path(output['cwd']).resolve()
        self.assertEqual(worker_cwd, expected_cwd)
        self.assertEqual(subprocess.check_output(['git', '-C', str(self.source_repo), 'rev-parse', 'HEAD'], text=True).strip(), self.source_commit)
        self.assertEqual(replay['attempt']['id'], attempt_id)
        linked_worktrees = subprocess.check_output(
            ['git', '-C', str(self.source_repo), 'worktree', 'list', '--porcelain'], text=True)
        self.assertEqual(sum(line.startswith('worktree ') for line in linked_worktrees.splitlines()), 2,
                         linked_worktrees)
        python_attempts = store.list_attempts(run_id)
        self.assertEqual(len(python_attempts), 1, python_attempts)
        self.assertEqual(python_attempts[0]['id'], attempt_id)

    def test_owner_inspects_checkpoint_without_changing_assignment(self):
        self.init_dispatch_repo()
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Checkpoint', 'lead', [{'id': 'codex', 'agentId': 'team-worker'}])
        run_id = run['id']
        assignment_id = store.assign(run_id, 'lead', 'codex', 'edit')
        store.set_phase(run_id, 'lead', 'specification', 'Approved', approved=True)
        store.set_phase(run_id, 'lead', 'build')
        path = '/v1/teams/' + run_id
        status, dispatched = self.request('POST', path + '/dispatch', {
            'assignmentId': assignment_id, 'requestId': 'inspect',
            'sourceRepo': str(self.source_repo), 'baseCommit': self.source_commit})
        self.assertIn(status, (200, 202), dispatched)
        before = store.get_run(run_id)
        checkpoint = path + '/checkpoint'
        self.assertEqual(self.request('POST', checkpoint, {}, token=None)[0], 401)
        self.assertEqual(self.request('POST', checkpoint, {}, token='wrong')[0], 403)
        self.assertEqual(self.request('GET', checkpoint)[0], 405)
        status, result = self.request('POST', path + '/checkpoint', {'assignmentId': assignment_id})
        self.assertEqual(status, 200, result)
        self.assertEqual(result['checkpoint']['commit'], self.source_commit)
        self.assertEqual(result['checkpoint']['unsafe'], [])
        self.assertEqual(store.get_run(run_id)['assignments'], before['assignments'])
        self.assertEqual(self.request('POST', path + '/checkpoint', {'assignmentId': 'missing'})[0], 404)

    def test_native_team_dispatch_applies_source_workspace_policy(self):
        self.init_dispatch_repo()
        script = ("import delegation_preferences as p; "
                  "p.set_policy({'timeoutMs': 200}, workspace=" + repr(str(self.source_repo)) + ")")
        env = dict(self.env, PYTHONPATH=str(ROOT / 'src'))
        subprocess.run([sys.executable, '-c', script], env=env, check=True)
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Scoped dispatch', 'lead', [{'id': 'codex', 'agentId': 'slow-team-worker'}])
        run_id = run['id']
        assignment = store.assign(run_id, 'lead', 'codex', 'take a long time')
        store.set_phase(run_id, 'lead', 'specification', 'Approved', approved=True)
        store.set_phase(run_id, 'lead', 'build')
        status, dispatched = self.request('POST', '/v1/teams/' + run_id + '/dispatch', {
            'assignmentId': assignment, 'sourceRepo': str(self.source_repo), 'baseCommit': self.source_commit})
        self.assertEqual(status, 202, dispatched)
        task = self.request('GET', '/v1/tasks/' + dispatched['attempt']['task_id'])[1]
        self.assertEqual(task['timeoutMs'], 200)
        self.assertNotEqual(Path(task['cwd']).resolve(), self.source_repo.resolve())
        self.assertEqual(self.wait(task)['status'], 'timed_out')

    def test_running_team_token_stays_revoked_after_reopen(self):
        self.init_dispatch_repo()
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Revoke running worker', 'lead', [
            {'id': 'codex', 'agentId': 'slow-team-worker'}])
        run_id = run['id']
        assignment = store.assign(run_id, 'lead', 'codex', 'take a long time')
        store.set_phase(run_id, 'lead', 'specification', 'Approved', approved=True)
        store.set_phase(run_id, 'lead', 'build')
        path = '/v1/teams/' + run_id
        status, result = self.request('POST', path + '/dispatch', {
            'assignmentId': assignment, 'sourceRepo': str(self.source_repo),
            'baseCommit': self.source_commit})
        self.assertIn(status, (200, 202), result)
        deadline = time.monotonic() + 5
        while not self.team_token_file.exists() and time.monotonic() < deadline:
            time.sleep(.05)
        self.assertTrue(self.team_token_file.exists(), 'worker did not start')
        token = self.team_token_file.read_text()
        self.assertEqual(self.request('GET', path, token=token)[0], 200)
        self.assertEqual(self.request('POST', path + '/close', {'summary': 'Done'})[0], 200)
        self.assertIn(self.request('GET', path, token=token)[0], (401, 403))
        self.assertEqual(self.request('POST', path + '/reopen', {'phase': 'review'})[0], 200)
        self.assertIn(self.request('GET', path, token=token)[0], (401, 403))
        self.assertEqual(self.request('GET', path)[0], 200)

    def test_resume_after_restart_rolls_back_rejected_admission(self):
        self.init_dispatch_repo()
        (self.source_repo / '.git' / 'info' / 'exclude').write_text('ignored\n')
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Resume', 'lead', [{'id': 'codex', 'agentId': 'slow-team-worker'}])
        run_id = run['id']
        assignment = store.assign(run_id, 'lead', 'codex', 'edit')
        store.set_phase(run_id, 'lead', 'specification', 'Approved', approved=True)
        store.set_phase(run_id, 'lead', 'build')
        path = '/v1/teams/' + run_id
        status, result = self.request('POST', path + '/dispatch', {
            'assignmentId': assignment, 'sourceRepo': str(self.source_repo),
            'baseCommit': self.source_commit})
        self.assertIn(status, (200, 202), result)
        prior = result['attempt']['id']
        from team_worktrees import _owned_path
        tree = _owned_path(Path(self.tmp.name), run_id, 'codex')
        (tree / 'change').write_text('checkpoint')
        subprocess.run(['git', '-C', str(tree), 'add', 'change'], check=True)
        subprocess.run(['git', '-C', str(tree), 'commit', '-qm', 'checkpoint'], check=True)
        checkpoint = subprocess.check_output(['git', '-C', str(tree), 'rev-parse', 'HEAD'], text=True).strip()
        self.stop()
        agents_path = Path(self.env['AGENT_RELAY_AGENTS_FILE'])
        agents = json.loads(agents_path.read_text())
        next(a for a in agents['agents'] if a['id'] == 'slow')['args'] = ['-c', 'sleep 30; echo "$0"']
        agents_path.write_text(json.dumps(agents))
        self.env['AGENT_RELAY_MAX_TASKS'] = '1'
        self.start()
        self.assertEqual(store.list_attempts(run_id)[0]['status'], 'interrupted')
        (tree / '.env').write_text('synthetic')
        subprocess.run(['git', '-C', str(tree), 'add', '.env'], check=True)
        subprocess.run(['git', '-C', str(tree), 'commit', '-qm', 'unsafe'], check=True)
        status, unsafe = self.request('POST', path + '/resume', {'assignmentId': assignment})
        self.assertEqual((status, unsafe['error']), (409, 'checkpoint_unsafe'))
        self.assertEqual(store.get_run(run_id)['assignments'][0]['revision'], 1)
        subprocess.run(['git', '-C', str(tree), 'reset', '--hard', '-q', checkpoint], check=True)
        occupying = self.submit('slow')
        status, refused = self.request('POST', path + '/resume', {'assignmentId': assignment})
        self.assertEqual((status, refused['error']), (429, 'queue_full'))
        view = store.get_run(run_id)
        self.assertEqual(view['assignments'][0]['revision'], 1)
        self.assertEqual([a['id'] for a in store.list_attempts(run_id)], [prior])
        self.assertFalse(any(e['kind'] == 'resumed' for e in view['events']))
        orphan = _owned_path(Path(self.tmp.name), run_id, 'codex', revision=2)
        (orphan / 'ignored').write_text('unexpected')
        status, refused = self.request('POST', path + '/resume', {'assignmentId': assignment})
        self.assertEqual((status, refused['error']), (400, 'worktree_error'))
        self.assertEqual(store.get_run(run_id)['assignments'][0]['revision'], 1)
        (orphan / 'ignored').unlink()
        self.assertEqual(self.request('POST', '/v1/tasks/' + occupying['id'] + '/cancel', {})[0], 200)
        self.wait(occupying)
        status, resumed = self.request('POST', path + '/resume', {'assignmentId': assignment})
        self.assertEqual(status, 202, resumed)
        self.assertEqual(resumed['checkpoint'], checkpoint)
        self.assertEqual(resumed['priorAttempt'], prior)
        self.assertEqual(resumed['revision'], 2)
        self.assertNotEqual(resumed['attempt']['id'], prior)
        self.assertEqual(self.request('POST', path + '/resume', {'assignmentId': assignment})[1]['error'], 'resume_not_interrupted')
        self.assertEqual(len(store.list_attempts(run_id)), 2)

    def _auto_resume_fixture(self, objective):
        self.init_dispatch_repo()
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run(objective, 'lead', [{'id': 'codex', 'agentId': 'slow-team-worker'}],
                               limits={'auto_resume': True})
        run_id = run['id']
        assignment = store.assign(run_id, 'lead', 'codex', 'edit')
        store.set_phase(run_id, 'lead', 'specification', 'Approved', approved=True)
        store.set_phase(run_id, 'lead', 'build')
        path = '/v1/teams/' + run_id
        status, dispatched = self.request('POST', path + '/dispatch', {
            'assignmentId': assignment, 'sourceRepo': str(self.source_repo),
            'baseCommit': self.source_commit})
        self.assertEqual(status, 202, dispatched)
        from team_worktrees import _owned_path
        tree = _owned_path(Path(self.tmp.name), run_id, 'codex')
        (tree / 'checkpoint').write_text('checkpoint')
        subprocess.run(['git', '-C', str(tree), 'add', 'checkpoint'], check=True)
        subprocess.run(['git', '-C', str(tree), 'commit', '-qm', 'checkpoint'], check=True)
        self.stop()
        return store, run_id, assignment, path, dispatched['attempt']['id'], tree

    def test_auto_resume_restarts_interrupted_native_attempt(self):
        store, run_id, assignment, path, prior, tree = self._auto_resume_fixture('Auto resume')
        agents_path = Path(self.env['AGENT_RELAY_AGENTS_FILE'])
        agents = json.loads(agents_path.read_text())
        next(a for a in agents['agents'] if a['id'] == 'slow-team-worker')['args'] = [
            '-c', 'echo resumed']
        agents_path.write_text(json.dumps(agents))
        self.start()
        attempts = store.list_attempts(run_id)
        self.assertEqual(len(attempts), 2, attempts)
        resumed = next(a for a in attempts if a['assignment_revision'] == 2)
        original = next(a for a in attempts if a['id'] == prior)
        self.assertIsNotNone(resumed['task_id'], resumed)
        self.assertEqual(original['status'], 'interrupted')
        self.assertTrue(any(e['kind'] == 'resumed' for e in store.get_run(run_id)['events']))

    def test_auto_resume_permanent_block_is_recorded_once_across_restarts(self):
        store, run_id, assignment, path, prior, tree = self._auto_resume_fixture('Blocked auto resume')
        (tree / '.env').write_text('unsafe')
        subprocess.run(['git', '-C', str(tree), 'add', '.env'], check=True)
        subprocess.run(['git', '-C', str(tree), 'commit', '-qm', 'unsafe'], check=True)
        self.start()
        view = store.get_run(run_id)
        blocks = [e for e in view['events'] if e['kind'] == 'resume_blocked']
        self.assertEqual(len(blocks), 1, blocks)
        self.assertEqual(json.loads(blocks[0]['body']), {
            'priorAttemptId': prior, 'reason': 'checkpoint_unsafe'})
        self.assertEqual(store.get_run(run_id)['assignments'][0]['revision'], 1)
        self.stop()
        self.start()
        blocks = [e for e in store.get_run(run_id)['events'] if e['kind'] == 'resume_blocked']
        self.assertEqual(len(blocks), 1, blocks)
        self.assertEqual(store.get_run(run_id)['assignments'][0]['revision'], 1)

    def test_auto_resume_skips_interrupted_non_native_attempt(self):
        store, run_id, assignment, path, prior, tree = self._auto_resume_fixture('Non-native auto resume')
        with sqlite3.connect(Path(self.tmp.name) / 'teams.sqlite3') as db:
            db.execute("UPDATE attempts SET status='interrupted' WHERE id=?", (prior,))
            db.execute('DELETE FROM native_attempt_owners WHERE attempt_id=?', (prior,))
        self.start()
        self.assertEqual(len(store.list_attempts(run_id)), 1)
        self.assertEqual(store.list_attempts(run_id)[0]['status'], 'interrupted')
        self.assertFalse(any(e['kind'] in ('resumed', 'resume_blocked')
                             for e in store.get_run(run_id)['events']))

    def test_native_team_attempt_survives_restart_and_replay(self):
        self.init_dispatch_repo()
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Restart dispatch', 'lead', [{'id': 'codex', 'agentId': 'slow-team-worker'}])
        run_id = run['id']
        assignment_id = store.assign(run_id, 'lead', 'codex', 'take a long time')
        store.set_phase(run_id, 'lead', 'specification', 'Approved', approved=True)
        store.set_phase(run_id, 'lead', 'build')
        path = '/v1/teams/' + run_id
        body = {'assignmentId': assignment_id, 'requestId': 'restart-stable-request',
                'sourceRepo': str(self.source_repo), 'baseCommit': self.source_commit}
        status, dispatched = self.request('POST', path + '/dispatch', body)
        self.assertIn(status, (200, 202), dispatched)
        attempt_id = dispatched['attempt']['id']
        deadline = time.monotonic() + 5
        current = []
        while time.monotonic() < deadline:
            current = store.list_attempts(run_id)
            if current and current[0]['status'] == 'running':
                break
            time.sleep(.05)
        self.assertTrue(current, 'dispatch did not create an attempt')
        self.stop()
        self.start()

        status, attempts = self.request('GET', path + '/attempts')
        self.assertEqual(status, 200)
        matching = [item for item in attempts['attempts'] if item['id'] == attempt_id]
        self.assertEqual(len(matching), 1, attempts)
        self.assertEqual(matching[0]['status'], 'interrupted', matching[0])
        status, replay = self.request('POST', path + '/dispatch', body)
        self.assertEqual(status, 200, replay)
        self.assertEqual(replay['attempt']['id'], attempt_id)
        status, attempts = self.request('GET', path + '/attempts')
        self.assertEqual(status, 200)
        self.assertEqual([item['id'] for item in attempts['attempts']], [attempt_id])
        self.assertEqual(len(store.list_attempts(run_id)), 1)

    def test_owner_team_summary_artifact_question_and_conclusion(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Owner records', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        run_id = run['id']
        base = '/v1/teams/' + run_id
        self.assertEqual(self.request('POST', base + '/summary', {
            'summary': 'Current summary',
        })[0], 200)
        artifact_status, _ = self.request('POST', base + '/artifacts', {
            'kind': 'document', 'title': 'Design', 'uri': 'file:///design.md',
        })
        self.assertEqual(artifact_status, 200)
        question_status, _ = self.request('POST', base + '/questions', {
            'question': 'Which platform should we target?',
        })
        self.assertEqual(question_status, 200)
        view = store.main_view(run_id)
        question = next(item for item in view['questions'] if item['pending'])
        self.assertEqual(view['summary']['text'], 'Current summary')
        self.assertEqual(view['artifacts'][0]['title'], 'Design')
        self.assertEqual(question['body'], 'Which platform should we target?')

        answer_status, _ = self.request('POST', base + '/questions/' + question['id'], {
            'answer': 'Linux',
        })
        self.assertEqual(answer_status, 200)
        answered = store.main_view(run_id)
        self.assertFalse(any(item['pending'] for item in answered['questions']))
        self.assertTrue(any(event['kind'] == 'user_answer' and event['body'] == 'Linux'
                            for event in answered['events']))

        _, message = self.request('POST', base + '/messages', {
            'recipientId': 'codex', 'body': 'Please review the design',
        })
        thread_id = store.list_inbox(run_id, 'codex', unread_only=True)[0]['id']
        conclusion_status, _ = self.request('POST', base + '/conclusions', {
            'threadId': thread_id, 'summary': 'Design reviewed',
            'rationale': 'It meets the requirements', 'action': 'proceed',
        })
        self.assertEqual(conclusion_status, 200)
        conclusion = next(event for event in store.main_view(run_id)['events']
                          if event['kind'] == 'conclusion')
        self.assertEqual(conclusion['thread_id'], thread_id)
        self.assertEqual(json.loads(conclusion['body'])['summary'], 'Design reviewed')

    def test_owner_team_history_export_and_attempts(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('History export', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        run_id = run['id']
        store.set_phase(run_id, 'lead', 'specification', 'Persisted spec', approved=True)
        external = Path(self.tmp.name) / 'outside-history'
        external.mkdir()
        history_repo = Path(self.tmp.name) / 'team-history'
        history_repo.symlink_to(external, target_is_directory=True)
        status, rejected = self.request('POST', '/v1/teams/' + run_id + '/history', {})
        self.assertEqual(status, 500)
        self.assertEqual(rejected['error'], 'history_export_failed')
        self.assertEqual(list(external.iterdir()), [])

        history_repo.unlink()
        status, first = self.request('POST', '/v1/teams/' + run_id + '/history', {})
        self.assertEqual(status, 200, first)
        self.assertTrue(first['changed'])
        self.assertEqual(first['paths'], ['runs/' + run_id + '/run.json',
                                          'runs/' + run_id + '/specification.md'])
        exported = team_history._records(store.get_run(run_id))
        for relative, expected_bytes in exported.items():
            self.assertEqual((history_repo / relative).read_bytes(), expected_bytes)

        unrelated = history_repo / 'unrelated.txt'
        unrelated.write_text('must not be committed')
        subprocess.run(['git', '-C', str(history_repo), 'add', '--', 'unrelated.txt'], check=True)
        status, refused = self.request('POST', '/v1/teams/' + run_id + '/history', {})
        self.assertEqual(status, 500)
        self.assertEqual(refused['error'], 'history_export_failed')
        subprocess.run(['git', '-C', str(history_repo), 'reset', '--quiet', '--', 'unrelated.txt'], check=True)
        unrelated.unlink()

        status, second = self.request('POST', '/v1/teams/' + run_id + '/history', {})
        self.assertEqual(status, 200, second)
        self.assertFalse(second['changed'])
        self.assertEqual(second['commit'], first['commit'])

        status, attempts = self.request('GET', '/v1/teams/' + run_id + '/attempts')
        self.assertEqual(status, 200)
        self.assertEqual(attempts, {'attempts': store.main_view(run_id)['attempts']})

    def test_native_mcp_owner_team_create_assign_and_get(self):
        def call(name, arguments, env=None):
            request = {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call',
                       'params': {'name': name, 'arguments': arguments}}
            result = subprocess.run([str(BIN), 'mcp'], input=json.dumps(request) + '\n',
                                    text=True, capture_output=True, env=env or self.env,
                                    timeout=10, check=True)
            response = json.loads(result.stdout.splitlines()[0])
            self.assertNotIn('error', response, response)
            return response['result']

        created = call('create_team', {'objective': 'Via native MCP',
                                       'participants': [{'id': 'codex', 'agentId': 'echo'}]})
        payload = json.loads(created['content'][0]['text'])
        team_id = payload['team']['id']
        assigned = call('assign_team_work', {'teamId': team_id, 'participantId': 'codex',
                                             'assignment': 'MCP assignment'})
        assigned_payload = json.loads(assigned['content'][0]['text'])
        self.assertEqual(assigned_payload['team']['assignments'][0]['text'], 'MCP assignment')
        fetched = call('get_team', {'teamId': team_id})
        fetched_payload = json.loads(fetched['content'][0]['text'])
        self.assertEqual(fetched_payload['team']['id'], team_id)
        self.assertEqual(fetched_payload['team']['assignments'][0]['id'],
                         assigned_payload['team']['assignments'][0]['id'])

    def test_team_participant_credentials_scope_rotation_and_revocation(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Credential scope', 'lead', [
            {'id': 'codex', 'agentId': 'echo'}, {'id': 'hidden', 'agentId': 'echo'},
        ])
        other = store.create_run('Other team', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        run_id, other_id = run['id'], other['id']
        store.assign(run_id, 'lead', 'codex', 'Codex private assignment')
        store.assign(run_id, 'lead', 'hidden', 'Hidden private assignment')
        store.post_message(run_id, 'lead', 'hidden', 'Hidden private message')
        path = '/v1/teams/' + run_id
        status, minted = self.request('POST', path + '/credentials', {'participantId': 'codex'})
        self.assertEqual(status, 201, minted)
        old_token = minted['token']
        self.assertEqual(self.request('POST', path + '/checkpoint', {}, token=old_token)[0], 403)
        status, view = self.request('GET', path, token=old_token)
        self.assertEqual(status, 200)
        serialized = json.dumps(view)
        self.assertIn('Codex private assignment', serialized)
        self.assertNotIn('Hidden private assignment', serialized)
        self.assertNotIn('Hidden private message', serialized)
        self.assertEqual(self.request('GET', '/v1/teams', token=old_token)[0], 403)
        self.assertEqual(self.request('GET', '/v1/teams/' + other_id, token=old_token)[0], 403)

        status, rotated = self.request('POST', path + '/credentials', {'participantId': 'codex'})
        self.assertEqual(status, 201)
        new_token = rotated['token']
        self.assertNotEqual(old_token, new_token)
        self.assertIn(self.request('GET', path, token=old_token)[0], (401, 403))
        self.assertEqual(self.request('GET', path, token=new_token)[0], 200)

        self.assertEqual(self.request('POST', path + '/close', {'summary': 'Done'})[0], 200)
        self.assertEqual(self.request('POST', path + '/reopen', {'phase': 'review'})[0], 200)
        self.assertIn(self.request('GET', path, token=new_token)[0], (401, 403))

    def test_participant_inbox_ack_and_message_scope(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Participant routes', 'lead', [
            {'id': 'codex', 'agentId': 'echo'}, {'id': 'hidden', 'agentId': 'echo'},
        ])
        run_id = run['id']
        owner_path = '/v1/teams/' + run_id
        own_thread = store.post_message(run_id, 'lead', 'codex', 'Private to codex')
        other_thread = store.post_message(run_id, 'lead', 'hidden', 'Private to hidden')
        status, credential = self.request('POST', owner_path + '/credentials', {
            'participantId': 'codex',
        })
        self.assertEqual(status, 201)
        token = credential['token']
        status, inbox = self.request('GET', owner_path + '/inbox', token=token)
        self.assertEqual(status, 200)
        self.assertEqual([event['id'] for event in inbox['events']], [own_thread])
        self.assertNotIn('Private to hidden', json.dumps(inbox))

        status, ack = self.request('POST', owner_path + '/ack', {'eventId': own_thread}, token=token)
        self.assertEqual(status, 200)
        self.assertEqual(ack['eventId'], own_thread)
        self.assertEqual(self.request('POST', owner_path + '/ack', {'eventId': other_thread}, token=token)[0], 404)

        status, sent = self.request('POST', owner_path + '/messages', {
            'actor': 'hidden', 'recipientId': 'lead', 'body': 'Codex response',
            'threadId': own_thread,
        }, token=token)
        self.assertEqual(status, 200, sent)
        recorded = next(event for event in store.get_run(run_id)['events']
                        if event['body'] == 'Codex response')
        self.assertEqual(recorded['actor'], 'codex')
        self.assertEqual(recorded['thread_id'], own_thread)
        self.assertEqual(self.request('POST', owner_path + '/messages', {
            'recipientId': 'lead', 'body': 'Unauthorized private reply',
            'threadId': other_thread,
        }, token=token)[0], 403)
        scoped = self.request('GET', owner_path, token=token)[1]['team']
        self.assertNotIn('Private to hidden', json.dumps(scoped))
        self.assertNotIn('Unauthorized private reply', json.dumps(scoped))

    def test_participant_new_thread_requires_own_assignment(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        run = store.create_run('Assignment scope', 'owner', [
            {'id': 'lead', 'agentId': 'echo'}, {'id': 'peer', 'agentId': 'echo'},
        ])
        run_id = run['id']
        own = store.assign(run_id, 'owner', 'lead', 'Own assignment')
        peer = store.assign(run_id, 'owner', 'peer', 'Peer secret assignment')
        store.post_message(run_id, 'owner', 'peer', 'Peer secret message')
        path = '/v1/teams/' + run_id
        status, credential = self.request('POST', path + '/credentials', {'participantId': 'lead'})
        self.assertEqual(status, 201)
        token = credential['token']
        body = {'recipientId': 'owner', 'body': 'New thread'}
        self.assertEqual(self.request('POST', path + '/messages', body, token=token)[0], 403)
        self.assertEqual(self.request('POST', path + '/messages', dict(body, assignmentId=peer), token=token)[0], 403)
        status, sent = self.request('POST', path + '/messages', dict(body, assignmentId=own), token=token)
        self.assertEqual(status, 200, sent)
        self.assertNotIn('Peer secret', json.dumps(sent))

    def test_native_mcp_participant_tool_and_token_scope(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        own = store.create_run('MCP participant', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        other = store.create_run('MCP other team', 'lead', [{'id': 'codex', 'agentId': 'echo'}])
        status, minted = self.request('POST', '/v1/teams/' + own['id'] + '/credentials', {
            'participantId': 'codex',
        })
        self.assertEqual(status, 201)
        participant_env = dict(self.env, AGENT_RELAY_TEAM_TOKEN=minted['token'],
                               AGENT_RELAY_TOKEN=TOKEN)
        requests = [
            {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/list'},
            {'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call',
             'params': {'name': 'get_team', 'arguments': {'teamId': own['id']}}},
            {'jsonrpc': '2.0', 'id': 3, 'method': 'tools/call',
             'params': {'name': 'get_team', 'arguments': {'teamId': other['id']}}},
            {'jsonrpc': '2.0', 'id': 4, 'method': 'tools/call',
             'params': {'name': 'create_team', 'arguments': {
                 'objective': 'Forbidden owner call', 'participants': [{'id': 'codex'}]}}},
            {'jsonrpc': '2.0', 'id': 5, 'method': 'tools/call',
             'params': {'name': 'delegate', 'arguments': {'agentId': 'echo', 'input': 'forbidden task'}}},
        ]
        result = subprocess.run([str(BIN), 'mcp'], input=''.join(json.dumps(item) + '\n' for item in requests),
                                text=True, capture_output=True, env=participant_env, timeout=10, check=True)
        responses = {item['id']: item for item in map(json.loads, result.stdout.splitlines())}
        tools = responses[1]['result']['tools']
        self.assertEqual({tool['name'] for tool in tools}, {
            'get_team', 'get_team_inbox', 'post_team_message', 'ack_team_delivery',
        })
        self.assertNotIn('error', responses[2], responses[2])
        self.assertIn(own['id'], json.dumps(responses[2]))
        self.assertTrue(responses[3].get('error') or responses[3].get('result', {}).get('isError'), responses[3])
        self.assertTrue(responses[4].get('error') or responses[4].get('result', {}).get('isError'), responses[4])
        self.assertTrue(responses[5].get('error') or responses[5].get('result', {}).get('isError'), responses[5])

    def test_cross_runtime_conversation_history(self):
        store = TeamStore(Path(self.tmp.name) / 'teams.sqlite3')
        with patch.object(artifact_store, 'state_dir', return_value=Path(self.env['AGENT_ARTIFACTS_DIR'])):
            artifact_store.publish('<p>review</p>', slug='review')
            comment = artifact_store.add_comment('review', 'Artifact feedback', to=['codex'])
            reply = artifact_store.reply(comment['id'], 'New feedback', author='owner')
            run = store.create_run('Review', 'lead', [{'id': 'codex'}])
            store.post_message(run['id'], 'lead', 'codex', 'Team feedback')
            status, thread = self.request('GET', '/v1/history/conversations?threadId=' + comment['id'])
            self.assertEqual(status, 200, thread)
            self.assertEqual({m['id'] for m in thread['messages']}, {'artifact:review:' + comment['id'], 'artifact:review:' + reply['id']})
            first_page = self.request('GET', '/v1/history/conversations?limit=1')[1]
            from urllib.parse import quote
            second_page = self.request('GET', '/v1/history/conversations?limit=1&cursor=' + quote(first_page['nextCursor']))[1]
            self.assertNotEqual(first_page['messages'][0]['id'], second_page['messages'][0]['id'])

    def test_modern_mcp_skills_embedded_bytes(self):
        def request(ident, method, params=None):
            return {'jsonrpc': '2.0', 'id': ident, 'method': method,
                    'params': {**(params or {}), '_meta': {PREFIX + 'protocolVersion': VERSION,
                               PREFIX + 'clientCapabilities': {'extensions': {EXTENSION: {}}}}}}
        calls = [request(1, 'server/discover'), request(2, 'skills/list')]
        calls += [request(10 + i, 'resources/read', {'uri': URI_ROOT + path}) for i, path in enumerate(FILES)]
        proc = subprocess.run([str(BIN), 'mcp'], input=''.join(json.dumps(c) + '\n' for c in calls),
                              text=True, capture_output=True, env=dict(self.env, AGENT_RELAY_MCP_SKILLS='1'), timeout=10, check=True)
        output = {v['id']: v for v in map(json.loads, proc.stdout.splitlines())}
        self.assertEqual(output[1]['result']['supportedVersions'], [VERSION])
        manifest, = output[2]['result']['skills']
        for i, (path, item) in enumerate(zip(FILES, manifest['resources'])):
            raw = (ROOT / 'skills' / 'agent-relay' / path).read_bytes()
            content, = output[10 + i]['result']['contents']
            self.assertEqual(content['text'].encode(), raw)
            self.assertEqual(item['digest'], 'sha256:' + hashlib.sha256(raw).hexdigest())

    def test_mcp_delegate(self):
        request = {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call',
                   'params': {'name': 'delegate', 'arguments': {'agentId': 'echo', 'input': 'mcp echo', 'waitMs': 5000}}}
        result = subprocess.run([str(BIN), 'mcp'], input=json.dumps(request) + '\n',
                                text=True, capture_output=True, env=self.env, timeout=10, check=True)
        response = json.loads(result.stdout.splitlines()[0])
        self.assertNotIn('error', response)
        self.assertIn('mcp echo', json.dumps(response))


LEGACY_SECRET = 'synthetic-legacy-token-D1-702-marker'
LEGACY_DEFAULT = {'profile': 'medium', 'mode': 'balanced', 'concurrency': 3,
                  'maxTasks': 6, 'maxDepth': 1, 'timeoutMs': 900000,
                  'retries': 1, 'reviewers': 1,
                  'routing': {'light': None, 'scoped': None, 'review': None}}
LEGACY_WORKER = '''import json, os, sys, time
json.load(sys.stdin)
with open(os.environ["RESULT_FILE"], "w") as f:
    json.dump({"token": os.environ.get("AGENT_RELAY_WORKER_TOKEN", ""),
               "parent": os.environ.get("AGENT_RELAY_PARENT_TASK_ID", "")}, f)
time.sleep(30)
print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": "held"}))
'''


class LegacyHomeParity(unittest.TestCase):
    """#702: a disposable legacy home behaves the same in Python and Rust.

    Every case uses a synthetic home under a temp dir and loopback only.
    The synthetic token value must never appear in output or responses.
    Known divergences are asserted as observed: malformed preferences fail
    Rust startup but only fail Python requests, and Python has no token
    uid check (mode plus readability only).
    """

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        # Resolve the /var symlink on macOS: the Rust sqlite open uses NOFOLLOW.
        self.home = Path(self.tmp.name).resolve()
        self.cfg = self.home / '.config' / 'agent-relay'
        self.cfg.mkdir(parents=True)
        self.worker_script = self.home / 'capture-worker.py'
        self.worker_script.write_text(LEGACY_WORKER)
        self.worker_result = self.home / 'worker-result.json'
        self.write_registry()
        self.write_token()
        self._starts = 0
        self._procs = []
        self._output_handles = []
        self.addCleanup(self._stop_all)

    def write_registry(self):
        (self.cfg / 'agents.json').write_text(json.dumps({'agents': [
            {'id': 'lead', 'type': 'stdio', 'command': sys.executable,
             'args': [str(self.worker_script)], 'delegateTo': ['echo'],
             'env': {'RESULT_FILE': str(self.worker_result)}},
            {'id': 'echo', 'command': '/bin/echo'}]}))

    def write_token(self, value=LEGACY_SECRET, mode=0o600, kind='file'):
        token = self.cfg / 'token'
        if token.is_symlink() or token.is_file():
            token.unlink()
        elif token.is_dir():
            token.rmdir()
        real = self.cfg / 'real-token'
        if real.exists() or real.is_symlink():
            real.unlink()
        if kind == 'file':
            token.write_text(value + '\n' if value else '')
            token.chmod(mode)
        elif kind == 'symlink':
            real.write_text(value + '\n')
            real.chmod(0o600)
            token.symlink_to(real)
        elif kind == 'dir':
            token.mkdir()
            token.chmod(mode)
        return token

    def base_env(self):
        env = {k: v for k, v in os.environ.items()
               if not k.startswith(('AGENT_RELAY_', 'A2A_'))}
        env.update(HOME=str(self.home),
                   AGENT_RELAY_TOKEN_FILE=str(self.cfg / 'token'),
                   AGENT_RELAY_AGENTS_FILE=str(self.cfg / 'agents.json'),
                   AGENT_RELAY_PREFERENCES_FILE=str(self.cfg / 'delegation.json'),
                   PYTHONPATH=str(ROOT / 'src'), AGENT_RELAY_PRESSURE_GUARD='0')
        return env

    def start(self, kind):
        self._starts += 1
        label = '%s-%d' % (kind, self._starts)
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
        out_path = self.home / (label + '.out')
        err_path = self.home / (label + '.err')
        out_handle, err_handle = open(out_path, 'w'), open(err_path, 'w')
        env = dict(self.base_env(), AGENT_RELAY_PORT=str(port), A2A_RELAY_PORT=str(port),
                   AGENT_RELAY_STATE_DIR=str(self.home / ('state-' + label)))
        cmd = [str(BIN), 'serve'] if kind == 'rust' else [sys.executable, str(ROOT / 'src' / 'server.py')]
        proc = subprocess.Popen(cmd, env=env, stdout=out_handle, stderr=err_handle, cwd=str(ROOT))
        self._procs.append(proc)
        self._output_handles.extend((out_handle, err_handle))
        handle = {'kind': kind, 'proc': proc, 'port': port, 'out': out_path,
                  'err': err_path, 'handles': (out_handle, err_handle), 'started': False}
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                return handle
            status, _ = self.request(port, 'GET', '/healthz', token=None)
            if status == 200:
                handle['started'] = True
                return handle
            time.sleep(.05)
        self.stop(handle)
        return handle

    def stop(self, handle):
        proc = handle['proc']
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()

    def _stop_all(self):
        for proc in self._procs:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
        for stream in self._output_handles:
            try:
                stream.close()
            except OSError:
                pass

    def output(self, handle):
        self.stop(handle)
        for stream in handle['handles']:
            try:
                stream.close()
            except OSError:
                pass
        return handle['err'].read_text(errors='replace') + handle['out'].read_text(errors='replace')

    def assert_no_secret(self, text, extra=()):
        self.assertNotIn(LEGACY_SECRET, text)
        for value in extra:
            if value:
                self.assertNotIn(value, text)

    def request(self, port, method, path, body=None, token=LEGACY_SECRET):
        headers = {'Content-Type': 'application/json'}
        if token is not None:
            headers['Authorization'] = 'Bearer ' + token
        req = urllib.request.Request('http://127.0.0.1:%d%s' % (port, path),
                                     data=None if body is None else json.dumps(body).encode(),
                                     headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=5) as response:
                return response.status, json.loads(response.read() or b'null')
        except urllib.error.HTTPError as exc:
            raw = exc.read()
            return exc.code, json.loads(raw or b'null')
        except (OSError, urllib.error.URLError):
            return None, None

    def python_prefs(self, script):
        return subprocess.run([sys.executable, '-c', script], env=self.base_env(),
                              capture_output=True, text=True, timeout=15)

    def python_effective(self):
        proc = self.python_prefs('import delegation_preferences as p, json; '
                                  'print(json.dumps(p.effective(), sort_keys=True))')
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return json.loads(proc.stdout)

    def rust_effective(self):
        proc = subprocess.run([str(BIN), 'preferences'], env=self.base_env(),
                              capture_output=True, text=True, timeout=15)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return json.loads(proc.stdout)

    def test_defaults_match_both_runtimes_and_servers_load_legacy_home(self):
        self.assertEqual(self.python_effective(), LEGACY_DEFAULT)
        self.assertEqual(self.rust_effective(), LEGACY_DEFAULT)
        for kind in ('python', 'rust'):
            with self.subTest(kind=kind):
                handle = self.start(kind)
                self.assertTrue(handle['started'])
                status, body = self.request(handle['port'], 'GET', '/v1/agents')
                self.assertEqual(status, 200, body)
                self.assertIn('echo', [a['id'] for a in body['agents']])
                for bad_token in (None, 'wrong-token'):
                    status, refused = self.request(handle['port'], 'GET', '/v1/agents', token=bad_token)
                    self.assertEqual(status, 401, refused)
                    self.assert_no_secret(json.dumps(refused))
                self.assert_no_secret(self.output(handle))

    def test_explicit_override_survives_restart_in_both_runtimes(self):
        (self.cfg / 'delegation.json').write_text(json.dumps({
            'version': 1, 'revision': 3, 'history': [], 'proposals': [],
            'policies': {'global': {'expiresAt': None, 'changes': {
                'concurrency': 2, 'timeoutMs': 12345, 'routing': {'light': 'echo'}}}}}))
        expected = dict(LEGACY_DEFAULT, concurrency=2, timeoutMs=12345,
                        routing={'light': 'echo', 'scoped': None, 'review': None})
        self.assertEqual(self.python_effective(), expected)
        self.assertEqual(self.rust_effective(), expected)
        for kind in ('python', 'rust'):
            with self.subTest(restart_kind=kind):
                handle = self.start(kind)
                self.assertTrue(handle['started'])
                status, body = self.request(handle['port'], 'GET', '/v1/delegation/policy')
                self.assertEqual(status, 200, body)
                self.assertEqual(body['policy']['concurrency'], 2)
                self.assertEqual(body['policy']['timeoutMs'], 12345)
                self.assertEqual(body['policy']['routing']['light'], 'echo')
                self.assert_no_secret(json.dumps(body))
                self.assert_no_secret(self.output(handle))
        # Python rewrites the file; fresh Rust and Python readers see it.
        proc = self.python_prefs("import delegation_preferences as p; "
                                  "p.set_policy({'concurrency': 4})")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.python_effective()['concurrency'], 4)
        self.assertEqual(self.rust_effective()['concurrency'], 4)
        # Rust records a proposal; Python approves it; both readers see it.
        handle = self.start('rust')
        self.assertTrue(handle['started'])
        status, proposal = self.request(handle['port'], 'POST', '/v1/delegation/proposals',
                                         {'changes': {'timeoutMs': 23456}, 'reason': 'parity test'})
        self.assertEqual(status, 201, proposal)
        self.assert_no_secret(self.output(handle))
        proc = self.python_prefs('import delegation_preferences as p; p.approve(%r)' % proposal['id'])
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.rust_effective()['timeoutMs'], 23456)
        self.assertEqual(self.python_effective()['timeoutMs'], 23456)
        handle = self.start('python')
        self.assertTrue(handle['started'])
        status, body = self.request(handle['port'], 'GET', '/v1/delegation/policy')
        self.assertEqual((status, body['policy']['timeoutMs']), (200, 23456), body)
        self.assert_no_secret(self.output(handle))

    @unittest.skipUnless(os.name == 'posix', 'file modes are POSIX-only')
    def test_token_permission_matrix_both_runtimes(self):
        cases = [
            ('0600 owned token', dict(mode=0o600), True, None),
            ('0644 world-readable', dict(mode=0o644), False,
             {'python': 'accessible to other users', 'rust': 'unsafe relay token file'}),
            ('0640 group-readable', dict(mode=0o640), False,
             {'python': 'accessible to other users', 'rust': 'unsafe relay token file'}),
            ('symlink to 0600 token', dict(kind='symlink'), False,
             {'python': 'is a symlink', 'rust': 'relay token unavailable'}),
            ('directory token path', dict(kind='dir', mode=0o700), False,
             {'python': 'cannot load the API token', 'rust': 'unsafe relay token file'}),
            ('empty token file', dict(value=''), False,
             {'python': 'is empty', 'rust': 'relay token unavailable'}),
        ]
        for label, kwargs, accepted, errors in cases:
            for kind in ('python', 'rust'):
                with self.subTest(case=label, kind=kind):
                    self.write_token(**kwargs)
                    handle = self.start(kind)
                    if accepted:
                        self.assertTrue(handle['started'])
                        status, body = self.request(handle['port'], 'GET', '/v1/agents')
                        self.assertEqual(status, 200, body)
                        self.assert_no_secret(json.dumps(body))
                        self.assert_no_secret(self.output(handle))
                    else:
                        self.assertFalse(handle['started'])
                        self.assertNotEqual(handle['proc'].poll(), None)
                        text = self.output(handle)
                        self.assertIn(errors[kind], text)
                        self.assert_no_secret(text)

    @unittest.skipUnless(os.name == 'posix', 'file ownership is POSIX-only')
    def test_wrong_owner_token_refused(self):
        # Constructing a readable other-owned 0600 file needs root. Without
        # it, an other-owned world-readable system file still exercises the
        # Rust uid check, and both loaders refuse the file.
        token = self.write_token()
        try:
            os.chown(token, 65534 if os.geteuid() != 65534 else 0, -1)
            token_path = str(token)
        except PermissionError:
            candidate = next((p for p in ('/etc/hosts', '/etc/passwd')
                              if os.path.exists(p) and os.stat(p).st_uid != os.geteuid()), None)
            if candidate is None:
                self.skipTest('cannot construct an other-owned token without root')
            token_path = candidate
        for kind in ('python', 'rust'):
            with self.subTest(kind=kind):
                if kind == 'python' and os.geteuid() == 0 and token_path == str(token):
                    continue  # root can read any 0600 file; Python has no uid check
                handle = self.start(kind) if token_path == str(token) else None
                if handle is None:
                    # Restart with the system file as the token file.
                    with socket.socket() as sock:
                        sock.bind(('127.0.0.1', 0))
                        free_port = sock.getsockname()[1]
                    proc_env = dict(self.base_env(), AGENT_RELAY_TOKEN_FILE=token_path,
                                    AGENT_RELAY_PORT=str(free_port), A2A_RELAY_PORT=str(free_port),
                                    AGENT_RELAY_STATE_DIR=str(self.home / ('state-wrong-owner-' + kind)))
                    proc = subprocess.run(
                        [str(BIN), 'serve'] if kind == 'rust'
                        else [sys.executable, str(ROOT / 'src' / 'server.py')],
                        env=proc_env, capture_output=True, text=True, timeout=15)
                    self.assertNotEqual(proc.returncode, 0)
                    self.assert_no_secret(proc.stdout + proc.stderr)
                    continue
                self.assertFalse(handle['started'])
                self.assert_no_secret(self.output(handle))

    def test_worker_context_refused_owner_routes_both_runtimes(self):
        owner_routes = [('GET', '/v1/delegation/history', None),
                        ('POST', '/v1/inbox/peek', {'recipient': 'owner'}),
                        ('GET', '/v1/sessions', None), ('GET', '/v1/workflows', None),
                        ('GET', '/v1/status', None)]
        for kind in ('python', 'rust'):
            with self.subTest(kind=kind):
                if self.worker_result.exists():
                    self.worker_result.unlink()
                handle = self.start(kind)
                self.assertTrue(handle['started'])
                status, task = self.request(handle['port'], 'POST', '/v1/tasks',
                                             {'agentId': 'lead', 'input': 'hold'})
                self.assertEqual(status, 202, task)
                deadline = time.monotonic() + 10
                while time.monotonic() < deadline and not self.worker_result.exists():
                    time.sleep(.05)
                self.assertTrue(self.worker_result.exists(), 'worker credential not captured')
                info = json.loads(self.worker_result.read_text())
                self.assertTrue(info['token'] and info['parent'])
                bodies = []
                for method, path, body in owner_routes:
                    worker_status, worker_body = self.request(
                        handle['port'], method, path, body, token=info['token'])
                    owner_status, owner_body = self.request(handle['port'], method, path, body)
                    self.assertEqual(worker_status, 403, (method, path, worker_body))
                    self.assertEqual(owner_status, 200, (method, path, owner_body))
                    bodies.append((worker_body, owner_body))
                worker_status, _ = self.request(handle['port'], 'GET', '/v1/history/tasks',
                                                 token=info['token'])
                self.assertEqual(worker_status, 403)
                policy_status, policy_body = self.request(
                    handle['port'], 'GET', '/v1/delegation/policy?taskId=' + info['parent'],
                    token=info['token'])
                self.assertEqual(policy_status, 200, policy_body)
                bodies.append(policy_body)
                self.assert_no_secret(json.dumps(bodies), (info['token'],))
                self.request(handle['port'], 'DELETE', '/v1/tasks/' + info['parent'])
                self.assert_no_secret(self.output(handle), (info['token'],))

    def test_malformed_registry_refused_both_runtimes(self):
        cases = [('broken json', '{broken', None),
                 ('agents not an array', '{"agents": {}}', 'config.agents must be an array')]
        for label, content, needle in cases:
            (self.cfg / 'agents.json').write_text(content)
            for kind in ('python', 'rust'):
                with self.subTest(case=label, kind=kind):
                    handle = self.start(kind)
                    self.assertFalse(handle['started'])
                    text = self.output(handle)
                    self.assert_no_secret(text)
                    if needle:
                        self.assertIn(needle, text)
                    elif kind == 'python':
                        self.assertIn('Configuration error', text)
                    else:
                        self.assertIn('error:', text)
        self.write_registry()

    def test_malformed_preferences_refused_both_runtimes(self):
        cases = [('broken json', '{broken', 'invalid delegation preferences file'),
                 ('wrong version', json.dumps({'version': 2, 'revision': 0, 'policies': {},
                                                'history': [], 'proposals': []}),
                  'invalid delegation preferences file'),
                 ('unknown preference', json.dumps({'version': 1, 'revision': 0, 'history': [],
                                                     'proposals': [], 'policies': {'global': {
                                                         'expiresAt': None,
                                                         'changes': {'bogus': 1}}}}),
                  'unknown preference: bogus')]
        for label, content, needle in cases:
            (self.cfg / 'delegation.json').write_text(content)
            with self.subTest(case=label):
                py = self.python_prefs('import delegation_preferences as p; p.effective()')
                self.assertNotEqual(py.returncode, 0)
                self.assertIn(needle, py.stderr)
                self.assert_no_secret(py.stdout + py.stderr)
                rs = subprocess.run([str(BIN), 'preferences'], env=self.base_env(),
                                    capture_output=True, text=True, timeout=15)
                self.assertNotEqual(rs.returncode, 0)
                self.assertIn(needle, rs.stderr)
                self.assert_no_secret(rs.stdout + rs.stderr)
                rust = self.start('rust')
                self.assertFalse(rust['started'])
                rust_text = self.output(rust)
                self.assertIn(needle, rust_text)
                self.assert_no_secret(rust_text)
                python = self.start('python')
                self.assertTrue(python['started'])
                status, body = self.request(python['port'], 'GET', '/v1/delegation/policy')
                self.assertEqual(status, 400, body)
                self.assertIn(needle, json.dumps(body))
                self.assert_no_secret(json.dumps(body))
                self.assert_no_secret(self.output(python))
            (self.cfg / 'delegation.json').unlink()


if __name__ == '__main__':
    unittest.main()
