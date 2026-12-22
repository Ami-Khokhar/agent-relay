"""Opt-in console mutations against disposable private state."""
import http.client
import json
import os
from pathlib import Path
import pty
import re
import select
import socket
import subprocess
import tempfile
import time
import unittest
from doorway_dispatch import BINARY, door


class ConsoleControls(unittest.TestCase):
    def test_opt_in_controls_and_transactional_guards(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            inbox, local = root / 'inbox', root / 'local'
            inbox.mkdir(mode=0o700)
            local.mkdir(mode=0o700)
            for state in (inbox, local):
                with door.connect(state / 'lab.sqlite3'):
                    pass
                (state / 'lab.sqlite3').chmod(0o600)
            path = inbox / 'inbox-profiles.json'
            path.write_text('["safe","other"]')
            path.chmod(0o600)
            profiles = {'safe': {'agentId': 'echo', 'cwd': tmp, 'input': 'private'}}
            with door.connect(local / 'lab.sqlite3') as db:
                token = door.issue(db, 'local', ['safe'], profiles)
                principal = door.authenticate(db, 'Bearer ' + token, int(time.time()))
                job = door.dispatch_tool(db, principal, profiles, 'submit_job',
                                         {'profile': 'safe', 'requestId': 'one'}, int(time.time()))['jobId']
            with socket.socket() as sock:
                sock.bind(('127.0.0.1', 0))
                port = sock.getsockname()[1]
            env = os.environ.copy()
            for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                env.pop(key, None)
            command = [str(BINARY), 'console', '--inbox-state', str(inbox), '--local-state', str(local),
                       '--port', str(port), '--allow-key-management', '--allow-job-denial']
            master, slave = pty.openpty()
            proc = subprocess.Popen(command, env=env, stdout=slave, stderr=slave)
            os.close(slave)
            try:
                output = b''
                deadline = time.monotonic() + 5
                while b'One-time code:' not in output and time.monotonic() < deadline:
                    if select.select([master], [], [], .2)[0]:
                        output += os.read(master, 4096)
                match = re.search(rb'One-time code: ([A-Za-z0-9_-]+)', output)
                self.assertIsNotNone(match, output)
                origin = f'http://127.0.0.1:{port}'
                def request(path, data, headers):
                    conn = http.client.HTTPConnection('127.0.0.1', port, timeout=4)
                    body = json.dumps(data).encode()
                    conn.request('POST', '/api/console/v1' + path, body,
                                 {'Content-Type': 'application/json', **headers})
                    response = conn.getresponse()
                    result = json.loads(response.read())
                    headers = dict(response.getheaders())
                    status = response.status
                    conn.close()
                    return status, headers, result
                status, headers, value = request('/session', {'code': match.group(1).decode()}, {'Origin': origin})
                self.assertEqual(status, 200)
                auth = {'Origin': origin, 'Cookie': headers['Set-Cookie'].split(';')[0], 'X-Console-CSRF': value['csrf']}
                self.assertEqual(request('/keys', {'name': 'new', 'profiles': ['safe'], 'ttlSeconds': 299}, auth)[0], 400)
                self.assertEqual(request('/keys', {'name': 'new', 'profiles': ['safe', 'safe'], 'ttlSeconds': 300}, auth)[0], 400)
                self.assertEqual(request('/keys', {'name': 'new', 'profiles': ['safe'], 'ttlSeconds': 300}, {**auth, 'X-Console-CSRF': 'wrong'})[0], 403)
                status, _, created = request('/keys', {'name': 'new', 'profiles': ['safe'], 'ttlSeconds': 300}, auth)
                self.assertEqual(status, 200)
                self.assertGreater(created['expiresAt'], int(time.time()))
                conn = http.client.HTTPConnection('127.0.0.1', port, timeout=4)
                conn.request('GET', '/api/console/v1/summary', headers={'Cookie': auth['Cookie']})
                summary = json.loads(conn.getresponse().read())
                conn.close()
                self.assertTrue(summary['capabilities']['keysWrite'])
                self.assertTrue(summary['capabilities']['jobDeny'])
                self.assertNotIn(created['key'], json.dumps(summary))
                with door.connect(inbox / 'lab.sqlite3') as db:
                    old = door.authenticate(db, 'Bearer ' + created['key'], int(time.time()))
                self.assertEqual(request('/keys/replace', {'name': 'new', 'revision': '0' * 64, 'ttlSeconds': 300}, auth)[0], 409)
                self.assertEqual(request('/keys/replace', {'name': 'new', 'revision': created['revision'], 'ttlSeconds': 299}, auth)[0], 400)
                with door.connect(inbox / 'lab.sqlite3') as db:
                    self.assertEqual(door.authenticate(db, 'Bearer ' + created['key'], int(time.time())), old)
                with door.connect(inbox / 'lab.sqlite3') as db:
                    db.execute("CREATE TRIGGER block_replace BEFORE INSERT ON keys WHEN NEW.name='new' BEGIN SELECT RAISE(ABORT, 'fixture'); END")
                self.assertEqual(request('/keys/replace', {'name': 'new', 'revision': created['revision'], 'ttlSeconds': 300}, auth)[0], 503)
                with door.connect(inbox / 'lab.sqlite3') as db:
                    self.assertEqual(door.authenticate(db, 'Bearer ' + created['key'], int(time.time())), old)
                    db.execute('DROP TRIGGER block_replace')
                status, _, replaced = request('/keys/replace', {'name': 'new', 'revision': created['revision'], 'ttlSeconds': 300}, auth)
                self.assertEqual(status, 200)
                self.assertNotEqual(replaced['key'], created['key'])
                with door.connect(inbox / 'lab.sqlite3') as db:
                    with self.assertRaises(door.Refusal):
                        door.authenticate(db, 'Bearer ' + created['key'], int(time.time()))
                    door.authenticate(db, 'Bearer ' + replaced['key'], int(time.time()))
                self.assertEqual(request('/keys/revoke', {'name': 'new', 'revision': created['revision']}, auth)[0], 409)
                self.assertEqual(request('/keys/revoke', {'name': 'new', 'revision': replaced['revision']}, auth)[0], 200)
                with door.connect(inbox / 'lab.sqlite3') as db:
                    with self.assertRaises(door.Refusal):
                        door.authenticate(db, 'Bearer ' + replaced['key'], int(time.time()))
                self.assertEqual(request('/jobs/deny', {'id': job}, auth)[0], 200)
                self.assertEqual(request('/jobs/deny', {'id': job}, auth)[0], 409)
                with door.connect(local / 'lab.sqlite3') as db:
                    self.assertEqual(db.execute('SELECT status FROM jobs WHERE id=?', (job,)).fetchone()[0], 'denied')
            finally:
                proc.terminate()
                proc.wait(timeout=5)
                os.close(master)


if __name__ == '__main__':
    unittest.main()
