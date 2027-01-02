#!/usr/bin/env python3
"""Remote task lifecycle across two Relay processes."""
from contextlib import closing
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import sqlite3
import sys
import tempfile
import threading
import time
import unittest
from urllib.request import Request, urlopen

sys.path.insert(0, str(Path(__file__).resolve().parent))
from peers import Peer


class RemoteTaskTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        hold = Path(self.tmp.name) / 'hold.sh'
        hold.write_text('#!/bin/sh\nsleep 30\n')
        hold.chmod(0o755)
        slow = Path(self.tmp.name) / 'slow.sh'
        slow.write_text('#!/bin/sh\nsleep 1\necho RESULT-FROM-B\n')
        slow.chmod(0o755)
        agents = [{'id': 'echo', 'command': '/bin/echo'},
                  {'id': 'hold', 'command': str(hold)},
                  {'id': 'slow', 'command': str(slow)}]
        self.a = Peer(self.tmp.name, 'a', 'token-a', agents)
        self.b = Peer(self.tmp.name, 'b', 'token-b', agents)
        self.addCleanup(self.a.stop)
        self.addCleanup(self.b.stop)
        self.pair(self.a, self.b)

    def pair(self, left, right, permissions=None, right_url=None):
        status, offer = left.request('POST', '/v1/peers/offers', {})
        self.assertEqual(status, 200, offer)
        status, joined = right.request('POST', '/v1/peers/join', {
            'peerUrl': left.url(), 'nonce': offer['nonce'], 'localUrl': right_url or right.url(),
            'permissions': permissions or ['events.read', 'tasks.delegate', 'tasks.cancel'],
            'projects': ['alpha']})
        self.assertEqual(status, 200, joined)
        self.assertEqual(left.request('POST', '/v1/peers/%s/confirm' % right.device(), {})[0], 200)
        self.assertEqual(right.request('POST', '/v1/peers/%s/confirm' % left.device(), {})[0], 200)

    def wait_status(self, peer, request_id, wanted, timeout=5):
        deadline = time.monotonic() + timeout
        last = None
        while time.monotonic() < deadline:
            status, last = peer.request('GET', '/v1/remote/tasks/' + request_id)
            if status == 200 and last.get('status') == wanted:
                return last
            time.sleep(0.05)
        self.fail('status %s not reached: %s' % (wanted, last))

    def test_delegate_disconnect_finish_reconnect_one_result(self):
        status, submitted = self.a.request('POST', '/v1/remote/tasks', {
            'peerId': self.b.device(), 'agentId': 'echo', 'input': 'from-a',
            'requestId': 'req-1', 'projectId': 'alpha'})
        self.assertEqual(status, 200, submitted)
        self.a.stop()
        time.sleep(0.3)
        self.a.start()
        row = self.wait_status(self.a, 'req-1', 'completed')
        self.assertEqual(row['ownerDevice'], self.b.device())
        again = self.a.request('POST', '/v1/remote/tasks', {
            'peerId': self.b.device(), 'agentId': 'echo', 'input': 'from-a',
            'requestId': 'req-1', 'projectId': 'alpha'})
        self.assertEqual(again[1]['requestId'], 'req-1')

    def test_output_of_a_remote_task_reaches_the_asking_relay(self):
        status, submitted = self.a.request('POST', '/v1/remote/tasks', {
            'peerId': self.b.device(), 'agentId': 'slow', 'input': 'x',
            'requestId': 'req-out', 'projectId': 'alpha'})
        self.assertEqual(status, 200, submitted)
        row = self.wait_status(self.a, 'req-out', 'completed')
        self.assertIn('RESULT-FROM-B', json.dumps(row['projection']))

    def test_a_completion_that_overtakes_the_answer_to_the_submission_counts(self):
        a, c = self.a, Peer(self.tmp.name, 'c', 'token-c')
        self.addCleanup(c.stop)
        overtook = []

        def completed(task_id):
            with closing(sqlite3.connect(a.state / 'events.sqlite3')) as db:
                return db.execute("SELECT 1 FROM events WHERE kind='task.completed' AND task_id=?",
                                  (task_id,)).fetchone()

        class HoldsAnswers(BaseHTTPRequestHandler):
            """Passes calls on to C, but answers a submission only once A has the completion."""
            def do_POST(self):
                body = self.rfile.read(int(self.headers['Content-Length']))
                headers = {name: self.headers[name] for name in ('Authorization', 'Content-Type')}
                with urlopen(Request(c.url() + self.path, body, headers), timeout=5) as reply:
                    answer = reply.read()
                if self.path == '/v1/peer/tasks':
                    deadline = time.monotonic() + 2.5
                    while not completed(json.loads(answer)['id']) and time.monotonic() < deadline:
                        time.sleep(0.02)
                    overtook.append(bool(completed(json.loads(answer)['id'])))
                self.send_response(200)
                self.send_header('Content-Length', str(len(answer)))
                self.end_headers()
                self.wfile.write(answer)

            def log_message(self, *args):
                pass

        proxy = ThreadingHTTPServer(('127.0.0.1', 0), HoldsAnswers)
        self.addCleanup(proxy.server_close)
        self.addCleanup(proxy.shutdown)
        threading.Thread(target=proxy.serve_forever, daemon=True).start()
        self.pair(a, c, right_url='http://127.0.0.1:%d' % proxy.server_port)
        status, submitted = a.request('POST', '/v1/remote/tasks', {
            'peerId': c.device(), 'agentId': 'echo', 'input': 'x',
            'requestId': 'req-late', 'projectId': 'alpha'})
        self.assertEqual((status, overtook), (200, [True]), submitted)
        self.assertNotEqual(submitted['status'], 'completed')
        self.wait_status(a, 'req-late', 'completed')

    def test_project_limited_peer_gets_events_only_of_tasks_it_submitted(self):
        status, own = self.b.request('POST', '/v1/tasks', {'agentId': 'echo', 'input': 'private'})
        self.assertIn(status, (200, 202), own)
        status, submitted = self.a.request('POST', '/v1/remote/tasks', {
            'peerId': self.b.device(), 'agentId': 'echo', 'input': 'shared',
            'requestId': 'req-scope', 'projectId': 'alpha'})
        self.assertEqual(status, 200, submitted)
        self.wait_status(self.a, 'req-scope', 'completed')
        # task.queued is recorded before B stores who submitted the task.
        wanted = {'task.queued', 'task.running', 'task.completed'}
        deadline = time.monotonic() + 5
        while True:
            db = sqlite3.connect(self.a.state / 'events.sqlite3')
            rows = db.execute('SELECT task_id, kind FROM events').fetchall()
            db.close()
            db = sqlite3.connect(self.b.state / 'peer-delivery.sqlite3')
            unsent = db.execute('SELECT COUNT(*) FROM outbound WHERE acked_at IS NULL').fetchone()[0]
            db.close()
            kinds = {kind for task, kind in rows if task == submitted['id']}
            if (wanted <= kinds and not unsent) or time.monotonic() > deadline:
                break
            time.sleep(0.05)
        self.assertLessEqual(wanted, kinds)
        self.assertNotIn(own['id'], [task for task, _ in rows])

    def test_reciprocal_delegation(self):
        status, submitted = self.b.request('POST', '/v1/remote/tasks', {
            'peerId': self.a.device(), 'agentId': 'echo', 'input': 'from-b',
            'requestId': 'req-b', 'projectId': 'alpha'})
        self.assertEqual(status, 200, submitted)
        self.wait_status(self.b, 'req-b', 'completed')

    def test_late_cancel_cannot_overwrite_completion(self):
        self.a.request('POST', '/v1/remote/tasks', {
            'peerId': self.b.device(), 'agentId': 'echo', 'input': 'done',
            'requestId': 'req-late', 'projectId': 'alpha'})
        self.wait_status(self.a, 'req-late', 'completed')
        status, cancelled = self.a.request('POST', '/v1/remote/tasks/req-late/cancel', {})
        self.assertEqual(status, 200, cancelled)
        self.assertEqual(cancelled.get('status'), 'completed')

    def wait_local(self, peer, wanted, timeout=5):
        deadline = time.monotonic() + timeout
        last = None
        while time.monotonic() < deadline:
            db = sqlite3.connect(peer.state / 'executions.sqlite3')
            last = db.execute('SELECT id, status FROM tasks').fetchall()
            db.close()
            if last and last[0][1] == wanted:
                return last[0][0]
            time.sleep(0.05)
        self.fail('local status %s not reached: %s' % (wanted, last))

    def test_cancel_stops_running_remote_task(self):
        status, submitted = self.a.request('POST', '/v1/remote/tasks', {
            'peerId': self.b.device(), 'agentId': 'hold', 'input': 'run',
            'requestId': 'req-run', 'projectId': 'alpha'})
        self.assertEqual(status, 200, submitted)
        task_id = self.wait_local(self.b, 'running')
        status, cancelled = self.a.request('POST', '/v1/remote/tasks/req-run/cancel', {})
        self.assertEqual(status, 200, cancelled)
        self.assertEqual(cancelled.get('status'), 'cancelled')
        self.assertEqual(self.wait_local(self.b, 'cancelled'), task_id)
        row = self.wait_status(self.a, 'req-run', 'cancelled')
        self.assertEqual(row['ownerDevice'], self.b.device())

    def test_another_computer_gets_only_the_code_word_of_a_refusal(self):
        refused = self.a.peer_post(self.b, '/v1/peer/tasks', {'agentId': 'nobody', 'input': 'x', 'requestId': 'req-wrong', 'projectId': 'alpha'})
        self.assertEqual(refused, (404, {'error': 'unknown_agent'}))

    def test_other_peer_cannot_cancel_remote_task(self):
        self.c = Peer(self.tmp.name, 'c', 'token-c')
        self.addCleanup(self.c.stop)
        self.pair(self.b, self.c, ['events.read'])
        status, submitted = self.a.request('POST', '/v1/remote/tasks', {
            'peerId': self.b.device(), 'agentId': 'hold', 'input': 'run',
            'requestId': 'req-owned', 'projectId': 'alpha'})
        self.assertEqual(status, 200, submitted)
        self.wait_local(self.b, 'running')
        denied = self.c.peer_post(self.b, '/v1/peer/cancel', {'requestId': 'req-owned'})
        self.assertEqual(denied[0], 403, denied)
        self.assertEqual(denied[1]['error'], 'forbidden')
        self.d = Peer(self.tmp.name, 'd', 'token-d')
        self.addCleanup(self.d.stop)
        self.pair(self.b, self.d, ['events.read', 'tasks.cancel'])
        foreign = self.d.peer_post(self.b, '/v1/peer/cancel', {'requestId': 'req-owned'})
        self.assertEqual(foreign[0], 404, foreign)
        self.assertEqual(foreign[1]['error'], 'not_found')
        self.wait_local(self.b, 'running')
        status, cancelled = self.a.request('POST', '/v1/remote/tasks/req-owned/cancel', {})
        self.assertEqual(status, 200, cancelled)
        self.wait_local(self.b, 'cancelled')

    def test_timeout_does_not_start_second_execution(self):
        self.b.stop()
        status, pending = self.a.request('POST', '/v1/remote/tasks', {
            'peerId': self.b.device(), 'agentId': 'echo', 'input': 'later',
            'requestId': 'req-timeout', 'projectId': 'alpha'})
        self.assertEqual(status, 202, pending)
        self.assertEqual(pending['status'], 'pending')
        self.assertTrue(pending['stale'])
        stored = self.a.request('GET', '/v1/remote/tasks/req-timeout')
        self.assertEqual(stored[0], 200, stored)
        self.assertTrue(stored[1]['stale'])
        retry = self.a.request('POST', '/v1/remote/tasks', {
            'peerId': self.b.device(), 'agentId': 'echo', 'input': 'later',
            'requestId': 'req-timeout', 'projectId': 'alpha'})
        self.assertEqual(retry[1]['requestId'], 'req-timeout')
        self.assertEqual(retry[1]['status'], 'pending')
        self.b.start()
        status, submitted = self.a.request('POST', '/v1/remote/tasks', {
            'peerId': self.b.device(), 'agentId': 'echo', 'input': 'later',
            'requestId': 'req-timeout', 'projectId': 'alpha'})
        self.assertEqual(status, 200, submitted)
        row = self.wait_status(self.a, 'req-timeout', 'completed')
        self.assertFalse(row['stale'])
        db = sqlite3.connect(self.b.state / 'executions.sqlite3')
        tasks = db.execute('SELECT id FROM tasks').fetchall()
        db.close()
        self.assertEqual(len(tasks), 1)

    def test_same_request_id_from_another_peer_starts_its_own_task(self):
        self.c = Peer(self.tmp.name, 'c', 'token-c', [
            {'id': 'echo', 'command': '/bin/echo'},
            {'id': 'hold', 'command': str(Path(self.tmp.name) / 'hold.sh')}])
        self.addCleanup(self.c.stop)
        self.pair(self.a, self.c)
        first = self.b.peer_post(self.a, '/v1/peer/tasks', {
            'agentId': 'hold', 'input': 'secret-from-b', 'requestId': 'job-1',
            'projectId': 'alpha'})
        self.assertIn(first[0], (200, 202), first)
        second = self.c.peer_post(self.a, '/v1/peer/tasks', {
            'agentId': 'hold', 'input': 'from-c', 'requestId': 'job-1',
            'projectId': 'alpha'})
        self.assertIn(second[0], (200, 202), second)
        self.assertNotEqual(second[1]['id'], first[1]['id'])
        db = sqlite3.connect(self.a.state / 'executions.sqlite3')
        tasks = db.execute('SELECT id FROM tasks').fetchall()
        db.close()
        self.assertEqual(len(tasks), 2)

    def test_foreign_origin_cannot_complete_remote_task(self):
        self.c = Peer(self.tmp.name, 'c', 'token-c')
        self.addCleanup(self.c.stop)
        self.pair(self.a, self.c, ['events.read'])
        status, submitted = self.a.request('POST', '/v1/remote/tasks', {
            'peerId': self.b.device(), 'agentId': 'hold', 'input': 'run',
            'requestId': 'job-run', 'projectId': 'alpha'})
        self.assertEqual(status, 200, submitted)
        self.wait_local(self.b, 'running')
        forged = {
            'eventId': 'task.completed:' + submitted['id'],
            'kind': 'task.completed',
            'origin': self.c.device(),
            'stream': 'task:' + submitted['id'],
            'streamSeq': 99,
            'taskId': submitted['id'],
            'payload': {'status': 'completed', 'taskId': submitted['id']},
            'hops': [self.c.device()],
        }
        delivered = self.c.peer_post(self.a, '/v1/peer/deliver', forged)
        self.assertEqual(delivered[0], 200, delivered)
        row = self.a.request('GET', '/v1/remote/tasks/job-run')
        self.assertEqual(row[0], 200, row)
        self.assertNotEqual(row[1]['status'], 'completed')
        self.wait_local(self.b, 'running')


if __name__ == '__main__':
    unittest.main()
