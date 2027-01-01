"""Exercise native synchronization with a disposable inbox."""
import json
from pathlib import Path
import tempfile
import time
import unittest

from helper import Doorway, call, send_json, start_http_server, stop_http_server


class DoorwaySync(unittest.TestCase):
    def test_sync_import_report_retry_and_private_key(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cloud = Doorway(root / 'cloud', advertised=['safe'])
            local = Doorway(root / 'local', {'safe': {'agentId': 'echo', 'cwd': tmp, 'input': 'secret input'}})
            self.assertNotEqual(local.run('init-runner-key', AGENT_RELAY_WORKER_TOKEN='worker').returncode, 0)
            self.assertEqual(local.run('init-runner-key').returncode, 0)
            self.assertEqual((local.folder / 'runner.key').stat().st_mode & 0o777, 0o600)
            self.assertNotEqual(local.run('init-runner-key').returncode, 0)
            runner_key = (local.folder / 'runner.key').read_text()
            cloud.write_private('runner.key', runner_key)
            token, principal = cloud.add_key('inbox-key-add', 'connector', 'safe')
            job = cloud.add_job(principal, 'safe', 'fixture')
            inbox = cloud.serve('serve-inbox')
            sent, answers = [], {}

            def pass_on(request):
                body = json.loads(request.rfile.read(int(request.headers['Content-Length'])))
                if body['operation'] == 'report':
                    sent.append({key: body[key] for key in body if key != 'operation'})
                status, answer = answers.get(body['operation']) or call(
                    inbox.base, 'POST', request.path, body, headers={'Authorization': request.headers['Authorization']})
                send_json(request, status, answer)
            server, port = start_http_server(pass_on)

            def sync():
                return local.run('--inbox-port', port, 'sync-once')
            try:
                first = sync()
                self.assertEqual(first.returncode, 0, first.stderr)
                self.assertIn('Imported 1', first.stdout)
                self.assertIn('Imported 0', sync().stdout)
                self.assertEqual(local.status(job), 'pending')
                local.read("UPDATE jobs SET status='claimed' WHERE id=?", job)
                answers['report'] = 503, {'error': 'synthetic failure'}
                self.assertNotEqual(sync().returncode, 0)
                self.assertIsNone(local.read('SELECT reported FROM poll_tracking WHERE id=?', job)[0])
                self.assertEqual(cloud.status(job), 'pending')
                answers.clear()
                sent.clear()
                self.assertEqual(sync().returncode, 0)
                self.assertEqual(cloud.status(job), 'claimed')
                self.assertEqual(sync().returncode, 0)
                self.assertEqual(sent, [{'jobId': job, 'status': 'claimed'}])
                for secret in (token, tmp, 'secret input', runner_key.strip()):
                    self.assertNotIn(secret, json.dumps(sent))
                valid = {'jobId': 'a' * 32, 'connectorId': 'b' * 32, 'profile': 'safe',
                         'requestId': 'another', 'expires': int(time.time()) + 300}
                answers['pull'] = 200, {'jobs': [valid, {'bad': True}]}
                self.assertNotEqual(sync().returncode, 0)
                self.assertEqual(local.read('SELECT count(*) FROM jobs WHERE id=?', 'a' * 32)[0], 0)
            finally:
                stop_http_server(server)
                inbox.stop()


if __name__ == '__main__':
    unittest.main()
