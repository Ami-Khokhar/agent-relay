#!/usr/bin/env python3
import json
import os
from pathlib import Path
import pty
import re
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest

from helper import BINARY, ROOT, call
from peers import Peer

EXACT = '\n  ja, bis März ✓\n\t- "then" drop it  \n'
SHELL = '''import json, os, subprocess, sys, urllib.error, urllib.request
token = os.environ.get('AGENT_RELAY_TEAM_TOKEN') or os.environ.get('AGENT_RELAY_WORKER_TOKEN')
def http(method, path, body=None):
    request = urllib.request.Request(os.environ['AGENT_RELAY_URL'] + path, body and json.dumps(body).encode(),
                                     {'Authorization': 'Bearer ' + token}, method=method)
    try:
        with urllib.request.urlopen(request, timeout=5) as response:
            return [response.status, json.load(response)]
    except urllib.error.HTTPError as error:
        return [error.code, json.load(error)]
def mcp(*requests, env=None):
    lines = [json.dumps({'jsonrpc': '2.0', 'id': n, 'method': method, 'params': params})
             for n, (method, params) in enumerate(requests)]
    done = subprocess.run(['agent-relay', 'mcp'], input=os.linesep.join(lines), capture_output=True, text=True, env=env)
    return [json.loads(line) for line in done.stdout.splitlines()]
def codex(named, *requests):
    passed = {name: os.environ[name] for name in ('HOME', 'PATH', *named) if name in os.environ}
    return mcp(*requests, env={**passed, 'A2A_RELAY_URL': 'http://127.0.0.1:1'})
def run(program, *args):
    if program in ('http', 'mcp', 'codex'):
        return globals()[program](*args)
    done = subprocess.run([program, *args], capture_output=True, text=True)
    return [done.returncode, done.stdout, done.stderr]
text = sys.argv[-1]
steps = json.JSONDecoder().raw_decode(text[text.index('[['):])[0]
print(json.dumps([run(*step) for step in steps]))
'''

class DecisionTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(os.path.realpath(self.tmp.name))
        for name in ('shop', 'blog'):
            subprocess.run(['/usr/bin/git', 'init', '-q', str(self.root / name)], check=True)
        (self.root / 'plain').mkdir()
        self.relay = Peer(self.root, 'a', 'token-a', [
            {'id': name, 'command': sys.executable, 'args': ['-Bc', SHELL], 'cwd': str(self.root / folder),
             'readOnly': {'args': ['-n']}}
            for name, folder in (('shopper', 'shop'), ('helper', 'shop'), ('blogger', 'blog'), ('drifter', 'plain'))])
        self.addCleanup(self.relay.stop)

    def request(self, method, path, body=None, expected=(200, 201, 202)):
        status, answer = self.relay.request(method, path, body)
        self.assertIn(status, expected if isinstance(expected, tuple) else (expected,), answer)
        return answer

    def start(self, agent, *steps, **fields):
        return self.request('POST', '/v1/tasks', {'agentId': agent, 'input': json.dumps(steps), **fields})['id']

    def work(self, agent, *steps, **fields):
        return self.results(self.start(agent, *steps, **fields))

    def results(self, task):
        ended = self.relay.wait_task(task)
        self.assertEqual(ended['status'], 'completed', ended)
        return json.loads(ended['output'])

    def command(self, *args, folder=None, **options):
        return subprocess.run([str(BINARY), *args], cwd=folder or self.root / 'shop', text=True, timeout=20,
                              env={**self.relay.env, 'AGENT_RELAY_URL': self.relay.url()},
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, **options)

    def from_an_agent(self, *args, **options):
        return self.command(*args, stdin=subprocess.DEVNULL, **options)

    def from_a_terminal(self, *args, **options):
        master, slave = pty.openpty()
        try:
            return self.command(*args, stdin=slave, **options)
        finally:
            os.close(master)
            os.close(slave)

    def call_tool(self, name, client='codex', binary=BINARY, **arguments):
        requests = [('initialize', {'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': {'name': client, 'version': '1'}}),
                    ('tools/call', {'name': name, 'arguments': arguments})]
        lines = ''.join(json.dumps({'jsonrpc': '2.0', 'id': n, 'method': method, 'params': params}) + '\n'
                        for n, (method, params) in enumerate(requests))
        done = subprocess.run([str(binary), 'mcp'], input=lines, cwd=self.root / 'shop', text=True, timeout=20, capture_output=True,
                              env={**self.relay.env, 'AGENT_RELAY_URL': self.relay.url()})
        return json.loads(done.stdout.splitlines()[1])

    def use_tool(self, name, **arguments):
        answer = self.call_tool(name, **arguments)
        self.assertIn('structuredContent', answer.get('result', {}), answer)
        return answer['result']['structuredContent']['decision']

    def refusal(self, name, **arguments):
        answer = self.call_tool(name, **arguments)
        if 'error' in answer:
            return answer['error']['message']
        self.assertTrue(answer['result']['isError'], answer)
        return answer['result']['content'][0]['text']

    def decisions(self, query=''):
        return self.request('GET', '/v1/decisions' + query)['decisions']

    def ask(self, question, folder='shop', **fields):
        return self.request('POST', '/v1/decisions', {'question': question, 'cwd': str(self.root / folder), **fields})['decision']

    def open_question(self, question=None):
        deadline = time.monotonic() + 10
        while not (found := [item for item in self.decisions('?state=open') if question in (None, item['question'])]):
            self.assertLess(time.monotonic(), deadline)
            time.sleep(.02)
        return found[0]

    def status(self, query=''):
        return self.request('GET', '/v1/status' + query)

    def team(self, *steps):
        team = self.request('POST', '/v1/teams', {
            'objective': 'Ship', 'participants': [{'id': 'writer', 'agentId': 'shopper'}]})['team']['id']
        if steps:
            base = '/v1/teams/' + team
            assigned = self.request('POST', base + '/assignments', {
                'participantId': 'writer', 'assignment': json.dumps(steps), 'purpose': 'research'})['team']['assignments'][0]['id']
            sent = self.request('POST', base + '/dispatch', {'assignmentId': assigned})['attempt']['task_id']
            return team, self.results(sent)
        return team

    def lead_asks(self, team, question, expected=(200, 201)):
        return self.request('POST', '/v1/decisions', {'question': question, 'teamId': team}, expected).get('decision', {}).get('id')

    def lead_inbox(self, team):
        return [event['body'] for event in self.request('GET', '/v1/teams/%s/inbox?unreadOnly=true' % team)['events']]

    def test_a_question_waits_for_the_owner_and_the_next_worker_sees_what_was_decided(self):
        (code, said, _), = self.work('shopper', ['agent-relay', 'ask', 'Keep the old table?', '-o', 'yes', '-o', 'no'])
        asked = self.open_question()
        self.assertEqual(code, 0)
        self.assertIn(asked['id'], said)
        self.assertEqual((asked['question'], asked['choices'], asked['askedBy'], asked['project']['name'], asked['answer']),
                         ('Keep the old table?', ['yes', 'no'], 'shopper', 'shop', None))

        self.relay.stop()
        self.relay.start()
        waiting, = self.status()['needsYou']['items']
        command = 'agent-relay answer %s "..."' % asked['id']
        self.assertEqual((waiting['title'], waiting['choices'], waiting['project']['name'], waiting['next']),
                         ('Keep the old table?', ['yes', 'no'], 'shop', command + ', or tell your agent (settle_decision)'))
        shown = self.from_a_terminal('status').stdout
        self.assertIn(command, shown)
        self.assertIn('choices: yes, no', shown)

        answered = self.from_a_terminal('answer', asked['id'], 'yes, until March')
        self.assertEqual((answered.returncode, answered.stderr), (0, ''))
        self.assertIn('has ended', answered.stdout)
        status = self.status()
        self.assertEqual(status['needsYou'], {'count': 0, 'items': []})
        decided, = status['decided']['items']
        self.assertEqual((decided['id'], decided['title'], decided['answer'], decided['agent'], decided['project']['name']),
                         (asked['id'], 'Keep the old table?', 'yes, until March', 'shopper', 'shop'))
        self.assertNotIn('reportedBy', decided)
        (code, seen, _), = self.work('helper', ['agent-relay', 'status'])
        self.assertEqual(code, 0)
        for text in (seen, self.from_a_terminal('status').stdout):
            self.assertRegex(text, r'Decided \(1\)[^\n]*\n  shop\n    Keep the old table\?\n      answer: yes, until March\n')
            self.assertNotIn('reported', text)

    def test_a_worker_that_waits_hears_the_exact_words(self):
        task = self.start('shopper', ['agent-relay', 'ask', 'Keep it?', '--wait'])
        asked = self.open_question()
        answered = self.from_a_terminal('answer', asked['id'], EXACT)
        self.assertEqual(answered.returncode, 0, answered.stderr)
        self.assertIn('still runs', answered.stdout)
        self.assertNotIn('has ended', answered.stdout)
        (code, heard, notes), = self.results(task)
        self.assertEqual((code, heard), (0, EXACT + '\n'))
        self.assertIn(asked['id'], notes)
        self.assertEqual(self.status()['decided']['items'][0]['answer'], EXACT)
        self.assertEqual(self.request('GET', '/v1/decisions/%s?waitMs=5000' % asked['id'])['decision']['answer'], EXACT)

    def test_a_wait_outlives_a_restart_and_ends_by_its_own_limit(self):
        asked = self.ask('Keep it?')
        began = time.monotonic()
        self.assertIsNone(self.request('GET', '/v1/decisions/%s?waitMs=200' % asked['id'])['decision']['answer'])
        self.assertGreaterEqual(time.monotonic() - began, .2)
        self.assertEqual(self.request('GET', '/v1/decisions/%s?waitMs=x' % asked['id'], expected=400)['error'], 'invalid_wait')
        heard = []
        waiter = threading.Thread(target=lambda: heard.append(self.from_an_agent('ask', 'Ship it?', '--wait')))
        waiter.start()
        while len(self.decisions('?state=open')) < 2:
            time.sleep(.02)
        self.relay.stop()
        self.relay.start()
        ship, = (item for item in self.decisions('?state=open') if item['question'] == 'Ship it?')
        self.request('POST', '/v1/decisions/%s/answer' % ship['id'], {'answer': 'yes', 'by': 'owner'})
        waiter.join(20)
        self.assertEqual((heard[0].returncode, heard[0].stdout), (0, 'yes\n'), heard[0].stderr)

    def test_the_first_answer_wins_and_a_second_one_shows_it(self):
        asked = self.ask('Which port?')
        path = '/v1/decisions/%s/answer' % asked['id']
        replies = []
        threads = [threading.Thread(target=lambda n=n: replies.append((n, self.relay.request('POST', path, {'answer': 'port %d' % n}))))
                   for n in range(8)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        (first, _), = ((n, reply) for n, (status, reply) in replies if status == 200)
        words = 'port %d' % first
        for n, (status, refused) in replies:
            if n != first:
                self.assertEqual((status, refused['error'], refused['decision']['answer']), (409, 'question_resolved', words))
                self.assertIn('"%s"' % words, refused['message'])
        late = self.from_a_terminal('answer', asked['id'], 'another port')
        self.assertEqual((late.returncode, late.stdout), (2, ''))
        self.assertIn('"%s"' % words, late.stderr)
        long = self.ask('Long?')
        self.request('POST', '/v1/decisions/%s/answer' % long['id'], {'answer': 'न' * 2000})
        self.assertIn('न' * 2000, self.from_a_terminal('answer', long['id'], 'x').stderr)
        self.assertEqual(self.decisions()[1]['answer'], words)
        self.assertIn('no question', self.from_a_terminal('answer', 'nobody', 'yes').stderr.lower())

    def test_a_repeated_request_gives_the_same_question(self):
        ask = ['agent-relay', 'ask', 'Keep it?']
        post = ['http', 'POST', '/v1/decisions']
        named = {'question': 'Which port?', 'choices': ['1', '2'], 'requestId': 'port'}
        results = self.work('shopper', ask, ask, [*post, {'question': 'Keep it?'}], [*post, named], [*post, named],
                            [*post, {**named, 'choices': ['1']}], [*post, {**named, 'question': 'Which host?'}])
        self.assertEqual([result[0] for result in results], [0, 0, 200, 201, 200, 409, 409])
        self.assertEqual(results[4][1], results[3][1])
        self.assertEqual({result[1]['error'] for result in results[5:]}, {'request_id_conflict'})
        self.assertEqual([item['question'] for item in self.decisions()], ['Which port?', 'Keep it?'])
        self.work('helper', ask)
        self.assertEqual([item['askedBy'] for item in self.decisions('?state=open')], ['helper', 'shopper', 'shopper'])

        first = self.ask('Ship it?', requestId='ship')
        self.assertEqual(self.ask('Ship it?')['id'], first['id'])
        self.request('POST', '/v1/decisions/%s/answer' % first['id'], {'answer': 'yes'})
        self.assertEqual(self.ask('Ship it?', requestId='ship')['answer'], 'yes')
        again = self.ask('Ship it?')
        self.assertNotEqual(again['id'], first['id'])
        self.assertIsNone(again['answer'])

    def test_a_worker_that_repeats_its_question_after_the_answer_gets_the_answer(self):
        ask, post = ['agent-relay', 'ask', 'Keep it?'], ['http', 'POST', '/v1/decisions']
        task = self.start('shopper', ask, ['agent-relay', 'ask', 'Go on?', '--wait'], [*ask, '--wait'], ask, [*post, {'question': 'Keep it?'}],
                          *[[*post, {'question': 'Question %d?' % n}] for n in range(6)])
        kept = self.open_question('Keep it?')
        self.assertEqual(self.from_a_terminal('answer', kept['id'], EXACT).returncode, 0)
        self.from_an_agent('answer', self.open_question('Go on?')['id'], 'yes')
        results = self.results(task)
        for code, heard, notes in results[2:4]:
            self.assertEqual((code, heard), (0, EXACT + '\n'))
            self.assertIn('asked this before', notes)
            self.assertNotIn('waits', notes)
        self.assertEqual((results[4][0], results[4][1]['decision']['id']), (200, kept['id']))
        self.assertEqual([result[0] for result in results[5:]], [201] * 5 + [429])
        self.assertEqual([item['question'] for item in self.decisions()].count('Keep it?'), 1)
        later, = self.work('shopper', ask)
        self.assertIn('waits for the owner', later[1])

    def test_a_worker_stays_in_the_project_of_its_task_and_never_answers(self):
        shop, blog = self.ask('For the shop?'), self.ask('For the blog?', folder='blog')
        path = '/v1/decisions/' + shop['id']
        mine, both, other, answer, moved, named, command = self.work(
            'blogger', ['http', 'GET', '/v1/decisions'], ['http', 'GET', '/v1/decisions?project=' + shop['project']['id']],
            ['http', 'GET', path], ['http', 'POST', '/v1/decisions/%s/answer' % blog['id'], {'answer': 'yes'}],
            ['http', 'POST', '/v1/decisions', {'question': 'x', 'cwd': str(self.root / 'shop')}],
            ['http', 'POST', '/v1/decisions', {'question': 'x', 'by': 'owner'}],
            ['agent-relay', 'answer', blog['id'], 'yes'])
        self.assertEqual([item['id'] for item in mine[1]['decisions']], [blog['id']])
        self.assertEqual((both[0], other[0], answer[0], moved[0], named[0]), (400, 404, 403, 400, 400))
        self.assertEqual((command[0], command[1]), (2, ''))
        self.assertIn('Only the owner', command[2])
        self.assertEqual(len(self.decisions('?state=open')), 2)

        lost = [['agent-relay', 'ask', 'Where am I?'], ['http', 'GET', '/v1/decisions']]
        _, own = self.work('drifter', *lost)
        self.assertEqual([(item['question'], item['project']) for item in own[1]['decisions']], [('Where am I?', None)])
        self.assertEqual(self.work('drifter', lost[1])[0][1]['decisions'], [])
        for token in ('wrong', self.request('POST', '/v1/projects/%s/participants' % shop['project']['id'], {'participantId': 'm'})['token']):
            self.assertEqual(self.relay.request('GET', '/v1/decisions', token=token)[0], 401)

    def test_without_relay_each_one_is_told_what_to_do(self):
        self.relay.stop()
        owner = self.from_a_terminal('ask', 'Keep it?')
        self.relay.env['AGENT_RELAY_PARENT_TASK_ID'] = 'read-only-task'
        worker = self.from_an_agent('ask', 'Keep it?', '--wait')
        for done, advice in ((owner, 'agent-relay diagnose'), (worker, 'into your result')):
            self.assertEqual((done.returncode, done.stdout), (2, ''))
            self.assertIn(advice, done.stderr)

    def test_a_read_only_worker_is_told_to_write_its_question_into_its_result(self):
        self.relay.stop()
        self.relay.env['PATH'] = '/usr/bin:/bin'
        self.relay.start()
        (code, said, advice), = self.work('shopper', ['agent-relay', 'ask', 'Keep it?'], readOnly=True)
        self.assertEqual((code, said), (2, ''))
        self.assertIn('into your result', advice)

    def test_a_team_member_is_told_to_ask_its_lead(self):
        shop = self.ask('For the shop?')
        team, results = self.team(
            ['agent-relay', 'ask', 'Which port?'], ['http', 'POST', '/v1/decisions', {'question': 'Which port?'}],
            ['agent-relay', 'status'], ['agent-relay', 'answer', shop['id'], 'yes'],
            ['mcp', ['initialize', {'protocolVersion': '2025-06-18', 'capabilities': {}}]])
        for code, out, error in (results[0], results[2], results[3]):
            self.assertEqual((code, out), (2, ''))
        for text in (results[0][2], results[1][1]['message'], results[2][2]):
            self.assertRegex(text, 'post_team_message.*requestKind question.*agent-relay team send lead')
        self.assertEqual((results[1][0], results[1][1]['error']), (403, 'lead_required'))
        self.assertEqual([item['id'] for item in self.decisions()], [shop['id']])
        base = '/v1/teams/' + team
        known = {'recipientId': 'lead', 'requestKind': 'question',
                 'assignmentId': self.request('GET', base)['team']['assignments'][0]['id']}
        token = self.request('POST', base + '/credentials', {'participantId': 'writer'})['token']
        self.relay.env['AGENT_RELAY_TEAM_TOKEN'] = token
        for body, told in (('Which port?', results[0][2]), ('Which host?', results[4][0]['result']['instructions'])):
            named = {field: value for field, value in known.items() if field in told}
            sent = self.call_tool('post_team_message', teamId=team, body=body, **named)
            self.assertFalse(sent['result'].get('isError'), sent)
        del self.relay.env['AGENT_RELAY_TEAM_TOKEN']
        stuck = self.status()['stuck']['items']
        self.assertEqual({item['title'] for item in stuck}, {'Which port?', 'Which host?'})
        self.assertIn('no question to the owner', self.refusal('settle_decision', id=stuck[0]['id'], answer='yes'))

    def test_questions_of_teams_and_of_workers_are_one_list(self):
        team, _ = self.team(['http', 'GET', '/v1/agents'])
        by_hand, by_tool, kept = (self.lead_asks(team, question) for question in ('Port?', 'Host?', 'Name?'))
        self.assertEqual(self.lead_asks(team, 'Name?'), kept)
        alone = self.ask('Alone?')
        self.assertEqual({item['id'] for item in self.status('?project=shop')['needsYou']['items']}, {by_hand, by_tool, kept, alone['id']})
        self.assertEqual(self.from_a_terminal('answer', by_hand, EXACT).returncode, 0)
        self.use_tool('settle_decision', id=by_tool, answer='localhost')
        self.assertEqual(self.lead_inbox(team), [EXACT, 'localhost'])
        recorded = {item['title']: item.get('reportedBy') for item in self.status()['decided']['items']}
        self.assertEqual(recorded, {'Port?': None, 'Host?': 'codex'})
        self.assertIn('reported by codex', ' '.join(self.from_a_terminal('status').stdout.split()))
        token = self.request('POST', '/v1/teams/%s/credentials' % team, {'participantId': 'writer'})['token']
        view = self.relay.request('GET', '/v1/teams/' + team, token=token)[1]['team']
        self.assertEqual([event['body'] for event in view['events'] if event['kind'] == 'user_answer'], [EXACT, 'localhost'])

        self.request('POST', '/v1/teams/%s/close' % team, {})
        self.lead_asks(team, 'Late?', 409)
        self.assertEqual({item['id'] for item in self.status()['needsYou']['items']}, {kept, alone['id']})
        answered = self.from_a_terminal('answer', kept, 'Relay')
        self.assertIn('inbox of the lead', answered.stdout)
        self.assertEqual(self.lead_inbox(team)[-1], 'Relay')
        surfaces = {item['body'] for item in self.request('GET', '/v1/history/conversations')['messages']}
        self.assertNotIn('Alone?', surfaces)

    def test_an_agent_asks_waits_and_passes_on_the_words_of_the_owner(self):
        asked = self.use_tool('request_decision', question='Keep it?', choices=['yes', 'no'])
        self.assertEqual((asked['askedBy'], asked['project']['name'], asked['choices'], asked['answer']), ('codex', 'shop', ['yes', 'no'], None))
        self.assertEqual(self.use_tool('request_decision', question='Keep it?', choices=['yes', 'no'])['id'], asked['id'])
        self.assertIsNone(self.use_tool('request_decision', id=asked['id'], waitMs=100)['answer'])
        heard = []
        waiter = threading.Thread(target=lambda: heard.append(self.use_tool('request_decision', id=asked['id'], waitMs=15000)))
        waiter.start()
        settled = self.use_tool('settle_decision', client='claude-code', id=asked['id'], answer=EXACT)
        waiter.join(20)
        self.assertEqual((settled['answer'], settled['recordedBy'], heard), (EXACT, 'claude-code', [settled]))
        self.assertEqual(self.status()['decided']['items'][0]['reportedBy'], 'claude-code')
        self.assertIn('as reported by claude-code: "%s"' % EXACT, self.refusal('settle_decision', id=asked['id'], answer='no'))
        self.assertEqual(self.decisions()[0]['answer'], EXACT)

    def test_no_client_can_pass_for_the_owner(self):
        for client in ('owner', '', 'a\nb', 7, 'x' * 129):
            asked = self.use_tool('request_decision', client=client, question='Ship %r?' % client)
            settled = self.use_tool('settle_decision', client=client, id=asked['id'], answer='yes')
            self.assertEqual((asked['askedBy'], settled['recordedBy']), ('an agent', 'an agent'))
        asked = self.use_tool('request_decision', question='Last?')
        self.assertIn('Unknown argument', self.refusal('settle_decision', id=asked['id'], answer='yes', by='owner'))
        self.assertIsNone(self.decisions()[0]['answer'])

    def test_the_lead_asks_for_its_team_and_finds_the_answer_in_its_inbox(self):
        team = self.team()
        asked = self.use_tool('request_decision', question='Which port?', teamId=team)
        self.assertEqual((asked['teamId'], asked['askedBy']), (team, 'lead'))
        self.assertEqual(self.request('GET', '/v1/teams/' + team)['team']['questions'][0]['id'], asked['id'])
        self.use_tool('settle_decision', id=asked['id'], answer=EXACT)
        self.assertEqual(self.lead_inbox(team), [EXACT])
        for unknown in ('nobody', '', 7):
            self.refusal('request_decision', question='Which host?', teamId=unknown)
            self.request('POST', '/v1/decisions', {'question': 'Which host?', 'teamId': unknown}, (400, 404))
        self.assertEqual(len(self.decisions()), 1)

    def test_a_worker_asks_with_the_tool_and_cannot_settle(self):
        blog = self.ask('For the blog?', folder='blog')
        def called(name, **arguments):
            return ['tools/call', {'name': name, 'arguments': arguments}]
        listed, asked, other, led, settled = self.work('shopper', ['mcp', ['tools/list', {}]], *(['mcp', call] for call in (
            called('request_decision', question='Keep it?'), called('request_decision', id=blog['id']),
            called('request_decision', question='Keep it?', teamId='x'), called('settle_decision', id=blog['id'], answer='yes'))))
        tools = {tool['name']: tool for tool in listed[0]['result']['tools']}
        self.assertNotIn('settle_decision', tools)
        documented = (ROOT / 'skills/agent-relay/references/api.md').read_text().split('### Worker credentials')[1].split('###')[0]
        self.assertEqual([name for name in tools if '`%s`' % name not in documented], [])
        self.assertNotIn('teamId', tools['request_decision']['inputSchema']['properties'])
        mine = asked[0]['result']['structuredContent']['decision']
        self.assertEqual((mine['askedBy'], mine['project']['name']), ('shopper', 'shop'))
        self.assertIn('no question to the owner with this ID', other[0]['result']['content'][0]['text'])
        self.assertEqual((led[0]['error']['code'], settled[0]['error']['message']), (-32602, 'Unknown tool'))
        self.assertEqual({item['id'] for item in self.decisions('?state=open')}, {blog['id'], mine['id']})

    def test_a_worker_in_codex_stays_a_worker_with_every_printed_registration(self):
        printed = self.from_an_agent('setup').stdout
        entries = [text.split('[mcp_servers.agent-relay]')[1].split('env = ')[0] for text in (
            printed, (ROOT / 'README.md').read_text())]
        named, = {''.join(re.findall('env_vars = (.*)', entry)) for entry in entries}
        codex = ['codex', json.loads(named or '[]')]
        listing = [*codex, ['tools/list', {}]]
        listed, asked = self.work('shopper', listing, [*codex, ['tools/call', {'name': 'request_decision', 'arguments': {'question': 'Keep it?'}}]])
        as_member, = self.team(listing)[1]
        for reply, own in ((listed, 'delegate'), (as_member, 'post_team_message')):
            tools = {tool['name'] for tool in reply[0]['result']['tools']}
            self.assertNotIn('settle_decision', tools)
            self.assertIn(own, tools)
        self.assertEqual(asked[0]['result']['structuredContent']['decision']['askedBy'], 'shopper')
        self.assertEqual(self.work('shopper', listing, readOnly=True), [[]])

    def test_a_wrong_call_says_what_to_give(self):
        asked = self.use_tool('request_decision', question='Keep it?')
        for arguments in ({}, {'choices': ['yes']}, {'question': 'Keep it?', 'id': asked['id']}, {'id': asked['id'], 'choices': ['yes']},
                          {'question': 'Keep it?', 'waitMs': 5}):
            self.assertIn('either question', self.refusal('request_decision', **arguments))
        self.assertIn('waitMs', self.refusal('request_decision', id=asked['id'], waitMs=0))
        for name in ('request_decision', 'settle_decision'):
            for unknown in ('nobody', '../status', 'a/b', ''):
                self.assertIn('no question', self.refusal(name, id=unknown, **({'answer': 'yes'} if name == 'settle_decision' else {})).lower())
        self.assertIn('answer is required', self.refusal('settle_decision', id=asked['id']))
        self.assertIn('1 to 2000', self.refusal('settle_decision', id=asked['id'], answer=' '))
        self.relay.stop()
        self.assertIn('agent-relay diagnose', self.refusal('request_decision', id=asked['id']))

    def test_an_older_client_is_told_the_new_tools(self):
        team = self.team()
        asked = self.lead_asks(team, 'Which port?')
        for name, now, arguments in (('ask_team_user_question', 'request_decision', {'question': 'x'}),
                                     ('get_team_questions', 'get_relay_status', {}),
                                     ('answer_team_user_question', 'settle_decision', {'questionId': asked, 'answer': 'x'})):
            self.assertIn(now, self.refusal(name, teamId=team, **arguments))
        for path, now in (('questions', 'request_decision'), ('questions/' + asked, 'settle_decision')):
            gone = self.request('POST', '/v1/teams/%s/%s' % (team, path), {'question': 'x', 'answer': 'x'}, 410)
            self.assertIn(now, gone['error'])
            self.assertRegex(gone['message'], 'Register agent-relay mcp.*' + now)
        self.assertEqual([item['answer'] for item in self.decisions()], [None])

    def test_an_answer_counts_as_reported_unless_a_person_typed_it(self):
        for question, by, shown in (('A?', None, 'an agent'), ('B?', 'codex', 'codex'), ('C?', 'owner', None)):
            asked = self.ask(question)
            self.request('POST', '/v1/decisions/%s/answer' % asked['id'], {'answer': 'yes', **({'by': by} if by else {})})
            self.assertEqual(self.status()['decided']['items'][0].get('reportedBy'), shown)
        asked = self.ask('D?')
        told = self.from_an_agent('answer', asked['id'], 'yes')
        self.assertIn('reported by an agent', told.stdout)
        self.assertEqual(self.decisions()[0]['recordedBy'], 'an agent')
        for name in ('', ' ', 'a\nb', 'x' * 129, 7):
            refused = self.request('POST', '/v1/decisions', {'question': 'E?', 'by': name}, 400)
            self.assertIn('also when the owner typed', refused['message'])

    def test_the_owner_asks_in_the_project_of_the_folder(self):
        inside = self.root / 'shop' / 'deep'
        inside.mkdir()
        for folder, ask, by in ((inside, self.from_a_terminal, 'owner'), (self.root / 'plain', self.from_an_agent, 'an agent')):
            asked = ask('ask', 'Keep it?', folder=folder)
            self.assertEqual((asked.returncode, asked.stderr), (0, ''))
            self.assertEqual(self.decisions()[0]['askedBy'], by)
            self.assertIn('agent-relay answer %s "..."' % self.decisions()[0]['id'], asked.stdout)
        self.assertEqual([item['project'] and item['project']['name'] for item in self.decisions()], [None, 'shop'])
        shop = self.decisions()[1]['project']['id']
        self.assertEqual(len(self.decisions('?project=' + shop)), 1)
        self.assertEqual(self.request('GET', '/v1/decisions?project=nope', expected=404)['error'], 'project_not_found')
        for query in ('?state=x', '?stat=open'):
            self.request('GET', '/v1/decisions' + query, expected=400)
        self.request('POST', '/v1/decisions', {'question': 'x', 'cwd': 'shop'}, 400)

    def test_limits_keep_a_runaway_worker_from_flooding_the_owner(self):
        post = ['http', 'POST', '/v1/decisions']
        results = self.work('shopper', *[[*post, {'question': 'Question %d?' % n}] for n in range(7)], [*post, {'question': 'Question 1?'}])
        self.assertEqual([result[0] for result in results], [201] * 5 + [429] * 2 + [200])
        self.assertEqual(results[5][1]['error'], 'too_many_open_questions')
        self.assertEqual(len(self.decisions('?state=open')), 5)
        for field, value in (('question', ' \n'), ('question', 'x' * 2001), ('question', 3), ('choices', 'yes'), ('choices', ['yes', ' ']),
                             ('choices', ['x' * 201]), ('choices', [str(n) for n in range(11)]), ('requestId', 'a b'), ('extra', 1)):
            self.request('POST', '/v1/decisions', {'question': 'Ok?', field: value}, 400)
        whole = self.ask('x' * 1990 + ' the end?')
        self.assertIn('the end?', self.status()['needsYou']['items'][-1]['title'])
        for words in ('', ' \n', '...', 'x' * 2001, None):
            self.request('POST', '/v1/decisions/%s/answer' % whole['id'], {'answer': words}, 400)
        self.assertIn('Put your answer in place of', self.from_a_terminal('answer', whole['id'], '...').stderr)
        self.request('POST', '/v1/decisions/%s/answer' % whole['id'], {'answer': '-1'})

    def test_cancelling_a_task_or_moving_its_folder_keeps_the_question(self):
        task = self.start('shopper', ['agent-relay', 'ask', 'Keep it?', '--wait'])
        asked = self.open_question()
        self.request('DELETE', '/v1/tasks/' + task)
        blog = self.ask('For the blog?', folder='blog')['project']['id']
        self.request('PATCH', '/v1/projects/' + blog, {'folder': str(self.root / 'shop')})
        self.assertEqual({(item['title'], item['project']['name']) for item in self.status()['needsYou']['items']},
                         {('Keep it?', 'shop'), ('For the blog?', 'blog')})
        self.assertIn('has ended', self.from_a_terminal('answer', asked['id'], 'yes').stdout)
        self.assertEqual(self.status()['decided']['items'][0]['project']['name'], 'shop')

    def test_questions_from_before_are_in_the_same_list(self):
        team = self.team()
        kept, told = (self.lead_asks(team, question) for question in ('Which port?', 'Which name?'))
        self.request('POST', '/v1/decisions/%s/answer' % told, {'answer': 'Relay', 'by': 'lead'})
        self.relay.stop()
        with sqlite3.connect(self.relay.state / 'teams.sqlite3') as db:
            for column in ('project_id', 'task_id', 'choices', 'request_id'):
                db.execute('ALTER TABLE user_questions DROP COLUMN ' + column)
        self.relay.start()
        status = self.status()
        self.assertEqual([item['title'] for item in status['needsYou']['items']], ['Which port?'])
        self.assertEqual([(item['answer'], item['reportedBy']) for item in status['decided']['items']], [('Relay', 'lead')])
        self.ask('New?')
        self.assertEqual({item['question'] for item in self.decisions()}, {'Which port?', 'Which name?', 'New?'})
        with sqlite3.connect(self.relay.state / 'teams.sqlite3') as db:
            db.execute("UPDATE events SET body=? WHERE body IN ('Which port?', 'Relay')", ('long ' * 16000,))
        status = self.status()
        for text in (status['needsYou']['items'][0]['title'], status['decided']['items'][0]['answer']):
            self.assertEqual((len(text), text[-1]), (2000, '…'))
        self.assertEqual(self.from_a_terminal('answer', kept, '43124').returncode, 0)

    def test_the_text_of_a_question_cannot_draw_on_the_terminal(self):
        asked = self.ask('Keep\x1b[2J it?\nReally?', choices=['\x1b[31myes'])
        self.request('POST', '/v1/decisions/%s/answer' % asked['id'], {'answer': 'one\x07\n\ntwo ' + 'wide ' * 40, 'by': 'me'})
        self.ask('Second\x1b]0;x\x07?')
        for shown in (self.from_a_terminal('status').stdout, self.work('helper', ['agent-relay', 'status'])[0][1]):
            self.assertFalse({char for char in shown if ord(char) < 32} - {'\n'}, shown)
            self.assertLessEqual(max(map(len, shown.splitlines())), 80)
            self.assertIn('      answer: one\n        two wide', shown)
        lines = ['w%d' % n for n in range(400)]
        self.ask('\n'.join(lines))
        shown = self.from_a_terminal('status').stdout.splitlines()
        self.assertLess(len(shown), 80)
        self.assertEqual([word for word in ' '.join(shown).split() if word in lines], lines)
        said = self.from_a_terminal('ask', 'Third\x1b[2J?').stdout
        self.assertNotIn('\x1b', said)
        refused = self.from_a_terminal('answer', asked['id'], 'again').stderr
        self.assertIn('two wide', refused)
        self.assertNotIn('\x07', refused)

    def test_a_worker_reads_the_newest_answers_of_a_long_history(self):
        for n in range(23):
            asked = self.ask('Question %d?' % n)
            self.request('POST', '/v1/decisions/%s/answer' % asked['id'], {'answer': 'yes', 'by': 'owner'})
        (_, shown, _), (_, whole, _) = self.work('helper', ['agent-relay', 'status'], ['agent-relay', 'status', '--json'])
        self.assertIn('Decided (23)', shown)
        self.assertEqual([line.strip() for line in shown.splitlines() if 'Question' in line], ['Question %d?' % n for n in range(22, 2, -1)])
        self.assertIn('3 more: older than these; agent-relay status --json lists up to 100', ' '.join(shown.split()))
        self.assertEqual(len(json.loads(whole)['decisions']), 23)

    def test_a_paired_device_gets_nothing_new(self):
        other = Peer(self.root, 'b', 'token-b')
        self.addCleanup(other.stop)
        offer = self.relay.request('POST', '/v1/peers/offers', {})[1]
        other.request('POST', '/v1/peers/join', {
            'peerUrl': self.relay.url(), 'nonce': offer['nonce'], 'localUrl': other.url(),
            'permissions': ['events.read', 'tasks.delegate'], 'projects': []})
        self.relay.request('POST', '/v1/peers/%s/confirm' % other.device(), {})
        other.request('POST', '/v1/peers/%s/confirm' % self.relay.device(), {})
        self.ask('Private?')
        self.assertEqual(other.peer_post(self.relay, '/v1/peer/ping', {})[0], 200)
        for path in ('/v1/peer/decisions', '/v1/decisions'):
            status, answer = other.peer_post(self.relay, path, {})
            self.assertGreaterEqual(status, 400)
            self.assertNotIn('Private?', json.dumps(answer))
        self.assertEqual(call(self.relay.base, 'GET', '/v1/decisions')[0], 401)


if __name__ == '__main__':
    unittest.main()
