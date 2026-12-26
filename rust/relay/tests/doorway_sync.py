"""Exercise native synchronization with a disposable Python inbox."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import time
import unittest
from doorway_dispatch import BINARY, ROOT
import sys
sys.path.insert(0, str(ROOT))
from src import cloud_doorway as door, doorway_poll as poll


class DoorwaySync(unittest.TestCase):
    def test_sync_import_report_retry_and_private_key(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            profiles = {'safe': {'agentId': 'echo', 'cwd': tmp, 'input': 'secret input'}}
            for filename, data in [('lab-profiles.json', json.dumps(profiles)), ('inbox-profiles.json', '["safe"]')]:
                path = root / filename
                path.write_text(data)
                path.chmod(0o600)
            env = os.environ.copy()
            for name in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                env.pop(name, None)
            base = [str(BINARY), 'doorway', '--state', tmp]
            def run(*args, context=env):
                return subprocess.run(base + list(args), env=context, capture_output=True, text=True, timeout=10)
            self.assertNotEqual(run('init-runner-key', context=dict(env, AGENT_RELAY_WORKER_TOKEN='worker')).returncode, 0)
            self.assertEqual(run('init-runner-key').returncode, 0)
            self.assertEqual((root / 'runner.key').stat().st_mode & 0o777, 0o600)
            self.assertNotEqual(run('init-runner-key').returncode, 0)
            with door.connect(root / 'cloud.sqlite3') as db:
                token = door.issue(db, 'connector', ['safe'], {'safe': None})
                principal = door.authenticate(db, 'Bearer ' + token, int(time.time()))
                job = door.dispatch_tool(db, principal, {'safe': None}, 'submit_job',
                                         {'profile': 'safe', 'requestId': 'fixture'}, int(time.time()))['jobId']
            sent = []
            original_record_fn = poll.record
            def capture_record(db, job_id, status):
                sent.append({'jobId': job_id, 'status': status})
                return original_record_fn(db, job_id, status)
            poll.record = capture_record
            inbox = door.DoorwayServer(('127.0.0.1', 0), poll.Inbox)
            inbox.root, inbox.authority = root, f'127.0.0.1:{inbox.server_port}'
            ready = threading.Event()
            def serve():
                with door.connect(root / 'cloud.sqlite3') as db:
                    inbox.db = db
                    ready.set()
                    inbox.serve_forever(poll_interval=0.02)
            thread = threading.Thread(target=serve, daemon=True)
            thread.start()
            self.assertTrue(ready.wait(5))
            args = ['--inbox-port', str(inbox.server_port), 'sync-once']
            try:
                first = run(*args)
                self.assertEqual(first.returncode, 0, first.stderr)
                self.assertIn('Imported 1', first.stdout)
                self.assertIn('Imported 0', run(*args).stdout)
                with door.connect(root / 'lab.sqlite3') as db:
                    self.assertEqual(db.execute('SELECT status FROM jobs WHERE id=?', (job,)).fetchone()[0], 'pending')
                    db.execute("UPDATE jobs SET status='claimed' WHERE id=?", (job,))
                original_record = poll.record
                def fail_record(*args):
                    raise ValueError('synthetic failure')
                poll.record = fail_record
                try:
                    self.assertNotEqual(run(*args).returncode, 0)
                finally:
                    poll.record = original_record
                with door.connect(root / 'lab.sqlite3') as db:
                    self.assertIsNone(db.execute('SELECT reported FROM poll_tracking WHERE id=?', (job,)).fetchone()[0])
                self.assertEqual(run(*args).returncode, 0)
                with door.connect(root / 'cloud.sqlite3') as db:
                    self.assertEqual(db.execute('SELECT status FROM jobs WHERE id=?', (job,)).fetchone()[0], 'claimed')
                self.assertEqual(run(*args).returncode, 0)
                self.assertEqual(sent, [{'jobId': job, 'status': 'claimed'}])
                for secret in (token, tmp, 'secret input', (root / 'runner.key').read_text().strip()):
                    self.assertNotIn(secret, json.dumps(sent))
                original_pull = poll.pull
                valid = {'jobId': 'a' * 32, 'connectorId': 'b' * 32, 'profile': 'safe',
                         'requestId': 'another', 'expires': int(time.time()) + 300}
                poll.pull = lambda *args: {'jobs': [valid, {'bad': True}]}
                try:
                    self.assertNotEqual(run(*args).returncode, 0)
                finally:
                    poll.pull = original_pull
                with door.connect(root / 'lab.sqlite3') as db:
                    self.assertEqual(db.execute('SELECT count(*) FROM jobs WHERE id=?', ('a' * 32,)).fetchone()[0], 0)
            finally:
                poll.record = original_record_fn
                inbox.shutdown()
                thread.join(5)
                inbox.server_close()
