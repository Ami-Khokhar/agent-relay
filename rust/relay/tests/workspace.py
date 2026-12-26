#!/usr/bin/env python3
"""Workspace and grouped inbox checks, including durable inbox fallback."""
from pathlib import Path
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from peers import Peer


class WorkspaceTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.a = Peer(self.tmp.name, 'a', 'token-a')
        self.b = Peer(self.tmp.name, 'b', 'token-b')
        self.addCleanup(self.a.stop)
        self.addCleanup(self.b.stop)

    def test_workspace_counts_and_grouped_inbox_fallback(self):
        status, offer = self.a.request('POST', '/v1/peers/offers', {})
        self.assertEqual(status, 200, offer)
        self.assertEqual(self.b.request('POST', '/v1/peers/join', {
            'peerUrl': self.a.url(), 'nonce': offer['nonce'], 'localUrl': self.b.url(),
            'permissions': ['events.read', 'tasks.delegate'], 'projects': ['alpha']})[0], 200)
        self.assertEqual(self.a.request('POST', '/v1/peers/%s/confirm' % self.b.device(), {})[0], 200)
        self.assertEqual(self.b.request('POST', '/v1/peers/%s/confirm' % self.a.device(), {})[0], 200)
        status, task = self.a.request('POST', '/v1/tasks', {
            'agentId': 'echo', 'input': 'hello', 'sessionId': 'conv-w', 'waitMs': 4000})
        self.assertEqual(status, 200, task)
        status, inbox = self.a.request('GET', '/v1/events/inbox?subscriptionId=auto:' + task['id'])
        self.assertEqual(status, 200, inbox)
        self.assertEqual(inbox['fallback'], 'inbox')
        self.assertEqual(len(inbox['groups']), 1)
        self.assertGreaterEqual(inbox['groups'][0]['count'], 1)
        self.assertTrue(all('eventId' in item for item in inbox['groups'][0]['items']))
        silent = self.a.request('GET', '/v1/events/inbox?subscriptionId=auto:' + task['id'] + '&notify=silent')
        self.assertEqual(silent[1]['groups'], [])
        status, workspace = self.a.request('GET', '/v1/workspace')
        self.assertEqual(status, 200, workspace)
        self.assertEqual(workspace['connected'], 1)
        self.assertEqual(workspace['fallback'], 'inbox')
        self.assertFalse(workspace['harnessPush'])
        self.assertIn('pending', workspace)
        self.assertIn('stale', workspace)
        self.b.stop()
        self.a.request('POST', '/v1/remote/tasks', {
            'peerId': self.b.device(), 'agentId': 'echo', 'input': 'later',
            'requestId': 'ws-1', 'projectId': 'alpha'})
        time.sleep(0.2)
        status, workspace = self.a.request('GET', '/v1/workspace')
        self.assertGreaterEqual(workspace['stale'], 1)


if __name__ == '__main__':
    unittest.main()
