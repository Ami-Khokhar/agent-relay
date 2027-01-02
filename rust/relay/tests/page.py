#!/usr/bin/env python3
import http.client
import json
import os
from pathlib import Path
import pty
import subprocess
import sys
import tempfile
import unittest

from helper import BINARY, TOKEN, Relay, send_json, start_http_server, stop_http_server

LATER = ['stuck', 'running', 'done', 'decided']
ASK = '''import json, subprocess
asked = subprocess.run(['agent-relay', 'ask', 'Keep it?', '-o', ' yes, <b>all</b> ', '--wait'], capture_output=True, text=True)
print(json.dumps(asked.stdout))
'''
MINT = '''import json, os, subprocess, urllib.error, urllib.request
token = os.environ.get('AGENT_RELAY_TEAM_TOKEN') or os.environ['AGENT_RELAY_WORKER_TOKEN']
try:
    urllib.request.urlopen(urllib.request.Request(os.environ['AGENT_RELAY_URL'] + '/v1/page/codes', b'{}', {'Authorization': 'Bearer ' + token}), timeout=5)
    status = 200
except urllib.error.HTTPError as error:
    status = error.code
opened = subprocess.run(['agent-relay', 'open'], capture_output=True, text=True)
print(json.dumps([status, opened.returncode, opened.stdout, opened.stderr]))
'''
BROWSER = '#!/bin/sh\nprintf "%s\\n" "$@" >> "$(dirname "$0")/opened"\nexit $(cat "$(dirname "$0")/code")\n'
OUTSIDE = '''GET /healthz
GET /v1/agents
POST /v1/agents
POST /v1/admin/reload
GET /v1/admin/update/state
POST /v1/admin/update/state
GET /v1/admin/update/idle
GET /v1/admin/update/drain
POST /v1/admin/update/drain
DELETE /v1/admin/update/drain
POST /v1/inbox/peek
POST /v1/inbox/claim
POST /v1/inbox/ack
GET /v1/history/conversations
GET /v1/history/tasks
GET /v1/history/usage
GET /v1/delegation/policy
GET /v1/delegation/usage
POST /v1/delegation/proposals
GET /v1/delegation/history
GET /v1/alerts
GET /v1/outcomes
GET /v1/outcomes/pending
GET /v1/outcomes/stream
POST /v1/outcomes/ack
GET /v1/events
POST /v1/events
GET /v1/events/inbox
POST /v1/events/ack
GET /v1/subscriptions
POST /v1/subscriptions
GET /v1/peers
POST /v1/peers/offers
POST /v1/peer/ping
GET /v1/remote/tasks
POST /v1/remote/tasks
GET /v1/workspace
GET /v1/projects
POST /v1/projects
POST /v1/decisions
GET /v1/decisions/x?waitMs=50
DELETE /v1/decisions/x/answer
GET /v1/output-references/x
POST /v1/teams
POST /v1/teams/x
DELETE /v1/teams/x
GET /v1/teams/x/inbox
GET /v1/teams/x/recovery
POST /v1/teams/x/messages
POST /v1/teams/x/credentials
POST /v1/teams/x/dispatch
POST /v1/teams/x/recovery
POST /v1/teams/x/questions/y
POST /v1/teams/x/close
GET /v1/sessions
POST /v1/sessions
GET /v1/pressure
POST /v1/pressure/kill
GET /v1/workflows
POST /v1/workflows
GET /v1/tasks
POST /v1/tasks
POST /v1/tasks/preview
GET /v1/tasks/x?waitMs=50
DELETE /v1/tasks/x
POST /v1/status
POST /v1/page/codes
POST /v1/page/sessions
GET /v1/status/
GET /v1//status
GET /v1/anything'''.splitlines()


class PageTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(os.path.realpath(self.tmp.name))
        self.browser = self.root / 'browser'
        self.browser.mkdir()
        (self.browser / 'code').write_text('0')
        for name in ('open', 'xdg-open'):
            (self.browser / name).write_text(BROWSER)
            (self.browser / name).chmod(0o755)
        self.relay = Relay([
            {'id': name, 'command': command, 'args': args, 'cwd': str(self.root)}
            for name, command, args in (
                ('done', '/bin/echo', []), ('broken', '/usr/bin/false', []),
                ('asker', sys.executable, ['-Bc', ASK]), ('minter', sys.executable, ['-Bc', MINT]))],
            folder=self.root / 'relay', env={'PATH': '%s:/usr/bin:/bin' % self.browser})
        self.addCleanup(self.relay.close)

    def open(self, **env):
        master, slave = pty.openpty()
        try:
            return subprocess.run([str(BINARY), 'open'], text=True, timeout=20, stdin=slave, capture_output=True,
                                  env={**self.relay.env, **env})
        finally:
            os.close(master)
            os.close(slave)

    def opened(self):
        return (self.browser / 'opened').read_text().split()

    def code(self):
        status, issued = self.relay.request('POST', '/v1/page/codes')
        self.assertEqual(status, 201, issued)
        return issued['code']

    def enter(self, code, **headers):
        return self.relay.request('POST', '/v1/page/sessions', {'code': code}, token=None, headers=headers)

    def session(self):
        status, entered = self.enter(self.code())
        self.assertEqual(status, 201, entered)
        return entered['session']

    def fetch(self, path, **headers):
        connection = http.client.HTTPConnection('127.0.0.1', self.relay.port, timeout=10)
        self.addCleanup(connection.close)
        connection.request('GET', path, headers=headers)
        response = connection.getresponse()
        return response.status, response.headers, response.read().decode()

    def ask(self, question='Keep it?', **fields):
        return self.relay.request('POST', '/v1/decisions', {'question': question, **fields})[1]['decision']['id']

    def answer(self, question, words, session, headers=None):
        return self.relay.request('POST', '/v1/decisions/%s/answer' % question, {'answer': words, 'by': 'owner'}, session, headers)

    def test_one_command_opens_a_page_that_shows_what_needs_you_and_takes_the_answer(self):
        failed = self.relay.run_task(agentId='broken', input='x')['id']
        done = self.relay.run_task(agentId='done', input='x')['id']
        asking = self.relay.submit(agentId='asker', input='x')[1]['id']
        while self.relay.request('GET', '/v1/status')[1]['needsYou']['count'] == 0:
            self.assertEqual(self.relay.request('GET', '/v1/tasks/' + asking)[1]['status'], 'running')

        ran = self.open()
        self.assertEqual((ran.returncode, ran.stderr), (0, ''))
        address, code = self.opened()[0].split('#')
        self.assertEqual(address, self.relay.base + '/')
        self.assertIn(address, ran.stdout)
        self.assertNotIn(code, ran.stdout)
        self.assertNotIn(TOKEN, ran.stdout + code)

        own = {'Origin': self.relay.base}
        session = self.enter(code, **own)[1]['session']
        status, shown = self.relay.request('GET', '/v1/status', token=session)
        self.assertEqual((status, shown), self.relay.request('GET', '/v1/status'))
        question, = shown['needsYou']['items']
        self.assertEqual([[item['id'] for item in shown[name]['items']] for name in LATER], [[failed], [asking], [done], []])

        words, = question['choices']
        status, settled = self.answer(question['id'], words, session, own)
        self.assertEqual((status, settled['decision']['recordedBy']), (200, 'owner'))
        self.assertEqual(json.loads(self.relay.wait_task(asking)['output']), words + '\n')
        after = self.relay.request('GET', '/v1/status', token=session)[1]
        self.assertEqual(after['needsYou']['count'], 0)
        decided, = after['decided']['items']
        self.assertEqual((decided['id'], decided['answer']), (question['id'], words))
        self.assertNotIn('reportedBy', decided)
        self.assertNotIn(code, self.relay.output())
        self.assertNotIn(session, self.relay.output())

    def test_an_answer_from_a_second_tab_shows_the_first_one(self):
        question, first, second = self.ask(), self.session(), self.session()
        self.assertEqual(self.answer(question, 'yes', first)[0], 200)
        status, refused = self.answer(question, 'no', second)
        self.assertEqual((status, refused['error'], refused['decision']['answer']), (409, 'question_resolved', 'yes'))
        self.assertIn('"yes"', refused['message'])

    def test_a_code_works_once_and_a_session_ends_with_relay(self):
        code = self.code()
        session = self.enter(code)[1]['session']
        for wrong in (code, session, TOKEN, '', None, ['x']):
            status, refused = self.enter(wrong)
            self.assertEqual((status, refused['error']), (401, 'invalid_code'))
            self.assertIn('agent-relay open', refused['message'])
        self.assertEqual(self.relay.request('GET', '/v1/status', token=code)[0], 401)
        unused = self.code()
        self.relay.stop()
        self.relay.start()
        for path in ('/v1/status', '/v1/teams', '/v1/teams/x'):
            self.assertIn(self.relay.request('GET', path, token=session)[0], (401, 403), path)
        self.assertEqual(self.answer('x', 'yes', session)[0], 401)
        self.assertEqual(self.enter(unused)[0], 401)

    def test_a_page_session_reaches_nothing_outside_its_list(self):
        session = self.session()
        for route in OUTSIDE:
            method, path = route.split()
            with self.subTest(route):
                body = {'agentId': 'done', 'input': 'x'} if method == 'POST' else None
                self.assertEqual(self.relay.request(method, path, body, session), (403, {'error': 'forbidden'}))
        self.assertEqual(self.relay.request('GET', '/v1/tasks')[1]['tasks'], [])
        team = self.relay.request('POST', '/v1/teams', {'objective': 'Ship', 'participants': [{'id': 'w', 'agentId': 'done'}]})[1]['team']['id']
        self.assertEqual([found['id'] for found in self.relay.request('GET', '/v1/teams', token=session)[1]['teams']], [team])
        self.assertEqual(self.relay.request('GET', '/v1/teams/' + team, token=session)[1]['team']['objective'], 'Ship')

    def test_no_other_origin_or_host_name_uses_the_page(self):
        session, question, port = self.session(), self.ask(), self.relay.port
        for headers in ({'Origin': 'https://evil.example'}, {'Origin': 'null'}, {'Origin': 'http://127.0.0.1:%d' % (port + 1)},
                        {'Origin': 'https://127.0.0.1:%d' % port}, {'Origin': 'http://localhost:%d' % port}, {'Host': 'evil.example:%d' % port},
                        {'Host': 'evil.example:%d' % port, 'Origin': 'http://evil.example:%d' % port}):
            with self.subTest(headers):
                code = self.code()
                self.assertEqual(self.enter(code, **headers)[0], 403)
                self.assertEqual(self.enter(code)[0], 201)
                self.assertEqual(self.answer(question, 'yes', session, headers)[0], 403)
                self.assertEqual(self.relay.request('GET', '/v1/status', token=session, headers=headers)[0], 403)
                self.assertEqual(self.fetch('/', **headers)[0], 403)
        named = {'Host': 'localhost:%d' % port, 'Origin': 'http://localhost:%d' % port}
        self.assertEqual(self.answer(question, 'yes', session, named)[0], 200)

    def test_only_the_owner_gets_a_code(self):
        self.assertEqual(self.relay.request('POST', '/v1/page/codes', token=None)[0], 401)
        self.assertEqual(self.relay.request('POST', '/v1/page/codes', token='unknown')[0], 403)
        status, code, out, error = json.loads(self.relay.run_task(agentId='minter', input='x')['output'])
        self.assertEqual((status, code, out), (403, 2, ''))
        self.assertIn('only to the relay owner', error)
        for name in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
            refused = self.open(**{name: 'x'})
            self.assertEqual((refused.returncode, refused.stdout), (2, ''))
        self.assertFalse((self.browser / 'opened').exists())

    def test_without_a_browser_the_code_is_printed_apart_from_the_address(self):
        (self.browser / 'code').write_text('3')
        nowhere = self.root / 'nowhere'
        nowhere.mkdir()
        for env in ({}, {'PATH': str(nowhere)}):
            ran = self.open(**env)
            self.assertEqual((ran.returncode, ran.stderr), (0, ''))
            *advice, code = ran.stdout.splitlines()
            self.assertIn(self.relay.base + '/ ', ' '.join(advice))
            self.assertNotIn('#', ran.stdout)
            self.assertEqual(self.enter(code)[0], 201)

    def test_without_relay_the_command_says_so(self):
        self.relay.stop()
        ran = self.open()
        self.assertEqual((ran.returncode, ran.stdout), (1, ''))
        self.assertIn('Relay is not running', ran.stderr)
        self.assertFalse((self.browser / 'opened').exists())

    def test_an_older_relay_is_named_as_the_reason(self):
        older, port = start_http_server(lambda request: send_json(request, 200 if request.path == '/healthz' else 404, {'error': 'not_found'}))
        self.addCleanup(stop_http_server, older)
        ran = self.open(AGENT_RELAY_PORT=str(port))
        self.assertEqual((ran.returncode, ran.stdout), (2, ''))
        self.assertIn('older than this command', ran.stderr)

    def test_both_pages_load_only_their_own_files_and_ask_for_no_token(self):
        for path, files in (('/', ['page.css', 'session.js', 'page.js']), ('/board/', ['board.css', '/session.js', 'board.js'])):
            page = self.fetch(path)[2]
            self.assertNotIn('password', page)
            for name in files:
                self.assertIn('"%s"' % name, page)
            for name in [''] + files:
                status, headers, text = self.fetch(name if name.startswith('/') else path + name)
                self.assertEqual(status, 200, name)
                self.assertIn("default-src 'none'; script-src 'self'", headers['Content-Security-Policy'])
                self.assertEqual((headers['X-Frame-Options'], headers['Cache-Control']), ('DENY', 'no-store'))
                self.assertNotRegex(text, 'innerHTML|http://|https://|localStorage')


if __name__ == '__main__':
    unittest.main()
