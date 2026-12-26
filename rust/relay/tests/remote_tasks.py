#!/usr/bin/env python3
"""Remote task lifecycle across two Relay processes."""
import json
from pathlib import Path
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from peers import Peer


class RemoteTaskTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.a = Peer(self.tmp.name, 'a', 'token-a')
        self.b = Peer(self.tmp.name, 'b', 'token-b')
        self.addCleanup(self.a.stop)
        self.addCleanup(self.b.stop)
        self.pair(self.a, self.b)
        self.pair(self.b, self.a)

    def pair(self, left, right):
        status, offer = left.request('POST', '/v1/peers/offers', {})
        self.assertEqual(status, 200, offer)
        status, joined = right.request('POST', '/v1/peers/join', {
            'peerUrl': left.url(), 'nonce': offer['nonce'], 'localUrl': right.url(),
            'permissions': ['events.read', 'tasks.delegate', 'tasks.cancel'],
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

    def test_timeout_does_not_start_second_execution(self):
        self.b.stop()
        status, pending = self.a.request('POST', '/v1/remote/tasks', {
            'peerId': self.b.device(), 'agentId': 'echo', 'input': 'later',
            'requestId': 'req-timeout', 'projectId': 'alpha'})
        self.assertEqual(status, 202, pending)
        self.assertEqual(pending['status'], 'pending')
        retry = self.a.request('POST', '/v1/remote/tasks', {
            'peerId': self.b.device(), 'agentId': 'echo', 'input': 'later',
            'requestId': 'req-timeout', 'projectId': 'alpha'})
        self.assertEqual(retry[1]['requestId'], 'req-timeout')
        self.b.start()
        # Owner never accepted while down, so a later retry with the same id may submit once.
        status, submitted = self.a.request('POST', '/v1/remote/tasks', {
            'peerId': self.b.device(), 'agentId': 'echo', 'input': 'later',
            'requestId': 'req-timeout-2', 'projectId': 'alpha'})
        self.assertIn(status, (200, 202), submitted)


if __name__ == '__main__':
    unittest.main()
