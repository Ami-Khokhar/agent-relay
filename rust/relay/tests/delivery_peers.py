#!/usr/bin/env python3
"""Durable peer delivery across two Relay processes with disconnect and replay."""
import sqlite3
import tempfile
import time
import unittest

from peers import Peer


class DurableDeliveryTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.a = Peer(self.tmp.name, 'a', 'token-a')
        self.b = Peer(self.tmp.name, 'b', 'token-b')
        self.addCleanup(self.a.stop)
        self.addCleanup(self.b.stop)
        status, offer = self.a.request('POST', '/v1/peers/offers', {})
        self.assertEqual(status, 200, offer)
        status, joined = self.b.request('POST', '/v1/peers/join', {
            'peerUrl': self.a.url(), 'nonce': offer['nonce'], 'localUrl': self.b.url(),
            'permissions': ['events.read'], 'projects': ['alpha']})
        self.assertEqual(status, 200, joined)
        self.assertEqual(self.a.request('POST', '/v1/peers/%s/confirm' % self.b.device(), {})[0], 200)
        self.assertEqual(self.b.request('POST', '/v1/peers/%s/confirm' % self.a.device(), {})[0], 200)

    def wait_receipt(self, event_id, timeout=4):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            path = self.b.state / 'peer-delivery.sqlite3'
            if path.exists():
                db = sqlite3.connect(path)
                row = db.execute('SELECT COUNT(*) FROM receipts WHERE event_id=?', (event_id,)).fetchone()
                db.close()
                if row[0]:
                    return row[0]
            time.sleep(0.05)
        return 0

    def test_replay_does_not_duplicate_receipt_or_event(self):
        status, published = self.a.request('POST', '/v1/events', {
            'kind': 'custom.note', 'payload': {'n': 1}, 'projectId': 'alpha',
            'eventId': 'custom.note:deliver1'})
        self.assertEqual(status, 200, published)
        self.assertEqual(self.wait_receipt('custom.note:deliver1'), 1)
        status, replay = self.a.peer_post(self.b, '/v1/peer/deliver', published)
        self.assertEqual(status, 200, replay)
        self.assertTrue(replay['duplicate'])
        self.assertEqual(self.wait_receipt('custom.note:deliver1'), 1)
        db = sqlite3.connect(self.b.state / 'events.sqlite3')
        row = db.execute("SELECT COUNT(*), origin FROM events WHERE id='custom.note:deliver1'").fetchone()
        db.close()
        self.assertEqual(row[0], 1)
        self.assertEqual(row[1], self.a.device())

    def test_disconnect_then_reconnect_replays_once(self):
        self.b.stop()
        status, published = self.a.request('POST', '/v1/events', {
            'kind': 'custom.note', 'payload': {'n': 2}, 'projectId': 'alpha',
            'eventId': 'custom.note:deliver2'})
        self.assertEqual(status, 200, published)
        time.sleep(0.4)
        self.b.start()
        self.assertEqual(self.wait_receipt('custom.note:deliver2'), 1)

    def test_revoked_peer_is_not_replayed_after_disconnect(self):
        self.b.stop()
        self.a.request('POST', '/v1/events', {
            'kind': 'custom.note', 'payload': {'n': 3}, 'projectId': 'alpha',
            'eventId': 'custom.note:deliver3'})
        self.assertEqual(self.a.request('POST', '/v1/peers/%s/revoke' % self.b.device(), {})[0], 200)
        self.b.start()
        time.sleep(0.8)
        self.assertEqual(self.wait_receipt('custom.note:deliver3', timeout=0.5), 0)

    def test_peer_cannot_deliver_another_devices_origin(self):
        c = Peer(self.tmp.name, 'c', 'token-c')
        self.addCleanup(c.stop)
        status, offer = self.a.request('POST', '/v1/peers/offers', {})
        self.assertEqual(status, 200, offer)
        status, joined = c.request('POST', '/v1/peers/join', {
            'peerUrl': self.a.url(), 'nonce': offer['nonce'], 'localUrl': c.url(),
            'permissions': ['events.read'], 'projects': ['alpha']})
        self.assertEqual(status, 200, joined)
        self.assertEqual(self.a.request('POST', '/v1/peers/%s/confirm' % c.device(), {})[0], 200)
        self.assertEqual(c.request('POST', '/v1/peers/%s/confirm' % self.a.device(), {})[0], 200)
        event = {
            'eventId': 'task.completed:forged-task', 'origin': self.b.device(),
            'stream': 'task:forged-task', 'streamSeq': 1, 'kind': 'task.completed',
            'taskId': 'forged-task', 'projectId': 'alpha',
            'payload': {'status': 'completed', 'taskId': 'forged-task'},
        }
        self.assertEqual(c.peer_post(self.a, '/v1/peer/deliver', event)[0], 403)
        db = sqlite3.connect(self.a.state / 'events.sqlite3')
        count = db.execute("SELECT COUNT(*) FROM events WHERE id='task.completed:forged-task'").fetchone()[0]
        db.close()
        self.assertEqual(count, 0)


if __name__ == '__main__':
    unittest.main()
