import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
import artifact_store as store


class ArtifactDeliveryTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.env = patch.dict(os.environ, {'AGENT_ARTIFACTS_DIR': self.tmp.name})
        self.env.start()
        self.addCleanup(self.env.stop)
        store.publish('<p>Hello</p>', slug='example')
        self.comment = store.add_comment('example', 'Hello', to=['alice', 'bob'])
        self.cid = self.comment['id']

    def test_claim_ack_and_reply(self):
        item = store.delivery_items('alice')[0]
        self.assertEqual((item['id'], item['state']), (self.cid, 'pending'))
        receipt = store.claim_delivery('example', self.cid, 'alice', 30)
        self.assertTrue(receipt)
        self.assertEqual(store.delivery_items('alice')[0]['state'], 'claimed')
        self.assertEqual(store.inbox('example', 'alice')['comments'], [])
        self.assertFalse(store.finish_delivery('example', self.cid, 'alice', 'wrong', 'ack'))
        self.assertTrue(store.finish_delivery('example', self.cid, 'alice', receipt, 'ack'))
        self.assertTrue(store.finish_delivery('example', self.cid, 'alice', receipt, 'ack'))
        self.assertEqual(store.delivery_items('alice'), [])
        self.assertNotIn(receipt, str(store.list_comments('example')))
        reply = store.reply(self.cid, 'Reply', author='bob')
        self.assertFalse(store.finish_delivery('example', self.cid, 'alice', receipt, 'ack'))
        self.assertEqual(store.delivery_items('alice')[0]['id'], reply['id'])

    def test_native_claim_release_and_expiration(self):
        self.assertEqual(len(store.inbox('example', 'alice')['comments']), 1)
        self.assertIsNone(store.claim_delivery('example', self.cid, 'alice', 30))
        store.release(self.cid, 'alice')
        receipt = store.claim_delivery('example', self.cid, 'alice', 2)
        with patch.object(store.time, 'time', return_value=store.time.time() + 3):
            self.assertFalse(store.finish_delivery('example', self.cid, 'alice', receipt, 'ack'))
            self.assertEqual(store.delivery_items('alice')[0]['state'], 'pending')
        self.assertFalse(store.claim_delivery('../example', self.cid, 'alice', 30))

    def test_self_reply_and_live_claim_cannot_be_taken_over(self):
        receipt = store.claim_delivery('example', self.cid, 'bob', 30)
        self.assertEqual(store.inbox('example', 'charlie', include_all=True)['comments'], [])
        reply = store.reply(self.cid, 'My reply', author='bob')
        self.assertEqual(store.delivery_items('bob'), [])
        self.assertEqual(store.inbox('example', 'bob')['comments'], [])
        self.assertFalse(store.finish_delivery('example', self.cid, 'bob', receipt, 'ack'))
        self.assertEqual(store.delivery_items('alice')[0]['id'], reply['id'])

    def test_symlink_artifact_rejected(self):
        target = Path(self.tmp.name) / 'example'
        (Path(self.tmp.name) / 'link').symlink_to(target, target_is_directory=True)
        self.assertIsNone(store.claim_delivery('link', self.cid, 'alice', 30))
        self.assertFalse(store.finish_delivery('link', self.cid, 'alice', 'x', 'ack'))

    def test_reopen_requeues_acked_delivery(self):
        receipt = store.claim_delivery('example', self.cid, 'alice', 30)
        self.assertTrue(store.finish_delivery('example', self.cid, 'alice', receipt, 'ack'))
        self.assertEqual(store.delivery_items('alice'), [])
        store.set_status(self.cid, 'resolved', 'owner')
        store.set_status(self.cid, 'open', 'owner')
        items = store.delivery_items('alice')
        self.assertEqual([(item['id'], item['state']) for item in items], [(self.cid, 'pending')])
        self.assertEqual([comment['id'] for comment in store.inbox('example', 'alice')['comments']],
                         [self.cid])
        stored = store.load('example')['comments'][0]
        self.assertFalse(stored.get('deliveryAcks'))
        self.assertFalse(stored.get('deliveryClaims'))

    def test_release_and_unaddressed(self):
        receipt = store.claim_delivery('example', self.cid, 'alice', 30)
        self.assertTrue(store.finish_delivery('example', self.cid, 'alice', receipt, 'release'))
        self.assertFalse(store.finish_delivery('example', self.cid, 'alice', receipt, 'ack'))
        self.assertEqual(store.delivery_items('charlie'), [])


if __name__ == '__main__':
    unittest.main()
