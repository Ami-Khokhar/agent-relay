#!/usr/bin/env python3
"""Exercise abort of Python-written transactions against a loopback relay."""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'src'))
import update_transaction as tx

BINARY = Path(os.environ.get('RELAY_NATIVE_BINARY', ROOT / 'rust/relay/target/debug/agent-relay'))


class Abort(unittest.TestCase):
    def test_abort_refuses_unproven_drain_then_retries_and_clears(self):
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp) / 'agent-relay'
            state.mkdir(mode=0o700)
            for name, value in [('device-id', 'a' * 32), ('consent.json', 'consent'), ('receipt.json', 'receipt')]:
                p = state / name
                p.write_text(value)
                p.chmod(0o600)
            refs = [{'path': str(state / name), 'digest': hashlib.sha256((state / name).read_bytes()).hexdigest()} for name in ('consent.json', 'receipt.json')]
            record = dict(schema=tx.TRANSACTION_SCHEMA, transactionId='txn-test', phase='prepared', revision='b' * 40, binding=tx.install_fingerprint(state), state=refs, evidence=[], drain=dict(revision='b' * 40, capability='c' * 64))
            tx._write_journal(state, record)
            snapshot = state / 'update' / 'txn-test' / 'snapshot'
            snapshot.mkdir(parents=True, mode=0o700)
            (snapshot / 'executions.sqlite3').write_text('copy of every task')
            mode = ['busy']
            calls = []
            class Handler(BaseHTTPRequestHandler):
                def log_message(self, *args): pass
                def answer(self, code, body):
                    assert self.headers.get('Authorization') == 'Bearer synthetic'
                    data = json.dumps(body).encode()
                    self.send_response(code)
                    self.send_header('Content-Length', str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)
                def do_GET(self):
                    calls.append(('GET', self.path.split('?')[0]))
                    if self.path == '/healthz':
                        self.answer(200, {'revision': 'b' * 40})
                    elif mode[0] == 'no-hold':
                        self.answer(409, {'error': 'drain_not_held'})
                    else:
                        from urllib.parse import parse_qs, urlsplit
                        query = parse_qs(urlsplit(self.path).query)
                        assert query == {'transactionId': ['txn-test'], 'revision': ['b' * 40], 'capability': ['c' * 64]}
                        self.answer(200, dict(transactionId='txn-test', revision='b' * 40, held=True, quiesced=mode[0] != 'busy', active=int(mode[0] == 'busy'), queued=0, workflows=0))
                def do_POST(self):
                    calls.append(('POST', self.path))
                    if mode[0] == 'refresh-fail':
                        self.answer(503, {'error': 'unavailable'})
                        return
                    current = tx.read_journal(state)
                    closed = current is not None and current['phase'] in ('prepared', 'draining')
                    if mode[0] == 'final-refresh-fail' and not closed:
                        self.answer(503, {'error': 'unavailable'})
                        return
                    owner = 'foreign' if mode[0] == 'foreign-barrier' else 'txn-test'
                    self.answer(200, {'admissionClosed': closed, 'barrier': {'transactionId': owner, 'reason': 'transaction live'} if closed else None})
                def do_DELETE(self):
                    calls.append(('DELETE', self.path))
                    data = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                    assert data == dict(transactionId='txn-test', revision='b' * 40, capability='c' * 64)
                    self.answer(503, {'error': 'unavailable'}) if mode[0] == 'release-fail' else self.answer(200, {'released': True, 'transactionId': 'txn-test'})
            server = HTTPServer(('127.0.0.1', 0), Handler)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                env = os.environ.copy()
                for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                    env.pop(key, None)
                env.update(XDG_STATE_HOME=tmp, AGENT_RELAY_URL='http://127.0.0.1:%d' % server.server_port, AGENT_RELAY_TOKEN='synthetic')
                def run():
                    return subprocess.run([str(BINARY), 'release', 'recover-abort', 'txn-test'], env=env, capture_output=True, text=True, timeout=15)
                # The lock, reference integrity, and owner boundary fail closed.
                lock = state / 'update' / 'transaction.lock'
                with lock.open('w') as held_lock:
                    fcntl.flock(held_lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    self.assertNotEqual(run().returncode, 0)
                    self.assertEqual(calls, [])
                (state / 'consent.json').write_text('changed')
                self.assertNotEqual(run().returncode, 0)
                self.assertNotIn(('GET', '/healthz'), calls)
                (state / 'consent.json').write_text('consent')
                env['AGENT_RELAY_WORKER_TOKEN'] = 'worker'
                calls.clear()
                self.assertNotEqual(run().returncode, 0)
                self.assertEqual(calls, [])
                env.pop('AGENT_RELAY_WORKER_TOKEN')
                calls.clear()
                result = run()
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(tx.read_journal(state), record)
                self.assertTrue((state / 'update' / tx.BARRIER_NAME).exists())
                self.assertNotIn(('DELETE', '/v1/admin/update/drain'), calls)
                calls.clear()
                mode[0] = 'foreign-barrier'
                self.assertNotEqual(run().returncode, 0)
                self.assertEqual(calls, [('POST', '/v1/admin/update/state')])
                self.assertEqual(tx.read_journal(state), record)
                self.assertTrue(snapshot.exists())
                calls.clear()
                mode[0] = 'idle'
                result = run()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(json.loads(result.stdout)['transactionId'], 'txn-test')
                self.assertNotIn('c' * 64, result.stdout + result.stderr)
                self.assertIn(('DELETE', '/v1/admin/update/drain'), calls)
                self.assertIsNone(tx.read_journal(state))
                self.assertFalse((state / 'update' / tx.BARRIER_NAME).exists())
                self.assertFalse(snapshot.exists())
                # A missing barrier is rebuilt before proofs, and a failed
                # refresh must be retried even though the rebuilt file exists.
                tx._write_journal(state, record)
                (state / 'update' / tx.BARRIER_NAME).unlink()
                mode[0] = 'refresh-fail'
                calls.clear()
                self.assertNotEqual(run().returncode, 0)
                self.assertEqual(tx.read_journal(state), record)
                self.assertTrue((state / 'update' / tx.BARRIER_NAME).exists())
                self.assertEqual(calls, [('POST', '/v1/admin/update/state')])
                mode[0] = 'no-hold'
                calls.clear()
                result = run()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertFalse(json.loads(result.stdout)['released'])
                self.assertNotIn(('DELETE', '/v1/admin/update/drain'), calls)
                self.assertIsNone(tx.read_journal(state))
                # A lost final refresh retains a recoverable terminal journal.
                tx._write_journal(state, record)
                mode[0] = 'final-refresh-fail'
                result = run()
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('recover', result.stderr)
                self.assertEqual(tx.read_journal(state)['phase'], 'rolled_back')
                (state / 'update' / tx.JOURNAL_NAME).unlink()
                # A failed release retains the terminal journal and capability.
                tx._write_journal(state, record)
                mode[0] = 'release-fail'
                result = run()
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('recover', result.stderr)
                retained = tx.read_journal(state)
                self.assertEqual(retained['phase'], 'rolled_back')
                self.assertEqual(retained['drain'], record['drain'])
                self.assertFalse((state / 'update' / tx.BARRIER_NAME).exists())
                self.assertNotEqual(run().returncode, 0)
                self.assertEqual(tx.read_journal(state), retained)
            finally:
                server.shutdown()
                thread.join()
                server.server_close()

if __name__ == '__main__': unittest.main()
