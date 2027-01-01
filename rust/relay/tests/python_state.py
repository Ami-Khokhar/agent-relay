#!/usr/bin/env python3
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
import urllib.request

from helper import BINARY, Artifactd, Doorway, Relay, copy_python_state

RUN = '5594daaffd0e4b3e9ed4dcb516947614'
SESSION = '2421558b-ef1c-44ef-91cc-120d75e9b30b'
ROOT_TASK = 'b1ddb8f5-f2a1-401a-a77c-892ef571b4e0'
WORKFLOW = 'wf-55e0fa177f404f62b169dac6b53a40c9'
WORKFLOW_TASKS = ['acbeb315-b1f1-445a-b77b-a1b3e5f016be', '080dd94e-bb24-4099-84a7-8979aa206972']
MESSAGES = ['54c015fe840449e684d79822113f456c', '666481db170e46c999d3b8c51b8958fa', '8b306d281531447ba14e8c2aee082b3b']
COMMENT, REPLY = 'cbccb952a5cd712ed', 'r747bcf'
DOORWAY_JOB = '414f8072b41d6bbf67e62486834d3fb2'
DOORWAY_KEY = '3016817c43b1a8dbe6ff7492d97410eb'
APPROVAL_DIGEST = '002a5dba644d2bd16ed241eebc5ebc9c3179aae31f029f32a00588ceea328bcc'


def only_fields_of(shape, value):
    if isinstance(shape, dict):
        return {key: only_fields_of(shape[key], value[key]) for key in shape}
    if isinstance(shape, list) and len(shape) == len(value):
        return [only_fields_of(*pair) for pair in zip(shape, value)]
    return value


