#!/usr/bin/env python3
"""Local event and subscription checks against a real native daemon."""
import json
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
TOKEN = 'events-test-token'


class EventServiceTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        root = Path(self.tmp.name)
        agents = root / 'agents.json'
        agents.write_text(json.dumps({'agents': [{'id': 'echo', 'command': '/bin/echo'}]}))
        sock = socket.socket()
        sock.bind(('127.0.0.1', 0))
        self.port = sock.getsockname()[1]
        sock.close()
        env = dict(os.environ, AGENT_RELAY_STATE_DIR=str(root / 'state'),
                   AGENT_RELAY_TOKEN=TOKEN, AGENT_RELAY_PORT=str(self.port),
                   AGENT_RELAY_AGENTS_FILE=str(agents),
                   AGENT_RELAY_PREFERENCES_FILE=str(root / 'preferences.json'))
        for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN',
                    'AGENT_RELAY_PARENT_TASK_ID', 'AGENT_RELAY_URL'):
            env.pop(key, None)
        self.proc = subprocess.Popen([str(BIN), 'serve'], env=env,
                                     stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        self.addCleanup(self.stop)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                self.fail('daemon exited: ' + self.proc.stderr.read().decode())
            try:
                self.request('GET', '/v1/status')
                return
            except (OSError, urllib.error.URLError, json.JSONDecodeError):
                time.sleep(0.05)
        self.fail('daemon did not start')

    def stop(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()
        self.proc.stderr.close()

    def request(self, method, path, body=None, token=TOKEN):
        headers = {'Content-Type': 'application/json'}
        if token is not None:
            headers['Authorization'] = 'Bearer ' + token
        data = None if body is None else json.dumps(body).encode()
        req = urllib.request.Request('http://127.0.0.1:%d%s' % (self.port, path),
                                     data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=5) as response:
                return response.status, json.load(response)
        except urllib.error.HTTPError as exc:
            return exc.code, json.load(exc)

    def test_delegator_is_auto_subscribed_and_runtime_events_are_reserved(self):
        status, task = self.request('POST', '/v1/tasks', {
            'agentId': 'echo', 'input': 'hello', 'sessionId': 'conv-1', 'waitMs': 4000})
        self.assertEqual(status, 200, task)
        self.assertEqual(task['status'], 'completed')
        status, listed = self.request('GET', '/v1/subscriptions')
        self.assertEqual(status, 200, listed)
        auto = [row for row in listed['subscriptions'] if row['subscriptionId'] == 'auto:' + task['id']]
        self.assertEqual(len(auto), 1)
        self.assertEqual(auto[0]['subscriber'], 'conv-1')
        self.assertEqual(auto[0]['lifetime'], 'task')
        status, inbox = self.request('GET', '/v1/events?subscriptionId=auto:' + task['id'])
        self.assertEqual(status, 200, inbox)
        kinds = [event['kind'] for event in inbox['events']]
        self.assertIn('task.completed', kinds)
        self.assertTrue(all('output' not in event and 'input' not in event for event in inbox['events']))
        reserved = self.request('POST', '/v1/events', {'kind': 'task.completed', 'payload': {'x': 1}})
        self.assertEqual(reserved[0], 400)
        self.assertEqual(reserved[1]['error'], 'reserved_event')
        published = self.request('POST', '/v1/events', {
            'kind': 'custom.note', 'payload': {'text': 'keep as data'},
            'sessionId': 'conv-1', 'eventId': 'custom.note:1'})
        self.assertEqual(published[0], 200, published)
        again = self.request('POST', '/v1/events', {
            'kind': 'custom.note', 'payload': {'text': 'keep as data'},
            'sessionId': 'conv-1', 'eventId': 'custom.note:1'})
        self.assertEqual(again[1]['eventId'], 'custom.note:1')

    def test_project_observer_and_session_lease(self):
        status, sub = self.request('POST', '/v1/subscriptions', {
            'scopeKind': 'project', 'scopeId': 'alpha', 'lifetime': 'persistent'})
        self.assertEqual(status, 200, sub)
        self.request('POST', '/v1/events', {
            'kind': 'custom.note', 'payload': {'n': 1}, 'projectId': 'beta'})
        self.request('POST', '/v1/events', {
            'kind': 'custom.note', 'payload': {'n': 2}, 'projectId': 'alpha'})
        status, inbox = self.request('GET', '/v1/events?subscriptionId=' + sub['subscriptionId'])
        self.assertEqual([event['projectId'] for event in inbox['events']], ['alpha'])
        status, lease = self.request('POST', '/v1/subscriptions', {
            'scopeKind': 'session', 'scopeId': 'conv-lease', 'lifetime': 'session',
            'leaseSeconds': 2})
        self.assertEqual(status, 200, lease)
        time.sleep(2.2)
        expired = self.request('GET', '/v1/events?subscriptionId=' + lease['subscriptionId'])
        self.assertEqual(expired, (410, {'error': 'subscription_expired'}))
        denied = self.request('GET', '/v1/events?subscriptionId=' + sub['subscriptionId'], token='wrong')
        self.assertEqual(denied[0], 401)


if __name__ == '__main__':
    unittest.main()
