"""Inbox claims that fail part-way, run by the Python and the native relay suites.

A host test supplies ``claim_host()`` (base URL, owner token, state folder), ``kill_relay()``
and ``start()``. Artifacts live in the state folder's ``artifacts`` directory.
"""
import json
import os
import sqlite3
import threading
import time
import unittest
from unittest.mock import patch
from urllib.error import HTTPError
from urllib.request import Request, urlopen

import artifact_store
from teams import TeamStore

RECEIPT_FIELDS = ('surface', 'sourceId', 'id', 'receipt')


class FailedClaimCases:
    def inbox(self, action, body):
        base, token, _ = self.claim_host()
        request = Request(base + '/v1/inbox/' + action, data=json.dumps(dict(body, recipient='codex')).encode(),
                          headers={'authorization': 'Bearer ' + token, 'content-type': 'application/json'})
        try:
            # Longer than the 10 seconds a commit waits for a reader.
            response = urlopen(request, timeout=30)
        except HTTPError as error:
            response = error
        with response:
            return response.status, json.loads(response.read())

    def seed(self):
        """Pending artifact items 'first' and 'last' around a pending team message, and one item of
        each kind that another claimant already holds."""
        _, _, state = self.claim_host()
        self.artifacts, self.database = state / 'artifacts', state / 'teams.sqlite3'
        directory = patch.object(artifact_store, 'state_dir', return_value=self.artifacts)
        directory.start()
        self.addCleanup(directory.stop)
        store = TeamStore(self.database)
        run = store.create_run('Review', 'lead', [{'id': 'codex'}])['id']
        ids = {}
        for slug in ('first', 'held', 'last'):
            artifact_store.publish('<p>review</p>', slug=slug)
            ids[slug] = artifact_store.add_comment(slug, 'Feedback', to=['codex'])['id']
        artifact = artifact_store.load('last')
        artifact['comments'][0]['created'] = '2099-01-01T00:00:00Z'
        artifact_store.save(artifact)
        held_message = store.post_message(run, 'lead', 'codex', 'Held')
        ids['message'] = store.post_message(run, 'lead', 'codex', 'Pending')
        self.others = [
            {'surface': 'artifact', 'sourceId': 'held', 'id': ids['held'],
             'receipt': artifact_store.claim_delivery('held', ids['held'], 'codex', 300)},
            {'surface': 'team', 'sourceId': run, 'id': held_message,
             'receipt': store.claim_delivery(run, held_message, 'codex', 300)}]
        self.assertEqual(self.states(), {ids['first']: 'pending', ids['message']: 'pending', ids['last']: 'pending',
                                         ids['held']: 'claimed', held_message: 'claimed'})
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

    def claim_with_blocked_commit(self, lease):
        """Start a claim whose team commit waits on a reader; return once both artifacts are leased."""
        # A first write can migrate the database, and that commit would wait on the reader too.
        self.assertEqual(self.inbox('ack', dict(self.others[1], receipt='stale'))[0], 409)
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

    def lease(self, slug):
        return (artifact_store.load(slug)['comments'][0].get('deliveryClaims') or {}).get('@codex')

    def expire_lease(self, slug):
        artifact = artifact_store.load(slug)
        artifact['comments'][0]['deliveryClaims']['@codex']['until'] = time.time() - 1
        artifact_store.save(artifact)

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
        # A deferred foreign key is checked at COMMIT, after every lease in the batch was taken.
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
        # The lease on 'first' runs out while the commit waits, and another claimant takes the item.
        self.expire_lease('first')
        self.others.append({'surface': 'artifact', 'sourceId': 'first', 'id': ids['first'],
                            'receipt': artifact_store.claim_delivery('first', ids['first'], 'codex', 300)})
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
        self.kill_relay()
        thread.join(10)
        reader.close()
        self.start()
        self.assertEqual(self.claim_ids(), [ids['message']])
        self.assertEqual([self.states()[ids[slug]] for slug in ('first', 'last')], ['claimed', 'claimed'])
        self.expire_lease('first')
        self.expire_lease('last')
        self.assertEqual(self.claim_ids(), [ids['first'], ids['last']])
        self.assert_others_kept_their_leases()
