#!/usr/bin/env python3
"""Nested project identities (#1005) and the work that joins a project by its folder (#1064)."""
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
from peers import Peer


class ProjectsTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.a = Peer(os.path.realpath(self.tmp.name), 'a', 'token-a')
        self.addCleanup(self.a.stop)
        self.db = self.a.state / 'teams.sqlite3'

    def test_nested_projects_round_trip_flat_data_and_cycles(self):
        state = self.a.state
        with sqlite3.connect(state / 'events.sqlite3') as db:
            db.execute("INSERT INTO events(id,origin,stream,stream_seq,kind,project_id,payload,created_at) "
                       "VALUES('legacy-evt','local','legacy-stream',1,'custom.note','flat-event','{}','2026-01-01T00:00:00Z')")
        with sqlite3.connect(state / 'peers.sqlite3') as db:
            db.execute("INSERT INTO peers(device_id,url,secret,permissions,projects,confirmed,remote_confirmed,paired_at) "
                       "VALUES('legacy-peer','http://127.0.0.1:1','x','[]','[\"flat-peer\"]',0,0,1)")
        status, listed = self.a.request('GET', '/v1/projects')
        self.assertEqual(status, 200, listed)
        self.assertEqual([(p['id'], p['name'], p['parentId'], p['path'], p['legacy']) for p in listed['projects']],
                         [('flat-event', 'flat-event', None, 'flat-event', True),
                          ('flat-peer', 'flat-peer', None, 'flat-peer', True)])

        status, empty = self.a.request('POST', '/v1/projects', {'name': 'Empty project'})
        self.assertEqual(status, 201, empty)
        empty = empty['project']
        self.assertEqual((empty['parentId'], empty['path'], empty['pathIds'], empty['legacy']),
                         (None, 'Empty project', [empty['id']], False))

        status, child = self.a.request('POST', '/v1/projects', {'name': 'Auth', 'parentId': 'flat-event'})
        self.assertEqual(status, 201, child)
        child = child['project']
        self.assertEqual((child['path'], child['pathIds']), ('flat-event / Auth', ['flat-event', child['id']]))
        status, twin = self.a.request('POST', '/v1/projects', {'name': 'Auth', 'parentId': 'flat-event'})
        self.assertEqual(status, 201, twin)
        twin = twin['project']
        self.assertEqual((twin['path'], twin['id'] != child['id']), (child['path'], True))
        status, grandchild = self.a.request('POST', '/v1/projects', {'name': 'Session', 'parentId': child['id']})
        self.assertEqual(status, 201, grandchild)
        grandchild = grandchild['project']
        self.assertEqual((grandchild['path'], grandchild['pathIds']),
                         ('flat-event / Auth / Session', ['flat-event', child['id'], grandchild['id']]))
        status, under_flat = self.a.request('POST', '/v1/projects', {
            'id': 'flat-child', 'name': 'Under legacy', 'parentId': 'flat-peer'})
        self.assertEqual(status, 201, under_flat)
        self.assertEqual((under_flat['project']['path'], under_flat['project']['id']),
                         ('flat-peer / Under legacy', 'flat-child'))
        status, shadow = self.a.request('POST', '/v1/projects', {'id': 'flat-event', 'name': 'Shadow'})
        self.assertEqual((status, shadow.get('error')), (409, 'project_exists'))
        status, fetched = self.a.request('GET', '/v1/projects/' + child['id'])
        self.assertEqual((status, fetched.get('project')), (200, child))

        for moving, parent in ((child['id'], grandchild['id']), (child['id'], child['id'])):
            status, refused = self.a.request('PATCH', '/v1/projects/' + moving, {'parentId': parent})
            self.assertEqual((status, refused.get('error')), (409, 'project_cycle'))
        status, unchanged = self.a.request('GET', '/v1/projects/' + child['id'])
        self.assertEqual((status, unchanged['project']['parentId']), (200, 'flat-event'))

        with sqlite3.connect(self.db) as db:
            db.execute("INSERT INTO projects(id,owner,name,parent_id,created,updated) "
                       "VALUES('foreign','other-owner','Foreign',NULL,1,1)")
        status, refused = self.a.request('PATCH', '/v1/projects/' + child['id'], {'parentId': 'foreign'})
        self.assertEqual((status, refused.get('error')), (403, 'forbidden_parent'))
        self.assertEqual(self.a.request('GET', '/v1/projects/foreign')[0], 404)
        listed = self.a.request('GET', '/v1/projects')[1]
        self.assertNotIn('foreign', [p['id'] for p in listed['projects']])

        status, team = self.a.request('POST', '/v1/teams', {
            'objective': 'Synthetic project team',
            'participants': [{'id': 'worker', 'agentId': 'echo'}]})
        self.assertEqual(status, 201, team)
        status, credential = self.a.request('POST', '/v1/teams/%s/credentials' % team['team']['id'],
                                            {'participantId': 'worker'})
        self.assertEqual(status, 201, credential)
        status, denied = self.a.request('GET', '/v1/projects/' + grandchild['id'], token=credential['token'])
        self.assertEqual(status, 403, denied)

        before = self.a.request('GET', '/v1/projects')[1]['projects']
        self.a.stop()
        self.a.start()
        status, after = self.a.request('GET', '/v1/projects')
        self.assertEqual(status, 200, after)
        self.assertEqual(after['projects'], before)

    def test_validation_and_owner_boundary(self):
        for method, path, body, expected in (
            ('POST', '/v1/projects', {}, 400),
            ('POST', '/v1/projects', {'name': '   '}, 400),
            ('POST', '/v1/projects', {'name': 'Ok', 'parentId': ''}, 400),
            ('POST', '/v1/projects', {'name': 'Ok', 'extra': True}, 400),
            ('POST', '/v1/projects', {'name': 'Ok', 'parentId': 'missing'}, 404),
            ('PATCH', '/v1/projects/missing', {'name': 'Nope'}, 404),
        ):
            self.assertEqual(self.a.request(method, path, body)[0], expected, (method, path, body))
        status, created = self.a.request('POST', '/v1/projects', {'name': 'Flat'})
        self.assertEqual(status, 201, created)
        project_id = created['project']['id']
        self.assertEqual(self.a.request('PUT', '/v1/projects/' + project_id, {'name': 'No'})[0], 405)
        self.assertEqual(self.a.request('DELETE', '/v1/projects/' + project_id)[0], 405)
        self.assertEqual(self.a.request('PATCH', '/v1/projects/' + project_id, {})[0], 400)
        status, renamed = self.a.request('PATCH', '/v1/projects/' + project_id, {'name': 'Renamed', 'parentId': None})
        self.assertEqual(status, 200, renamed)
        self.assertEqual((renamed['project']['name'], renamed['project']['path']), ('Renamed', 'Renamed'))
        self.assertEqual(self.a.request('GET', '/v1/projects', token='wrong-token')[0], 403)
        self.assertEqual(self.a.request('GET', '/v1/projects', token=False)[0], 401)
        self.assertEqual(os.stat(self.db).st_mode & 0o777, 0o600)


