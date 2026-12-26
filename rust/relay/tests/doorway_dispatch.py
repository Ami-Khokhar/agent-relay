#!/usr/bin/env python3
"""Exercise owner claims against a disposable loopback Relay boundary."""
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'src'))
import cloud_doorway as door

BINARY = Path(os.environ.get('RELAY_NATIVE_BINARY', ROOT / 'rust/relay/target/debug/agent-relay'))


class DoorwayDispatch(unittest.TestCase):
    def test_claims_refusals_imported_jobs_and_duplicate_approvals(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            profiles = {'safe': {'agentId': 'echo', 'cwd': tmp, 'input': 'synthetic café'}}
            profile_path = root / 'lab-profiles.json'
            profile_path.write_text(json.dumps(profiles))
            profile_path.chmod(0o600)
            db_path = root / 'lab.sqlite3'
            db = door.connect(db_path)
            db_path.chmod(0o600)
            credential = door.issue(db, 'synthetic', ['safe'], profiles)
            principal = credential.split('.')[0].removeprefix('relay_')
            now = int(time.time())
            def job(request_id):
                job_id = door.dispatch_tool(db, principal, profiles, 'submit_job',
                                            {'profile': 'safe', 'requestId': request_id}, now)['jobId']
                row = db.execute('SELECT * FROM jobs WHERE id=?', (job_id,)).fetchone()
                return job_id, door.approval_view(row, profiles['safe'])[1]
            def status(job_id):
                return db.execute('SELECT status FROM jobs WHERE id=?', (job_id,)).fetchone()[0]
            mode = ['ok']
            received = threading.Event()
            release = threading.Event()
            seen = []
            class Handler(BaseHTTPRequestHandler):
                def log_message(self, *args):
                    pass

                def do_POST(self):
                    assert self.path == '/v1/tasks'
                    assert self.headers['Authorization'] == 'Bearer synthetic-owner'
                    body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                    job_id = body['requestId'].removeprefix('doorway-')
                    with sqlite3.connect('file:%s?mode=ro' % db_path, uri=True) as check:
                        claimed = check.execute('SELECT status FROM jobs WHERE id=?', (job_id,)).fetchone()[0]
                    seen.append((claimed, body))
                    if mode[0] == 'hold':
                        received.set()
                        release.wait(timeout=5)
                    if mode[0] == 'lost':
                        self.connection.shutdown(2)
                        self.connection.close()
                        return
                    if mode[0] == 'refused':
                        code, body = 404, {'error': 'unknown_agent'}
                    elif mode[0] == 'ambiguous':
                        code, body = 500, {'error': 'unknown_agent'}
                    elif mode[0] == 'redirect':
                        code, body = 302, {'id': 'task-1'}
                    else:
                        code, body = 200, {'id': 'task-1', 'status': 'queued'}
                    data = json.dumps(body).encode()
                    self.send_response(code)
                    self.send_header('Content-Type', 'application/json')
                    self.send_header('Content-Length', str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)
            server = HTTPServer(('127.0.0.1', 0), Handler)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            env = os.environ.copy()
            for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                env.pop(key, None)
            env['AGENT_RELAY_TOKEN'] = 'synthetic-owner'
            command = [str(BINARY), 'doorway', '--state', str(root),
                       '--relay-port', str(server.server_port)]
            def cli(*args, context=env):
                return subprocess.run(command + list(args), env=context, capture_output=True,
                                      text=True, timeout=12)
            try:
                first, digest = job('first')
                self.assertNotEqual(cli('approve', first, '0' * 64).returncode, 0)
                self.assertEqual(status(first), 'pending')
                self.assertEqual(seen, [])
                for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                    result = cli('approve', first, digest, context=dict(env, **{key: 'worker'}))
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn('owner', result.stderr)
                result = cli('approve', first, digest)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, '')
                self.assertEqual(status(first), 'queued')
                self.assertEqual(seen[0][0], 'claimed')
                self.assertTrue(seen[0][1]['readOnly'])
                self.assertEqual(seen[0][1]['input'], profiles['safe']['input'])
                self.assertNotEqual(cli('approve', first, digest).returncode, 0)
                refused, digest = job('refused')
                mode[0] = 'refused'
                self.assertNotEqual(cli('approve', refused, digest).returncode, 0)
                self.assertEqual(status(refused), 'refused')
                unknown, digest = job('ambiguous')
                mode[0] = 'ambiguous'
                self.assertNotEqual(cli('approve', unknown, digest).returncode, 0)
                self.assertEqual(status(unknown), 'claimed')
                lost, digest = job('lost')
                mode[0] = 'lost'
                self.assertNotEqual(cli('approve', lost, digest).returncode, 0)
                self.assertEqual(status(lost), 'claimed')
                db.execute("UPDATE jobs SET status='denied' WHERE id IN (?,?)", (unknown, lost))
                redirected, digest = job('redirect')
                mode[0] = 'redirect'
                self.assertNotEqual(cli('approve', redirected, digest).returncode, 0)
                self.assertEqual(status(redirected), 'claimed')
                db.execute("UPDATE jobs SET status='denied' WHERE id=?", (redirected,))
                denied, _ = job('deny')
                self.assertEqual(cli('deny', denied).returncode, 0)
                self.assertEqual(status(denied), 'denied')
                expired, digest = job('expired')
                db.execute('UPDATE jobs SET expires=? WHERE id=?', (now - 1, expired))
                self.assertNotEqual(cli('approve', expired, digest).returncode, 0)
                self.assertNotEqual(cli('deny', expired).returncode, 0)
                revoked, digest = job('revoked')
                db.execute('UPDATE keys SET active=0 WHERE id=?', (principal,))
                before = len(seen)
                self.assertNotEqual(cli('approve', revoked, digest).returncode, 0)
                self.assertEqual(status(revoked), 'pending')
                self.assertEqual(len(seen), before)
                db.execute('UPDATE keys SET active=1 WHERE id=?', (principal,))
                db.execute('UPDATE jobs SET status=\'denied\' WHERE id=?', (revoked,))
                imported, digest = job('imported')
                db.execute('CREATE TABLE poll_tracking(id TEXT PRIMARY KEY)')
                db.execute('INSERT INTO poll_tracking VALUES(?)', (imported,))
                db.execute('UPDATE keys SET digest=NULL WHERE id=?', (principal,))
                before = len(seen)
                self.assertNotEqual(cli('approve', imported, digest).returncode, 0)
                self.assertNotEqual(cli('deny', imported).returncode, 0)
                self.assertEqual(status(imported), 'pending')
                self.assertEqual(len(seen), before)
                db.execute('UPDATE keys SET digest=? WHERE id=?', ('local', principal))
                self.assertIn('approval_origin_unresolved', cli('approve', imported, digest).stderr)
                self.assertEqual(status(imported), 'pending')
                self.assertEqual(len(seen), before)
                db.execute('DELETE FROM poll_tracking WHERE id=?', (imported,))
                db.execute('UPDATE jobs SET status=\'denied\' WHERE id=?', (imported,))
                concurrent, digest = job('concurrent')
                mode[0] = 'hold'
                first_process = subprocess.Popen(command + ['approve', concurrent, digest], env=env,
                                                 stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
                try:
                    self.assertTrue(received.wait(timeout=5))
                    self.assertEqual(status(concurrent), 'claimed')
                    self.assertNotEqual(cli('approve', concurrent, digest).returncode, 0)
                finally:
                    release.set()
                    out, err = first_process.communicate(timeout=8)
                self.assertEqual(first_process.returncode, 0, out + err)
                self.assertEqual(status(concurrent), 'queued')
                self.assertEqual(sum(item[1]['requestId'] == 'doorway-' + concurrent for item in seen), 1)
            finally:
                release.set()
                db.close()
                server.shutdown()
                thread.join()
                server.server_close()


if __name__ == '__main__':
    unittest.main()
