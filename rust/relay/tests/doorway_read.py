#!/usr/bin/env python3
"""Native read-only Doorway inspection matches the Python lab."""
import json
import sqlite3
import tempfile
import time
import unittest
from pathlib import Path

from helper import Doorway

JOB = '5e' * 16
CONNECTOR = 'c0' * 16
APPROVAL_DIGEST = '282871976902e88b57b54b2dedb3e4436b08c5a6f33ce2be8a8b8f4addb60627'


class DoorwayRead(unittest.TestCase):
    def test_python_parity_unicode_and_refusals_leave_state_unchanged(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fiction = {'agentId': 'reader', 'cwd': '/tmp/fiction', 'input': 'café, 😀, 雪, and DEL \x7f'}
            doorway = Doorway(root, {'fiction': fiction})
            doorway.add_key('key-add', 'synthetic', 'fiction')
            doorway.read('UPDATE keys SET id=?', CONNECTOR)
            now = int(time.time())
            doorway.add_job(CONNECTOR, 'fiction', 'request', JOB, now)
            pending = {'id': JOB, 'profile': 'fiction', 'principal': CONNECTOR, 'expires': now + 900}
            expected = {'job': JOB, 'connectorId': CONNECTOR, 'expires': now + 900, 'profile': 'fiction',
                        'effective': {**fiction, 'readOnly': True, 'requestId': 'doorway-' + JOB},
                        'approvalDigest': APPROVAL_DIGEST}
            call = doorway.run

            before = {p.name: p.read_bytes() for p in root.iterdir()}
            result = call('pending')
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(json.loads(result.stdout), [pending])
            result = call('inspect', JOB)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(json.loads(result.stdout), expected)
            self.assertEqual({p.name: p.read_bytes() for p in root.iterdir()}, before)
            for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                result = call('inspect', JOB, **{key: 'synthetic'})
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('owner', result.stderr)
            self.assertIn('unknown_job', call('inspect', 'missing').stderr)
            writer = doorway.database()
            try:
                writer.execute('BEGIN IMMEDIATE')
                writer.execute('UPDATE keys SET active=0')
                self.assertNotEqual(call('inspect', JOB).returncode, 0)
            finally:
                writer.execute('ROLLBACK')
                writer.close()
            self.assertEqual(json.loads(call('inspect', JOB).stdout), expected)
            doorway.read('UPDATE keys SET active=0')
            self.assertIn('unauthorized', call('inspect', JOB).stderr)
            doorway.read('UPDATE keys SET active=1, scopes=?', '[]')
            self.assertIn('profile_not_allowed', call('inspect', JOB).stderr)
            doorway.read('UPDATE keys SET scopes=?', json.dumps(['fiction']))
            doorway.read('INSERT INTO key_expiry VALUES (?,?)', CONNECTOR, now - 1)
            self.assertIn('unauthorized', call('inspect', JOB).stderr)
            doorway.read('DELETE FROM key_expiry')
            doorway.write_private('lab-profiles.json', json.dumps({'fiction': {**fiction, 'input': 'changed'}}))
            self.assertIn('profile_changed', call('inspect', JOB).stderr)
            doorway.read('UPDATE jobs SET expires=?', now - 1)
            self.assertIn('job_not_pending', call('inspect', JOB).stderr)
            self.assertEqual(json.loads(call('pending').stdout), [])

    def test_missing_or_unsafe_state_is_refused_without_creation(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            missing = root / 'missing'
            doorway = Doorway(root)
            def run(path):
                doorway.folder = path
                return doorway.run('pending')
            self.assertNotEqual(run(missing).returncode, 0)
            self.assertFalse(missing.exists())
            self.assertNotEqual(run(root).returncode, 0)
            self.assertEqual(list(root.iterdir()), [])
            doorway = Doorway(root, {'safe': {'agentId': 'echo', 'cwd': tmp, 'input': 'private'}})
            doorway.add_key('key-add', 'synthetic', 'safe')
            self.assertEqual(run(root).returncode, 0)
            link = root.parent / (root.name + '-link')
            link.symlink_to(root, target_is_directory=True)
            try:
                self.assertNotEqual(run(link).returncode, 0)
            finally:
                link.unlink()
            (root / 'lab.sqlite3').chmod(0o644)
            self.assertNotEqual(run(root).returncode, 0)
            self.assertEqual(sorted(p.name for p in root.iterdir()), ['lab-profiles.json', 'lab.sqlite3'])
            (root / 'lab.sqlite3').chmod(0o600)
            for suffix in ('-wal', '-shm', '-journal'):
                sidecar = root / ('lab.sqlite3' + suffix)
                sidecar.write_text('unsafe')
                before = {p.name: p.read_bytes() for p in root.iterdir()}
                self.assertNotEqual(run(root).returncode, 0)
                self.assertEqual({p.name: p.read_bytes() for p in root.iterdir()}, before)
                sidecar.unlink()
            (root / 'profiles.json').symlink_to(root / 'missing-broker')
            self.assertNotEqual(run(root).returncode, 0)
            (root / 'profiles.json').unlink()
            db = sqlite3.connect(root / 'lab.sqlite3')
            db.execute('PRAGMA journal_mode=WAL')
            db.close()
            before = {p.name: p.read_bytes() for p in root.iterdir()}
            self.assertNotEqual(run(root).returncode, 0)
            self.assertEqual({p.name: p.read_bytes() for p in root.iterdir()}, before)


if __name__ == '__main__':
    unittest.main()
