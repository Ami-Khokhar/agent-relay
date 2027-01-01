#!/usr/bin/env python3
"""Native admission honors durable Python update state and owner refresh."""
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'src'))
import update_transaction as tx

BIN = Path(os.environ.get('RELAY_NATIVE_BINARY', ROOT / 'rust/relay/target/debug/agent-relay'))


class UpdateState(unittest.TestCase):
    def test_startup_refresh_refusals_and_task_replay(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            state = base / 'agent-relay'
            state.mkdir(mode=0o700)
            (state / 'device-id').write_text('a' * 32)
            (state / 'device-id').chmod(0o600)
            agents = base / 'agents.json'
            agents.write_text(json.dumps({'agents': [{'id': 'echo', 'type': 'command',
                                                       'command': '/bin/echo'}]}))
            with socket.socket() as sock:
                sock.bind(('127.0.0.1', 0))
                port = sock.getsockname()[1]
            env = os.environ.copy()
            for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN',
                        'AGENT_RELAY_PARENT_TASK_ID'):
                env.pop(key, None)
            env.update(HOME=tmp, XDG_STATE_HOME=tmp,
                       AGENT_RELAY_STATE_DIR=str(base / 'native'), AGENT_RELAY_TOKEN='owner',
                       AGENT_RELAY_PORT=str(port), AGENT_RELAY_AGENTS_FILE=str(agents),
                       A2A_AGENTS_FILE=str(agents))

            def request(method, path, body=None, token='owner'):
                headers = {'Content-Type': 'application/json'}
                if token:
                    headers['Authorization'] = 'Bearer ' + token
                data = None if body is None else json.dumps(body).encode()
                req = urllib.request.Request('http://127.0.0.1:%d%s' % (port, path),
                                             data=data, headers=headers, method=method)
                try:
                    with urllib.request.urlopen(req, timeout=5) as response:
                        return response.status, json.load(response)
                except urllib.error.HTTPError as error:
                    return error.code, json.loads(error.read())

            def write_live():
                record = dict(schema=tx.TRANSACTION_SCHEMA, transactionId='txn-test',
                              phase='prepared', revision='b' * 40,
                              binding=tx.install_fingerprint(state), state=[], evidence=[])
                tx._write_journal(state, record)

            def start():
                process = subprocess.Popen([str(BIN), 'serve'], env=env,
                                           stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
                for _ in range(100):
                    if process.poll() is not None:
                        self.fail(process.stderr.read().decode())
                    try:
                        request('GET', '/v1/status')
                        return process
                    except (OSError, urllib.error.URLError):
                        time.sleep(.05)
                process.terminate()
                process.wait(timeout=5)
                self.fail('relay did not start')

            def stop(process):
                process.terminate()
                process.wait(timeout=5)
                process.stderr.close()

            write_live()
            process = start()
            try:
                status, queued = request('POST', '/v1/tasks', {'agentId': 'echo', 'input': 'blocked'})
                self.assertEqual(status, 202)
                self.assertTrue(queued['durableQueued'])
                self.assertEqual(request('POST', '/v1/workflows', {'name': 'blocked', 'steps': []})[0], 503)
                self.assertEqual(request('POST', '/v1/teams', {})[0], 503)
                self.assertEqual(request('POST', '/v1/teams/run/dispatch', {})[0], 503)
                self.assertEqual(request('POST', '/v1/teams/run/resume', {})[0], 503)
                self.assertEqual(request('POST', '/v1/workflows/wf-test/resume', {})[0], 503)
                self.assertEqual(request('GET', '/v1/admin/update/state', token='wrong')[0], 403)
                status, body = request('GET', '/v1/admin/update/state')
                self.assertEqual(status, 200)
                self.assertTrue(body['admissionClosed'])
                self.assertEqual(body['barrier']['transactionId'], 'txn-test')
                self.assertTrue(request('POST', '/v1/admin/update/state')[1]['admissionClosed'])
                barrier = state / 'update' / tx.BARRIER_NAME
                barrier.write_text('{')
                status, body = request('POST', '/v1/admin/update/state')
                self.assertEqual(status, 200)
                self.assertTrue(body['admissionClosed'])
                self.assertIsNone(body['barrier']['transactionId'])
                self.assertEqual(request('POST', '/v1/tasks', {'agentId': 'echo', 'input': 'blocked'})[0], 503)
                barrier.unlink()
                (state / 'update' / tx.JOURNAL_NAME).unlink()
                self.assertFalse(request('POST', '/v1/admin/update/state')[1]['admissionClosed'])
                task = {'agentId': 'echo', 'input': 'open', 'requestId': 'test-replay'}
                status, created = request('POST', '/v1/tasks', task)
                self.assertEqual(status, 202)
                write_live()
                self.assertTrue(request('POST', '/v1/admin/update/state')[1]['admissionClosed'])
                status, replay = request('POST', '/v1/tasks', task)
                self.assertEqual(status, 200)
                self.assertEqual(replay['id'], created['id'])
                status, queued_new = request('POST', '/v1/tasks', {'agentId': 'echo', 'input': 'new'})
                self.assertEqual(status, 202)
                self.assertTrue(queued_new['durableQueued'])
            finally:
                stop(process)
            process = start()
            try:
                self.assertTrue(request('GET', '/v1/admin/update/state')[1]['admissionClosed'])
                status, queued2 = request('POST', '/v1/tasks', {'agentId': 'echo', 'input': 'blocked'})
                self.assertEqual(status, 202)
                self.assertTrue(queued2['durableQueued'])
            finally:
                stop(process)


if __name__ == '__main__':
    unittest.main()
