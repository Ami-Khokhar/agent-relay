#!/usr/bin/env python3
"""Exercise owner claims against a disposable loopback Relay boundary."""
import json
import sqlite3
import subprocess
import tempfile
import threading
import unittest

from helper import TOKEN, Doorway, send_json, start_http_server, stop_http_server


class DoorwayDispatch(unittest.TestCase):
    def test_claims_refusals_imported_jobs_and_duplicate_approvals(self):
        with tempfile.TemporaryDirectory() as tmp:
            profiles = {'safe': {'agentId': 'echo', 'cwd': tmp, 'input': 'synthetic café'}}
            doorway = Doorway(tmp, profiles)
            principal = doorway.add_key('key-add', 'synthetic', 'safe')[1]
            status = doorway.status
            db = doorway.database()
            def job(request_id):
                job_id = doorway.add_job(principal, 'safe', request_id)
                return job_id, doorway.approval(job_id)[1]
            mode = ['ok']
            received = threading.Event()
            release = threading.Event()
            seen = []
            def handle(request):
                assert request.path == '/v1/tasks'
                assert request.headers['Authorization'] == 'Bearer ' + TOKEN
                body = json.loads(request.rfile.read(int(request.headers['Content-Length'])))
                job_id = body['requestId'].removeprefix('doorway-')
                with sqlite3.connect('file:%s/lab.sqlite3?mode=ro' % tmp, uri=True) as check:
                    claimed = check.execute('SELECT status FROM jobs WHERE id=?', (job_id,)).fetchone()[0]
                seen.append((claimed, body))
                if mode[0] == 'hold':
                    received.set()
                    release.wait(timeout=5)
                if mode[0] == 'lost':
                    request.connection.shutdown(2)
                elif mode[0] == 'refused':
                    send_json(request, 404, {'error': 'unknown_agent'})
                elif mode[0] == 'blocked':
                    send_json(request, 503, {'error': 'agent_not_launchable'})
                elif mode[0] == 'ambiguous':
                    send_json(request, 500, {'error': 'unknown_agent'})
                elif mode[0] == 'redirect':
                    send_json(request, 302, {'id': 'task-1'})
                else:
                    send_json(request, 200, {'id': 'task-1', 'status': 'queued'})
            server, port = start_http_server(handle)
            def cli(*args, **env):
                return doorway.run('--relay-port', port, *args, **env)
            try:
                first, digest = job('first')
                self.assertNotEqual(cli('approve', first, '0' * 64).returncode, 0)
                self.assertEqual(status(first), 'pending')
                self.assertEqual(seen, [])
                for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                    result = cli('approve', first, digest, **{key: 'worker'})
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn('owner', result.stderr)
                result = cli('approve', first, digest)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, '')
                self.assertEqual(status(first), 'queued')
                self.assertEqual(seen[0][0], 'claimed')
                self.assertTrue(seen[0][1]['readOnly'])
                self.assertEqual(seen[0][1]['input'], profiles['safe']['input'])
                self.assertNotEqual(cli('approve', first, digest).returncode, 0)
                for mode[0] in ('refused', 'blocked'):
                    refused, digest = job(mode[0])
                    self.assertNotEqual(cli('approve', refused, digest).returncode, 0)
                    self.assertEqual(status(refused), 'refused')
                unknown, digest = job('ambiguous')
                mode[0] = 'ambiguous'
                self.assertNotEqual(cli('approve', unknown, digest).returncode, 0)
                self.assertEqual(status(unknown), 'claimed')
                lost, digest = job('lost')
                mode[0] = 'lost'
                self.assertNotEqual(cli('approve', lost, digest).returncode, 0)
                self.assertEqual(status(lost), 'claimed')
                db.execute("UPDATE jobs SET status='denied' WHERE id IN (?,?)", (unknown, lost))
                redirected, digest = job('redirect')
                mode[0] = 'redirect'
                self.assertNotEqual(cli('approve', redirected, digest).returncode, 0)
                self.assertEqual(status(redirected), 'claimed')
                db.execute("UPDATE jobs SET status='denied' WHERE id=?", (redirected,))
                denied, _ = job('deny')
                self.assertEqual(cli('deny', denied).returncode, 0)
                self.assertEqual(status(denied), 'denied')
                expired, digest = job('expired')
                db.execute('UPDATE jobs SET expires=? WHERE id=?', (1, expired))
                self.assertNotEqual(cli('approve', expired, digest).returncode, 0)
                self.assertNotEqual(cli('deny', expired).returncode, 0)
                revoked, digest = job('revoked')
                db.execute('UPDATE keys SET active=0 WHERE id=?', (principal,))
                before = len(seen)
                self.assertNotEqual(cli('approve', revoked, digest).returncode, 0)
                self.assertEqual(status(revoked), 'pending')
                self.assertEqual(len(seen), before)
                db.execute('UPDATE keys SET active=1 WHERE id=?', (principal,))
                db.execute('UPDATE jobs SET status=\'denied\' WHERE id=?', (revoked,))
                imported, digest = job('imported')
                db.execute('CREATE TABLE poll_tracking(id TEXT PRIMARY KEY)')
                db.execute('INSERT INTO poll_tracking VALUES(?)', (imported,))
                db.execute('UPDATE keys SET digest=NULL WHERE id=?', (principal,))
                before = len(seen)
                self.assertNotEqual(cli('approve', imported, digest).returncode, 0)
                self.assertNotEqual(cli('deny', imported).returncode, 0)
                self.assertEqual(status(imported), 'pending')
                self.assertEqual(len(seen), before)
                db.execute('UPDATE keys SET digest=? WHERE id=?', ('local', principal))
                self.assertIn('approval_origin_unresolved', cli('approve', imported, digest).stderr)
                self.assertEqual(status(imported), 'pending')
                self.assertEqual(len(seen), before)
                db.execute('DELETE FROM poll_tracking WHERE id=?', (imported,))
                db.execute('UPDATE jobs SET status=\'denied\' WHERE id=?', (imported,))
                concurrent, digest = job('concurrent')
                mode[0] = 'hold'
                first_process = subprocess.Popen(doorway.command('--relay-port', port, 'approve', concurrent, digest),
                                                 env=doorway.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
                try:
                    self.assertTrue(received.wait(timeout=5))
                    self.assertEqual(status(concurrent), 'claimed')
                    self.assertNotEqual(cli('approve', concurrent, digest).returncode, 0)
                finally:
                    release.set()
                    out, err = first_process.communicate(timeout=8)
                self.assertEqual(first_process.returncode, 0, out + err)
                self.assertEqual(status(concurrent), 'queued')
                self.assertEqual(sum(item[1]['requestId'] == 'doorway-' + concurrent for item in seen), 1)
            finally:
                release.set()
                db.close()
                stop_http_server(server)


if __name__ == '__main__':
    unittest.main()
