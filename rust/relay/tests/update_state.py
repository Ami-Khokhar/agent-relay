#!/usr/bin/env python3
"""Native admission honors durable Python update state and owner refresh."""
from pathlib import Path
import tempfile
import unittest

from helper import Relay, close_admission

DRAIN = '/v1/admin/update/drain'


class UpdateState(unittest.TestCase):
    def test_startup_refresh_refusals_and_task_replay(self):
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp) / 'xdg-state/agent-relay'
            journal, barrier = close_admission(state)
            relay = Relay({'id': 'echo', 'command': '/bin/echo'}, folder=tmp)
            request = relay.request
            try:
                status, queued = request('POST', '/v1/tasks', {'agentId': 'echo', 'input': 'blocked'})
                self.assertEqual(status, 202)
                self.assertTrue(queued['durableQueued'])
                self.assertEqual(request('POST', '/v1/workflows', {'name': 'blocked', 'steps': []})[0], 503)
                self.assertEqual(request('POST', '/v1/teams', {})[0], 503)
                self.assertEqual(request('POST', '/v1/teams/run/dispatch', {})[0], 503)
                self.assertEqual(request('POST', '/v1/teams/run/resume', {})[0], 503)
                self.assertEqual(request('POST', '/v1/workflows/wf-test/resume', {})[0], 503)
                self.assertEqual(request('GET', '/v1/admin/update/state', token='wrong')[0], 403)
                status, body = request('GET', '/v1/admin/update/state')
                self.assertEqual(status, 200)
                self.assertTrue(body['admissionClosed'])
                self.assertEqual(body['barrier']['transactionId'], 'txn-test')
                self.assertTrue(request('POST', '/v1/admin/update/state')[1]['admissionClosed'])
                barrier.write_text('{')
                status, body = request('POST', '/v1/admin/update/state')
                self.assertEqual(status, 200)
                self.assertTrue(body['admissionClosed'])
                self.assertIsNone(body['barrier']['transactionId'])
                self.assertEqual(request('POST', '/v1/tasks', {'agentId': 'echo', 'input': 'blocked'})[0], 503)
                barrier.unlink()
                journal.unlink()
                self.assertFalse(request('POST', '/v1/admin/update/state')[1]['admissionClosed'])
                task = {'agentId': 'echo', 'input': 'open', 'requestId': 'test-replay'}
                status, created = request('POST', '/v1/tasks', task)
                self.assertEqual(status, 202)
                close_admission(state)
                self.assertTrue(request('POST', '/v1/admin/update/state')[1]['admissionClosed'])
                status, replay = request('POST', '/v1/tasks', task)
                self.assertEqual(status, 200)
                self.assertEqual(replay['id'], created['id'])
                status, queued_new = request('POST', '/v1/tasks', {'agentId': 'echo', 'input': 'new'})
                self.assertEqual(status, 202)
                self.assertTrue(queued_new['durableQueued'])
                relay.stop()
                relay.start()
                self.assertTrue(request('GET', '/v1/admin/update/state')[1]['admissionClosed'])
                status, queued2 = request('POST', '/v1/tasks', {'agentId': 'echo', 'input': 'blocked'})
                self.assertEqual(status, 202)
                self.assertTrue(queued2['durableQueued'])
            finally:
                relay.stop()

if __name__ == '__main__':
    unittest.main()
