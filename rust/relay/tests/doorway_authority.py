"""Native inbox interoperability with Python and native clients."""
import http.client
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
import unittest
from doorway_dispatch import BINARY, ROOT
import sys
sys.path.insert(0, str(ROOT))
from src import doorway_poll as poll, cloud_doorway as door


class DoorwayAuthority(unittest.TestCase):
    def test_inbox_sync_grants_revocation_and_privacy(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cloud, local = root / 'cloud', root / 'local'
            cloud.mkdir(mode=0o700)
            local.mkdir(mode=0o700)
            for path, value in [(cloud / 'inbox-profiles.json', ['safe']),
                                (local / 'lab-profiles.json', {'safe': {'agentId': 'echo', 'cwd': tmp, 'input': 'private input'}})]:
                path.write_text(json.dumps(value))
                path.chmod(0o600)
            env = os.environ.copy()
            env['AGENT_RELAY_TOKEN'] = 'fictional-owner'
            for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                env.pop(key, None)
            def cli(state, *args):
                return subprocess.run([str(BINARY), 'doorway', '--state', str(state), *args],
                                      env=env, text=True, capture_output=True, timeout=10)
            self.assertEqual(cli(cloud, 'init-runner-key').returncode, 0)
            key = (cloud / 'runner.key').read_text().strip()
            (local / 'runner.key').write_text(key)
            (local / 'runner.key').chmod(0o600)
            issued = cli(cloud, 'inbox-key-add', 'sample', 'safe')
            self.assertEqual(issued.returncode, 0, issued.stderr)
            token = issued.stdout.strip()
            with socket.socket() as sock:
                sock.bind(('127.0.0.1', 0))
                port = sock.getsockname()[1]
            server = subprocess.Popen([str(BINARY), 'doorway', '--state', str(cloud), 'serve-inbox', '--port', str(port)],
                                      env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            def rpc(name, args):
                conn = http.client.HTTPConnection('127.0.0.1', port, timeout=3)
                body = json.dumps({'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call',
                                   'params': {'name': name, 'arguments': args}})
                conn.request('POST', '/mcp', body, {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + token})
                response = conn.getresponse()
                data = json.loads(response.read())
                conn.close()
                return json.loads(data['result']['content'][0]['text'])
            try:
                for _ in range(100):
                    try:
                        job = rpc('submit_job', {'profile': 'safe', 'requestId': 'one'})
                        break
                    except OSError:
                        time.sleep(.02)
                else:
                    self.fail('inbox did not start')
                pulled = poll.call_inbox(port, key, {'operation': 'pull', 'profiles': ['safe']})
                envelope = pulled['jobs'][0]
                self.assertEqual(envelope['jobId'], job['jobId'])
                self.assertNotIn(tmp, json.dumps(pulled))
                self.assertNotIn('private input', json.dumps(pulled))
                result = cli(local, '--inbox-port', str(port), 'sync-once')
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn('Imported 1', result.stdout)
                self.assertIn('Imported 0', cli(local, '--inbox-port', str(port), 'sync-once').stdout)
                binding = 'a' * 64
                request = {'operation': 'authorize', **envelope, 'binding': binding}
                grant = poll.call_inbox(port, key, request)
                self.assertTrue(grant['authorized'])
                self.assertEqual(grant['binding'], binding)
                self.assertEqual(poll.call_inbox(port, key, request), {'authorized': False})
                for state in ('running', 'queued', 'completed', 'running'):
                    self.assertEqual(poll.call_inbox(port, key, {'operation': 'report', 'jobId': job['jobId'], 'status': state}), {'accepted': True})
                self.assertEqual(rpc('job_status', {'jobId': job['jobId']})['status'], 'completed')
                other = rpc('submit_job', {'profile': 'safe', 'requestId': 'two'})
                envelope = poll.call_inbox(port, key, {'operation': 'pull', 'profiles': ['safe']})['jobs'][0]
                self.assertEqual(envelope['jobId'], other['jobId'])
                self.assertIn('Imported 1', cli(local, '--inbox-port', str(port), 'sync-once').stdout)
                with door.connect(local / 'lab.sqlite3') as db:
                    row = db.execute('SELECT * FROM jobs WHERE id=?', (other['jobId'],)).fetchone()
                    profile = {'agentId': 'echo', 'cwd': tmp, 'input': 'private input'}
                    digest = door.approval_view(row, profile)[1]
                self.assertEqual(cli(cloud, 'key-revoke', 'sample').returncode, 0)
                self.assertEqual(poll.call_inbox(port, key, {'operation': 'authorize', **envelope, 'binding': binding}), {'authorized': False})
                with socket.socket() as relay:
                    relay.bind(('127.0.0.1', 0))
                    relay.listen()
                    relay.settimeout(.2)
                    result = cli(local, '--inbox-port', str(port), '--relay-port', str(relay.getsockname()[1]),
                                 'approve', other['jobId'], digest)
                    self.assertNotEqual(result.returncode, 0)
                    with self.assertRaises(TimeoutError):
                        relay.accept()
                with door.connect(local / 'lab.sqlite3') as db:
                    self.assertEqual(db.execute('SELECT status FROM jobs WHERE id=?', (other['jobId'],)).fetchone()[0], 'refused')
            finally:
                server.terminate()
                server.communicate(timeout=5)
