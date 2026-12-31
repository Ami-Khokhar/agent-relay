"""Owner console PTY bootstrap and read-only HTTP integration."""
import http.client
import json
import os
from pathlib import Path
import pty
import re
import select
import socket
import sqlite3
import subprocess
import tempfile
import time
import unittest
from doorway_dispatch import BINARY, door


class ConsoleTests(unittest.TestCase):
    def test_console_requires_tty_and_read_only_session(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            inbox, local = root / 'inbox', root / 'local'
            inbox.mkdir(mode=0o700)
            local.mkdir(mode=0o700)
            for state in (inbox, local):
                db = door.connect(state / 'lab.sqlite3')
                db.close()
                (state / 'lab.sqlite3').chmod(0o600)
            path = inbox / 'inbox-profiles.json'
            path.write_text('["safe"]')
            path.chmod(0o600)
            with socket.socket() as sock:
                sock.bind(('127.0.0.1', 0))
                port = sock.getsockname()[1]
            team_dir = root / 'team'
            team_dir.mkdir(mode=0o700)
            team_db = team_dir / 'teams.sqlite3'
            with sqlite3.connect(team_db) as db:
                db.executescript("""
                    CREATE TABLE runs(id TEXT, phase TEXT, updated INTEGER, closed INTEGER);
                    CREATE TABLE events(seq INTEGER, id TEXT, run_id TEXT, thread_id TEXT, kind TEXT, actor TEXT, recipient TEXT, assignment_id TEXT, body TEXT, created REAL);
                    CREATE TABLE user_questions(event_id TEXT, answer_event_id TEXT);
                    CREATE TABLE assignments(id TEXT,run_id TEXT,participant_id TEXT,updated REAL,dependencies TEXT,revision INTEGER);
                    CREATE TABLE attempts(id TEXT,assignment_id TEXT,assignment_revision INTEGER,updated REAL,status TEXT);
                    INSERT INTO runs VALUES('team1','build',1,0);
                    INSERT INTO assignments VALUES('task1','team1','worker',1,'[]',1);
                    INSERT INTO events VALUES(1,'q1','team1',NULL,'user_question','lead',NULL,NULL,'Choose a release date',1);
                    INSERT INTO events VALUES(2,'q2','team1',NULL,'user_question','lead',NULL,NULL,'Already answered',2);
                    INSERT INTO events VALUES(3,'peer','team1','thread1','question','worker','lead',NULL,'private peer text',3);
                    INSERT INTO events VALUES(4,'asg1','team1',NULL,'assignment','lead','worker','task1','private assignment',4);
                    INSERT INTO user_questions VALUES('q1',NULL),('q2','answer');
                """)
            command = [str(BINARY), 'console', '--team-db', str(team_db), '--inbox-state', str(inbox), '--local-state', str(local), '--port', str(port)]
            env = os.environ.copy()
            for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                env.pop(key, None)
            result = subprocess.run(command, env=env, capture_output=True, timeout=5)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b'private terminal', result.stderr)
            worker = subprocess.run(command, env=dict(env, AGENT_RELAY_WORKER_TOKEN='worker'), capture_output=True, timeout=5)
            self.assertNotEqual(worker.returncode, 0)
            self.assertIn(b'owner', worker.stderr)
            master, slave = pty.openpty()
            proc = subprocess.Popen(command, env=env, stdout=slave, stderr=slave)
            os.close(slave)
            try:
                output = b''
                deadline = time.monotonic() + 5
                while b'One-time code:' not in output and time.monotonic() < deadline:
                    if select.select([master], [], [], .2)[0]:
                        output += os.read(master, 4096)
                match = re.search(rb'One-time code: ([A-Za-z0-9_-]+)', output)
                self.assertIsNotNone(match, output)
                code = match.group(1).decode()
                origin = f'http://127.0.0.1:{port}'
                def request(method, path, data=None, headers=None):
                    conn = http.client.HTTPConnection('127.0.0.1', port, timeout=4)
                    body = json.dumps(data).encode() if data is not None else None
                    h = dict(headers or {})
                    if body is not None:
                        h['Content-Type'] = 'application/json'
                    conn.request(method, path, body, h)
                    response = conn.getresponse()
                    contents = response.read()
                    status, hdr = response.status, dict(response.getheaders())
                    conn.close()
                    return status, hdr, contents
                api = '/api/console/v1'
                self.assertEqual(request('GET', '/console/')[0], 200)
                self.assertEqual(request('GET', api + '/summary')[0], 401)
                self.assertEqual(request('POST', api + '/session', {'code': code})[0], 403)
                status, headers, body = request('POST', api + '/session', {'code': code}, {'Origin': origin})
                self.assertEqual(status, 200, body)
                cookie = headers['Set-Cookie'].split(';')[0]
                csrf = json.loads(body)['csrf']
                self.assertEqual(request('POST', api + '/session', {'code': code}, {'Origin': origin})[0], 401)
                self.assertEqual(request('GET', api + '/summary', headers={'Cookie': cookie + '; ' + cookie})[0], 401)
                status, _, body = request('GET', api + '/summary', headers={'Cookie': cookie})
                self.assertEqual(status, 200, body)
                data = json.loads(body)
                pyproject = (Path(__file__).resolve().parents[3] / 'pyproject.toml').read_text()
                self.assertEqual(data['release']['installedVersion'],
                                 re.search(r'^version = "([^"]+)"', pyproject, re.M).group(1))
                self.assertEqual(data['profiles'], ['safe'])
                self.assertEqual(data['questions'], [{'id': 'q1', 'teamId': 'team1'}])
                self.assertNotIn('Choose a release date', body.decode())
                self.assertNotIn('private peer text', body.decode())
                self.assertNotIn('Already answered', body.decode())
                self.assertEqual(request('GET', api + '/trace/team1')[0], 401)
                status, _, body = request('GET', api + '/trace/team1', headers={'Cookie': cookie})
                self.assertEqual(status, 200, body)
                trace = json.loads(body)
                self.assertEqual((trace['runId'], trace['source'], trace['truncated']), ('team1', 'team', False))
                self.assertEqual(trace['tasks'][0]['id'], 'task1')
                self.assertEqual([event['kind'] for event in trace['events']], ['user_question', 'user_question', 'question', 'assignment'])
                self.assertEqual(trace['events'][3]['assignmentId'], 'task1')
                self.assertNotIn('private assignment', body.decode())
                self.assertNotIn('private peer text', body.decode())
                self.assertEqual(request('GET', api + '/trace/team1?after_seq=0')[0], 401)
                status, _, body = request('GET', api + '/trace/team1?after_seq=2', headers={'Cookie': cookie})
                self.assertEqual(status, 200, body)
                delta = json.loads(body)
                self.assertEqual([event['seq'] for event in delta['events']], [3, 4])
                self.assertNotIn('private assignment', body.decode())
                status, _, body = request('GET', api + '/trace/team1?after_seq=4', headers={'Cookie': cookie})
                self.assertEqual(status, 200, body)
                self.assertEqual(json.loads(body)['events'], [])
                for bad in ('', 'after_seq=-1', 'after_seq=abc', 'foo=1'):
                    status, _, body = request('GET', f'{api}/trace/team1?{bad}', headers={'Cookie': cookie})
                    self.assertEqual(status, 400, bad)
                    self.assertEqual(json.loads(body), {'error': 'invalid_request'})
                self.assertEqual(request('GET', api + '/trace/missing', headers={'Cookie': cookie})[0], 404)
                self.assertFalse(data['capabilities']['keysWrite'])
                self.assertFalse(data['capabilities']['jobDeny'])
                self.assertEqual(request('POST', api + '/keys', {}, {'Origin': origin, 'Cookie': cookie, 'X-Console-CSRF': csrf})[0], 403)
                for path, payload in [('/keys', {'name': 'synthetic', 'profiles': ['safe'], 'ttlSeconds': 300}),
                                      ('/keys/replace', {'name': 'synthetic', 'revision': '0' * 64, 'ttlSeconds': 300}),
                                      ('/keys/revoke', {'name': 'synthetic', 'revision': '0' * 64}),
                                      ('/jobs/deny', {'id': 'synthetic-job'}),
                                      ('/decisions/resolve', {'teamId': 'team1', 'questionId': 'q1', 'answer': 'nope'}),
                                      ('/messages', {'teamId': 'team1', 'recipient': 'worker', 'body': 'nope'})]:
                    status, _, body = request('POST', api + path, payload, {'Origin': origin, 'Cookie': cookie, 'X-Console-CSRF': csrf})
                    self.assertEqual(status, 403, body)
                    self.assertEqual(json.loads(body), {'error': 'mutation_disabled'})
                status, _, body = request('GET', api + '/summary', headers={'Cookie': cookie})
                self.assertEqual(status, 200, body)
                summary = json.loads(body)
                self.assertFalse(summary['capabilities']['keysWrite'])
                self.assertFalse(summary['capabilities']['jobDeny'])
                for state in (inbox, local):
                    with door.connect(state / 'lab.sqlite3') as db:
                        self.assertEqual(db.execute('SELECT COUNT(*) FROM keys').fetchone()[0], 0)
                        self.assertEqual(db.execute('SELECT COUNT(*) FROM jobs').fetchone()[0], 0)
                self.assertEqual(request('DELETE', api + '/session', headers={'Origin': origin, 'Cookie': cookie, 'X-Console-CSRF': 'wrong'})[0], 403)
                self.assertEqual(request('DELETE', api + '/session', headers={'Origin': origin, 'Cookie': cookie, 'X-Console-CSRF': csrf})[0], 200)
                self.assertEqual(request('GET', api + '/summary', headers={'Cookie': cookie})[0], 401)
            finally:
                proc.terminate()
                proc.wait(timeout=5)
                os.close(master)


    def test_console_decision_resolve_with_allow_team_writes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            inbox, local = root / 'inbox', root / 'local'
            inbox.mkdir(mode=0o700)
            local.mkdir(mode=0o700)
            for state in (inbox, local):
                db = door.connect(state / 'lab.sqlite3')
                db.close()
                (state / 'lab.sqlite3').chmod(0o600)
            path = inbox / 'inbox-profiles.json'
            path.write_text('["safe"]')
            path.chmod(0o600)
            with socket.socket() as sock:
                sock.bind(('127.0.0.1', 0))
                port = sock.getsockname()[1]
            team_dir = root / 'team'
            team_dir.mkdir(mode=0o700)
            team_db = team_dir / 'teams.sqlite3'
            with sqlite3.connect(team_db) as db:
                db.executescript("""
                    CREATE TABLE runs(id TEXT PRIMARY KEY, objective TEXT, lead TEXT, phase TEXT, spec TEXT,
                        approved INTEGER, closed INTEGER, limits TEXT, created REAL, window_started REAL, updated REAL);
                    CREATE TABLE participants(run_id TEXT, id TEXT, role TEXT, PRIMARY KEY(run_id, id));
                    CREATE TABLE assignments(id TEXT PRIMARY KEY, run_id TEXT, participant_id TEXT, updated REAL, dependencies TEXT, revision INTEGER);
                    CREATE TABLE attempts(id TEXT PRIMARY KEY, assignment_id TEXT, assignment_revision INTEGER, updated REAL, status TEXT);
                    CREATE TABLE events(seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT UNIQUE NOT NULL, run_id TEXT NOT NULL,
                        kind TEXT NOT NULL, actor TEXT NOT NULL, recipient TEXT, thread_id TEXT, assignment_id TEXT, body TEXT NOT NULL, created REAL NOT NULL);
                    CREATE TABLE user_questions(event_id TEXT PRIMARY KEY, answer_event_id TEXT);
                    CREATE TABLE deliveries(event_id TEXT NOT NULL, recipient TEXT NOT NULL, acknowledged REAL, PRIMARY KEY(event_id, recipient));
                    CREATE TABLE projects(id TEXT PRIMARY KEY, owner TEXT, name TEXT, parent_id TEXT, created REAL, updated REAL);
                    CREATE TABLE project_participants(project_id TEXT, participant_id TEXT, kind TEXT, created REAL, PRIMARY KEY(project_id, participant_id));
                    CREATE TABLE project_links(project_id TEXT, kind TEXT, ref_id TEXT, created REAL, PRIMARY KEY(project_id, kind, ref_id));
                    INSERT INTO projects VALUES('root','owner','Root',NULL,1,1),('shared-a','owner','Shared','root',2,2),('shared-b','owner','Shared','root',3,3);
                    INSERT INTO project_participants VALUES('shared-a','worker','agent',2),('shared-b','worker','agent',3);
                    INSERT INTO project_links VALUES('shared-a','team','team1',2),('shared-b','team','team1',3);
                    INSERT INTO runs VALUES('team1','ship','lead','build',NULL,1,0,'{}',1,1,1);
                    INSERT INTO participants VALUES('team1','lead','lead'),('team1','worker','worker');
                    INSERT INTO assignments VALUES('task1','team1','worker',1,'[]',1);
                    INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,assignment_id,body,created)
                        VALUES('q1','team1','user_question','lead',NULL,NULL,NULL,'Ship on Friday?',1);
                    INSERT INTO user_questions VALUES('q1',NULL);
                """)
            team_db.chmod(0o600)
            command = [str(BINARY), 'console', '--team-db', str(team_db), '--allow-team-writes',
                       '--inbox-state', str(inbox), '--local-state', str(local), '--port', str(port)]
            env = os.environ.copy()
            for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                env.pop(key, None)
            master, slave = pty.openpty()
            proc = subprocess.Popen(command, env=env, stdout=slave, stderr=slave)
            os.close(slave)
            try:
                output = b''
                deadline = time.monotonic() + 5
                while b'One-time code:' not in output and time.monotonic() < deadline:
                    if select.select([master], [], [], .2)[0]:
                        output += os.read(master, 4096)
                code = re.search(rb'One-time code: ([A-Za-z0-9_-]+)', output).group(1).decode()
                origin = f'http://127.0.0.1:{port}'
                def request(method, req_path, data=None, headers=None):
                    conn = http.client.HTTPConnection('127.0.0.1', port, timeout=4)
                    body = json.dumps(data).encode() if data is not None else None
                    h = dict(headers or {})
                    if body is not None:
                        h['Content-Type'] = 'application/json'
                    conn.request(method, req_path, body, h)
                    response = conn.getresponse()
                    contents = response.read()
                    status, hdr = response.status, dict(response.getheaders())
                    conn.close()
                    return status, hdr, contents
                api = '/api/console/v1'
                status, headers, body = request('POST', api + '/session', {'code': code}, {'Origin': origin})
                self.assertEqual(status, 200, body)
                cookie = headers['Set-Cookie'].split(';')[0]
                csrf = json.loads(body)['csrf']
                auth = {'Origin': origin, 'Cookie': cookie, 'X-Console-CSRF': csrf}
                # Negative auth & unknown checks
                self.assertEqual(request('POST', api + '/decisions/resolve',
                                         {'teamId': 'team1', 'questionId': 'q1', 'answer': 'Ship'},
                                         {'Origin': origin, 'Cookie': cookie})[0], 403)
                self.assertEqual(request('POST', api + '/decisions/resolve',
                                         {'teamId': 'team1', 'questionId': 'missing', 'answer': 'Ship'},
                                         auth)[0], 404)
                # Resolve, idempotent retry, and stale conflict
                status, _, body = request('POST', api + '/decisions/resolve',
                                          {'teamId': 'team1', 'questionId': 'q1', 'answer': 'Ship'}, auth)
                self.assertEqual(status, 200, body)
                first = json.loads(body)
                self.assertFalse(first['idempotent'])
                status, _, body = request('POST', api + '/decisions/resolve',
                                          {'teamId': 'team1', 'questionId': 'q1', 'answer': 'Ship'}, auth)
                self.assertEqual(status, 200, body)
                retry = json.loads(body)
                self.assertTrue(retry['idempotent'])
                self.assertEqual(retry['eventId'], first['eventId'])
                status, _, body = request('POST', api + '/decisions/resolve',
                                          {'teamId': 'team1', 'questionId': 'q1', 'answer': 'Hold'}, auth)
                self.assertEqual(status, 409, body)
                status, _, body = request('GET', api + '/trace/team1', headers={'Cookie': cookie})
                self.assertEqual(status, 200, body)
                answers = [e for e in json.loads(body)['events'] if e['kind'] == 'user_answer']
                self.assertEqual(len(answers), 1)
                self.assertEqual(answers[0]['id'], first['eventId'])

                # Message composer write path: unauthorized, unknown recipient, and valid send
                self.assertEqual(request('POST', api + '/messages',
                                         {'teamId': 'team1', 'recipient': 'worker', 'body': 'hi'},
                                         {'Origin': origin, 'Cookie': cookie})[0], 403)
                self.assertEqual(request('POST', api + '/messages',
                                         {'teamId': 'team1', 'recipient': 'ghost', 'body': 'hi'},
                                         auth)[0], 404)
                status, _, body = request('POST', api + '/messages',
                                          {'teamId': 'team1', 'recipient': 'worker', 'body': 'Check status'}, auth)
                self.assertEqual(status, 200, body)
                sent = json.loads(body)
                self.assertEqual(sent['recipient'], 'worker')
                status, _, body = request('GET', api + '/trace/team1', headers={'Cookie': cookie})
                self.assertEqual(status, 200, body)
                trace_after = json.loads(body)
                self.assertIn('worker', trace_after['participants'])
                self.assertIn(sent['eventId'], [e['id'] for e in trace_after['events']])
                self.assertEqual([e['visibility'] for e in trace_after['events'] if e['id'] == sent['eventId']], ['direct'])

                # Two same-named nested projects remain distinct in the composer summary; shared threads are explicit.
                status, _, body = request('GET', api + '/summary', headers={'Cookie': cookie})
                self.assertEqual(status, 200, body)
                summary = json.loads(body)
                self.assertEqual([(p['id'], p['path'], p['teamIds'], p['participants']) for p in summary['projects']],
                                 [('root', 'Root', [], []), ('shared-a', 'Root / Shared', ['team1'], ['worker']),
                                  ('shared-b', 'Root / Shared', ['team1'], ['worker'])])
                self.assertEqual(request('POST', api + '/messages',
                                         {'teamId': 'team1', 'visibility': 'team', 'recipient': 'worker', 'body': 'x'}, auth)[0], 400)
                status, _, body = request('POST', api + '/messages',
                                          {'teamId': 'team1', 'visibility': 'team', 'body': 'Shared update'}, auth)
                self.assertEqual(status, 200, body)
                shared = json.loads(body)
                self.assertEqual((shared['recipient'], shared['visibility'], shared['threadId']), (None, 'team', shared['eventId']))
                status, _, body = request('POST', api + '/messages',
                                          {'teamId': 'team1', 'visibility': 'team', 'threadId': shared['threadId'], 'body': 'Reply'}, auth)
                self.assertEqual(status, 200, body)
                self.assertEqual(json.loads(body)['threadId'], shared['threadId'])
                # A direct thread cannot be continued as a shared team thread.
                self.assertEqual(request('POST', api + '/messages',
                                         {'teamId': 'team1', 'visibility': 'team', 'threadId': sent['threadId'], 'body': 'No'}, auth)[0], 404)
                status, _, body = request('GET', api + '/trace/team1', headers={'Cookie': cookie})
                trace_after = json.loads(body)
                self.assertEqual([e['visibility'] for e in trace_after['events'] if e['id'] in (sent['eventId'], shared['eventId'])],
                                 ['direct', 'team'])
                status, _, body = request('GET', api + '/summary', headers={'Cookie': cookie})
                threads = [t for t in json.loads(body)['conversations'] if t['id'] == shared['threadId']]
                self.assertEqual(threads, [{'id': shared['threadId'], 'teamId': 'team1', 'status': 'open', 'visibility': 'team'}])
            finally:
                proc.terminate()
                proc.wait(timeout=5)
                os.close(master)

if __name__ == '__main__':
    unittest.main()
