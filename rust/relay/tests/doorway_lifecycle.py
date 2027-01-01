#!/usr/bin/env python3
"""Owner lifecycle of connector keys and jobs in the doorway state."""
import fcntl
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import unittest

from helper import TOKEN, Doorway, doorway_tool, send_json, start_http_server, stop_http_server


class DoorwayLifecycle(unittest.TestCase):
    def test_keys_refresh_and_resolve(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            doorway = Doorway(root, {'safe': {'agentId': 'echo', 'cwd': tmp, 'input': 'private'}})
            entered, release = threading.Event(), threading.Event()
            states = ['queued']
            codes = [200]
            calls = []
            def handle(request):
                calls.append((request.path, request.headers['Authorization']))
                entered.set()
                release.wait(5)
                send_json(request, codes[0], {'status': states[0]})
            server, port = start_http_server(handle)
            def run(*args, **env):
                return doorway.run('--relay-port', port, *args, **env)
            try:
                for operation in [('key-add', 'bad', 'missing'), ('key-revoke', 'missing'),
                                  ('refresh', 'missing'), ('resolve-unknown', 'missing')]:
                    self.assertNotEqual(run(*operation, AGENT_RELAY_WORKER_TOKEN='worker').returncode, 0)
                self.assertNotEqual(run('key-add', 'bad', 'missing').returncode, 0)
                self.assertFalse((root / 'lab.sqlite3').exists())
                issued = run('key-add', 'sample', 'safe', 'safe')
                self.assertEqual(issued.returncode, 0, issued.stderr)
                token = issued.stdout.strip()
                self.assertRegex(token, r'^relay_[a-f0-9]{32}\.[A-Za-z0-9_-]{43}$')
                self.assertEqual((root / 'lab.sqlite3').stat().st_mode & 0o777, 0o600)
                db = doorway.database()
                connector = doorway.serve('serve')
                try:
                    self.assertEqual(doorway_tool(connector, token, 'list_profiles'), {'profiles': ['safe']})
                    self.assertNotEqual(run('key-add', 'sample', 'safe').returncode, 0)
                    self.assertEqual(run('key-revoke', 'sample').returncode, 0)
                    self.assertEqual(doorway_tool(connector, token, 'list_profiles'), 401)
                    new, principal = doorway.add_key('key-add', 'sample', 'safe')
                    self.assertNotEqual(new, token)
                    self.assertNotEqual(run('key-revoke', 'missing').returncode, 0)
                    self.assertEqual(doorway_tool(connector, new, 'list_profiles'), {'profiles': ['safe']})
                    job = doorway.add_job(principal, 'safe', 'first')
                    db.execute("UPDATE jobs SET status='claimed' WHERE id=?", (job,))
                    lock_path = root / 'owner-dispatch.lock'
                    with lock_path.open('w') as lock:
                        os.chmod(lock_path, 0o600)
                        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                        self.assertNotEqual(run('resolve-unknown', job).returncode, 0)
                    self.assertEqual(run('resolve-unknown', job).returncode, 0)
                    self.assertNotEqual(run('resolve-unknown', job).returncode, 0)
                    self.assertEqual(doorway.status(job), 'dispatch_unknown')
                    db.execute("UPDATE jobs SET status='submitted', relay_id='task-1' WHERE id=?", (job,))
                    proc = subprocess.Popen(doorway.command('--relay-port', port, 'refresh', job), env=doorway.env, text=True,
                                            stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                    self.assertTrue(entered.wait(5))
                    db.execute("UPDATE jobs SET status='running' WHERE id=?", (job,))
                    release.set()
                    out, err = proc.communicate(timeout=8)
                    self.assertEqual(proc.returncode, 0, out + err)
                    self.assertEqual(doorway.status(job), 'running')
                    self.assertEqual(calls, [('/v1/tasks/task-1', 'Bearer ' + TOKEN)])
                    codes[0] = 302
                    states[0] = 'completed'
                    self.assertNotEqual(run('refresh', job).returncode, 0)
                    self.assertEqual(doorway.status(job), 'running')
                    codes[0] = 200
                    self.assertEqual(run('refresh', job).returncode, 0)
                    self.assertEqual(doorway.status(job), 'completed')
                    self.assertEqual(run('refresh', job).returncode, 0)
                    self.assertEqual(len(calls), 3)
                finally:
                    connector.stop()
                    db.close()
            finally:
                release.set()
                stop_http_server(server)


if __name__ == '__main__':
    unittest.main()
