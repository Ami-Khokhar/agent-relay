"""Loopback coverage of unified delivery across both durable stores."""
import json
import sys
import tempfile
import threading
import unittest
from http.server import ThreadingHTTPServer
from pathlib import Path
from unittest.mock import patch
from urllib.error import HTTPError
from urllib.request import Request, urlopen

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
import artifact_store
import server
from failed_claim_cases import FailedClaimCases
from relay_helpers import PYTHON, TOKEN, Relay
from teams import TeamStore


class DeliveryAPI(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        root = Path(self.tmp.name)
        self.store = TeamStore(root / 'teams.sqlite3')
        for name, value in [('TOKEN', 'owner-secret'), ('TEAM_STORE', self.store),
                            ('TEAM_RECONCILER_STARTED', True), ('TEAM_RECOVERY_DONE', True),
                            ('TEAM_CREDENTIALS', {}), ('ALLOWED_ORIGINS', set())]:
            p = patch.object(server, name, value)
            p.start()
            self.addCleanup(p.stop)
        p = patch.object(artifact_store, 'state_dir', return_value=root / 'artifacts')
        p.start()
        self.addCleanup(p.stop)
        self.httpd = ThreadingHTTPServer(('127.0.0.1', 0), server.Handler)
        self.thread = threading.Thread(target=self.httpd.serve_forever, kwargs={'poll_interval': .01}, daemon=True)
        self.thread.start()
        self.addCleanup(self.stop_server)
        self.base = 'http://127.0.0.1:%d' % self.httpd.server_port

    def stop_server(self):
        self.httpd.shutdown()
        self.httpd.server_close()
        self.thread.join(2)

    def call(self, action, body, token='owner-secret'):
        req = Request(self.base + '/v1/inbox/' + action, data=json.dumps(body).encode(),
                      headers={'authorization': 'Bearer ' + token, 'content-type': 'application/json'})
        try:
            response = urlopen(req, timeout=3)
        except HTTPError as error:
            response = error
        with response:
            return response.status, json.loads(response.read())

    def test_reply_invalidates_receipt_and_resolution_removes_thread(self):
        artifact_store.publish('<p>review</p>', slug='review')
        comment = artifact_store.add_comment('review', 'First', to=['codex'])
        _, claimed = self.call('claim', {'recipient': 'codex'})
        item = claimed['items'][0]
        receipt = {'recipient': 'codex', **{k: item[k] for k in ('surface', 'sourceId', 'id', 'receipt')}}
        reply = artifact_store.reply(comment['id'], 'New feedback', author='owner')
        self.assertEqual(self.call('ack', receipt)[0], 409)
        status, inbox = self.call('peek', {'recipient': 'codex'})
        self.assertEqual(status, 200)
        self.assertEqual(len(inbox['items']), 1)
        pending = inbox['items'][0]
        self.assertEqual((pending['state'], pending['threadId'], pending['id']),
                         ('pending', comment['id'], reply['id']))
        artifact_store.set_status(comment['id'], 'resolved')
        self.assertEqual(self.call('peek', {'recipient': 'codex'})[1]['items'], [])

    def test_team_participant_cannot_access_owner_inbox(self):
        run = self.store.create_run('Review', 'lead', [{'id': 'codex'}])
        server._remember_team_token('participant-secret', run['id'], 'codex')
        self.assertEqual(self.call('peek', {'recipient': 'codex'}, token='participant-secret')[0], 403)

    def test_mixed_claim_release_ack_and_stale_receipt(self):
        artifact_store.publish('<p>review</p>', slug='review')
        comment = artifact_store.add_comment('review', 'Artifact feedback', to=['codex'])
        run = self.store.create_run('Review', 'lead', [{'id': 'codex'}])
        self.store.post_message(run['id'], 'lead', 'codex', 'Team feedback')
        status, peek = self.call('peek', {'recipient': 'codex'})
        self.assertEqual(status, 200)
        self.assertEqual([i['surface'] for i in peek['items']], ['artifact', 'team'])
        self.assertEqual(peek['items'][0]['id'], comment['id'])
        self.assertEqual([i['sourceId'] for i in peek['items']], ['review', run['id']])
        status, claimed = self.call('claim', {'recipient': '@codex', 'limit': 2, 'lease': 30})
        self.assertEqual(status, 200)
        self.assertEqual(len(claimed['items']), 2)
        self.assertTrue(all(i['receipt'] for i in claimed['items']))
        self.assertEqual(len(self.call('peek', {'recipient': 'codex'})[1]['items']), 2)
        self.assertEqual(self.call('claim', {'recipient': 'codex'})[1]['items'], [])
        first, second = claimed['items']
        def payload(item):
            return {'recipient': 'codex', **{k: item[k] for k in ('surface', 'sourceId', 'id', 'receipt')}}
        self.assertEqual(self.call('release', payload(first))[0], 200)
        self.assertEqual(self.call('ack', payload(first))[0], 409)
        self.assertEqual(self.call('ack', payload(second))[0], 200)
        status, replacement = self.call('claim', {'recipient': 'codex'})
        self.assertEqual(status, 200)
        self.assertEqual(len(replacement['items']), 1)
        self.assertNotEqual(first['receipt'], replacement['items'][0]['receipt'])
        self.assertEqual(self.call('ack', payload(first))[0], 409)
        self.assertEqual(self.call('ack', payload(replacement['items'][0]))[0], 200)
        self.assertEqual(self.call('peek', {'recipient': 'codex'})[1]['items'], [])
        self.assertEqual(self.call('peek', {'recipient': 'codex'}, token='bad')[0], 401)

    def test_peek_limit_returns_the_oldest_team_items(self):
        run = self.store.create_run('Review', 'lead', [{'id': 'codex'}])
        first = self.store.post_message(run['id'], 'lead', 'codex', 'First')
        self.store.post_message(run['id'], 'lead', 'codex', 'Second')
        status, peek = self.call('peek', {'recipient': 'codex', 'limit': 1})
        self.assertEqual(status, 200)
        self.assertEqual([item['id'] for item in peek['items']], [first])


    def test_claim_limit_skips_active_leases_and_claims_next_pending_item(self):
        run = self.store.create_run('Review', 'lead', [{'id': 'codex'}])
        first = self.store.post_message(run['id'], 'lead', 'codex', 'First')
        second = self.store.post_message(run['id'], 'lead', 'codex', 'Second')
        third = self.store.post_message(run['id'], 'lead', 'codex', 'Third')
        status, claim1 = self.call('claim', {'recipient': 'codex', 'limit': 1, 'lease': 60})
        self.assertEqual(status, 200)
        self.assertEqual([item['id'] for item in claim1['items']], [first])
        status, claim2 = self.call('claim', {'recipient': 'codex', 'limit': 2, 'lease': 60})
        self.assertEqual(status, 200)
        self.assertEqual([item['id'] for item in claim2['items']], [second, third])
        status, claim3 = self.call('claim', {'recipient': 'codex', 'limit': 5, 'lease': 60})
        self.assertEqual(status, 200)
        self.assertEqual(claim3['items'], [])

    def test_concurrent_claims_with_limit_one_claim_distinct_items(self):
        run = self.store.create_run('Review', 'lead', [{'id': 'codex'}])
        first = self.store.post_message(run['id'], 'lead', 'codex', 'First')
        second = self.store.post_message(run['id'], 'lead', 'codex', 'Second')
        barrier = threading.Barrier(2)
        claimed = []
        def worker():
            barrier.wait()
            status, body = self.call('claim', {'recipient': 'codex', 'limit': 1, 'lease': 60})
            self.assertEqual(status, 200)
            claimed.append([item['id'] for item in body['items']])
        threads = [threading.Thread(target=worker) for _ in range(2)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(sorted(item for batch in claimed for item in batch), sorted([first, second]))


class FailedClaimAPI(FailedClaimCases, unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.start()
        self.addCleanup(lambda: self.relay.close())

    def start(self):
        self.relay = Relay({'id': 'unused', 'command': PYTHON, 'args': ['-c', '']},
                           env={'AGENT_RELAY_STATE_DIR': self.tmp.name,
                                'AGENT_ARTIFACTS_DIR': self.tmp.name + '/artifacts'})

    def kill_relay(self):
        self.relay.proc.kill()
        self.relay.proc.wait()
        self.relay.close()

    def claim_host(self):
        return self.relay.base, TOKEN, Path(self.tmp.name)


if __name__ == '__main__':
    unittest.main()
