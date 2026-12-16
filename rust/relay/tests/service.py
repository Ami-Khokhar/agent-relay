#!/usr/bin/env python3
"""Integration tests for the native relay service (build agent-relay first)."""
import json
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
        worker = Path(self.tmp.name) / 'worker.py'
        worker.write_text('''import json, os, sys, time, urllib.request
request = json.load(sys.stdin)
token = os.environ["AGENT_RELAY_WORKER_TOKEN"]
parent = os.environ["AGENT_RELAY_PARENT_TASK_ID"]
body = json.dumps({"agentId": "echo", "input": "child"}).encode()
req = urllib.request.Request(os.environ["RELAY_URL"] + "/v1/tasks", data=body, headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"})
with urllib.request.urlopen(req) as response:
    child = json.load(response)
with open(os.environ["RESULT_FILE"], "w") as f:
    json.dump({"token": token, "parent": parent, "child": child}, f)
print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": request["task"]["input"]}))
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
            {'id': 'echo', 'type': 'command', 'command': '/bin/echo'},
            {'id': 'slow', 'type': 'command', 'command': '/bin/sh',
             'args': ['-c', 'sleep 2; echo "$0"']},
        ]}))
        self.env = dict(os.environ, AGENT_RELAY_STATE_DIR=self.tmp.name,
                        AGENT_RELAY_TOKEN=TOKEN, AGENT_RELAY_PORT=str(self.port),
                        AGENT_RELAY_AGENTS_FILE=str(agents), A2A_AGENTS_FILE=str(agents),
                        AGENT_RELAY_MAX_ACTIVE='1')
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

    def test_mcp_delegate(self):
        request = {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call',
                   'params': {'name': 'delegate', 'arguments': {'agentId': 'echo', 'input': 'mcp echo', 'waitMs': 5000}}}
        result = subprocess.run([str(BIN), 'mcp'], input=json.dumps(request) + '\n',
                                text=True, capture_output=True, env=self.env, timeout=10, check=True)
        response = json.loads(result.stdout.splitlines()[0])
        self.assertNotIn('error', response)
        self.assertIn('mcp echo', json.dumps(response))


if __name__ == '__main__':
    unittest.main()
