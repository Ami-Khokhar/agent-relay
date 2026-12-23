"""Exercise the native owner CLI against Python-written transaction state."""
import json
import os
import shlex
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'src'))
import update_transaction as tx

BINARY = ROOT / 'rust/relay/target/debug/agent-relay'


class Status(unittest.TestCase):
    def test_transactions_and_refusals(self):
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp) / 'agent-relay'
            env = {**os.environ, 'XDG_STATE_HOME': tmp}
            for key in ('AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                env.pop(key, None)

            def run():
                return subprocess.run([str(BINARY), 'release', 'status'], env=env,
                                      capture_output=True, text=True, timeout=10)

            result = run()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIsNone(json.loads(result.stdout)['transaction'])
            self.assertFalse(state.exists())
            state.mkdir(mode=0o700)
            (state / 'device-id').write_text('a' * 32)
            (state / 'device-id').chmod(0o600)
            record = dict(schema=tx.TRANSACTION_SCHEMA, transactionId='txn-test',
                          phase='prepared', revision='b' * 40,
                          binding=tx.install_fingerprint(state), drain={'capability': 'secret-capability'})
            for phase in tx.PHASES:
                record['phase'] = phase
                tx._write_journal(state, record)
                result = run()
                self.assertEqual(result.returncode, 0, result.stderr)
                output = json.loads(result.stdout)['transaction']
                self.assertEqual(output['phase'], phase)
                self.assertIn('recover-abort' if phase in ('prepared', 'draining') else 'recover', output['next'])
                self.assertNotIn('secret-capability', result.stdout + result.stderr)
            record['phase'] = 'restarted'
            tx._write_journal(state, record)
            stale = state / 'update' / tx.BARRIER_NAME
            stale_data = json.loads(stale.read_text())
            stale_data['phase'] = 'activating'
            stale.write_text(json.dumps(stale_data))
            result = run()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('release recover', json.loads(result.stdout)['transaction']['next'])
            record['phase'] = 'prepared'
            for transaction_id in ('~', '~root', '-option', 'a~b._-'):
                with self.subTest(transaction_id=transaction_id):
                    record['transactionId'] = transaction_id
                    tx._write_journal(state, record)
                    result = run()
                    self.assertEqual(result.returncode, 0, result.stderr)
                    instruction = json.loads(result.stdout)['transaction']['next']
                    self.assertTrue(instruction.endswith("'" + transaction_id + "'"))
                    self.assertEqual(shlex.split(instruction), ['agent-relay', 'release',
                                                               'recover-abort', '--', transaction_id])
            record['transactionId'] = 'txn-test'
            tx._write_journal(state, record)
            barrier = state / 'update' / tx.BARRIER_NAME
            barrier.unlink()  # A crash after the journal write is recoverable.
            self.assertEqual(run().returncode, 0)
            tx._write_journal(state, record)
            data = json.loads(barrier.read_text())
            data['transactionId'] = 'another'
            barrier.write_text(json.dumps(data))
            self.assertNotEqual(run().returncode, 0)
            barrier.unlink()
            journal = state / 'update' / tx.JOURNAL_NAME
            journal.write_text('{"schema":')
            self.assertNotEqual(run().returncode, 0)
            tx._write_journal(state, record)
            (state / 'device-id').write_text('c' * 32)
            self.assertNotEqual(run().returncode, 0)
            (state / 'device-id').write_text('a' * 32)
            journal.chmod(0o644)
            self.assertNotEqual(run().returncode, 0)
            journal.chmod(0o600)
            journal.write_text('{"x": 1, "x": 2}')
            self.assertNotEqual(run().returncode, 0)
            journal.write_text(' ' * (256 * 1024 + 1))
            self.assertNotEqual(run().returncode, 0)
            journal.unlink()
            self.assertNotEqual(run().returncode, 0)  # orphan barrier
            barrier.unlink()
            journal.symlink_to(state / 'device-id')
            self.assertNotEqual(run().returncode, 0)
            journal.unlink()
            tx._write_journal(state, record)
            before = {p.name: p.read_bytes() for p in (state / 'update').iterdir()}
            self.assertEqual(run().returncode, 0)
            self.assertEqual(before, {p.name: p.read_bytes() for p in (state / 'update').iterdir()})
            env['AGENT_RELAY_WORKER_TOKEN'] = 'worker'
            self.assertNotEqual(run().returncode, 0)


if __name__ == '__main__':
    unittest.main()
