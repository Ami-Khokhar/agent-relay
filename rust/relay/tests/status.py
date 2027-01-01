#!/usr/bin/env python3
"""One answer to what is done, what is stuck and what needs the owner (#1065)."""
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from peers import BIN, Peer

GROUPS = ('needsYou', 'stuck', 'running', 'done')
BLOCKED = '''import json, os, urllib.request
def call(path, body=None):
    request = urllib.request.Request(
        os.environ['AGENT_RELAY_URL'] + '/v1/teams/' + os.environ['AGENT_RELAY_TEAM_ID'] + path, body and json.dumps(body).encode(),
        {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + os.environ['AGENT_RELAY_TEAM_TOKEN']})
    return json.load(urllib.request.urlopen(request, timeout=5))
assignment = call('')['team']['assignments'][0]['id']
call('/messages', {'recipientId': 'lead', 'body': 'The key is missing', 'kind': 'blocker', 'assignmentId': assignment})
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
            {'id': 'pi', 'command': '/bin/sleep', 'cwd': shop},
            {'id': 'slow', 'command': sys.executable, 'args': ['-c', 'import time; time.sleep(9)'], 'cwd': blog, 'timeoutMs': 200,
             'readOnly': {'args': ['-n']}},
            {'id': 'asker', 'command': sys.executable, 'args': ['-c', BLOCKED], 'cwd': shop, 'readOnly': {'args': ['-n']}}])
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

    def team(self, agent='claude'):
        team = self.post('/v1/teams', {'objective': 'Ship', 'participants': [{'id': 'writer', 'agentId': agent}]})['team']['id']
        assigned = self.post('/v1/teams/%s/assignments' % team, {
            'participantId': 'writer', 'assignment': 'Look', 'purpose': 'research'})['team']['assignments'][0]['id']
        sent = self.post('/v1/teams/%s/dispatch' % team, {'assignmentId': assigned})['attempt']['task_id']
        self.a.request('GET', '/v1/tasks/%s?waitMs=4000' % sent)
        return team, sent

    def ask(self, team, question='Which port should the demo use?'):
        asked = self.post('/v1/teams/%s/questions' % team, {'question': question})
        return asked['team']['events'][-1]['id']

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
        return {'needsYou': {self.ask(team)}, 'stuck': {self.task('codex')['id']},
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
        self.assertIn('answer_team_user_question', question['next'])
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
            'Needs you (1)', 'shop', 'Which port', 'Stuck (1)', 'blog', 'codex', 'Running (1)', 'pi', 'Done (2)', 'claude')]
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
        self.assertEqual((after['needsYou'], after['done']), (before['needsYou'], before['done']))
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
        self.assertEqual(self.seen('?project=blog'), {**night, 'needsYou': set(), 'running': set(), 'done': set()})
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
        self.assertEqual((seen['needsYou'], seen['done']), (night['needsYou'], set()))
        self.assertEqual(self.seen('?since=4d')['done'], night['done'])

    def test_counts_are_complete_and_lists_are_short(self):
        for _ in range(12):
            last = self.task('claude')
        done = self.status()['done']
        self.assertEqual((done['count'], len(done['items']), done['items'][0]['id']), (12, 10, last['id']))
        times = [item['at'] for item in done['items']]
        self.assertEqual(times, sorted(times, reverse=True))
        self.assertIn('2 more', self.cli('status').stdout)

    def test_a_workflow_is_one_thing_and_says_which_step_failed(self):
        done, failed, running = (self.workflow(*agents) for agents in (('claude', 'claude'), ('claude', 'codex'), ('pi',)))
        for run in (done, failed):
            self.a.request('GET', '/v1/workflows/%s?waitMs=4000' % run)
        self.once(lambda answer: answer['active'])
        self.assertEqual(self.seen(), {'needsYou': set(), 'stuck': {failed}, 'running': {running}, 'done': {done}})
        stuck = self.status()['stuck']['items'][0]
        self.assertEqual((stuck['kind'], stuck['title'], stuck['agent']), ('workflow', 'nightly', 'codex'))
        self.assertIn('s1', stuck['why'])
        self.a.stop()
        self.a.start()
        self.assertEqual(self.seen(), {'needsYou': set(), 'stuck': {failed, running}, 'running': set(), 'done': {done}})
        whys = {item['id']: item['why'] for item in self.status()['stuck']['items']}
        self.assertEqual(whys[running], 'relay_restarted')

    def test_a_failed_team_task_needs_the_owner_once_and_a_closed_team_needs_nobody(self):
        for agent, why in (('codex', 'confirmed_failure'), ('slow', 'lost_contact')):
            team, _ = self.team(agent)
            answer = self.once(lambda answer: answer['needsYou']['count'])
            offer = answer['needsYou']['items'][0]
            self.assertEqual((offer['kind'], offer['agent'], offer['why'], offer['teamId']),
                             ('recovery_offer', agent, why, team))
            self.assertIn('/v1/teams/%s/recovery' % team, offer['next'])
            self.assertEqual((answer['needsYou']['count'], answer['stuck']['count']), (1, 0))
            self.post('/v1/teams/%s/close' % team, {})
            self.assertEqual(self.seen(), dict.fromkeys(GROUPS, set()))

    def test_an_unanswered_blocker_and_a_worker_that_cannot_be_woken_are_stuck(self):
        team, _ = self.team('asker')
        events = self.a.request('GET', '/v1/teams/' + team)[1]['team']['events']
        blocker = next(event['id'] for event in events if event['kind'] == 'blocker')
        quiet, _ = self.team('silent')
        assignment = self.a.request('GET', '/v1/teams/' + quiet)[1]['team']['assignments'][0]['id']
        self.post('/v1/teams/%s/messages' % quiet, {
            'recipientId': 'writer', 'body': 'Use the other key', 'assignmentId': assignment})
        stuck = {item['title']: item for item in self.status()['stuck']['items']}
        self.assertEqual({title: (item['agent'], item['why']) for title, item in stuck.items()}, {
            'The key is missing': ('asker', 'unanswered'),
            'Use the other key': ('silent', 'communication_none')})
        self.assertEqual(stuck['The key is missing']['id'], blocker)
        self.post('/v1/teams/%s/messages' % team, {
            'recipientId': 'writer', 'body': 'It is in the vault', 'replyTo': blocker})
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
        preferences = self.a.root / 'preferences.json'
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
        self.assertEqual(answer['unreadable'], ['teams: file is not a database', 'workflow ' + broken])
        self.assertEqual([item['id'] for item in answer['done']['items']], [task['id']])
        self.assertIn('cannot read teams', self.cli('status').stdout.splitlines()[0])

    def test_workers_and_team_members_see_no_more_than_before(self):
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


if __name__ == '__main__':
    unittest.main()
