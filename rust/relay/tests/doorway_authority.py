"""The inbox and its runner: pull, grants, reports, revocation and privacy."""
import json
from pathlib import Path
import socket
import tempfile
import unittest

from helper import Doorway, call, doorway_tool


class DoorwayAuthority(unittest.TestCase):
    def test_inbox_sync_grants_revocation_and_privacy(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cloud = Doorway(root / 'cloud', advertised=['safe'])
            local = Doorway(root / 'local', {'safe': {'agentId': 'echo', 'cwd': tmp, 'input': 'private input'}})
            self.assertEqual(cloud.run('init-runner-key').returncode, 0)
            key = (cloud.folder / 'runner.key').read_text().strip()
            local.write_private('runner.key', key)
            token = cloud.add_key('inbox-key-add', 'sample', 'safe')[0]
            inbox = cloud.serve('serve-inbox')

            def runner(operation, **fields):
                status, answer = call(inbox.base, 'POST', '/runner/v1', {'operation': operation, **fields}, key)
                self.assertEqual(status, 200, answer)
                return answer

            def sync():
                return local.run('--inbox-port', inbox.port, 'sync-once')
            try:
                job = doorway_tool(inbox, token, 'submit_job', profile='safe', requestId='one')
                pulled = runner('pull', profiles=['safe'])
                envelope = pulled['jobs'][0]
                self.assertEqual(envelope['jobId'], job['jobId'])
                self.assertNotIn(tmp, json.dumps(pulled))
                self.assertNotIn('private input', json.dumps(pulled))
                result = sync()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn('Imported 1', result.stdout)
                self.assertIn('Imported 0', sync().stdout)
                binding = 'a' * 64
                grant = runner('authorize', **envelope, binding=binding)
                self.assertTrue(grant['authorized'])
                self.assertEqual(grant['binding'], binding)
                self.assertEqual(runner('authorize', **envelope, binding=binding), {'authorized': False})
                for state in ('running', 'queued', 'completed', 'running'):
                    self.assertEqual(runner('report', jobId=job['jobId'], status=state), {'accepted': True})
                self.assertEqual(doorway_tool(inbox, token, 'job_status', jobId=job['jobId'])['status'], 'completed')
                other = doorway_tool(inbox, token, 'submit_job', profile='safe', requestId='two')
                envelope = runner('pull', profiles=['safe'])['jobs'][0]
                self.assertEqual(envelope['jobId'], other['jobId'])
                self.assertIn('Imported 1', sync().stdout)
                self.assertEqual(cloud.run('key-revoke', 'sample').returncode, 0)
                self.assertEqual(runner('authorize', **envelope, binding=binding), {'authorized': False})
                with socket.socket() as relay:
                    relay.bind(('127.0.0.1', 0))
                    relay.listen()
                    relay.settimeout(.2)
                    result = local.run('--inbox-port', inbox.port, '--relay-port', relay.getsockname()[1],
                                       'approve', other['jobId'], local.approval(other['jobId'])[1])
                    self.assertNotEqual(result.returncode, 0)
                    with self.assertRaises(socket.timeout):
                        relay.accept()
                self.assertEqual(local.status(other['jobId']), 'refused')
            finally:
                inbox.stop()


if __name__ == '__main__':
    unittest.main()
