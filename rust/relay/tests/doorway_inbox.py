#!/usr/bin/env python3
"""Imported approvals against the inbox and a disposable Relay boundary."""
import json
from pathlib import Path
import tempfile
import time
import unittest

from helper import TOKEN, Doorway, call, send_json, start_http_server, stop_http_server


class DoorwayInbox(unittest.TestCase):
    def test_import_authorization_and_uncertain_results(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cloud = Doorway(root / 'cloud', advertised=['safe'])
            local = Doorway(root / 'local', {'safe': {'agentId': 'echo', 'cwd': tmp, 'input': 'private input'}})
            runner_key = 'runner_' + 'x' * 43
            for doorway in (cloud, local):
                doorway.write_private('runner.key', runner_key)
            key, principal = cloud.add_key('inbox-key-add', 'test', 'safe')
            jobs = [cloud.add_job(principal, 'safe', 'case' + str(i)) for i in range(3)]
            inbox = cloud.serve('serve-inbox')
            captures, mode, calls = [], ['ok'], []

            def pass_on(request):
                body = json.loads(request.rfile.read(int(request.headers['Content-Length'])))
                if body['operation'] == 'authorize':
                    captures.append(body)
                    if mode[0] == 'ambiguous':
                        return send_json(request, 200, {'authorized': True, 'binding': '0' * 64,
                                                        'validUntil': int(time.time()) + 3})
                send_json(request, *call(inbox.base, 'POST', request.path, body,
                                         headers={'Authorization': request.headers['Authorization']}))

            def accept(request):
                calls.append(json.loads(request.rfile.read(int(request.headers['Content-Length']))))
                send_json(request, 200, {'id': 'task-1', 'status': 'queued'})
            inbox_server, inbox_port = start_http_server(pass_on)
            relay_server, relay_port = start_http_server(accept)

            def approve(job, inbox_args=('--inbox-port', inbox_port)):
                digest = local.approval(job)[1]
                return local.run('--relay-port', relay_port, *inbox_args, 'approve', job, digest), digest
            try:
                imported = local.run('--inbox-port', inbox_port, 'sync-once')
                self.assertIn('Imported 3', imported.stdout, imported.stderr)
                result, digest = approve(jobs[0], ())
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(local.status(jobs[0]), 'pending')
                result, _ = approve(jobs[0])
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(local.status(jobs[0]), 'queued')
                self.assertEqual(len(calls), 1)
                self.assertNotEqual(approve(jobs[0])[0].returncode, 0)
                self.assertEqual(set(captures[0]), {'operation', 'jobId', 'connectorId', 'profile', 'requestId', 'expires', 'binding'})
                for secret in (digest, tmp, 'private input', TOKEN, key, runner_key):
                    self.assertNotIn(secret, json.dumps(captures))
                self.assertEqual(cloud.run('key-revoke', 'test').returncode, 0)
                result, _ = approve(jobs[1])
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(local.status(jobs[1]), 'refused')
                self.assertEqual(len(calls), 1)
                mode[0] = 'ambiguous'
                result, _ = approve(jobs[2])
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(local.status(jobs[2]), 'claimed')
                self.assertNotEqual(approve(jobs[2])[0].returncode, 0)
                self.assertEqual(len(calls), 1)
            finally:
                stop_http_server(inbox_server)
                stop_http_server(relay_server)
                inbox.stop()


if __name__ == '__main__':
    unittest.main()
