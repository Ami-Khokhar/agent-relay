import tempfile
import time
import unittest

from helper import PYTHON, Relay, Teams


class TeamLimits(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.agents = [{'id': name, 'command': PYTHON, 'args': ['-c', 'print("done")'], 'cwd': folder.name,
                        'readOnly': {'args': ['--ro']}} for name in ('one', 'two')]
        self.relay = Relay(self.agents)
        self.addCleanup(self.relay.close)
        self.teams = Teams(self.relay)

    def create(self, **limits):
        return self.teams.create_run('goal', [{'id': name, 'agentId': name} for name in ('one', 'two')], limits)['id']

    def post(self, run, action, **body):
        status, answer = self.relay.request('POST', f'/v1/teams/{run}/{action}', body)
        return status, answer.get('error'), answer

    def dispatch(self, run, assignment, request='first'):
        status, _, answer = self.post(run, 'dispatch', assignmentId=assignment, requestId=request)
        self.assertIn(status, (200, 202), answer)
        self.relay.wait_task(answer['attempt']['task_id'])
        deadline = time.monotonic() + 10
        while any(attempt['status'] in ('queued', 'running') for attempt in self.teams.list_attempts(run)):
            self.assertLess(time.monotonic(), deadline)
            time.sleep(.05)

    def test_a_run_stops_at_its_number_of_messages_but_assignments_are_free(self):
        run = self.create(max_messages=1)
        for name in ('one', 'two'):
            self.teams.assign(run, name, 'work')
        self.assertEqual(self.post(run, 'messages', recipientId='one', body='the only one')[0], 200)
        self.assertEqual(self.post(run, 'messages', recipientId='two', body='too many')[:2], (409, 'message_limit'))

    def test_a_run_that_is_out_of_time_can_only_be_closed_and_a_reopened_run_gets_new_time(self):
        run = self.create(max_elapsed_seconds=2)
        assignment = self.teams.assign(run, 'one', 'work', purpose='research')
        changes = (('phase', {'phase': 'prototype'}), ('assignments', {'participantId': 'one', 'assignment': 'more'}),
                   ('messages', {'recipientId': 'one', 'body': 'still there?'}))
        time.sleep(2.1)
        for action, body in (*changes, ('dispatch', {'assignmentId': assignment, 'requestId': 'late'})):
            with self.subTest(out_of_time=action):
                self.assertEqual(self.post(run, action, **body)[:2], (409, 'time_limit'))
        self.assertEqual(self.post(run, 'close')[0], 200)
        for action, body in changes:
            with self.subTest(closed=action):
                self.assertEqual(self.post(run, action, **body)[:2], (409, 'run_closed'))
        self.assertEqual(self.teams.list_attempts(run), [])
        self.assertEqual(self.post(run, 'reopen', phase='review')[0], 200)
        self.assertEqual(self.post(run, 'messages', recipientId='one', body='again')[0], 200)

    def test_one_participant_that_cannot_wake_does_not_stop_the_next_and_sees_only_its_own_work(self):
        run = self.create()
        for name in ('one', 'two'):
            self.dispatch(run, self.teams.assign(run, name, f'work of {name}', purpose='research'), name)
        for name in ('one', 'two'):
            view = self.relay.request('GET', f'/v1/teams/{run}', token=self.teams.token(run, name))[1]['team']
            self.assertEqual(len(view['attempts']), 1, view['attempts'])
        self.relay.write_registry(self.agents[1:])
        self.assertEqual(self.relay.reload()[0], 200)
        for name in ('one', 'two'):
            self.post(run, 'messages', recipientId=name, body='a question', kind='question')
        deadline = time.monotonic() + 10
        while len(self.teams.list_attempts(run)) < 3:
            self.assertLess(time.monotonic(), deadline)
            time.sleep(.05)
        owner = {item['id']: item['participant_id'] for item in self.teams.get_run(run)['assignments']}
        self.assertEqual(sorted(owner[attempt['assignment_id']] for attempt in self.teams.list_attempts(run)),
                         ['one', 'two', 'two'])


if __name__ == '__main__':
    unittest.main()
