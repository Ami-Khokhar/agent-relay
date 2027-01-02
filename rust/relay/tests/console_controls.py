"""Opt-in console mutations against disposable private state."""
import http.client
import json
import os
from pathlib import Path
import pty
import re
import select
import subprocess
import tempfile
import time
import unittest

from helper import BINARY, Doorway, doorway_tool, free_port


class ConsoleControls(unittest.TestCase):
    def test_opt_in_controls_and_transactional_guards(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            inbox, local = root / 'inbox', root / 'local'
            cloud = Doorway(inbox, advertised=['safe', 'other'])
            doorway = Doorway(local, {'safe': {'agentId': 'echo', 'cwd': tmp, 'input': 'private'}})
            cloud.create_database()
            cloud.run('init-runner-key')
            job = doorway.add_job(doorway.add_key('key-add', 'local', 'safe')[1], 'safe', 'one')
            port = free_port()
            command = [str(BINARY), 'console', '--inbox-state', str(inbox), '--local-state', str(local),
                       '--port', str(port), '--allow-key-management', '--allow-job-denial']
            master, slave = pty.openpty()
            proc = subprocess.Popen(command, stdout=slave, stderr=slave)
            os.close(slave)
            connector = cloud.serve('serve-inbox')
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
                accepted = {'profiles': ['safe']}
                self.assertEqual(doorway_tool(connector, created['key'], 'list_profiles'), accepted)
                self.assertEqual(request('/keys/replace', {'name': 'new', 'revision': '0' * 64, 'ttlSeconds': 300}, auth)[0], 409)
                self.assertEqual(request('/keys/replace', {'name': 'new', 'revision': created['revision'], 'ttlSeconds': 299}, auth)[0], 400)
                self.assertEqual(doorway_tool(connector, created['key'], 'list_profiles'), accepted)
                cloud.read("CREATE TRIGGER block_replace BEFORE INSERT ON keys WHEN NEW.name='new' BEGIN SELECT RAISE(ABORT, 'fixture'); END")
                self.assertEqual(request('/keys/replace', {'name': 'new', 'revision': created['revision'], 'ttlSeconds': 300}, auth)[0], 503)
                self.assertEqual(doorway_tool(connector, created['key'], 'list_profiles'), accepted)
                cloud.read('DROP TRIGGER block_replace')
                status, _, replaced = request('/keys/replace', {'name': 'new', 'revision': created['revision'], 'ttlSeconds': 300}, auth)
                self.assertEqual(status, 200)
                self.assertNotEqual(replaced['key'], created['key'])
                self.assertEqual(doorway_tool(connector, created['key'], 'list_profiles'), 401)
                self.assertEqual(doorway_tool(connector, replaced['key'], 'list_profiles'), accepted)
                self.assertEqual(request('/keys/revoke', {'name': 'new', 'revision': created['revision']}, auth)[0], 409)
                self.assertEqual(request('/keys/revoke', {'name': 'new', 'revision': replaced['revision']}, auth)[0], 200)
                self.assertEqual(doorway_tool(connector, replaced['key'], 'list_profiles'), 401)
                self.assertEqual(request('/jobs/deny', {'id': job}, auth)[0], 200)
                self.assertEqual(request('/jobs/deny', {'id': job}, auth)[0], 409)
                self.assertEqual(doorway.status(job), 'denied')
            finally:
                connector.stop()
                proc.terminate()
                proc.wait(timeout=5)
                os.close(master)


if __name__ == '__main__':
    unittest.main()
