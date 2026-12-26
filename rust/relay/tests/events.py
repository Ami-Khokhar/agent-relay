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
        self.token_file = root / 'worker.token'
        worker = root / 'hold.py'
        worker.write_text(
            'import json, os, sys, time\n'
            'json.load(sys.stdin)\n'
            'open(os.environ["TOKEN_FILE"], "w").write('
            'os.environ["AGENT_RELAY_WORKER_TOKEN"] + "\\n" + '
            'os.environ["AGENT_RELAY_PARENT_TASK_ID"])\n'
            'time.sleep(20)\n'
            'print(json.dumps({"protocolVersion":"relay.adapter/v1",'
            '"status":"completed","output":"done"}))\n'
        )
        agents.write_text(json.dumps({'agents': [
            {'id': 'echo', 'command': '/bin/echo'},
            {'id': 'hold', 'type': 'stdio', 'command': sys.executable,
             'args': [str(worker)], 'env': {'TOKEN_FILE': str(self.token_file)}},
        ]}))
        sock = socket.socket()
        sock.bind(('127.0.0.1', 0))
        self.port = sock.getsockname()[1]
        sock.close()
        env = dict(os.environ, AGENT_RELAY_STATE_DIR=str(root / 'state'),
                   AGENT_RELAY_TOKEN=TOKEN, AGENT_RELAY_PORT=str(self.port),
                   AGENT_RELAY_AGENTS_FILE=str(agents),
                   AGENT_RELAY_PREFERENCES_FILE=str(root / 'preferences.json'),
                   XDG_STATE_HOME=str(root / 'xdg-state'),
                   XDG_CONFIG_HOME=str(root / 'xdg-config'))
        for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN',
                    'AGENT_RELAY_PARENT_TASK_ID', 'AGENT_RELAY_URL'):
            env.pop(key, None)
        self.env = env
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

    def wait_worker(self, task_id):
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if self.token_file.exists():
                lines = self.token_file.read_text().splitlines()
                if len(lines) >= 2 and lines[1] == task_id:
                    return lines[0]
            time.sleep(0.05)
        self.fail('worker token was not published')

    def wait_status(self, task_id, wanted):
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            status, task = self.request('GET', '/v1/tasks/' + task_id)
            if status == 200 and task.get('status') == wanted:
                return task
            time.sleep(0.05)
        self.fail('task %s did not reach %s' % (task_id, wanted))

    def test_worker_cannot_reserve_runtime_event_id_or_foreign_inbox(self):
        status, victim = self.request('POST', '/v1/tasks', {
            'agentId': 'hold', 'input': 'victim', 'sessionId': 'victim-sess'})
        self.assertEqual(status, 202, victim)
        token = self.wait_worker(victim['id'])
        reserved = self.request('POST', '/v1/events', {
            'kind': 'custom.x', 'eventId': 'task.completed:' + victim['id'],
            'payload': {'n': 1}}, token=token)
        self.assertEqual(reserved[0], 400, reserved)
        self.assertEqual(reserved[1]['error'], 'reserved_event')
        status, other = self.request('POST', '/v1/tasks', {
            'agentId': 'hold', 'input': 'other', 'sessionId': 'other-sess'})
        self.assertEqual(status, 202, other)
        other_token = self.wait_worker(other['id'])
        forged = self.request('POST', '/v1/events', {
            'kind': 'custom.forged', 'payload': {'x': 1},
            'taskId': victim['id']}, token=other_token)
        self.assertEqual(forged[0], 403, forged)
        inbox = self.request('GET', '/v1/events?subscriptionId=auto:' + victim['id'])
        self.assertEqual(inbox[0], 200, inbox)
        self.assertFalse(any(event['kind'] == 'custom.forged' for event in inbox[1]['events']))
        self.request('DELETE', '/v1/tasks/' + victim['id'])
        self.request('DELETE', '/v1/tasks/' + other['id'])
        self.wait_status(victim['id'], 'cancelled')
        done = self.request('GET', '/v1/events?subscriptionId=auto:' + victim['id'])
        self.assertIn('task.cancelled', [event['kind'] for event in done[1]['events']])

    def test_restart_records_interrupted_task_event(self):
        status, task = self.request('POST', '/v1/tasks', {
            'agentId': 'hold', 'input': 'restart', 'sessionId': 'restart-sess'})
        self.assertEqual(status, 202, task)
        self.wait_worker(task['id'])
        self.stop()
        self.proc = subprocess.Popen([str(BIN), 'serve'], env=self.env,
                                     stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            try:
                self.request('GET', '/v1/status')
                break
            except (OSError, urllib.error.URLError, json.JSONDecodeError):
                time.sleep(0.05)
        else:
            self.fail('daemon did not restart')
        inbox = self.request('GET', '/v1/events?subscriptionId=auto:' + task['id'])
        self.assertEqual(inbox[0], 200, inbox)
        self.assertIn('task.interrupted', [event['kind'] for event in inbox[1]['events']])

    def test_terminal_ack_keeps_unread_events_and_workflow_scope(self):
        status, task = self.request('POST', '/v1/tasks', {
            'agentId': 'echo', 'input': 'hello', 'sessionId': 'ack-sess', 'waitMs': 4000})
        self.assertEqual(status, 200, task)
        sub = 'auto:' + task['id']
        inbox = self.request('GET', '/v1/events?subscriptionId=' + sub)
        kinds = [event['kind'] for event in inbox[1]['events']]
        self.assertIn('task.queued', kinds)
        self.assertIn('task.completed', kinds)
        ack = self.request('POST', '/v1/events/ack', {
            'subscriptionId': sub, 'eventId': 'task.completed:' + task['id']})
        self.assertEqual(ack[0], 200, ack)
        again = self.request('GET', '/v1/events?subscriptionId=' + sub)
        self.assertEqual(again[0], 200, again)
        self.assertIn('task.queued', [event['kind'] for event in again[1]['events']])


if __name__ == '__main__':
    unittest.main()
