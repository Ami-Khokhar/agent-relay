#!/usr/bin/env python3
"""Native owner lifecycle interoperability with Python doorway state."""
import fcntl
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer

from doorway_dispatch import BINARY, door


class DoorwayLifecycle(unittest.TestCase):
    def test_keys_refresh_and_resolve(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            profiles = {'safe': {'agentId': 'echo', 'cwd': tmp, 'input': 'private'}}
            path = root / 'lab-profiles.json'
            path.write_text(json.dumps(profiles))
            path.chmod(0o600)
            entered, release = threading.Event(), threading.Event()
            states = ['queued']
            codes = [200]
            calls = []
            class Handler(BaseHTTPRequestHandler):
                def log_message(self, *args):
                    pass
                def do_GET(self):
                    calls.append((self.path, self.headers['Authorization']))
                    entered.set()
                    release.wait(5)
                    data = json.dumps({'status': states[0]}).encode()
                    self.send_response(codes[0])
                    self.send_header('Content-Length', str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)
            server = HTTPServer(('127.0.0.1', 0), Handler)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            env = os.environ.copy()
            for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                env.pop(key, None)
            env.update(AGENT_RELAY_TOKEN='test-owner', HTTP_PROXY='http://127.0.0.1:1', NO_PROXY='')
            base = [str(BINARY), 'doorway', '--state', tmp, '--relay-port', str(server.server_port)]
            def run(*args, context=env):
                return subprocess.run(base + list(args), env=context, text=True, capture_output=True, timeout=10)
            try:
                for operation in [('key-add', 'bad', 'missing'), ('key-revoke', 'missing'),
                                  ('refresh', 'missing'), ('resolve-unknown', 'missing')]:
                    worker = dict(env, AGENT_RELAY_WORKER_TOKEN='worker')
                    self.assertNotEqual(run(*operation, context=worker).returncode, 0)
                self.assertNotEqual(run('key-add', 'bad', 'missing').returncode, 0)
                self.assertFalse((root / 'lab.sqlite3').exists())
                issued = run('key-add', 'sample', 'safe', 'safe')
                self.assertEqual(issued.returncode, 0, issued.stderr)
                token = issued.stdout.strip()
                self.assertRegex(token, r'^relay_[a-f0-9]{32}\.[A-Za-z0-9_-]{43}$')
                self.assertEqual((root / 'lab.sqlite3').stat().st_mode & 0o777, 0o600)
                db = door.connect(root / 'lab.sqlite3')
                try:
                    principal = door.authenticate(db, 'Bearer ' + token, int(time.time()))
                    self.assertEqual(door.scoped(db, principal, profiles), {'safe'})
                    self.assertNotEqual(run('key-add', 'sample', 'safe').returncode, 0)
                    self.assertEqual(run('key-revoke', 'sample').returncode, 0)
                    with self.assertRaises(door.Refusal):
                        door.authenticate(db, 'Bearer ' + token, int(time.time()))
                    new = run('key-add', 'sample', 'safe')
                    self.assertEqual(new.returncode, 0, new.stderr)
                    self.assertNotEqual(new.stdout.strip(), token)
                    self.assertNotEqual(run('key-revoke', 'missing').returncode, 0)
                    new_id = door.authenticate(db, 'Bearer ' + new.stdout.strip(), int(time.time()))
                    job = door.dispatch_tool(db, new_id, profiles, 'submit_job',
                                             {'profile': 'safe', 'requestId': 'first'}, int(time.time()))['jobId']
                    db.execute("UPDATE jobs SET status='claimed' WHERE id=?", (job,))
                    lock_path = root / 'owner-dispatch.lock'
                    with lock_path.open('w') as lock:
                        os.chmod(lock_path, 0o600)
                        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                        self.assertNotEqual(run('resolve-unknown', job).returncode, 0)
                    self.assertEqual(run('resolve-unknown', job).returncode, 0)
                    self.assertNotEqual(run('resolve-unknown', job).returncode, 0)
                    self.assertEqual(db.execute('SELECT status FROM jobs WHERE id=?', (job,)).fetchone()[0], 'dispatch_unknown')
                    db.execute("UPDATE jobs SET status='submitted', relay_id='task-1' WHERE id=?", (job,))
                    proc = subprocess.Popen(base + ['refresh', job], env=env, text=True,
                                            stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                    self.assertTrue(entered.wait(5))
                    db.execute("UPDATE jobs SET status='running' WHERE id=?", (job,))
                    release.set()
                    out, err = proc.communicate(timeout=8)
                    self.assertEqual(proc.returncode, 0, out + err)
                    self.assertEqual(db.execute('SELECT status FROM jobs WHERE id=?', (job,)).fetchone()[0], 'running')
                    self.assertEqual(calls, [('/v1/tasks/task-1', 'Bearer test-owner')])
                    codes[0] = 302
                    states[0] = 'completed'
                    self.assertNotEqual(run('refresh', job).returncode, 0)
                    self.assertEqual(db.execute('SELECT status FROM jobs WHERE id=?', (job,)).fetchone()[0], 'running')
                    codes[0] = 200
                    self.assertEqual(run('refresh', job).returncode, 0)
                    self.assertEqual(db.execute('SELECT status FROM jobs WHERE id=?', (job,)).fetchone()[0], 'completed')
                    self.assertEqual(run('refresh', job).returncode, 0)
                    self.assertEqual(len(calls), 3)
                finally:
                    db.close()
            finally:
                release.set()
                server.shutdown()
                thread.join(5)
                server.server_close()
