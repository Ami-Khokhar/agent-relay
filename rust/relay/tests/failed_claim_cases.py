import contextlib
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import threading
import time
import unittest

from helper import Artifactd, Teams

RECEIPT_FIELDS = ('surface', 'sourceId', 'id', 'receipt')
SECONDS_A_COMMIT_WAITS_FOR_A_READER = 10


class FailedClaimCases:
    def inbox(self, action, body):
        return self.request('POST', '/v1/inbox/' + action, dict(body, recipient='codex'),
                            timeout=SECONDS_A_COMMIT_WAITS_FOR_A_READER + 20)

    def seed(self):
        self.artifacts, self.database = Path(self.env['AGENT_ARTIFACTS_DIR']), Path(self.tmp.name) / 'teams.sqlite3'
        artifactd = Artifactd(self.artifacts)
        self.addCleanup(artifactd.stop)

        def comment(slug):
            artifactd.publish('<p>review</p>', slug)
            return artifactd.add_comment(slug, 'Feedback', to=['codex'])['id']
        teams = Teams(self.relay)
        run = teams.create_run('Review', [{'id': 'codex', 'agentId': 'echo'}])['id']
        held = {comment('held'), teams.post_message(run, 'lead', 'codex', 'Held')}
        status, claimed = self.inbox('claim', {'lease': 300})
        self.assertEqual(status, 200, claimed)
        self.others = [{key: item[key] for key in RECEIPT_FIELDS} for item in claimed['items']]
        self.assertEqual({item['id'] for item in self.others}, held)
        ids = {'first': comment('first'), 'last': comment('last')}
        with self.changed_comment('last') as last:
            last['created'] = '2099-01-01T00:00:00Z'
        ids['message'] = teams.post_message(run, 'lead', 'codex', 'Pending')
        self.assertEqual(self.states(), {**dict.fromkeys(ids.values(), 'pending'), **dict.fromkeys(held, 'claimed')})
        return ids

    def states(self):
        status, body = self.inbox('peek', {})
        self.assertEqual(status, 200, body)
        return {item['id']: item['state'] for item in body['items']}

    def claim_ids(self, **body):
        status, claimed = self.inbox('claim', body)
        self.assertEqual(status, 200, claimed)
        for item in claimed['items']:
            self.assertEqual(self.inbox('ack', {key: item[key] for key in RECEIPT_FIELDS})[0], 200, item)
        return [item['id'] for item in claimed['items']]

    def assert_others_kept_their_leases(self):
        for delivery in self.others:
            self.assertEqual(self.inbox('ack', delivery), (200, {'ok': True}), delivery)

    def lock_directory(self, slug):
        (self.artifacts / slug).chmod(0o500)
        self.addCleanup((self.artifacts / slug).chmod, 0o700)

    def make_the_relay_finish_its_first_write(self):
        self.assertEqual(self.inbox('ack', dict(self.others[0], receipt='stale'))[0], 409)

    def claim_with_blocked_commit(self, lease):
        self.make_the_relay_finish_its_first_write()
        reader = sqlite3.connect(self.database, isolation_level=None)
        self.addCleanup(reader.close)
        reader.execute('BEGIN')
        reader.execute('SELECT count(*) FROM deliveries').fetchone()
        outcome = []

        def claim():
            try:
                outcome.append(self.inbox('claim', {'lease': lease}))
            except OSError as error:
                outcome.append(error)
        thread = threading.Thread(target=claim)
        thread.start()
        self.addCleanup(thread.join)
        deadline = time.monotonic() + 5
        while not all(self.lease(slug) for slug in ('first', 'last')):
            self.assertLess(time.monotonic(), deadline, 'the claim never leased both artifacts')
            time.sleep(.01)
        self.assertEqual(outcome, [])
        return reader, thread, outcome

    @contextlib.contextmanager
    def changed_comment(self, slug):
        path = self.artifacts / slug / 'artifact.json'
        artifact = json.loads(path.read_text())
        yield artifact['comments'][0]
        changed = path.with_suffix('.changed')
        changed.write_text(json.dumps(artifact))
        changed.replace(path)

    def lease(self, slug):
        artifact = json.loads((self.artifacts / slug / 'artifact.json').read_text())
        return (artifact['comments'][0].get('deliveryClaims') or {}).get('@codex')

    def expire_lease(self, slug):
        with self.changed_comment(slug) as comment:
            comment['deliveryClaims']['@codex']['until'] = time.time() - 1

    def claim_as_another_client(self, slug, comment_id):
        with self.changed_comment(slug) as comment:
            comment['deliveryClaims']['@codex'] = {
                'eventId': comment_id, 'receiptHash': hashlib.sha256(b'another client').hexdigest(),
                'until': time.time() + 300}
        self.others.append({'surface': 'artifact', 'sourceId': slug, 'id': comment_id, 'receipt': 'another client'})

    @unittest.skipIf(os.geteuid() == 0, 'root ignores directory permissions')
    def test_retry_recovers_every_item_after_the_second_artifact_claim_fails(self):
        ids = self.seed()
        self.lock_directory('last')
        status, body = self.inbox('claim', {'lease': 300})
        self.assertGreaterEqual(status, 400, body)
        (self.artifacts / 'last').chmod(0o700)
        self.assertEqual(self.claim_ids(), [ids['first'], ids['message'], ids['last']])
        self.assert_others_kept_their_leases()

    def test_retry_recovers_every_item_after_the_team_commit_fails(self):
        ids = self.seed()
        with sqlite3.connect(self.database) as db:
            db.executescript('''CREATE TABLE parent(id INTEGER PRIMARY KEY);
                CREATE TABLE child(id INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED);
                CREATE TRIGGER fail_commit AFTER UPDATE OF receipt ON deliveries
                BEGIN INSERT INTO child VALUES(1); END;''')
        db.close()
        status, body = self.inbox('claim', {'lease': 300})
        self.assertGreaterEqual(status, 400, body)
        self.assertIn('FOREIGN KEY', body['message'])
        with sqlite3.connect(self.database) as db:
            db.execute('DROP TRIGGER fail_commit')
        db.close()
        self.assertEqual(self.claim_ids(), [ids['first'], ids['message'], ids['last']])
        self.assert_others_kept_their_leases()

    @unittest.skipIf(os.geteuid() == 0, 'root ignores directory permissions')
    def test_failed_commit_spares_a_new_claimant_and_names_what_it_could_not_release(self):
        ids = self.seed()
        reader, thread, outcome = self.claim_with_blocked_commit(lease=300)
        self.claim_as_another_client('first', ids['first'])
        self.lock_directory('last')
        thread.join(30)
        reader.close()
        status, body = outcome[0]
        self.assertGreaterEqual(status, 400, body)
        self.assertIn('database is locked', body['message'])
        self.assertIn(ids['last'], body['message'])
        self.assertNotIn(ids['first'], body['message'])
        self.assertEqual(self.claim_ids(), [ids['message']])
        self.assert_others_kept_their_leases()

    def test_crash_before_the_team_commit_redelivers_artifacts_when_their_leases_expire(self):
        ids = self.seed()
        reader, thread, _ = self.claim_with_blocked_commit(lease=300)
        self.relay.kill()
        thread.join(10)
        reader.close()
        self.start()
        self.assertEqual(self.claim_ids(), [ids['message']])
        self.assertEqual([self.states()[ids[slug]] for slug in ('first', 'last')], ['claimed', 'claimed'])
        self.expire_lease('first')
        self.expire_lease('last')
        self.assertEqual(self.claim_ids(), [ids['first'], ids['last']])
        self.assert_others_kept_their_leases()
