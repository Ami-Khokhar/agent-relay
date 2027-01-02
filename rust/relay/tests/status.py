#!/usr/bin/env python3
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest

from helper import BINARY as BIN
from peers import Peer

GROUPS = ('needsYou', 'stuck', 'running', 'done', 'decided')
BLOCKED = '''import json, os, urllib.request
def call(path, body=None):
    request = urllib.request.Request(
        os.environ['AGENT_RELAY_URL'] + '/v1/teams/' + os.environ['AGENT_RELAY_TEAM_ID'] + path, body and json.dumps(body).encode(),
        {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + os.environ['AGENT_RELAY_TEAM_TOKEN']})
    return json.load(urllib.request.urlopen(request, timeout=5))
assignment = call('')['team']['assignments'][0]['id']
call('/messages', {'recipientId': 'lead', 'body': 'The key is missing', 'kind': 'blocker', 'assignmentId': assignment})
call('/messages', {'recipientId': 'lead', 'body': 'Which key is it?', 'kind': 'question', 'assignmentId': assignment})
call('/messages', {'recipientId': 'lead', 'body': 'I use the demo key', 'kind': 'message', 'assignmentId': assignment})
'''
PEEK = '''import os, urllib.error, urllib.request
token = os.environ.get('AGENT_RELAY_TEAM_TOKEN') or os.environ['AGENT_RELAY_WORKER_TOKEN']
try:
    urllib.request.urlopen(urllib.request.Request(
        os.environ['AGENT_RELAY_URL'] + '/v1/status', headers={'Authorization': 'Bearer ' + token}), timeout=5)
    print('answered')
except urllib.error.HTTPError as error:
    print(error.code)
'''


class StatusTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(os.path.realpath(self.tmp.name))
        for name in ('shop', 'blog'):
            subprocess.run(['/usr/bin/git', 'init', '-q', str(self.root / name)], check=True)
        shop, blog = (str(self.root / name) for name in ('shop', 'blog'))
        self.a = Peer(self.root, 'a', 'token-a', [
            {'id': 'claude', 'command': '/bin/echo', 'cwd': shop, 'readOnly': {'args': ['-n']}},
            {'id': 'silent', 'command': '/bin/echo', 'cwd': shop, 'communication': 'none', 'readOnly': {'args': ['-n']}},
            {'id': 'codex', 'command': '/usr/bin/false', 'cwd': blog, 'readOnly': {'args': ['-n']}},
            {'id': 'loud', 'command': '/bin/sh', 'args': ['-c', 'echo "STDERR-TEXT $0" >&2; exit 3'], 'cwd': blog},
            {'id': 'pi', 'command': '/bin/sleep', 'cwd': shop},
            {'id': 'slow', 'command': sys.executable, 'args': ['-Bc', 'import time; time.sleep(9)'], 'cwd': blog, 'timeoutMs': 200,
             'readOnly': {'args': ['-n']}},
            {'id': 'asker', 'command': sys.executable, 'args': ['-Bc', BLOCKED], 'cwd': shop, 'readOnly': {'args': ['-n']}},
            {'id': 'peek', 'command': sys.executable, 'args': ['-Bc', PEEK], 'cwd': shop, 'readOnly': {'args': ['-n']}},
            {'id': 'gone', 'command': str(self.root / 'tool'), 'cwd': blog}])
        self.addCleanup(self.a.stop)

    def post(self, path, body, expected=(200, 201, 202)):
        status, answer = self.a.request('POST', path, body)
        self.assertIn(status, expected, answer)
        return answer

    def task(self, agent, **fields):
        task = self.post('/v1/tasks', {'agentId': agent, 'input': 'x', **fields})
        if agent != 'pi':
            task = self.a.request('GET', '/v1/tasks/%s?waitMs=4000' % task['id'])[1]
        return task

    def workflow(self, *agents, **fields):
        run = self.post('/v1/workflows', {'name': 'nightly', 'steps': [
            {'id': 's%d' % n, 'agentId': agent, 'input': '30', **fields} for n, agent in enumerate(agents)]})
        return run['id']

    def lock_teams(self):
        db = sqlite3.connect(self.a.state / 'teams.sqlite3', isolation_level=None, check_same_thread=False)
        self.addCleanup(db.close)
        db.execute('BEGIN EXCLUSIVE')
        return db

    def team(self, agent='claude'):
        team = self.post('/v1/teams', {'objective': 'Ship', 'participants': [{'id': 'writer', 'agentId': agent}]})['team']['id']
        assigned = self.post('/v1/teams/%s/assignments' % team, {
            'participantId': 'writer', 'assignment': 'Look', 'purpose': 'research'})['team']['assignments'][0]['id']
        sent = self.post('/v1/teams/%s/dispatch' % team, {'assignmentId': assigned})['attempt']['task_id']
        self.a.request('GET', '/v1/tasks/%s?waitMs=4000' % sent)
        return team, sent

    def ask(self, team, question='Which port should the demo use?'):
        return self.post('/v1/decisions', {'question': question, 'teamId': team})['decision']['id']

    def status(self, query='', expected=200):
        code, answer = self.a.request('GET', '/v1/status' + query)
        self.assertEqual(code, expected, answer)
        return answer

    def once(self, ready):
        deadline = time.monotonic() + 5
        while not ready(answer := self.status()):
            self.assertLess(time.monotonic(), deadline, answer)
            time.sleep(0.05)
        return answer

    def seen(self, query=''):
        answer = self.status(query)
        for group in GROUPS:
            self.assertEqual(answer[group]['count'], len(answer[group]['items']))
        return {group: {item['id'] for item in answer[group]['items']} for group in GROUPS}

    def night(self):
        team, research = self.team()
        decided = self.ask(team, 'Which name should it get?')
        self.post('/v1/decisions/%s/answer' % decided, {'answer': 'Relay', 'by': 'owner'})
        return {'needsYou': {self.ask(team)}, 'decided': {decided}, 'stuck': {self.task('codex')['id']},
                'running': {self.task('pi', input='60')['id']}, 'done': {self.task('claude')['id'], research}}

    def cli(self, *args, **env):
        return subprocess.run([str(BIN), *args], env={**self.a.env, 'AGENT_RELAY_URL': self.a.url(), **env},
                              capture_output=True, text=True, timeout=20)

    def mcp(self, *requests, **env):
        lines = ''.join(json.dumps({'jsonrpc': '2.0', 'id': n, 'method': method, 'params': params}) + '\n'
                        for n, (method, params) in enumerate(requests))
        done = subprocess.run([str(BIN), 'mcp'], input=lines, env={**self.a.env, 'AGENT_RELAY_URL': self.a.url(), **env},
                              capture_output=True, text=True, timeout=20)
        return [json.loads(line) for line in done.stdout.splitlines()]

    def test_one_look_after_a_night_shows_each_thing_in_its_group_under_its_project(self):
        night = self.night()
        answer = self.status()
        self.assertEqual(self.seen(), night)
        self.assertEqual({key: answer[key] for key in ('active', 'queued', 'durableQueued', 'intakeAmbiguous')},
                         {'active': 1, 'queued': 0, 'durableQueued': 0, 'intakeAmbiguous': 0})
        question, failed = answer['needsYou']['items'][0], answer['stuck']['items'][0]
        self.assertEqual((question['title'], question['project']['name']), ('Which port should the demo use?', 'shop'))
        self.assertEqual(question['next'], 'agent-relay answer %s "...", or tell your agent (settle_decision)' % question['id'])
        self.assertEqual((failed['agent'], failed['why'], failed['project']['name']), ('codex', 'failed', 'blog'))

        called = self.mcp(('tools/call', {'name': 'get_relay_status', 'arguments': {}}))[0]['result']
        self.assertEqual(called['structuredContent'], answer)
        self.assertEqual(json.loads(self.cli('status', '--json').stdout), answer)

        shown = self.cli('status', TZ='Asia/Kolkata')
        self.assertEqual((shown.returncode, shown.stderr), (0, ''))
        lines = shown.stdout.splitlines()
        self.assertLessEqual(len(lines), 24)
        self.assertLessEqual(max(map(len, lines)), 80)
        self.assertNotIn('\x1b', shown.stdout)
        order = [shown.stdout.index(text) for text in (
            'Needs you (1)', 'shop', 'Which port', 'Stuck (1)', 'blog', 'codex', 'Running (1)', 'pi', 'Done (2)', 'claude', 'Decided (1)', 'answer: Relay')]
        self.assertEqual(order, sorted(order))
        for ids in night.values():
            for thing in ids:
                self.assertIn(thing, shown.stdout)
        local = time.gmtime(time.mktime(time.strptime(failed['at'][:19], '%Y-%m-%dT%H:%M:%S')) - time.timezone + 19800)
        self.assertIn(time.strftime('%H:%M', local), shown.stdout)

    def test_a_restart_changes_nothing_but_the_work_it_interrupted(self):
        night = self.night()
        before = self.status()
        self.a.stop()
        self.a.start()
        after = self.status()
        self.assertEqual(self.seen(), {**night, 'stuck': night['stuck'] | night['running'], 'running': set()})
        for group in ('needsYou', 'done', 'decided'):
            self.assertEqual(after[group], before[group])
        interrupted = next(item for item in after['stuck']['items'] if item['id'] in night['running'])
        self.assertEqual((interrupted['why'], interrupted['project']['name']), ('interrupted', 'shop'))
        for item in after['stuck']['items']:
            self.assertNotIn('next', item)

    def test_project_and_since_narrow_every_group(self):
        night = self.night()
        shop = self.status()['done']['items'][0]['project']
        self.assertEqual(shop['name'], 'shop')
        for project in (shop['id'], 'shop'):
            self.assertEqual(self.seen('?project=' + project), {**night, 'stuck': set()})
        self.assertEqual(self.seen('?project=blog'), {**dict.fromkeys(GROUPS, set()), 'stuck': night['stuck']})
        self.assertEqual(self.status('?project=sho', 404)['error'], 'project_not_found')
        with sqlite3.connect(self.a.state / 'teams.sqlite3') as db:
            self.assertEqual(db.execute('SELECT COUNT(*) FROM projects').fetchone()[0], 2)
        time.sleep(1.1)
        self.assertEqual(self.seen('?since=1h'), night)
        self.assertEqual(self.cli('status', '--project', 'blog', '--since', '2d').stdout.count('codex'), 1)
        for refused in ('1', '0h', 'h', '-1h', '1w', '99999999999999999999h', '999999999999d'):
            self.assertEqual(self.status('?since=' + refused, 400)['error'], 'invalid_since')
        self.assertEqual(self.status('?projct=shop', 400)['error'], 'invalid_request')
        refused = self.cli('status', '--project', 'nope')
        self.assertEqual((refused.returncode, refused.stdout), (2, ''))
        self.assertIn('project_not_found', refused.stderr)

    def test_old_work_leaves_done_and_stuck_but_an_open_question_stays(self):
        night = self.night()
        self.a.stop()
        old = time.strftime('%Y-%m-%dT%H:%M:%S+00:00', time.gmtime(time.time() - 73 * 3600))
        with sqlite3.connect(self.a.state / 'executions.sqlite3') as db:
            db.execute('UPDATE tasks SET createdAt=?,startedAt=?,finishedAt=?', (old, old, old))
        with sqlite3.connect(self.a.state / 'teams.sqlite3') as db:
            db.execute('UPDATE events SET created=created-73*3600')
        self.a.start()
        seen = self.seen()
        self.assertEqual((seen['needsYou'], seen['done'], seen['decided']), (night['needsYou'], set(), set()))
        seen = self.seen('?since=4d')
        self.assertEqual((seen['done'], seen['decided']), (night['done'], night['decided']))

    def test_counts_are_complete_and_lists_are_short(self):
        for _ in range(12):
            last = self.task('claude')
        done = self.status()['done']
        self.assertEqual((done['count'], len(done['items']), done['items'][0]['id']), (12, 10, last['id']))
        times = [item['at'] for item in done['items']]
        self.assertEqual(times, sorted(times, reverse=True))
        self.assertIn('2 more: narrow with --project or --since', self.cli('status').stdout)

    def test_a_long_list_of_questions_and_of_running_work_says_where_the_rest_is(self):
        team, _ = self.team()
        for n in range(11):
            self.ask(team, 'Question %d?' % n)
        running = {self.task('pi', input='60')['id'] for _ in range(12)}
        shown = ' '.join(self.cli('status').stdout.split())
        self.assertIn('1 more: narrow with --project, or settle some of these first', shown)
        self.assertEqual([item['title'] for item in self.status()['needsYou']['items']], ['Question %d?' % n for n in range(10)])
        self.assertIn('2 more: narrow with --project, or see agent-relay history tasks --status running (or queued)', shown)
        self.assertNotIn('--since', shown)
        listed = [json.loads(self.cli('history', 'tasks', '--status', status).stdout)['tasks'] for status in ('running', 'queued')]
        self.assertEqual({task['id'] for tasks in listed for task in tasks}, running)

    def test_a_question_is_shown_whole(self):
        team, _ = self.team()
        question = 'We have to choose a region for the demo. ' * 7 + 'Option A is Mumbai, option B is Frankfurt. Which one?'
        self.ask(team, question)
        self.assertEqual(self.status()['needsYou']['items'][0]['title'], question)
        self.assertIn('option B is Frankfurt. Which one?', ' '.join(self.cli('status').stdout.split()))

    def test_two_projects_with_one_name_are_told_apart(self):
        other = self.root / 'other' / 'shop'
        other.mkdir(parents=True)
        subprocess.run(['/usr/bin/git', 'init', '-q', str(other)], check=True)
        registry = self.a.folder / 'agents.json'
        agents = json.loads(registry.read_text())
        agents['agents'].append({'id': 'twin', 'command': '/bin/echo', 'cwd': str(other)})
        self.a.stop()
        registry.write_text(json.dumps(agents))
        self.a.start()
        self.task('codex')
        ids = [self.task(agent)['projectId'] for agent in ('claude', 'twin')]
        shown = self.cli('status').stdout.splitlines()
        for project in ids:
            self.assertIn('  shop (%s)' % project, shown)
            self.assertIn('  shop', self.cli('status', '--project', project).stdout.splitlines())
        self.assertIn('  blog', shown)

    def test_a_workflow_is_one_thing_and_says_which_step_failed(self):
        done, failed, running = (self.workflow(*agents) for agents in (('claude', 'claude'), ('claude', 'codex'), ('pi',)))
        for run in (done, failed):
            self.a.request('GET', '/v1/workflows/%s?waitMs=4000' % run)
        self.once(lambda answer: answer['active'])
        self.assertEqual(self.seen(), {**dict.fromkeys(GROUPS, set()), 'stuck': {failed}, 'running': {running}, 'done': {done}})
        stuck = self.status()['stuck']['items'][0]
        self.assertEqual((stuck['kind'], stuck['title'], stuck['agent']), ('workflow', 'nightly', 'codex'))
        self.assertEqual(stuck['why'], 'step s1 failed')
        self.a.stop()
        self.a.start()
        self.assertEqual(self.seen(), {**dict.fromkeys(GROUPS, set()), 'stuck': {failed, running}, 'done': {done}})
        whys = {item['id']: item['why'] for item in self.status()['stuck']['items']}
        self.assertEqual(whys[running], 'relay_restarted')

    def test_a_failed_workflow_shows_the_reason_of_relay_and_no_text_of_its_worker(self):
        whys = {}
        for agent, fields in (('loud', {'input': 'PROMPT-TEXT'}), ('claude', {'failIfOutputMatches': '30'})):
            run = self.workflow(agent, **fields)
            ended = self.a.request('GET', '/v1/workflows/%s?waitMs=4000' % run)[1]
            whys[agent] = next(item['why'] for item in self.status()['stuck']['items'] if item['id'] == run)
            if agent == 'loud':
                self.assertIn('STDERR-TEXT PROMPT-TEXT', ended['error'])
        self.assertEqual(whys, {'loud': 'step s0 failed', 'claude': 'step s0 failed: output_matched_fail_pattern'})
        self.assertNotIn('-TEXT', json.dumps(self.status()) + self.cli('status').stdout)

    def test_a_workflow_that_just_started_is_never_stuck(self):
        seen, started = set(), threading.Event()

        def look():
            while not started.is_set():
                seen.update(item['why'] for item in self.status()['stuck']['items'])

        lookers = [threading.Thread(target=look) for _ in range(3)]
        for looker in lookers:
            looker.start()
        try:
            for _ in range(20):
                self.workflow('claude')
        finally:
            started.set()
            for looker in lookers:
                looker.join()
        self.assertEqual(seen, set())

    def test_every_workflow_of_the_window_is_counted(self):
        folder = self.a.state / 'workflows-native'
        folder.mkdir()
        now = time.strftime('%Y-%m-%dT%H:%M:%S+00:00', time.gmtime())
        for n in range(1100):
            run = 'wf-%032x' % n
            (folder / (run + '.json')).write_text(json.dumps({
                'id': run, 'name': 'nightly', 'status': 'completed', 'createdAt': now, 'finishedAt': now, 'steps': []}))
        for _ in range(2):
            self.assertEqual(self.status()['done']['count'], 1100)

    def test_a_failed_team_task_needs_the_owner_once_and_a_closed_team_needs_nobody(self):
        for agent, why in (('codex', 'confirmed_failure'), ('slow', 'lost_contact')):
            team, _ = self.team(agent)
            answer = self.once(lambda answer: answer['needsYou']['count'])
            offer = answer['needsYou']['items'][0]
            self.assertEqual((offer['kind'], offer['agent'], offer['why'], offer['teamId']),
                             ('recovery_offer', agent, why, team))
            self.assertIn('tell your agent', offer['next'])
            self.assertIn('/v1/teams/%s/recovery' % team, offer['next'])
            self.assertEqual((answer['needsYou']['count'], answer['stuck']['count']), (1, 0))
            self.post('/v1/teams/%s/close' % team, {})
            self.assertEqual(self.seen(), dict.fromkeys(GROUPS, set()))

    def test_a_lead_that_owes_an_answer_and_a_worker_that_cannot_be_woken_are_stuck(self):
        team, _ = self.team('asker')
        events = self.a.request('GET', '/v1/teams/' + team)[1]['team']['events']
        asked = {event['kind']: event['id'] for event in events if event['kind'] in ('blocker', 'question')}
        quiet, _ = self.team('silent')
        assignment = self.a.request('GET', '/v1/teams/' + quiet)[1]['team']['assignments'][0]['id']
        self.post('/v1/teams/%s/messages' % quiet, {
            'recipientId': 'writer', 'body': 'Use the other key', 'kind': 'question', 'assignmentId': assignment})
        stuck = {item['title']: item for item in self.status()['stuck']['items']}
        self.assertEqual({title: (item['agent'], item['why']) for title, item in stuck.items()}, {
            'The key is missing': ('asker', 'unanswered'),
            'Which key is it?': ('asker', 'unanswered'),
            'Use the other key': ('silent', 'communication_none')})
        for title, kind in (('The key is missing', 'blocker'), ('Which key is it?', 'question')):
            self.assertEqual((stuck[title]['kind'], stuck[title]['id']), (kind, asked[kind]))
            self.assertIn('tell your agent the answer', stuck[title]['next'])
        for request in asked.values():
            self.post('/v1/teams/%s/messages' % team, {
                'recipientId': 'writer', 'body': 'It is in the vault', 'replyTo': request})
        self.assertEqual([item['title'] for item in self.status()['stuck']['items']], ['Use the other key'])

    def test_policy_proposals_and_notices_wait_for_the_owner(self):
        self.post('/v1/delegation/proposals', {'changes': {'concurrency': 2}, 'reason': 'Less\x1b[31m load'})
        team, _ = self.team()
        self.post('/v1/teams/%s/lead/disconnect' % team, {'abandonedExpiresAt': time.time() + 60})
        waiting = {item['kind']: item for item in self.status()['needsYou']['items']}
        self.assertEqual(set(waiting), {'policy_proposal', 'notice'})
        self.assertEqual(waiting['policy_proposal']['title'], 'Less [31m load')
        self.assertIn(waiting['policy_proposal']['id'], waiting['policy_proposal']['next'])
        self.assertEqual((waiting['notice']['title'], waiting['notice']['next']),
                         ('expiry_reminder', 'Review abandoned work before its snapshot expires'))
        preferences = self.a.folder / 'preferences.json'
        preferences.write_text(preferences.read_text().replace('"pending"', '"dismissed"'))
        claimed = self.post('/v1/inbox/claim', {'recipient': 'owner'})['items'][0]
        self.post('/v1/inbox/ack', {key: claimed[key] for key in ('surface', 'sourceId', 'id', 'receipt')} | {'recipient': 'owner'})
        self.assertEqual(self.status()['needsYou'], {'count': 0, 'items': []})

    def test_a_store_that_cannot_be_read_is_named(self):
        task = self.task('claude')
        (self.a.state / 'teams.sqlite3').write_bytes(b'not a database at all' * 100)
        broken = 'wf-' + '0' * 32
        (self.a.state / 'workflows-native').mkdir()
        (self.a.state / 'workflows-native' / (broken + '.json')).write_text('{')
        answer = self.status()
        self.assertEqual(answer['unreadable'], [
            'teams: Error code 26: File opened that is not a database file', 'workflow ' + broken])
        self.assertEqual([item['id'] for item in answer['done']['items']], [task['id']])
        self.assertIn('cannot read teams', self.cli('status').stdout.splitlines()[0])
        refused = self.status('?project=shop', 503)
        self.assertEqual((refused['error'], refused['message']), ('project_store_unavailable', answer['unreadable'][0]))
        store = self.a.state / 'teams.sqlite3'
        store.rename(self.a.state / 'moved')
        store.symlink_to(self.a.state / 'moved')
        unreadable = self.status()['unreadable'][0]
        self.assertIn('teams: Error code', unreadable)
        self.assertNotIn(str(self.root), unreadable)

    def test_a_locked_store_is_named_even_when_the_lock_ends_during_the_request(self):
        team, _ = self.team('codex')
        self.once(lambda answer: answer['needsYou']['count'])
        locked = ['teams: Error code 5: The database file is locked']
        db = self.lock_teams()
        release = threading.Timer(3.5, db.execute, ('ROLLBACK',))
        release.start()
        answer = self.status()
        release.cancel()
        release.join()
        if db.in_transaction:
            db.execute('ROLLBACK')
        self.assertEqual((answer['unreadable'], answer['needsYou']['count']), (locked, 0))
        self.assertEqual(self.status()['needsYou']['items'][0]['teamId'], team)
        self.lock_teams()
        self.assertEqual(self.status('?project=shop', 503)['message'], locked[0])

    def test_workers_and_team_members_see_no_more_than_before(self):
        for task in (self.task('peek')['id'], self.team('peek')[1]):
            self.assertIn(self.a.request('GET', '/v1/tasks/' + task)[1]['output'], ('401', '403'))
        member = self.post('/v1/projects/%s/participants' % self.task('claude')['projectId'], {'participantId': 'm'})
        for token in (member['token'], 'wrong', False):
            self.assertIn(self.a.request('GET', '/v1/status', token=token)[0], (401, 403))

    def test_without_a_relay_the_command_says_so_and_names_the_next_step(self):
        self.a.stop()
        self.addCleanup(self.a.start)
        for args in ((), ('--json',)):
            shown = self.cli('status', *args)
            self.assertEqual((shown.returncode, shown.stdout), (1, ''))
            self.assertIn('Relay is not running at ' + self.a.url(), shown.stderr)
            self.assertIn('agent-relay serve', shown.stderr)

    def test_a_new_session_learns_what_relay_is_and_what_it_may_do(self):
        begin = ('initialize', {'protocolVersion': '2025-06-18', 'capabilities': {}})
        discover = ('server/discover', {'_meta': {'io.modelcontextprotocol/protocolVersion': '2026-07-28',
                                                  'io.modelcontextprotocol/clientCapabilities': {}}})
        texts = {}
        for role, env in (('owner', {}), ('worker', {'AGENT_RELAY_WORKER_TOKEN': 'w', 'AGENT_RELAY_PARENT_TASK_ID': 't'}),
                          ('team', {'AGENT_RELAY_TEAM_TOKEN': 't'}), ('project', {'AGENT_RELAY_PROJECT_TOKEN': 'p'})):
            first, modern = (reply['result']['instructions'] for reply in self.mcp(begin, discover, **env))
            self.assertEqual(first, modern)
            self.assertLessEqual(first.count('. ') + 1, 4)
            self.assertLess(len(first), 600)
            tools = {tool['name'] for tool in self.mcp(('tools/list', {}), **env)[0]['result']['tools']}
            named = {word.strip('.,;') for word in first.split() if '_' in word} | ({'delegate'} if 'delegate' in first else set())
            self.assertTrue(named and named <= tools, named - tools)
            texts[role] = first
        for name in ('get_relay_status', 'list_agents', 'delegate'):
            self.assertIn(name, texts['owner'])
        self.assertIn('get_team_inbox', texts['team'])
        advice = {role: next(line for line in text.split('. ') if 'only the owner can decide' in line) for role, text in texts.items()}
        for role, how in (('owner', ('request_decision', 'teamId', 'settle_decision')), ('worker', ('request_decision', 'agent-relay status')),
                          ('team', ('your lead', 'post_team_message', 'requestKind question', 'request_decision')), ('project', ('request_decision',))):
            for word in how:
                self.assertIn(word, advice[role])

    def test_a_worker_that_cannot_start_is_refused_before_a_task_exists(self):
        wanted = {'agentId': 'gone', 'input': 'x', 'requestId': 'r'}
        refused = self.post('/v1/tasks', wanted, (503,))
        self.assertEqual((refused['error'], refused['launchability']['reason']),
                         ('agent_not_launchable', 'worker_command_unavailable'))
        self.assertIn('not executable', refused['message'])
        self.assertEqual(self.a.request('GET', '/v1/history/tasks')[1]['tasks'], [])
        self.assertEqual(self.a.request('GET', '/v1/projects')[1]['projects'], [])
        preview = {'agentId': 'gone', 'input': 'x'}
        planned = self.post('/v1/tasks/preview', preview)
        self.assertEqual((planned['canRun'], planned['refusal']),
                         (False, {'code': refused['error'], 'message': refused['message']}))
        told = self.mcp(('tools/call', {'name': 'delegate', 'arguments': preview}))[0]['result']
        self.assertTrue(told['isError'])
        self.assertIn('no task was created', told['structuredContent']['message'])
        self.assertIn('agent-relay diagnose --agent', told['structuredContent']['message'])
        tool = self.root / 'tool'
        tool.write_text('#!/bin/sh\necho ran\n')
        tool.chmod(0o755)
        self.assertTrue(self.post('/v1/tasks/preview', preview)['canRun'])
        outside = self.post('/v1/tasks/preview', {**preview, 'cwd': str(self.root / 'shop')})
        self.assertEqual((outside['canRun'], outside['refusal']['code']), (False, 'cwd_not_allowed'))
        task = self.task('gone', requestId='r')
        self.assertEqual(task['output'], 'ran')
        tool.unlink()
        for restart in (False, True):
            if restart:
                self.a.stop()
                self.a.start()
            self.assertEqual(self.post('/v1/tasks', wanted, (200,))['id'], task['id'])
        run = self.workflow('gone', retries=1)
        ended = self.a.request('GET', '/v1/workflows/%s?waitMs=8000' % run)[1]
        self.assertEqual((ended['status'], ended['steps'][0]['attempts']), ('failed', 2))

    def test_a_workflow_step_takes_the_same_fields_and_waits_the_same_way_over_mcp(self):
        steps = [{'id': 'a', 'agentId': 'claude', 'input': 'x', 'cwd': str(self.root / 'shop'), 'readOnly': True, 'options': {}}]
        listed, called = self.mcp(('tools/list', {}), ('tools/call', {
            'name': 'run_workflow', 'arguments': {'spec': {'steps': steps}, 'waitMs': 4000}}))
        schema = next(tool for tool in listed['result']['tools'] if tool['name'] == 'run_workflow')
        fields = schema['inputSchema']['properties']['spec']['properties']['steps']['items']['properties']
        self.assertEqual([fields[name]['type'] for name in ('cwd', 'options', 'readOnly')], ['string', 'object', 'boolean'])
        self.assertEqual(called['result']['structuredContent']['status'], 'completed')
        run = self.workflow('pi')
        for path in ('/v1/workflows/%s?waitMs=60', '/v1/workflows/%s/wait?timeoutMs=60'):
            waited = self.a.request('GET', path % run)[1]
            self.assertEqual((waited['waitExpired'], waited['waitedMs']), (True, 60))
            self.assertIn('get_workflow', waited['hint'])
        self.assertNotIn('waitExpired', self.a.request('GET', '/v1/workflows/' + run)[1])
        over_mcp = self.mcp(('tools/call', {'name': 'get_workflow', 'arguments': {'workflowId': run, 'maxWaitMs': 70}}))
        self.assertEqual(over_mcp[0]['result']['structuredContent']['waitedMs'], 70)


if __name__ == '__main__':
    unittest.main()