GIT = '/usr/bin/git'
COUNTING_GIT = """#!/bin/sh
echo "$@" >> '%(root)s/git-calls'
[ -e '%(root)s/slow-git' ] && exec sleep 20
if [ -e '%(root)s/lingering-git' ]; then sleep 4 & fi
exec /usr/bin/git "$@"
"""
LEAD = """import json, os, sys, urllib.error, urllib.request
answers = []
for body in json.loads(sys.argv[1]):
    request = urllib.request.Request(os.environ["AGENT_RELAY_URL"] + "/v1/tasks", json.dumps(body).encode(), {
        "Authorization": "Bearer " + os.environ["AGENT_RELAY_WORKER_TOKEN"], "Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(request) as answer:
            answers.append([answer.status, json.load(answer)])
    except urllib.error.HTTPError as refused:
        answers.append([refused.code, json.load(refused)])
print(json.dumps(answers))
"""


class ProjectFoldersTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(os.path.realpath(self.tmp.name))
        self.shop = self.repository('shop')
        self.plain = self.root / 'plain'
        self.plain.mkdir()
        git = self.root / 'counting-git'
        git.write_text(COUNTING_GIT % {'root': self.root})
        git.chmod(0o755)
        lead = self.root / 'lead.py'
        lead.write_text(LEAD)
        research = {'args': ['--read-only']}
        self.agents = [
            {'id': 'claude', 'command': '/bin/echo', 'cwd': str(self.root), 'readOnly': research},
            {'id': 'codex', 'command': '/bin/echo', 'cwd': str(self.root), 'readOnly': research},
            {'id': 'sleeper', 'command': '/bin/sleep', 'cwd': str(self.shop)},
            {'id': 'lead', 'command': sys.executable, 'args': [str(lead)], 'cwd': str(self.root), 'delegateTo': ['claude', 'lead']}]
        with patch.dict(os.environ, {'AGENT_RELAY_GIT': str(git)}):
            self.a = Peer(self.root, 'a', 'token-a', self.agents)
        self.addCleanup(self.a.stop)

    def git(self, folder, *args):
        return subprocess.run([GIT, '-C', str(folder), '-c', 'user.name=t', '-c', 'user.email=t@t', *args],
                              check=True, capture_output=True, text=True).stdout.strip()

    def repository(self, name):
        folder = self.root / name
        folder.mkdir()
        self.git(folder, 'init', '-q')
        self.git(folder, 'commit', '-qm', 'first', '--allow-empty')
        return folder

    def worktree(self, repository, name):
        folder = self.root / 'trees' / name
        self.git(repository, 'worktree', 'add', '-q', str(folder))
        return folder

    def git_calls(self):
        calls = self.root / 'git-calls'
        return len(calls.read_text().splitlines()) if calls.exists() else 0

    def submit(self, folder=None, agent='claude', **fields):
        body = {'agentId': agent, 'input': 'x', **fields}
        if folder:
            body['cwd'] = str(folder)
        status, task = self.a.request('POST', '/v1/tasks', body)
        self.assertIn(status, (200, 202), task)
        return task

    def finished(self, task):
        status, task = self.a.request('GET', '/v1/tasks/%s?waitMs=4000' % task['id'])
        self.assertEqual((status, task.get('status')), (200, 'completed'), task)
        return task

    def projects(self):
        status, listed = self.a.request('GET', '/v1/projects')
        self.assertEqual(status, 200, listed)
        return {project['id']: project for project in listed['projects']}

    def history(self, query=''):
        status, page = self.a.request('GET', '/v1/history/tasks' + query)
        self.assertEqual(status, 200, page)
        return {task['id']: task['projectId'] for task in page['tasks']}

    def logged_without_project(self):
        self.a.proc.terminate()
        log = self.a.proc.stderr.read().decode()
        self.a.proc.wait(timeout=5)
        self.assertNotIn(str(self.root / 'shop'), log)
        self.assertNotIn(str(self.root / 'blog'), log)
        return re.findall('relay: task (.+) starts without a project: (.+)', log)

    def test_two_agents_in_two_worktrees_share_a_project_that_nobody_created(self):
        first = self.finished(self.submit(self.worktree(self.shop, 'one'), 'claude'))
        second = self.finished(self.submit(self.worktree(self.shop, 'two'), 'codex'))
        project = first['projectId']
        self.assertEqual(second['projectId'], project)
        self.assertEqual([(p['name'], p['folders']) for p in self.projects().values()], [('shop', [str(self.shop)])])
        self.assertEqual(self.git_calls(), 2)
        for folder in ('trees/one', 'trees/two', 'shop'):
            self.assertEqual(self.submit(self.root / folder)['projectId'], project)
        self.assertEqual(self.git_calls(), 2)
        elsewhere = self.submit(self.repository('blog'))['projectId']
        self.assertNotIn(elsewhere, (None, project))
        listed = self.a.request('GET', '/v1/tasks')[1]['tasks']
        self.assertEqual({task['projectId'] for task in listed}, {project, elsewhere})

        before = self.history()
        self.a.stop()
        self.a.start()
        self.assertEqual(self.history(), before)
        only = self.history('?projectId=' + project)
        self.assertEqual(only, {task: value for task, value in before.items() if value == project})
        self.assertEqual(len(only), 5)
        self.assertEqual(self.a.request('GET', '/v1/history/usage?projectId=' + project)[1]['totals']['taskCount'], 5)
        self.assertEqual(self.submit(self.root / 'trees/one')['projectId'], project)
        self.a.stop()
        stored = b''.join(path.read_bytes() for path in self.a.state.glob('executions.sqlite3*'))
        self.assertNotIn(str(self.root).encode(), stored)

    def test_a_folder_without_git_has_no_project_and_writes_nothing(self):
        self.assertNotIn('projectId', self.submit(self.plain))
        self.assertNotIn('projectId', self.submit())
        self.assertFalse(self.db().exists())
        self.assertEqual(set(self.history().values()), {None})

    def db(self):
        return self.a.state / 'teams.sqlite3'

    def test_a_child_task_follows_its_parent_unless_it_names_a_folder(self):
        blog = self.repository('blog')
        children = [{'agentId': 'claude', 'input': 'x'},
                    {'agentId': 'claude', 'input': 'x', 'cwd': str(blog)},
                    {'agentId': 'claude', 'input': 'x', 'cwd': str(self.plain)},
                    {'agentId': 'claude', 'input': 'x', 'projectId': 'any'}]
        parent = self.finished(self.submit(self.shop, 'lead', input=json.dumps(children)))
        answers = json.loads(parent['output'])
        names = {project: details['name'] for project, details in self.projects().items()}
        self.assertEqual([(status, names.get(child.get('projectId'))) for status, child in answers],
                         [(202, 'shop'), (202, 'blog'), (202, None), (403, None)])
        outside = self.finished(self.submit(self.plain, 'lead', input=json.dumps(children[:1])))
        self.assertNotIn('projectId', json.loads(outside['output'])[0][1])

    def test_a_caller_may_name_a_known_project(self):
        status, made = self.a.request('POST', '/v1/projects', {'name': 'By hand'})
        self.assertEqual(status, 201, made)
        made = made['project']['id']
        self.assertEqual(self.submit(self.shop, projectId=made, requestId='r')['projectId'], made)
        for unknown in ('missing', '', 7, None):
            status, refused = self.a.request('POST', '/v1/tasks', {
                'agentId': 'claude', 'input': 'x', 'projectId': unknown})
            self.assertEqual((status, refused), (404, {'error': 'project_not_found'}))
        other = self.a.request('POST', '/v1/projects', {'name': 'Other'})[1]['project']['id']
        again = {'agentId': 'claude', 'input': 'x', 'cwd': str(self.shop), 'requestId': 'r'}
        for restart in (False, True):
            if restart:
                self.a.stop()
                self.a.start()
            self.assertEqual(self.a.request('POST', '/v1/tasks', {**again, 'projectId': made})[0], 200)
            self.assertEqual(self.a.request('POST', '/v1/tasks', {**again, 'projectId': other})[0], 409)

    def test_the_owner_moves_a_folder_to_another_project(self):
        tree = self.worktree(self.shop, 'one')
        old = self.submit(tree)
        status, made = self.a.request('POST', '/v1/projects', {'name': 'Launch'})
        launch = made['project']['id']
        self.assertEqual(made['project']['folders'], [])
        inner = self.shop / 'docs'
        inner.mkdir()
        for folder in (self.shop, self.plain):
            status, moved = self.a.request('PATCH', '/v1/projects/' + launch, {'folder': str(folder)})
            self.assertEqual(status, 200, moved)
        self.assertEqual(moved['project']['folders'], [str(self.plain), str(self.shop)])
        self.assertEqual(self.projects()[old['projectId']]['folders'], [])
        for folder in (tree, self.shop, inner, self.plain):
            self.assertEqual(self.submit(folder)['projectId'], launch)
        status, _ = self.a.request('PATCH', '/v1/projects/' + old['projectId'], {'folder': str(inner), 'name': 'Docs'})
        self.assertEqual(status, 200)
        self.assertEqual(self.submit(inner)['projectId'], old['projectId'])
        self.assertEqual(self.submit(self.shop)['projectId'], launch)
        self.assertEqual(self.history()[old['id']], old['projectId'])
        for refused in ('shop', str(self.root / 'missing'), '', None, 7):
            status, answer = self.a.request('PATCH', '/v1/projects/' + launch, {'folder': refused})
            self.assertEqual((status, answer['error']), (400, 'invalid_folder'))
        self.assertEqual(self.a.request('PATCH', '/v1/projects/missing', {'folder': str(self.plain)})[0], 404)
        self.assertEqual(self.submit(self.plain)['projectId'], launch)
        status, member = self.a.request('POST', '/v1/projects/%s/participants' % launch, {'participantId': 'm'})
        for path in ('', '/' + launch):
            status, seen = self.a.request('GET', '/v1/projects' + path, token=member['token'])
            self.assertEqual(status, 200, seen)
            self.assertNotIn(str(self.root), json.dumps(seen))

    def test_slow_git_delays_one_task_a_little_and_every_task_it_costs_a_project_is_logged(self):
        (self.root / 'slow-git').touch()
        started = time.monotonic()
        without = [self.submit(self.shop)]
        self.assertLess(time.monotonic() - started, 2.5)
        started = time.monotonic()
        without.append(self.submit(self.shop))
        self.assertLess(time.monotonic() - started, 0.5)
        self.assertEqual(self.git_calls(), 1)
        (self.root / 'slow-git').unlink()
        healthy = time.monotonic()
        while 'projectId' not in (task := self.submit(self.shop)):
            self.assertLess(time.monotonic() - healthy, 10, 'git answers again, but new tasks still get no project')
            without.append(task)
            time.sleep(0.2)
        self.assertEqual(self.logged_without_project(), [(task['id'], 'git took too long') for task in without])

    def test_a_process_that_git_leaves_behind_does_not_hold_up_the_task(self):
        (self.root / 'lingering-git').touch()
        started = time.monotonic()
        self.assertIn('projectId', self.submit(self.shop))
        self.assertLess(time.monotonic() - started, 2.5)

    def test_a_locked_store_neither_refuses_nor_holds_up_a_task(self):
        known = self.submit(self.shop)['projectId']
        blog = self.repository('blog')
        db = sqlite3.connect(self.db(), isolation_level=None)
        self.addCleanup(db.close)
        db.execute('BEGIN IMMEDIATE')
        self.assertEqual(self.submit(self.shop)['projectId'], known)
        started = time.monotonic()
        without = self.submit(blog)
        self.assertNotIn('projectId', without)
        self.assertLess(time.monotonic() - started, 2.5)
        db.execute('ROLLBACK')
        self.assertIsNotNone(self.submit(blog)['projectId'])
        self.assertEqual(self.logged_without_project(), [(without['id'], 'the project store is busy or unreadable')])

    def test_a_refused_child_creates_no_project(self):
        self.a.stop()
        self.a.env['AGENT_RELAY_MAX_DELEGATED_TASKS'] = '1'
        self.a.start()
        children = [{'agentId': agent, 'input': 'x', 'cwd': str(self.repository(name))} for agent, name in (
            ('codex', 'not-allowed'), ('lead', 'in-a-circle'), ('claude', 'accepted'), ('claude', 'over-budget'))]
        parent = self.finished(self.submit(self.plain, 'lead', input=json.dumps(children)))
        answers = json.loads(parent['output'])
        self.assertEqual([(status, child.get('error')) for status, child in answers], [
            (403, 'delegation_not_allowed'), (409, 'delegation_cycle'), (202, None), (429, 'delegation_budget_exhausted')])
        self.assertEqual([project['name'] for project in self.projects().values()], ['accepted'])
        self.assertIn(answers[2][1]['projectId'], self.projects())

    def test_a_killed_relay_keeps_the_project_of_the_work_it_was_doing(self):
        task = self.submit(agent='sleeper', input='5')
        project = task['projectId']
        status, watch = self.a.request('POST', '/v1/subscriptions', {
            'scopeKind': 'project', 'scopeId': project, 'lifetime': 'persistent'})
        self.assertEqual(status, 200, watch)
        running = self.a.request('GET', '/v1/tasks/' + task['id'])[1]
        self.a.proc.kill()
        self.a.proc.wait(timeout=5)
        self.a.proc.stderr.close()
        self.a.start()
        self.assertEqual(self.history('?status=interrupted'), {task['id']: project}, running)
        events = self.a.request('GET', '/v1/events?subscriptionId=' + watch['subscriptionId'])[1]['events']
        self.assertEqual([(e['kind'], e['projectId']) for e in events][-1], ('task.interrupted', project))
        self.assertEqual(self.submit(self.shop)['projectId'], project)

    def test_a_workflow_shows_the_project_of_its_steps(self):
        status, run = self.a.request('POST', '/v1/workflows', {'steps': [
            {'id': 'plan', 'agentId': 'claude', 'input': 'x', 'cwd': str(self.shop)},
            {'id': 'check', 'agentId': 'codex', 'input': 'x', 'cwd': str(self.worktree(self.shop, 'one')), 'needs': ['plan']}]})
        self.assertEqual(status, 202, run)
        deadline = time.monotonic() + 8
        while run['status'] not in ('completed', 'failed') and time.monotonic() < deadline:
            time.sleep(0.05)
            run = self.a.request('GET', '/v1/workflows/' + run['id'])[1]
        self.assertEqual(run['status'], 'completed', run)
        self.assertEqual(self.projects()[run['projectId']]['name'], 'shop')
        self.assertEqual(set(self.history('?workflowId=' + run['id']).values()), {run['projectId']})
        self.a.stop()
        self.a.start()
        listed = self.a.request('GET', '/v1/workflows')[1]['workflows']
        self.assertEqual([w['projectId'] for w in listed], [run['projectId']])

    def dispatch(self, run, participant, purpose, **source):
        status, assigned = self.a.request('POST', '/v1/teams/%s/assignments' % run, {
            'participantId': participant, 'assignment': purpose, 'purpose': purpose})
        self.assertEqual(status, 200, assigned)
        assignment = next(a['id'] for a in assigned['team']['assignments'] if a['purpose'] == purpose)
        status, sent = self.a.request('POST', '/v1/teams/%s/dispatch' % run, {'assignmentId': assignment, **source})
        self.assertEqual(status, 202, sent)
        return self.finished({'id': sent['attempt']['task_id']})

    def test_a_team_run_takes_the_project_of_the_repository_it_edits(self):
        run = self.a.request('POST', '/v1/teams', {'objective': 'Ship', 'participants': [
            {'id': 'reader', 'agentId': 'codex'}, {'id': 'writer', 'agentId': 'claude'}]})[1]['team']
        self.assertNotIn('projectId', run)
        for name, folder in (('Desk', self.root), ('shop', self.shop)):
            made = self.a.request('POST', '/v1/projects', {'name': name})[1]['project']['id']
            self.assertEqual(self.a.request('PATCH', '/v1/projects/' + made, {'folder': str(folder)})[0], 200)
        names = {project: details['name'] for project, details in self.projects().items()}
        shown = lambda: [names.get(team.get('projectId')) for team in (
            self.a.request('GET', '/v1/teams/' + run['id'])[1]['team'], self.a.request('GET', '/v1/teams')[1]['teams'][0])]

        research = self.dispatch(run['id'], 'reader', 'research')
        self.assertEqual((names[research['projectId']], shown()), ('Desk', ['Desk', 'Desk']))
        for phase in ({'phase': 'specification', 'spec': 'Plan', 'approved': True}, {'phase': 'build'}):
            status, moved = self.a.request('POST', '/v1/teams/%s/phase' % run['id'], phase)
            self.assertEqual(status, 200, moved)
        edit = self.dispatch(run['id'], 'writer', 'implementation', sourceRepo=str(self.shop),
                             baseCommit=self.git(self.shop, 'rev-parse', 'HEAD'))
        self.assertIn(str(self.a.state), edit['cwd'])
        self.assertEqual((names[edit['projectId']], shown()), ('shop', ['shop', 'shop']))
        review = self.dispatch(run['id'], 'reader', 'review')
        self.assertEqual((names[review['projectId']], shown()), ('shop', ['shop', 'shop']))
        self.a.stop()
        self.a.start()
        self.assertEqual(shown(), ['shop', 'shop'])

        with sqlite3.connect(self.db()) as db:
            db.execute("INSERT INTO runs VALUES('older','x','lead','exploration',NULL,0,0,'{}',1,1,1)")
        self.assertEqual(self.a.request('GET', '/v1/teams/older')[0], 200)

    def paired(self, name, projects, permissions=('events.read',)):
        device = Peer(self.root, name, 'token-' + name)
        self.addCleanup(device.stop)
        status, offer = self.a.request('POST', '/v1/peers/offers', {})
        self.assertEqual(status, 200, offer)
        status, joined = device.request('POST', '/v1/peers/join', {
            'peerUrl': self.a.url(), 'nonce': offer['nonce'], 'localUrl': device.url(),
            'permissions': list(permissions), 'projects': projects})
        self.assertEqual(status, 200, joined)
        self.assertEqual(self.a.request('POST', '/v1/peers/%s/confirm' % device.device(), {})[0], 200)
        self.assertEqual(device.request('POST', '/v1/peers/%s/confirm' % self.a.device(), {})[0], 200)
        return device

    def events_at(self, device, tasks):
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            with sqlite3.connect(self.a.state / 'peer-delivery.sqlite3') as db:
                waiting = db.execute('SELECT COUNT(*) FROM outbound WHERE acked_at IS NULL').fetchone()[0]
            if not waiting:
                break
            time.sleep(0.05)
        self.assertEqual(waiting, 0)
        with sqlite3.connect(device.state / 'events.sqlite3') as db:
            rows = db.execute('SELECT task_id,kind,project_id FROM events').fetchall()
        return {name: sorted((kind, project) for task, kind, project in rows if task == task_id)
                for name, task_id in tasks.items()}

    def test_a_paired_device_learns_of_a_project_only_when_it_lists_it(self):
        shop = self.submit(self.shop)['projectId']
        unlimited = self.paired('unlimited', [])
        rights = ('events.read', 'tasks.delegate', 'tasks.cancel')
        lists_it = self.paired('lists-it', [shop], rights)
        limited = self.paired('limited', ['other'], rights)
        status, _ = self.a.request('PATCH', '/v1/projects/' + shop, {'folder': str(self.root)})
        self.assertEqual(status, 200)

        tasks = {'own': self.finished(self.submit(self.shop))['id']}
        for name, device, listed, shown in (('by-limited', limited, 'other', None), ('by-lister', lists_it, shop, shop)):
            status, asked = device.request('POST', '/v1/remote/tasks', {
                'peerId': self.a.device(), 'agentId': 'claude', 'input': 'x', 'requestId': 'r', 'projectId': listed})
            self.assertEqual((status, asked.get('projectId')), (200, shown), asked)
            tasks[name] = self.finished(asked)['id']
            self.assertEqual(self.history()[asked['id']], shop)
            for path, body in (('/v1/peer/tasks', {'requestId': 'r', 'projectId': listed}), ('/v1/peer/cancel', {'requestId': 'r'})):
                status, answer = device.peer_post(self.a, path, body)
                self.assertEqual((status, answer['id'], answer.get('projectId')), (200, asked['id'], shown))

        kinds = ('task.completed', 'task.queued', 'task.running')
        without, named = [(kind, None) for kind in kinds], [(kind, shop) for kind in kinds]
        self.assertEqual(self.events_at(unlimited, tasks), {'own': without, 'by-limited': without, 'by-lister': without})
        self.assertEqual(self.events_at(limited, tasks), {'own': [], 'by-limited': without, 'by-lister': []})
        self.assertEqual(self.events_at(lists_it, tasks), {'own': [], 'by-limited': [], 'by-lister': named})

        self.a.request('POST', '/v1/events', {'kind': 'custom.note', 'projectId': shop, 'taskId': tasks['own']})
        self.assertEqual(self.events_at(lists_it, tasks)['own'], [('custom.note', shop)])
        self.assertEqual(self.events_at(unlimited, tasks)['own'], without)


if __name__ == '__main__':
    unittest.main()