class PythonState(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name).resolve()
        copy_python_state(self.folder)

    def open_relay(self):
        self.relay = Relay({'id': 'count', 'command': '/bin/echo'}, folder=self.folder, env={
            'AGENT_RELAY_STATE_DIR': self.folder / 'relay',
            'AGENT_RELAY_PREFERENCES_FILE': self.folder / 'delegation.json'})
        self.addCleanup(self.relay.stop)
        return self.get

    def get(self, path):
        status, value = self.relay.request('GET', path)
        self.assertEqual(status, 200, value)
        return value

    def test_teams(self):
        get = self.open_relay()
        self.assertEqual([(team['id'], team['objective'], team['phase']) for team in get('/v1/teams')['teams']],
                         [(RUN, 'Ship the review page', 'build')])
        written = json.loads((self.folder / 'team-view.json').read_text())
        team = get(f'/v1/teams/{RUN}')['team']
        self.assertEqual(only_fields_of(written, team), written)
        self.assertEqual([(question['body'], question['pending']) for question in team['questions']],
                         [('Which colour does the page use?', True)])
        self.assertEqual([attempt['status'] for attempt in get(f'/v1/teams/{RUN}/attempts')['attempts']],
                         ['completed', 'interrupted'])
        thread = get('/v1/history/conversations?threadId=' + MESSAGES[0])['messages']
        self.assertEqual([(message['id'], message['body']) for message in thread[:3]], [
            (f'team:{RUN}:{event}', body) for event, body in zip(
                MESSAGES, ['Message one', 'Message two', 'Message three'])])
        self.assertEqual([json.loads(message['body'])['summary'] for message in thread[3:]], ['Keep the evidence'])

    def test_finished_tasks_and_sessions(self):
        get = self.open_relay()
        rows = {row['id']: row for row in get('/v1/history/tasks')['tasks']}
        self.assertEqual({task: row['status'] for task, row in rows.items()}, {
            ROOT_TASK: 'completed', WORKFLOW_TASKS[0]: 'completed', WORKFLOW_TASKS[1]: 'completed',
            'seed-child': 'completed', 'seed-queued': 'interrupted', 'seed-running': 'interrupted'})
        child = rows['seed-child']
        self.assertEqual((child['parentTaskId'], child['rootTaskId'], child['depth'], child['sessionId'],
                          child['teamId'], child['participantId'], child['inputTokens'], child['outputTokens'],
                          child['runtimeMs']), (ROOT_TASK, ROOT_TASK, 1, SESSION, RUN, 'codex', 17, 9, 2000))
        self.assertEqual([(rows[task]['workflowId'], rows[task]['stepId']) for task in WORKFLOW_TASKS],
                         [(WORKFLOW, 'first'), (WORKFLOW, 'second')])
        for task, tokens in (('seed-queued', (5, None)), ('seed-running', (6, 2))):
            self.assertEqual((rows[task]['inputTokens'], rows[task]['outputTokens']), tokens)
            self.assertIsNone(rows[task]['runtimeMs'])
            self.assertIsNotNone(rows[task]['finishedAt'])
        self.assertNotIn('seed child', json.dumps(rows))
        created = self.relay.run_task(agentId='count', input='new task')
        self.relay.stop()
        self.relay.start()
        after = {row['id']: row for row in get('/v1/history/tasks')['tasks']}
        self.assertEqual(after.pop(created['id'])['status'], 'completed')
        self.assertEqual(after, rows)
        totals = get('/v1/history/usage')['totals']
        self.assertEqual((totals['taskCount'], totals['inputTokens'], totals['outputTokens']), (7, 37, 23))
        self.assertEqual([(session['sessionId'], session['name']) for session in get('/v1/sessions')['sessions']],
                         [(SESSION, 'Release review')])

    def test_finished_workflow(self):
        get = self.open_relay()
        workflow = get(f'/v1/workflows/{WORKFLOW}')
        self.assertEqual((workflow['name'], workflow['status']), ('legacy', 'completed'))
        self.assertEqual([(step['id'], step['output'], step['attempts']) for step in workflow['steps']],
                         [('first', 'original', 1), ('second', 'original', 1)])

    def test_preferences(self):
        def show(*scope):
            shown = subprocess.run([str(BINARY), 'preferences', *scope], env=relay.env, capture_output=True,
                                   text=True, timeout=10)
            self.assertEqual(shown.returncode, 0, shown.stderr)
            return json.loads(shown.stdout)
        get = self.open_relay()
        relay = self.relay
        policy = show()
        self.assertEqual((policy['concurrency'], policy['timeoutMs'], policy['routing']['light']), (2, 12345, 'count'))
        for scope, timeout in (('workspace=/synthetic/workspace/app', 600), ('sessionId=review-session', 300),
                               ('sessionId=finished-session', 12345)):
            self.assertEqual(get('/v1/delegation/policy?' + scope)['policy']['timeoutMs'], timeout, scope)
        self.assertEqual([(proposal['reason'], proposal['changes'], proposal['status']) for proposal in show('proposals')],
                         [('The review needs more time', {'timeoutMs': 23456}, 'pending')])

    def test_artifact(self):
        self.open_relay()
        status, inbox = self.relay.request('POST', '/v1/inbox/peek', {'recipient': 'codex'})
        self.assertEqual(status, 200, inbox)
        self.assertEqual([(item['id'], item['body']) for item in inbox['items'] if item['surface'] == 'artifact'],
                         [(REPLY, 'Is it ready?')])
        artifactd = Artifactd(self.folder / 'artifacts')
        self.addCleanup(artifactd.stop)
        comment, = artifactd.ask('GET', '/v1/artifacts/review-page/comments')['comments']
        self.assertEqual((comment['id'], comment['body'], comment['anchor']['quote'], comment['replies'][0]['body']),
                         (COMMENT, 'Check this paragraph', 'keep anchor intact', 'Is it ready?'))
        with urllib.request.urlopen(f'{artifactd.content}/a/review-page/raw', timeout=5) as page:
            self.assertEqual(page.read(), b"<section id='section-2'><p>keep anchor intact</p></section>")

    def test_doorway_job_that_waits_for_approval(self):
        doorway = Doorway(self.folder / 'doorway')
        self.assertEqual(json.loads(doorway.run('pending').stdout), [
            {'id': DOORWAY_JOB, 'profile': 'review', 'principal': DOORWAY_KEY, 'expires': 4102444800}])
        shown = doorway.run('inspect', DOORWAY_JOB)
        self.assertEqual(shown.returncode, 0, shown.stderr)
        self.assertEqual(json.loads(shown.stdout), {
            'job': DOORWAY_JOB, 'connectorId': DOORWAY_KEY, 'expires': 4102444800, 'profile': 'review',
            'effective': {'agentId': 'count', 'cwd': '/synthetic/project', 'input': 'Review the change',
                          'readOnly': True, 'requestId': 'doorway-' + DOORWAY_JOB},
            'approvalDigest': APPROVAL_DIGEST})
        self.assertEqual(doorway.run('deny', DOORWAY_JOB).returncode, 0)
        self.assertEqual(doorway.status(DOORWAY_JOB), 'denied')


if __name__ == '__main__':
    unittest.main()
