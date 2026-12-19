import os
import tempfile
import unittest

import messages


class MessageStoreTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.store = messages.MessageStore(os.path.join(self.dir, "messages.sqlite3"))

    def test_addressed_message_always_has_a_delivery_row(self):
        m = self.store.append("artifact", "a1", "@owner", "comment", "hi", recipients=["@agent"])
        self.assertEqual(self.store.recipients(m["id"]), ["@agent"])
        self.assertEqual(self.store.delivery_state(m["id"], "@agent")["state"], messages.PENDING)

    def test_a_reply_must_name_an_existing_thread(self):
        root = self.store.append("artifact", "a1", "@owner", "comment", "root")
        reply = self.store.append("artifact", "a1", "@agent", "reply", "ok",
                                  thread_id=root["thread_id"])
        self.assertEqual(reply["thread_id"], root["thread_id"])
        with self.assertRaises(KeyError):
            self.store.append("artifact", "a1", "@agent", "reply", "orphan", thread_id="nope")

    def test_a_live_claim_blocks_a_second_claim_and_an_expired_one_is_reclaimed(self):
        m = self.store.append("artifact", "a1", "@owner", "comment", "hi", recipients=["@agent"])
        self.assertTrue(self.store.claim(m["id"], "@agent", session="s1", until=100, now=10))
        self.assertFalse(self.store.claim(m["id"], "@agent", session="s2", until=200, now=10))
        self.assertTrue(self.store.claim(m["id"], "@agent", session="s2", until=200, now=150))

    def test_inbox_redelivers_after_the_lease_expires(self):
        m = self.store.append("artifact", "a1", "@owner", "comment", "hi", recipients=["@agent"])
        first = self.store.inbox("artifact", "a1", "@agent", session="s1", until=100, now=10)
        self.assertEqual([x["id"] for x in first], [m["id"]])
        again = self.store.inbox("artifact", "a1", "@agent", session="s2", until=200, now=50)
        self.assertEqual(again, [])
        after = self.store.inbox("artifact", "a1", "@agent", session="s3", until=300, now=150)
        self.assertEqual([x["id"] for x in after], [m["id"]])

    def test_ack_settles_and_requeue_keeps_the_sender(self):
        m = self.store.append("artifact", "a1", "@owner", "comment", "hi",
                              recipients=["@agent", "@reviewer"])
        self.assertTrue(self.store.ack(m["id"], "@reviewer", now=5))
        self.assertEqual(self.store.delivery_state(m["id"], "@reviewer")["state"], messages.ACKED)
        self.store.requeue(m["id"], keep="@agent")
        self.assertEqual(self.store.delivery_state(m["id"], "@reviewer")["state"], messages.PENDING)

    def test_resolve_settles_every_recipient(self):
        m = self.store.append("artifact", "a1", "@owner", "comment", "hi",
                              recipients=["@agent", "@reviewer"])
        self.store.resolve(m["id"])
        for who in ("@agent", "@reviewer"):
            self.assertEqual(self.store.delivery_state(m["id"], who)["state"], messages.RESOLVED)

    def test_contexts_do_not_leak_into_each_other(self):
        a = self.store.append("artifact", "a1", "@owner", "comment", "x", recipients=["@agent"])
        self.store.append("team", "a1", "@owner", "message", "y", recipients=["@agent"])
        self.assertEqual([x["id"] for x in self.store.list_context("artifact", "a1")], [a["id"]])


if __name__ == "__main__":
    unittest.main()
