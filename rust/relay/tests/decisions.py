#!/usr/bin/env python3
import contextlib
import http.server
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
        self.assertEqual(self.relay.request('GET', '/v1/decisions', token='wrong')[0], 401)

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

    def test_a_member_of_a_team_asks_the_owner_itself_and_passes_no_answer_on(self):
        shop, blog = self.ask('For the shop?'), self.ask('For the blog?', folder='blog')
        listing = ['mcp', ['initialize', {'protocolVersion': '2025-06-18', 'capabilities': {}}], ['tools/list', {}]]
        team, results = self.team(
            ['agent-relay', 'ask', 'Which port?', '-o', '43124'], ['agent-relay', 'ask', 'Which port?', '-o', '43124'], listing,
            ['mcp', ['tools/call', {'name': 'request_decision', 'arguments': {'question': 'Which host?'}}]],
            ['agent-relay', 'status'], ['agent-relay', 'answer', shop['id'], 'yes'],
            ['mcp', ['tools/call', {'name': 'settle_decision', 'arguments': {'id': shop['id'], 'answer': 'yes'}}]])
        port, again, (hello, listed), host, seen, answered, settled = results
        self.assertNotIn('--wait', port[1])
        given = self.request('GET', '/v1/tasks/%s?includeInput=true' % self.request('GET', '/v1/tasks')['tasks'][0]['id'])['input']
        for way in ('Ask the lead about the work', 'what only the owner can decide with request_decision', 'agent-relay ask "<question>"'):
            self.assertIn(way, given)
        self.assertNotIn('user decisions to the lead', given)
        self.assertEqual((port[0], again[0], seen[0]), (0, 0, 0), results)
        self.assertIn('request_decision', hello['result']['instructions'])
        tools = {tool['name']: tool for tool in listed['result']['tools']}
        self.assertIn('request_decision', tools)
        self.assertNotIn('settle_decision', tools)
        self.assertNotIn('teamId', tools['request_decision']['inputSchema']['properties'])
        self.assertEqual(host[0]['result']['structuredContent']['decision']['askedBy'], 'writer')
        self.assertIn('For the shop?', seen[1])
        self.assertNotIn('For the blog?', seen[1])
        self.assertEqual((answered[0], answered[1], settled[0]['error']['message']), (2, '', 'Unknown tool'))
        self.assertIn('Only the owner', answered[2])

        waiting = {item['title']: item for item in self.status('?project=shop')['needsYou']['items']}
        self.assertEqual(set(waiting), {'For the shop?', 'Which port?', 'Which host?'})
        port = self.open_question('Which port?')
        self.assertEqual((port['teamId'], port['askedBy'], port['choices'], port['project']['name']), (team, 'writer', ['43124'], 'shop'))
        told = self.from_a_terminal('answer', port['id'], EXACT)
        self.assertIn('the inbox of writer and of its lead', told.stdout)
        self.assertEqual(self.lead_inbox(team), [EXACT])
        token = self.request('POST', '/v1/teams/%s/credentials' % team, {'participantId': 'writer'})['token']
        inbox = self.relay.request('GET', '/v1/teams/%s/inbox' % team, token=token)[1]['events']
        self.assertEqual([(event['kind'], event['body'], event['recipient']) for event in inbox if event['kind'] != 'assignment'],
                         [('user_answer', EXACT, 'writer')])
        self.assertEqual(self.status()['stuck']['items'], [])

        known = {'recipientId': 'lead', 'requestKind': 'question',
                 'assignmentId': self.request('GET', '/v1/teams/' + team)['team']['assignments'][0]['id']}
        named = {field: value for field, value in known.items() if field in hello['result']['instructions']}
        self.relay.env['AGENT_RELAY_TEAM_TOKEN'] = token
        before = self.decisions()
        sent = self.call_tool('post_team_message', teamId=team, body='Which name?', **named)
        self.assertFalse(sent['result'].get('isError'), sent)
        del self.relay.env['AGENT_RELAY_TEAM_TOKEN']
        self.assertEqual(self.decisions(), before)
        stuck, = self.status()['stuck']['items']
        self.assertEqual(stuck['title'], 'Which name?')
        self.assertIn('no question to the owner', self.refusal('settle_decision', id=stuck['id'], answer='yes'))

    def member(self, name, folder='shop'):
        project = self.ask('Who takes part?', folder=folder)['project']['id']
        return self.request('POST', '/v1/projects/%s/participants' % project, {'participantId': name})['token']

    def test_agents_of_a_project_ask_and_pass_an_answer_on_without_a_lead(self):
        ann, bob, blogger = self.member('ann'), self.member('bob'), self.member('ann', 'blog')
        def asks(token, question, status=201, **fields):
            code, answer = self.relay.request('POST', '/v1/decisions', {'question': question, **fields}, token=token)
            self.assertEqual(code, status, answer)
            return answer.get('decision', answer)
        def answers(token, asked, words, **fields):
            return self.relay.request('POST', '/v1/decisions/%s/answer' % asked['id'], {'answer': words, **fields}, token=token)
        keep = asks(ann, 'Keep it?', choices=['yes', 'no'], requestId='keep')
        self.assertEqual((keep['askedBy'], keep['project']['name'], keep['teamId'], keep['taskId']), ('ann', 'shop', None, None))
        self.assertEqual(asks(ann, 'Keep it?', 200, choices=['yes', 'no'], requestId='keep')['id'], keep['id'])
        self.assertEqual(asks(ann, 'Drop it?', 409, requestId='keep')['error'], 'request_id_conflict')
        peer = asks(bob, 'Keep it?')
        self.assertNotEqual(peer['id'], keep['id'])
        self.assertEqual(asks(ann, 'x', 400, by='owner')['error'], 'unknown_field')
        twins = [asks(ann, 'Same words?', requestId=name)['id'] for name in ('one', 'two')]
        self.assertEqual(len({*twins, asks(ann, 'Same words?', choices=['yes'])['id']}), 3)
        self.assertEqual(asks(ann, 'Same words?', 200)['id'], twins[1])
        self.assertEqual(asks(ann, 'Other words?', 409, requestId='two')['error'], 'request_id_conflict')
        self.relay.stop()
        self.relay.start()

        code, settled = answers(bob, keep, EXACT)
        self.assertEqual((code, settled['decision']['answer'], settled['decision']['recordedBy']), (200, EXACT, 'bob'))
        self.assertEqual(answers(bob, keep, EXACT), (200, settled))
        self.assertEqual(answers(ann, keep, EXACT)[0], 409)
        code, late = answers(ann, keep, 'no')
        self.assertEqual((code, late['error'], late['decision']['answer']), (409, 'question_resolved', EXACT))
        self.assertEqual(answers(ann, peer, 'yes', by='owner')[1]['error'], 'unknown_field')
        decided, = self.status()['decided']['items']
        self.assertEqual((decided['answer'], decided['reportedBy']), (EXACT, 'bob'))

        code, hidden = answers(blogger, peer, 'yes')
        self.assertEqual((code, hidden['error']), (404, 'question_not_found'))
        self.assertEqual(self.relay.request('GET', '/v1/decisions/' + peer['id'], token=blogger)[0], 404)
        seen = self.relay.request('GET', '/v1/decisions', token=blogger)[1]['decisions']
        self.assertEqual({item['project']['name'] for item in seen}, {'blog'})
        heard = []
        waiter = threading.Thread(target=lambda: heard.append(self.relay.request('GET', '/v1/decisions/%s?waitMs=9000' % peer['id'], token=bob)))
        waiter.start()
        time.sleep(.3)
        self.request('DELETE', '/v1/projects/%s/participants/bob' % keep['project']['id'])
        self.assertEqual(answers(bob, peer, 'yes'), (401, {'error': 'unauthorized'}))
        self.relay.env['AGENT_RELAY_PROJECT_TOKEN'] = bob
        self.assertIn('the owner removes the agent', self.refusal('request_decision', question='Still here?'))
        self.assertIn('the owner removes the agent', self.from_an_agent('status').stderr)
        del self.relay.env['AGENT_RELAY_PROJECT_TOKEN']
        self.assertIsNone(self.request('GET', '/v1/decisions/' + peer['id'])['decision']['answer'])
        self.request('POST', '/v1/decisions/%s/answer' % peer['id'], {'answer': 'secret', 'by': 'owner'})
        waiter.join(10)
        self.assertEqual(heard, [(401, {'error': 'unauthorized'})])

    def test_no_member_has_the_name_of_somebody_else(self):
        project = self.ask('Keep it?')['project']['id']
        for name in ('owner', 'lead'):
            self.request('POST', '/v1/projects/%s/participants' % project, {'participantId': name}, 400)
            self.request('POST', '/v1/teams', {'objective': 'x', 'participants': [{'id': name, 'agentId': 'shopper'}]}, 400)

    def test_the_steps_in_the_readme_add_an_agent_to_a_project_and_remove_it(self):
        shop = self.ask('Keep it?')['project']['id']
        home = Path(self.relay.env['HOME'])
        (home / '.config/agent-relay').mkdir(parents=True)
        (home / '.config/agent-relay/token').write_text('token-a')
        section = (ROOT / 'README.md').read_text().split('### Add an agent to a project\n')[1].split('\n### ')[0]
        add, remove = (text.split('```')[0].replace('http://127.0.0.1:43124', self.relay.url()) for text in section.split('```bash\n')[1:])
        self.assertNotIn('43124', add + remove)

        def typed(block):
            done = subprocess.run(['/bin/sh', '-c', block.replace('PROJECT_ID', shop)], env=self.relay.env, capture_output=True, text=True, timeout=20)
            self.assertEqual(done.returncode, 0, done.stderr)
            return json.loads('[%s]' % done.stdout.replace('}{', '},{'))
        listed, added = typed(add)
        self.assertEqual([project['id'] for project in listed['projects']], [shop])
        token = added['token']
        self.assertEqual(self.relay.request('GET', '/v1/decisions', token=token)[1]['count'], 1)
        self.assertTrue(typed(remove)[0]['removed'])
        self.assertEqual(self.relay.request('GET', '/v1/decisions', token=token)[0], 401)

    def test_an_answer_that_is_on_its_way_when_the_owner_removes_the_agent_is_not_recorded(self):
        asked, token, heard = self.ask('Keep it?'), self.member('bob'), []
        sender = threading.Thread(target=lambda: heard.append(self.relay.request('POST', '/v1/decisions/%s/answer' % asked['id'], {'answer': 'yes'}, token=token)))
        with contextlib.closing(sqlite3.connect(self.relay.state / 'teams.sqlite3', isolation_level=None)) as db:
            db.execute('BEGIN IMMEDIATE')
            sender.start()
            time.sleep(.5)
            db.execute('DELETE FROM project_credentials')
            db.execute('COMMIT')
        sender.join(20)
        self.assertEqual(heard, [(401, {'error': 'unauthorized'})])
        self.assertIsNone(self.request('GET', '/v1/decisions/' + asked['id'])['decision']['answer'])

    def test_a_store_that_cannot_be_read_does_not_look_like_a_removed_agent(self):
        self.ask('Keep it?')
        token = self.member('bob')
        with contextlib.closing(sqlite3.connect(self.relay.state / 'teams.sqlite3')) as db:
            db.execute('ALTER TABLE project_credentials RENAME COLUMN token_hash TO hidden')
            db.commit()
        self.assertEqual(self.relay.request('GET', '/v1/decisions', token=token), (500, {'error': 'project_store_unavailable'}))

    def test_an_agent_of_the_project_passes_on_the_answer_to_a_team_and_to_a_worker(self):
        token = self.member('ann')
        team, _ = self.team(['agent-relay', 'ask', 'Which port?'])
        self.work('helper', ['agent-relay', 'ask', 'Which host?'])
        for question in ('Which port?', 'Which host?'):
            path = '/v1/decisions/%s/answer' % self.open_question(question)['id']
            self.assertEqual(self.relay.request('POST', path, {'answer': 'mine'}, token=token)[0], 200)
        self.assertEqual(self.lead_inbox(team), ['mine'])
        self.assertEqual({item.get('reportedBy') for item in self.status()['decided']['items']}, {'ann'})

    def test_an_agent_of_a_project_has_two_tools_and_no_command_of_the_owner(self):
        asked = self.ask('Keep it?')
        blog = self.ask('For the blog?', folder='blog')
        token = self.member('ann')
        self.relay.env['AGENT_RELAY_PROJECT_TOKEN'] = token
        mine = self.use_tool('request_decision', question='Ship it?')
        self.assertEqual((mine['askedBy'], mine['project']['name']), ('ann', 'shop'))
        self.assertIn('no question', self.refusal('settle_decision', id=blog['id'], answer='yes').lower())
        settled = self.use_tool('settle_decision', client='owner', id=asked['id'], answer=EXACT, source='chat', interpretation='Drop it')
        self.assertEqual([settled[field] for field in ('answer', 'recordedBy', 'source', 'interpretation')], [EXACT, 'ann', 'chat', 'Drop it'])
        for name in ('delegate', 'get_relay_status', 'get_team', 'list_agents'):
            self.assertIn('Unknown tool', self.refusal(name))
        said = self.from_a_terminal('answer', mine['id'], 'yes')
        self.assertEqual((said.returncode, said.stderr), (0, ''))
        self.assertIn('as reported by ann', said.stdout)
        shown = self.from_an_agent('status').stdout
        self.assertIn('Ship it?', shown)
        self.assertNotIn('For the blog?', shown)
        del self.relay.env['AGENT_RELAY_PROJECT_TOKEN']
        for name in ('AGENT_RELAY_PROJECT_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
            self.relay.env[name] = token
            for command in (['usage'], ['history', 'tasks'], ['inspect', 'tasks'], ['open'], ['serve'], ['install'], ['preferences', 'reset'],
                            ['release', 'updates']):
                refused = self.from_a_terminal(*command)
                self.assertNotEqual(refused.returncode, 0, (name, command, refused.stdout))
                self.assertRegex(refused.stderr, 'owner|worker', (name, command))
                if command == ['open']:
                    self.assertIn(name + ' is set here', refused.stderr)
                self.assertNotIn('Usage:', refused.stderr)
            del self.relay.env[name]
        self.relay.env['AGENT_RELAY_PROJECT_TOKEN'] = token
        task = self.from_an_agent('tasks', 'submit', '--agent', 'helper', '--input', '[["true"]]')
        self.assertIn('unavailable to a member', task.stderr)
        self.assertEqual(self.request('GET', '/v1/history/tasks')['tasks'], [])
        for other in ('AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
            self.relay.env[other] = 'x'
            for command in ('status', 'mcp'):
                refused = self.from_an_agent(command)
                self.assertNotEqual(refused.returncode, 0)
                self.assertIn('AGENT_RELAY_PROJECT_TOKEN and %s are both set' % other, refused.stderr)
            del self.relay.env[other]
        self.relay.env['AGENT_RELAY_PROJECT_TOKEN'] = ' '
        self.assertNotEqual(self.from_an_agent('status').returncode, 0)
        self.assertNotEqual(self.from_an_agent('mcp').returncode, 0)
        del self.relay.env['AGENT_RELAY_PROJECT_TOKEN']
        self.assertEqual([item['reportedBy'] for item in self.status()['decided']['items']], ['ann', 'ann'])

    def test_a_worker_never_inherits_the_place_of_a_project_member(self):
        self.relay.stop()
        self.relay.env['AGENT_RELAY_PROJECT_TOKEN'] = 'project_x'
        refused = self.from_an_agent('serve')
        self.assertIn('only to the relay owner', refused.stderr)
        del self.relay.env['AGENT_RELAY_PROJECT_TOKEN']
        agents = json.loads(self.relay.config.read_text())
        agents['agents'][0]['env'] = {'AGENT_RELAY_PROJECT_TOKEN': 'project_x'}
        self.relay.config.write_text(json.dumps(agents))
        self.relay.start()
        (code, said, _), (_, place, _) = self.work('shopper', ['agent-relay', 'ask', 'Keep it?'], ['/usr/bin/env'])
        self.assertEqual(code, 0)
        self.assertNotIn('AGENT_RELAY_PROJECT_TOKEN', place)
        self.assertEqual(self.open_question()['askedBy'], 'shopper')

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

    def test_an_answer_counts_only_for_the_words_that_its_id_names(self):
        first = self.ask('Drop the table?', by='codex', choices=['yes', 'no'], references=['task-1'])
        path = '/v1/decisions/%s' % first['id']
        heard = []
        waiter = threading.Thread(target=lambda: heard.append(self.relay.request('GET', path + '?waitMs=9000')))
        waiter.start()
        time.sleep(.3)
        new = {'question': 'Drop the table and its backup?', 'choices': ['both', 'none'], 'revises': first['id'], 'by': 'codex'}
        second = self.ask(**new)
        self.assertNotEqual(second['id'], first['id'])
        self.assertEqual((second['question'], second['choices'], second['revision'], second['askedAt'], 'references' in second),
                         ('Drop the table and its backup?', ['both', 'none'], 2, first['askedAt'], False))
        waiter.join(5)
        self.assertEqual([(status, reply['error'], reply['decision']) for status, reply in heard], [(409, 'question_changed', second)])
        read = self.request('GET', '/v1/decisions/' + second['id'])['decision']
        self.assertEqual(read, {**second, 'earlier': [{field: first[field] for field in ('id', 'askedAt', 'question', 'choices', 'references')}]})
        self.assertEqual(self.ask(**new), second)

        late = self.from_a_terminal('answer', first['id'], 'yes')
        self.assertEqual((late.returncode, late.stdout), (2, ''))
        for text in ('It is now: "Drop the table and its backup?", with the choices "both", "none", and waits', 'earlier words does not count', second['id']):
            self.assertIn(text, late.stderr)
        for refusal in (self.refusal('settle_decision', id=first['id'], answer='yes'), self.refusal('request_decision', id=first['id'], waitMs=9000)):
            self.assertEqual(late.stderr, 'error: %s\n' % refusal)
        refused = self.request('POST', path + '/answer', {'answer': 'yes', 'by': 'owner'}, 409)
        self.assertEqual((refused['error'], refused['decision']), ('question_changed', second))
        self.assertEqual(self.request('POST', '/v1/decisions', {**new, 'question': 'Else?', 'cwd': str(self.root / 'shop')}, 409)['error'], 'question_changed')
        waiting, = self.status()['needsYou']['items']
        self.assertEqual((waiting['id'], waiting['title'], waiting['revision']), (second['id'], second['question'], 2))
        self.assertIn('changed since it was first asked', ' '.join(self.from_a_terminal('status').stdout.split()))
        for reply in (self.decisions()[0], self.use_tool('request_decision', id=second['id'])):
            self.assertEqual(reply, second)
        with contextlib.closing(sqlite3.connect(self.relay.state / 'teams.sqlite3')) as db:
            rows = db.execute('SELECT e.id,e.body,q.choices FROM user_questions q JOIN events e ON e.id=q.event_id').fetchall()
        self.assertEqual(rows, [(second['id'], second['question'], '["both","none"]')])

        self.assertEqual(self.from_a_terminal('answer', second['id'], 'both').returncode, 0)
        self.relay.stop()
        self.relay.start()
        refused = self.request('GET', path, expected=409)
        self.assertEqual((refused['error'], refused['decision']['answer']), ('question_resolved', 'both'))
        decided, = self.status()['decided']['items']
        self.assertEqual((decided['choices'], decided['revision']), (['both', 'none'], 2))
        for earlier in ('both', 'yes'):
            refused = self.request('POST', path + '/answer', {'answer': earlier, 'by': 'owner'}, 409)
            self.assertEqual(refused['error'], 'question_resolved')
            self.assertIn('its ID is now ' + second['id'] + '. There is an answer to "Drop the table and its backup?", with the choices "both", "none": "both"', refused['message'])
        again = self.request('POST', '/v1/decisions', {'question': 'Else?', 'revises': second['id'], 'by': 'codex', 'cwd': str(self.root / 'shop')}, 409)
        self.assertEqual((again['error'], again['decision']['answer']), ('question_resolved', 'both'))
        for refusal in (again['message'], self.from_a_terminal('answer', second['id'], 'none').stderr):
            self.assertNotIn('was changed', refusal)
        self.assertEqual(self.ask(**new)['answer'], 'both')
        self.assertEqual(len(self.decisions()), 1)

    def test_an_agent_never_gets_an_answer_to_other_words_as_its_own(self):
        self.team()
        for changed in (['Keep the\x1b table?'], ['Drop the table?', '-o', 'drop all', '-o', 'keep all']):
            heard = []
            waiter = threading.Thread(target=lambda: heard.append(self.from_an_agent('ask', 'Drop the table?', '-o', 'keep all', '-o', 'drop all', '--wait')))
            waiter.start()
            first = self.open_question()
            self.assertEqual(self.from_an_agent('ask', *changed, '--revises', first['id']).returncode, 0)
            waiter.join(5)
            second = self.open_question()
            self.assertEqual((heard[0].returncode, heard[0].stdout), (2, ''))
            self.assertIn('error: This question was changed, and its ID is now ' + second['id'], heard[0].stderr)
            self.assertIn('It is now: "%s"' % changed[0].replace('\x1b', ' '), heard[0].stderr)
            self.request('POST', '/v1/decisions/%s/answer' % second['id'], {'answer': 'yes', 'by': 'owner'})

        reword = 'agent-relay ask "Keep the branch?" --revises $(agent-relay ask "Drop the branch?" | grep -oE "[0-9a-f]{32}") && agent-relay ask "Keep the branch?" --wait'
        task = self.start('shopper', ['/bin/sh', '-c', reword], ['agent-relay', 'ask', 'Drop the branch?'], ['agent-relay', 'ask', 'Keep the branch?'])
        while self.open_question()['question'] != 'Keep the branch?':
            time.sleep(.02)
        self.assertEqual(self.from_a_terminal('answer', self.open_question()['id'], 'yes').returncode, 0)
        kept, dropped, again = self.results(task)
        self.assertEqual((kept[0], kept[1].splitlines()[-1], again[:2]), (0, 'yes', [0, 'yes\n']))
        self.assertIn('waits for the owner', dropped[1])
        self.assertIsNone(self.open_question('Drop the branch?')['answer'])

    def test_a_change_of_the_choices_or_the_background_alone_is_shown_in_the_refusal(self):
        first = self.ask('Which one?', choices=['1 keep', '2 delete'], by='codex')
        second = self.ask('Which one?', choices=['1 delete', '2 keep'], by='codex', revises=first['id'])
        self.assertIn('"Which one?", with the choices "1 delete", "2 keep", and waits', self.from_a_terminal('answer', first['id'], '1').stderr)
        self.ask('Which one?', choices=['1 delete', '2 keep'], references=['pull/8'], by='codex', revises=second['id'])
        self.assertIn('"2 keep", see "pull/8", and waits', self.from_a_terminal('answer', second['id'], '1').stderr)
        self.assertEqual(len(self.decisions('?state=open')), 1)

    def test_a_new_command_still_asks_an_earlier_relay(self):
        seen = []
        class Earlier(http.server.BaseHTTPRequestHandler):
            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                seen.append(sorted(body))
                unknown = set(body) - {'question', 'choices', 'cwd', 'by'}
                reply = json.dumps({'error': 'unknown_field', 'message': 'Unknown request field'} if unknown else {'decision': {
                    'id': 'a' * 32, 'question': body['question'], 'answer': None, 'project': None}}).encode()
                self.send_response(400 if unknown else 201)
                self.send_header('Content-Length', str(len(reply)))
                self.end_headers()
                self.wfile.write(reply)
            def log_message(self, *_):
                pass
        with http.server.ThreadingHTTPServer(('127.0.0.1', 0), Earlier) as earlier:
            threading.Thread(target=earlier.serve_forever, daemon=True).start()
            self.relay.base = 'http://127.0.0.1:%d' % earlier.server_port
            plain, refers = self.from_an_agent('ask', 'Keep it?'), self.from_an_agent('ask', 'Keep it?', '-r', 'x')
            earlier.shutdown()
        self.assertEqual((plain.returncode, seen[0]), (0, ['choices', 'cwd', 'question']), plain.stderr)
        self.assertEqual(refers.returncode, 2)
        self.assertIn('older than this command; restart it', refers.stderr)

    def test_an_answer_and_new_words_at_the_same_moment_never_mix(self):
        for n in range(12):
            first, replies, ready = self.ask('Question %d?' % n, by='codex'), {}, threading.Barrier(2)
            def send(name, path, body):
                ready.wait()
                replies[name] = self.relay.request('POST', path, body)
            threads = [threading.Thread(target=send, args=sent) for sent in (
                ('answer', '/v1/decisions/%s/answer' % first['id'], {'answer': 'yes', 'by': 'owner'}),
                ('words', '/v1/decisions', {'question': 'Other %d?' % n, 'revises': first['id'], 'by': 'codex', 'cwd': str(self.root / 'shop')}))]
            for thread in threads:
                thread.start()
            for thread in threads:
                thread.join()
            kept, = (found for found in self.decisions() if found['question'].endswith(' %d?' % n))
            outcome = (replies['answer'][0], replies['words'][0], kept['question'], kept['answer'])
            self.assertIn(outcome, [(200, 409, 'Question %d?' % n, 'yes'), (409, 201, 'Other %d?' % n, None)])

    def test_only_the_one_who_asked_gives_a_question_other_words(self):
        ann, bob, blogger = self.member('ann'), self.member('bob'), self.member('ann', 'blog')
        def sends(token, **body):
            return self.relay.request('POST', '/v1/decisions', body, token=token)
        asked = sends(ann, question='Keep it?')[1]['decision']
        for token in (bob, blogger):
            code, refused = sends(token, question='Drop it?', revises=asked['id'])
            self.assertEqual((code, refused['error']), (404, 'question_not_found'))
            self.assertNotIn('Keep it?', json.dumps(refused))
        refused = self.request('POST', '/v1/decisions', {'question': 'Drop it?', 'revises': asked['id'], 'by': 'codex', 'cwd': str(self.root / 'shop')}, 404)
        self.assertIn('Only the one who asked', refused['message'])
        self.assertIn('the tool or the command', refused['message'])
        worker, own, reworded = self.work('shopper', ['http', 'POST', '/v1/decisions', {'question': 'Drop it?', 'revises': asked['id']}],
                                          ['agent-relay', 'ask', 'Which port?'], ['agent-relay', 'ask', 'Which port?', '--revises', asked['id']])
        self.assertEqual((worker[0], own[0], reworded[0]), (404, 0, 2))
        self.assertEqual(self.request('GET', '/v1/decisions/' + asked['id'])['decision']['question'], 'Keep it?')
        code, changed = sends(ann, question='Keep it for a year?', revises=asked['id'])
        self.assertEqual((code, changed['decision']['askedBy'], changed['decision']['revision']), (201, 'ann', 2))
        self.assertEqual(self.relay.request('GET', '/v1/decisions/' + asked['id'], token=blogger)[0], 404)
        code, seen = self.relay.request('GET', '/v1/decisions/' + asked['id'], token=bob)
        self.assertEqual((code, seen['decision']['question']), (409, 'Keep it for a year?'))
        team = self.team()
        token = self.request('POST', '/v1/teams/%s/credentials' % team, {'participantId': 'writer'})['token']
        mine = sends(token, question='Port?')[1]['decision']
        code, changed = sends(token, question='Which port?', revises=mine['id'])
        self.assertEqual((code, changed['decision']['askedBy'], changed['decision']['teamId']), (201, 'writer', team))

    def test_a_team_sees_only_the_newest_words_and_gets_their_answer(self):
        team = self.team()
        first = self.use_tool('request_decision', question='Port?', teamId=team)
        self.assertIn('with its teamId', self.refusal('request_decision', question='Which port?', revises=first['id']))
        second = self.use_tool('request_decision', question='Which port?', teamId=team, revises=first['id'])
        third = self.use_tool('request_decision', question='Which port for the page?', teamId=team, revises=second['id'])
        pending, = self.request('GET', '/v1/teams/' + team)['team']['questions']
        self.assertEqual((pending['id'], pending['body']), (third['id'], 'Which port for the page?'))
        states = {item['body']: item['status'] for item in self.request('GET', '/v1/history/conversations')['messages']}
        self.assertEqual(states, {'Port?': None, 'Which port?': None, 'Which port for the page?': 'pending'})
        self.use_tool('settle_decision', id=third['id'], answer=EXACT)
        for asked, said in ((second, ['Which port?']), (third, ['Which port for the page?', EXACT])):
            thread = self.request('GET', '/v1/history/conversations?threadId=' + asked['id'])['messages']
            self.assertEqual(sorted(item['body'] for item in thread), sorted(said))
        event, = self.request('GET', '/v1/teams/%s/inbox?unreadOnly=true' % team)['events']
        self.assertEqual((event['body'], event['thread_id']), (EXACT, third['id']))
        self.assertEqual(self.request('GET', '/v1/teams/' + team)['team']['questions'], [])
        late = self.use_tool('request_decision', question='Host?', teamId=team)
        self.request('POST', '/v1/teams/%s/close' % team, {})
        self.assertIn('Closed team runs', self.refusal('request_decision', question='Which host?', teamId=team, revises=late['id']))

    def test_a_question_shows_where_its_background_is(self):
        places = ['https://example.com/pull/7', 'docs/\x1b[31mplan.md', 'https://example.com/' + 'deep/' * 60]
        asked = self.use_tool('request_decision', question='Merge it?', references=places)
        self.assertEqual(asked['references'], places)
        self.assertEqual(self.status()['needsYou']['items'][0]['references'], places)
        shown = self.from_a_terminal('status').stdout
        self.assertNotIn('\x1b', shown)
        self.assertRegex(shown, r'\n      see: https://example.com/pull/7, docs/ ?\[31mplan\.md,\n')
        self.assertIn(places[2], shown)
        self.assertNotEqual(self.use_tool('request_decision', question='Merge it?')['id'], asked['id'])
        said, = self.work('shopper', ['agent-relay', 'ask', 'Ship it?', '-r', 'task-1', '--reference', 'notes.md'])
        self.assertEqual((said[0], self.open_question('Ship it?')['references']), (0, ['task-1', 'notes.md']))
        plain = self.open_question('Merge it?')
        self.assertEqual({'references', 'revision', 'source', 'interpretation', 'earlier'} & set(plain), set())

    def test_what_an_agent_takes_the_words_to_mean_stays_apart_from_them(self):
        asked = self.use_tool('request_decision', question='Which one?')
        report = {'id': asked['id'], 'answer': EXACT, 'source': 'https://gone.invalid/chat#4', 'interpretation': 'Drop it\nafter March'}
        settled = self.use_tool('settle_decision', **report)
        self.assertEqual({field: settled[field] for field in report}, report)
        self.assertEqual(self.use_tool('settle_decision', **report), settled)
        for other in ({**report, 'interpretation': 'Keep it'}, {'id': asked['id'], 'answer': EXACT}, {**report, 'source': 'elsewhere'}):
            self.assertIn('There is an answer to "Which one?", as reported by codex', self.refusal('settle_decision', **other))
        decided, = self.status()['decided']['items']
        self.assertEqual((decided['answer'], decided['reportedBy'], decided['source'], decided['interpretation']),
                         (EXACT, 'codex', report['source'], report['interpretation']))
        shown = self.from_a_terminal('status').stdout
        self.assertIn('      codex takes this to mean: Drop it\n        after March\n      said in: https://gone.invalid/chat#4\n', shown)
        self.assertEqual(self.decisions()[0], settled)

        own = self.ask('And this one?')
        for field in ('source', 'interpretation'):
            refused = self.request('POST', '/v1/decisions/%s/answer' % own['id'], {'answer': 'yes', 'by': 'owner', field: 'x'}, 400)
            self.assertIn('passes on what the owner said', refused['message'])
        self.assertEqual(self.from_a_terminal('answer', own['id'], 'yes', '--source', 'x').returncode, 2)
        self.assertIsNone(self.decisions('?state=open')[0]['answer'])
        waiter = self.start('shopper', ['agent-relay', 'ask', 'Go on?', '--wait'])
        self.from_an_agent('answer', self.open_question('Go on?')['id'], EXACT, '--source', 'chat', '--interpretation', 'Go')
        (code, heard, notes), = self.results(waiter)
        self.assertEqual((code, heard), (0, EXACT + '\n'))
        self.assertIn('reported by an agent.\nIt takes this to mean: Go\n', notes)

    def test_a_key_of_its_own_keeps_equal_questions_apart_and_makes_a_repeat_safe(self):
        keys = {key: self.use_tool('request_decision', question='Same words?', requestId=key)['id'] for key in ('one', 'two')}
        self.assertNotEqual(keys['one'], keys['two'])
        self.assertEqual(self.use_tool('request_decision', question='Same words?', requestId='one')['id'], keys['one'])
        self.assertIn(keys['one'], self.refusal('request_decision', question='Same words?', references=['x'], requestId='one'))
        changed = self.use_tool('request_decision', question='New words?', revises=keys['one'])
        self.assertEqual(self.use_tool('request_decision', question='New words?', requestId='one')['id'], changed['id'])
        self.assertIn(changed['id'], self.refusal('request_decision', question='Same words?', requestId='one'))
        self.assertIn('needs no requestId', self.refusal('request_decision', question='x', revises=changed['id'], requestId='three'))
        self.assertEqual({item['id'] for item in self.decisions()}, {changed['id'], keys['two']})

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
        self.assertIn('AGENT_RELAY_PROJECT_TOKEN', codex[1])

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
                             ('choices', ['x' * 201]), ('choices', [str(n) for n in range(11)]), ('requestId', 'a b'), ('extra', 1),
                             ('references', 'x'), ('references', [' ']), ('references', ['x' * 501]), ('references', ['x'] * 11), ('revises', ''), ('revises', 7)):
            self.request('POST', '/v1/decisions', {'question': 'Ok?', field: value}, 400)
        whole = self.ask('x' * 1990 + ' the end?')
        self.assertIn('the end?', self.status()['needsYou']['items'][-1]['title'])
        for words in ('', ' \n', '...', 'x' * 2001, None):
            self.request('POST', '/v1/decisions/%s/answer' % whole['id'], {'answer': words}, 400)
        self.assertIn('Put your answer in place of', self.from_a_terminal('answer', whole['id'], '...').stderr)
        for field, value in (('source', ' '), ('source', 'x' * 501), ('interpretation', 'x' * 2001), ('interpretation', 1)):
            self.request('POST', '/v1/decisions/%s/answer' % whole['id'], {'answer': 'yes', field: value}, 400)
        self.request('POST', '/v1/decisions/%s/answer' % whole['id'], {'answer': '-1'})
        asked = self.ask('Words 0?', by='codex')['id']
        for n in range(1, 11):
            asked = self.ask('Words %d?' % n, by='codex', revises=asked)['id']
        refused = self.request('POST', '/v1/decisions', {'question': 'Words 11?', 'by': 'codex', 'revises': asked, 'cwd': str(self.root / 'shop')}, 429)
        self.assertEqual(refused['error'], 'too_many_changes')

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
            for column in ('project_id', 'task_id', 'choices', 'request_id', 'refs', 'earlier', 'source', 'interpretation'):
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
        before = len(self.from_a_terminal('status').stdout.splitlines())
        self.ask('\n'.join(lines))
        shown = self.from_a_terminal('status').stdout.splitlines()
        self.assertLess(len(shown) - before, 62)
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
