"""Native doorway MCP over actual disposable loopback sockets."""
import http.client
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
import unittest
from doorway_dispatch import BINARY, door


class DoorwayMcp(unittest.TestCase):
    def test_scoped_mcp_and_http_guards(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            profiles = {'safe': {'agentId': 'echo', 'cwd': tmp, 'input': 'private input'}}
            path = root / 'lab-profiles.json'
            path.write_text(json.dumps(profiles))
            path.chmod(0o600)
            db = door.connect(root / 'lab.sqlite3')
            (root / 'lab.sqlite3').chmod(0o600)
            token = door.issue(db, 'sample', ['safe'], profiles)
            with socket.socket() as sock:
                sock.bind(('127.0.0.1', 0))
                port = sock.getsockname()[1]
            env = os.environ.copy()
            for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                env.pop(key, None)
            worker = subprocess.run([str(BINARY), 'doorway', '--state', tmp, 'serve', '--port', str(port)],
                                    env=dict(env, AGENT_RELAY_WORKER_TOKEN='worker'), capture_output=True)
            self.assertNotEqual(worker.returncode, 0)
            proc = subprocess.Popen([str(BINARY), 'doorway', '--state', tmp, 'serve', '--port', str(port)],
                                    env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            def send(payload, headers=None, method='POST', path='/mcp'):
                conn = http.client.HTTPConnection('127.0.0.1', port, timeout=3)
                data = payload if isinstance(payload, bytes) else json.dumps(payload).encode()
                h = {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'}
                h.update(headers or {})
                conn.request(method, path, data, h)
                response = conn.getresponse()
                body = response.read()
                conn.close()
                return response.status, json.loads(body) if body else None
            def rpc(method, params=None):
                return send({'jsonrpc': '2.0', 'id': 1, 'method': method, 'params': params or {}})
            try:
                for _ in range(100):
                    try:
                        code, init = rpc('initialize', {'protocolVersion': '2025-06-18'})
                        break
                    except OSError:
                        time.sleep(0.02)
                else:
                    self.fail('doorway server did not start')
                self.assertEqual(code, 200)
                self.assertEqual(init['result']['protocolVersion'], '2025-06-18')
                self.assertEqual(send({'jsonrpc': '2.0', 'method': 'notifications/initialized'})[0], 202)
                self.assertEqual(send({}, {'Origin': 'https://example.invalid'})[0], 403)
                self.assertEqual(send({}, {'Host': 'localhost:' + str(port)})[0], 403)
                self.assertEqual(send({}, {'MCP-Protocol-Version': 'invalid'})[0], 400)
                self.assertEqual(send({}, {'Authorization': 'Bearer wrong'})[0], 401)
                self.assertEqual(send(b'{"jsonrpc":"2.0","jsonrpc":"2.0"}')[0], 400)
                self.assertEqual(send({}, method='GET')[0], 405)
                for extra in ('Content-Length: 2\r\nContent-Length: 2',
                              'Content-Length: 2\r\nTransfer-Encoding: chunked'):
                    with socket.create_connection(('127.0.0.1', port), timeout=3) as sock:
                        request = (f'POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n'
                                   f'Authorization: Bearer {token}\r\nContent-Type: application/json\r\n'
                                   f'{extra}\r\n\r\n{{}}')
                        sock.sendall(request.encode())
                        self.assertIn(b' 400 ', sock.recv(1024))
                with socket.create_connection(('127.0.0.1', port), timeout=5) as slow:
                    slow.sendall(b'POST /mcp HTTP/1.1\r\n')
                    for _ in range(8):
                        time.sleep(0.45)
                        try:
                            slow.sendall(b'X')
                        except OSError:
                            break
                    self.assertIn(b' 400 ', slow.recv(1024))
                code, listed = rpc('tools/call', {'name': 'list_profiles', 'arguments': {}})
                self.assertEqual(json.loads(listed['result']['content'][0]['text']), {'profiles': ['safe']})
                params = {'name': 'submit_job', 'arguments': {'profile': 'safe', 'requestId': 'one'}}
                code, created = rpc('tools/call', params)
                job = json.loads(created['result']['content'][0]['text'])
                self.assertEqual(job['status'], 'pending')
                self.assertEqual(json.loads(rpc('tools/call', params)[1]['result']['content'][0]['text']), job)
                status = rpc('tools/call', {'name': 'job_status', 'arguments': {'jobId': job['jobId']}})[1]
                self.assertEqual(json.loads(status['result']['content'][0]['text']), job)
                self.assertNotIn(tmp, json.dumps(status))
                self.assertNotIn('private input', json.dumps(status))
                self.assertEqual(db.execute('SELECT count(*) FROM jobs').fetchone()[0], 1)
                principal = token.split('.')[0].removeprefix('relay_')
                db.execute('UPDATE keys SET window=?,count=30 WHERE id=?', (int(time.time()) // 60, principal))
                self.assertEqual(rpc('tools/list')[0], 429)
                db.execute('UPDATE keys SET count=0 WHERE id=?', (principal,))
                door.revoke(db, 'sample')
                self.assertEqual(rpc('tools/list')[0], 401)
            finally:
                proc.terminate()
                proc.communicate(timeout=5)
                db.close()
