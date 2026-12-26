#!/usr/bin/env python3
"""Imported approvals against the Python inbox and a disposable Relay boundary."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer

from doorway_dispatch import BINARY, ROOT
import sys
sys.path.insert(0, str(ROOT))
from src import cloud_doorway as door, doorway_poll as poll


class DoorwayInbox(unittest.TestCase):
    def test_import_authorization_and_uncertain_results(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            profiles = {'safe': {'agentId': 'echo', 'cwd': tmp, 'input': 'private input'}}
            for name, content in [('lab-profiles.json', json.dumps(profiles)),
                                  ('inbox-profiles.json', '["safe"]'),
                                  ('runner.key', 'runner_' + 'x' * 43)]:
                path = root / name
                path.write_text(content)
                path.chmod(0o600)
            now = int(time.time())
            cloud = door.connect(root / 'cloud.sqlite3')
            key = door.issue(cloud, 'test', ['safe'], {'safe': None})
            principal = door.authenticate(cloud, 'Bearer ' + key, now)
            jobs = [door.dispatch_tool(cloud, principal, {'safe': None}, 'submit_job',
                                       {'profile': 'safe', 'requestId': 'case' + str(i)}, now)['jobId']
                    for i in range(3)]
            cloud.close()
            local = door.connect(root / 'lab.sqlite3')
            (root / 'lab.sqlite3').chmod(0o600)
            local.execute('CREATE TABLE poll_tracking (id TEXT PRIMARY KEY, reported TEXT)')
            with door.connect(root / 'cloud.sqlite3') as db:
                poll.import_jobs(local, poll.pull(db, {'safe': None}, now), profiles, now)
            captures, mode = [], ['ok']
            original = poll.authorize
            def capture(db, available, data, now=None):
                captures.append(data.copy())
                if mode[0] == 'ambiguous':
                    return {'authorized': True, 'binding': '0' * 64, 'validUntil': int(time.time()) + 3}
                return original(db, available, data, now)
            poll.authorize = capture
            class Relay(BaseHTTPRequestHandler):
                calls = []
                def log_message(self, *args):
                    pass
                def do_POST(self):
                    self.calls.append(json.loads(self.rfile.read(int(self.headers['Content-Length']))))
                    data = b'{"id":"task-1","status":"queued"}'
                    self.send_response(200)
                    self.send_header('Content-Length', str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)
            relay = HTTPServer(('127.0.0.1', 0), Relay)
            relay_thread = threading.Thread(target=relay.serve_forever, daemon=True)
            relay_thread.start()
            inbox = door.DoorwayServer(('127.0.0.1', 0), poll.Inbox)
            inbox.root = root
            inbox.authority = f'127.0.0.1:{inbox.server_port}'
            ready = threading.Event()
            def serve():
                with door.connect(root / 'cloud.sqlite3') as db:
                    inbox.db = db
                    ready.set()
                    inbox.serve_forever(poll_interval=0.02)
            thread = threading.Thread(target=serve, daemon=True)
            thread.start()
            self.assertTrue(ready.wait(5))
            env = os.environ.copy()
            for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                env.pop(key, None)
            env['AGENT_RELAY_TOKEN'] = 'test-owner'
            env['HTTP_PROXY'] = env['http_proxy'] = 'http://127.0.0.1:1'
            env['NO_PROXY'] = env['no_proxy'] = ''
            base = [str(BINARY), 'doorway', '--state', str(root), '--relay-port', str(relay.server_port)]
            def approve(job, inbox_port=True):
                row = local.execute('SELECT * FROM jobs WHERE id=?', (job,)).fetchone()
                digest = door.approval_view(row, profiles['safe'])[1]
                args = base + (['--inbox-port', str(inbox.server_port)] if inbox_port else [])
                return subprocess.run(args + ['approve', job, digest], env=env, capture_output=True, text=True), digest
            def status(job):
                return local.execute('SELECT status FROM jobs WHERE id=?', (job,)).fetchone()[0]
            try:
                result, digest = approve(jobs[0], False)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(status(jobs[0]), 'pending')
                result, _ = approve(jobs[0])
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(status(jobs[0]), 'queued')
                self.assertEqual(len(Relay.calls), 1)
                self.assertNotEqual(approve(jobs[0])[0].returncode, 0)
                self.assertEqual(set(captures[0]), {'operation', 'jobId', 'connectorId', 'profile', 'requestId', 'expires', 'binding'})
                for secret in (digest, tmp, 'private input', 'test-owner', key, 'runner_' + 'x' * 43):
                    self.assertNotIn(secret, json.dumps(captures))
                with door.connect(root / 'cloud.sqlite3') as db:
                    door.revoke(db, 'test')
                result, _ = approve(jobs[1])
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(status(jobs[1]), 'refused')
                self.assertEqual(len(Relay.calls), 1)
                mode[0] = 'ambiguous'
                result, _ = approve(jobs[2])
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(status(jobs[2]), 'claimed')
                self.assertNotEqual(approve(jobs[2])[0].returncode, 0)
                self.assertEqual(len(Relay.calls), 1)
            finally:
                poll.authorize = original
                inbox.shutdown()
                thread.join(5)
                inbox.server_close()
                relay.shutdown()
                relay_thread.join(5)
                relay.server_close()
                local.close()


if __name__ == '__main__':
    unittest.main()
