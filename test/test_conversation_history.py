import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
import conversation_history as history
from teams import TeamStore


class ConversationHistoryTests(unittest.TestCase):
    def test_mixed_threads_pagination_filters_and_symlinks(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            store = TeamStore(root / 'teams.sqlite3')
            run = store.create_run('Build', 'lead', [{'id': 'worker'}])
            store.post_message(run['id'], 'lead', 'worker', 'Hello')
            store.add_artifact(run['id'], 'lead', 'review', 'Review', 'artifact://review')
            artifacts = root / 'artifacts'
            folder = artifacts / 'review'
            folder.mkdir(parents=True)
            (folder / 'artifact.json').write_text(json.dumps({'slug': 'review', 'presence': {}, 'comments': [
                {'id': 'c1', 'author': '@owner', 'body': 'Please review', 'created': '2024-01-01T00:00:00Z',
                 'to': ['@worker'], 'status': 'open', 'replies': [
                     {'id': 'r1', 'author': '@worker', 'body': 'Done', 'created': '2024-01-02T00:00:00Z'}]}]}))
            (artifacts / 'linked').symlink_to(folder, target_is_directory=True)
            with patch.object(history.artifact_store, 'state_dir', return_value=artifacts):
                all_messages = history.list_conversations(root, {})['messages']
                self.assertEqual(len(all_messages), 3)
                reply = next(m for m in all_messages if m['kind'] == 'reply')
                self.assertEqual((reply['threadId'], reply['replyTo']), ('c1', 'c1'))
                self.assertEqual(len(history.list_conversations(root, {'slug': 'review'})['messages']), 3)
                self.assertEqual(len(history.list_conversations(root, {'threadId': 'c1'})['messages']), 2)
                self.assertEqual(len(history.list_conversations(root, {'surface': 'artifact', 'recipient': '@worker', 'unreadOnly': 'true'})['messages']), 2)
                first = history.list_conversations(root, {'limit': '1'})
                second = history.list_conversations(root, {'limit': '1', 'cursor': first['nextCursor']})
                self.assertNotEqual(first['messages'][0]['id'], second['messages'][0]['id'])
                with self.assertRaises(ValueError):
                    history.list_conversations(root, {'surface': 'team', 'cursor': first['nextCursor']})
                (folder / 'artifact.json').unlink()
                (folder / 'artifact.json').symlink_to(root / 'outside')
                self.assertEqual(len(history.list_conversations(root, {})['messages']), 1)

    def test_timezone_offset_and_bad_cursor(self):
        self.assertEqual(history._stamp('2024-01-01T01:00:00+01:00'), history._stamp('2024-01-01T00:00:00Z'))
        with self.assertRaises(ValueError):
            history.list_conversations('/nonexistent', {'cursor': 'a'})
