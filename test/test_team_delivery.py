import os
import sqlite3
import tempfile
import threading
import unittest
from test_teams import team

class TeamDeliveryTests(unittest.TestCase):
    def test_claim_race_and_ack(self):
        with tempfile.TemporaryDirectory() as root:
            path = os.path.join(root, 'team.db')
            store, run = team(path)
            event = store.post_message(run, 'lead', 'worker-b', 'Review')
            barrier = threading.Barrier(2)
            receipts = []
            def claim():
                other = type(store)(path)
                barrier.wait()
                receipts.append(other.claim_delivery(run, event, 'worker-b', 60))
            threads = [threading.Thread(target=claim) for _ in range(2)]
            for t in threads: t.start()
            for t in threads: t.join()
            receipt, = [r for r in receipts if r]
            self.assertEqual(store.delivery_items('worker-b')[0]['state'], 'claimed')
            self.assertFalse(store.finish_delivery(run, event, 'worker-a', receipt, 'ack'))
            self.assertTrue(store.finish_delivery(run, event, 'worker-b', receipt, 'ack'))
            self.assertTrue(store.finish_delivery(run, event, 'worker-b', receipt, 'ack'))
            self.assertEqual(store.delivery_items('worker-b'), [])

    def test_pending_item_status_follows_thread_conclusion(self):
        with tempfile.TemporaryDirectory() as root:
            path = os.path.join(root, 'team.db')
            store, run = team(path)
            opened = store.post_message(run, 'lead', 'worker-b', 'Review')
            other = store.post_message(run, 'lead', 'worker-b', 'Unrelated')
            store.conclude(run, 'lead', opened, 'Looks good', 'Checked the change')
            items = {item['id']: item['status'] for item in store.delivery_items('worker-b')}
            self.assertEqual(items[opened], 'concluded')
            self.assertEqual(items[other], 'open')

    def test_peek_limit_keeps_the_oldest_pending_items(self):
        with tempfile.TemporaryDirectory() as root:
            path = os.path.join(root, 'team.db')
            store, run = team(path)
            first = store.post_message(run, 'lead', 'worker-b', 'First')
            second = store.post_message(run, 'lead', 'worker-b', 'Second')
            third = store.post_message(run, 'lead', 'worker-b', 'Third')
            limited = store.delivery_items('worker-b', 2)
            self.assertEqual([item['id'] for item in limited], [first, second])
            self.assertEqual([item['id'] for item in store.delivery_items('worker-b')],
                             [first, second, third])

    def test_migration_and_native_ack(self):
        with tempfile.TemporaryDirectory() as root:
            path = os.path.join(root, 'team.db')
            with sqlite3.connect(path) as db:
                db.execute('CREATE TABLE deliveries(event_id TEXT NOT NULL, recipient TEXT NOT NULL, acknowledged REAL, PRIMARY KEY(event_id,recipient))')
            store, run = team(path)
            event = store.post_message(run, 'lead', 'worker-b', 'Review')
            receipt = store.claim_delivery(run, event, 'worker-b', 60)
            store.acknowledge_delivery(run, 'worker-b', event)
            self.assertFalse(store.finish_delivery(run, event, 'worker-b', receipt, 'ack'))
            self.assertEqual(store.delivery_items('worker-b'), [])
