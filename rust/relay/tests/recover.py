#!/usr/bin/env python3
"""Terminal release recovery against disposable state and a loopback relay."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer

from abort import BINARY, tx


class Recover(unittest.TestCase):
    def test_terminal_recovery_proofs_and_owner_boundary(self):
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp) / 'agent-relay'
            state.mkdir(mode=0o700)
            for name, value in [('device-id', 'a' * 32), ('consent.json', 'consent'),
                                ('receipt.json', 'receipt')]:
                path = state / name
                path.write_text(value)
                path.chmod(0o600)
            refs = [{'path': str(state / name),
                     'digest': hashlib.sha256((state / name).read_bytes()).hexdigest()}
                    for name in ('consent.json', 'receipt.json')]
            record = dict(schema=tx.TRANSACTION_SCHEMA, transactionId='txn-test',
                          phase='activated', revision='b' * 40,
                          binding=tx.install_fingerprint(state), state=refs, evidence=[],
                          drain=dict(revision='b' * 40, capability='c' * 64))
            tx._write_journal(state, record)
            tx._write_barrier(state, dict(schema=tx.BARRIER_SCHEMA, transactionId='txn-test',
                                          phase='restarted', revision=record['revision'],
                                          binding=record['binding']))
            mode = ['fail']
            calls = []

            class Handler(BaseHTTPRequestHandler):
                def log_message(self, *args):
                    pass

                def answer(self, code, body):
                    self.assert_authorized()
                    data = json.dumps(body).encode()
                    self.send_response(code)
                    self.send_header('Content-Length', str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)

                def assert_authorized(self):
                    assert self.headers.get('Authorization') == 'Bearer synthetic'

                def do_POST(self):
                    calls.append(('POST', self.path))
                    if mode[0] == 'foreign':
                        self.answer(200, {'admissionClosed': True,
                                          'barrier': {'transactionId': 'foreign'}})
                    elif mode[0] == 'contradictory':
                        self.answer(200, {'admissionClosed': False,
                                          'barrier': {'transactionId': 'txn-test'}})
                    elif mode[0] == 'malformed':
                        self.answer(200, {'admissionClosed': 'unknown'})
                    elif mode[0] == 'fail':
                        self.answer(503, {'error': 'unavailable'})
                    elif mode[0] == 'stale' and (state / 'update' / tx.BARRIER_NAME).exists():
                        self.answer(200, {'admissionClosed': True,
                                          'barrier': {'transactionId': 'txn-test'}})
                    else:
                        self.answer(200, {'admissionClosed': False, 'barrier': None})

                def do_DELETE(self):
                    calls.append(('DELETE', self.path))
                    body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                    assert body == {'transactionId': 'txn-test', 'revision': 'b' * 40,
                                    'capability': 'c' * 64}
                    self.answer(200, {'released': True, 'transactionId': 'txn-test'})

                def do_GET(self):
                    calls.append(('GET', self.path.split('?')[0]))
                    if mode[0] == 'still-held':
                        self.answer(200, {'held': True})
                    else:
                        self.answer(409, {'error': 'drain_not_held'})

            server = HTTPServer(('127.0.0.1', 0), Handler)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                env = os.environ.copy()
                for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN',
                            'AGENT_RELAY_PARENT_TASK_ID'):
                    env.pop(key, None)
                env.update(XDG_STATE_HOME=tmp,
                           AGENT_RELAY_URL='http://127.0.0.1:%d' % server.server_port,
                           AGENT_RELAY_TOKEN='synthetic')

                def run(transaction='txn-test'):
                    return subprocess.run([str(BINARY), 'release', 'recover', transaction],
                                          env=env, capture_output=True, text=True, timeout=15)

                env['AGENT_RELAY_WORKER_TOKEN'] = 'worker'
                self.assertNotEqual(run().returncode, 0)
                self.assertEqual(calls, [])
                env.pop('AGENT_RELAY_WORKER_TOKEN')
                self.assertNotEqual(run('wrong-id').returncode, 0)
                self.assertEqual(calls, [])
                for failure in ('malformed', 'foreign', 'contradictory', 'fail'):
                    mode[0] = failure
                    self.assertNotEqual(run().returncode, 0, failure)
                    self.assertEqual(tx.read_journal(state)['phase'], 'activated')
                    self.assertTrue((state / 'update' / tx.BARRIER_NAME).exists())
                mode[0] = 'stale'
                calls.clear()
                result = run()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual([item[0] for item in calls], ['POST', 'POST'])
                self.assertIsNone(tx.read_journal(state))
                self.assertFalse((state / 'update' / tx.BARRIER_NAME).exists())

                record['phase'] = 'rolled_back'
                tx._write_journal(state, record)
                calls.clear()
                mode[0] = 'still-held'
                self.assertNotEqual(run().returncode, 0)
                self.assertEqual([item[0] for item in calls], ['DELETE', 'GET'])
                self.assertEqual(tx.read_journal(state)['phase'], 'rolled_back')
                calls.clear()
                mode[0] = 'ok'
                result = run()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual([item[0] for item in calls], ['DELETE', 'GET', 'POST'])
                self.assertIsNone(tx.read_journal(state))
            finally:
                server.shutdown()
                thread.join()
                server.server_close()


if __name__ == '__main__':
    unittest.main()
