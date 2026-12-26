#!/usr/bin/env python3
"""Native read-only Doorway inspection matches the Python lab."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))
from src import cloud_doorway as reference

BINARY = ROOT / 'rust/relay/target/debug/agent-relay'


class DoorwayRead(unittest.TestCase):
    def test_python_parity_unicode_and_refusals_leave_state_unchanged(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            profiles = {'fiction': {'agentId': 'reader', 'cwd': '/tmp/fiction',
                                    'input': 'café, 😀, 雪, and DEL \x7f'}}
            profile_file = root / 'lab-profiles.json'
            profile_file.write_text(json.dumps(profiles))
            profile_file.chmod(0o600)
            db_path = root / 'lab.sqlite3'
            db = reference.connect(db_path)
            db_path.chmod(0o600)
            token = reference.issue(db, 'synthetic', ['fiction'], profiles)
            principal = token.split('.')[0].removeprefix('relay_')
            now = int(time.time())
            job = reference.dispatch_tool(db, principal, profiles, 'submit_job',
                                          {'profile': 'fiction', 'requestId': 'request'}, now)['jobId']
            row, (effective, digest) = reference.inspect_job(db, profiles, job, now)
            expected = {'job': job, 'connectorId': principal, 'expires': row['expires'],
                        'profile': 'fiction', 'effective': effective, 'approvalDigest': digest}
            pending = [dict(row) for row in db.execute(
                "SELECT id,profile,principal,expires FROM jobs WHERE status='pending' AND expires>? ORDER BY created", (now,))]
            db.close()
            env = os.environ.copy()
            for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                env.pop(key, None)

            def call(*args, context=env):
                return subprocess.run([str(BINARY), 'doorway', '--state', str(root), *args],
                                      env=context, capture_output=True, text=True, timeout=10)

            before = {p.name: p.read_bytes() for p in root.iterdir()}
            result = call('pending')
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(json.loads(result.stdout), pending)
            result = call('inspect', job)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(json.loads(result.stdout), expected)
            self.assertEqual({p.name: p.read_bytes() for p in root.iterdir()}, before)
            for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                result = call('inspect', job, context=dict(env, **{key: 'synthetic'}))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('owner', result.stderr)
            self.assertIn('unknown_job', call('inspect', 'missing').stderr)
            writer = reference.connect(db_path)
            try:
                writer.execute('BEGIN IMMEDIATE')
                writer.execute('UPDATE keys SET active=0 WHERE id=?', (principal,))
                self.assertNotEqual(call('inspect', job).returncode, 0)
            finally:
                writer.execute('ROLLBACK')
                writer.close()
            self.assertEqual(json.loads(call('inspect', job).stdout), expected)
            db = reference.connect(db_path)
            db.execute('UPDATE keys SET active=0 WHERE id=?', (principal,))
            db.close()
            self.assertIn('unauthorized', call('inspect', job).stderr)
            db = reference.connect(db_path)
            db.execute('UPDATE keys SET active=1, scopes=? WHERE id=?', ('[]', principal))
            db.close()
            self.assertIn('profile_not_allowed', call('inspect', job).stderr)
            db = reference.connect(db_path)
            db.execute('UPDATE keys SET scopes=? WHERE id=?', (json.dumps(['fiction']), principal))
            db.execute('INSERT INTO key_expiry VALUES (?,?)', (principal, now - 1))
            db.close()
            self.assertIn('unauthorized', call('inspect', job).stderr)
            db = reference.connect(db_path)
            db.execute('DELETE FROM key_expiry WHERE id=?', (principal,))
            db.close()
            profile_file.write_text(json.dumps({'fiction': {**profiles['fiction'], 'input': 'changed'}}))
            self.assertIn('profile_changed', call('inspect', job).stderr)
            db = reference.connect(db_path)
            db.execute('UPDATE jobs SET expires=? WHERE id=?', (now - 1, job))
            db.close()
            self.assertIn('job_not_pending', call('inspect', job).stderr)
            self.assertEqual(json.loads(call('pending').stdout), [])

    def test_missing_or_unsafe_state_is_refused_without_creation(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            missing = root / 'missing'
            def run(path):
                return subprocess.run([str(BINARY), 'doorway', '--state', str(path), 'pending'],
                                      capture_output=True, text=True, timeout=10)
            self.assertNotEqual(run(missing).returncode, 0)
            self.assertFalse(missing.exists())
            self.assertNotEqual(run(root).returncode, 0)
            self.assertEqual(list(root.iterdir()), [])
            db = reference.connect(root / 'lab.sqlite3')
            db.close()
            (root / 'lab.sqlite3').chmod(0o600)
            link = root.parent / (root.name + '-link')
            link.symlink_to(root, target_is_directory=True)
            try:
                self.assertNotEqual(run(link).returncode, 0)
            finally:
                link.unlink()
            (root / 'lab.sqlite3').chmod(0o644)
            self.assertNotEqual(run(root).returncode, 0)
            self.assertEqual(sorted(p.name for p in root.iterdir()), ['lab.sqlite3'])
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
            db = reference.connect(root / 'lab.sqlite3')
            db.execute('PRAGMA journal_mode=WAL')
            db.close()
            before = {p.name: p.read_bytes() for p in root.iterdir()}
            self.assertNotEqual(run(root).returncode, 0)
            self.assertEqual({p.name: p.read_bytes() for p in root.iterdir()}, before)


if __name__ == '__main__':
    unittest.main()
