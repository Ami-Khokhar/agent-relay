import json
from pathlib import Path
import tempfile
import time
import unittest

from helper import PYTHON, Relay

ECHO = 'import sys; sys.stdout.write(sys.argv[1])'
COUNT = ('import os, sys\n'
         'with open(os.environ["RUNS"], "a") as runs: runs.write(sys.argv[1] + "\\n")\n'
         'n = sum(line.strip() == sys.argv[1] for line in open(os.environ["RUNS"]))\n')
WAIT = ('import os, sys, time\n'
        'while not os.path.exists(sys.argv[1]): time.sleep(.01)\n'
        'print("released")')
ENDED = ('completed', 'failed', 'cancelled')


def step(name, agent='echo', text='x', **fields):
    return {'id': name, 'agentId': agent, 'input': text, **fields}


class WorkflowCase(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name).resolve()
        self.runs = self.folder / 'runs'
        scripts = {'echo': ECHO, 'wait': WAIT, 'sleep': 'import time; time.sleep(30)', 'count': COUNT + 'print(f"round {n}")',
                   'complain': 'import sys; sys.exit(sys.argv[1])',
                   'stall': 'import sys, time; print(sys.argv[1], flush=True); time.sleep(30)',
                   'flaky': COUNT + 'sys.exit("not yet") if n == 1 else print("recovered")',
                   'meet': ('import os, sys, time\nmine, other = sys.argv[1].split()\nopen(mine, "w").close()\n'
                            'while not os.path.exists(other): time.sleep(.01)\n'),
                   'noisy': ('import sys\nprint("partial " + sys.argv[1])\nif sys.argv[1] == "good": sys.exit()\n'
                             'for n in range(5): print(f"banner {n}", file=sys.stderr)\n'
                             'sys.exit("ERROR: no space left " + "x" * 9000)')}
        self.agents = [{'id': name, 'command': PYTHON, 'args': ['-c', script], 'env': {'RUNS': str(self.runs)}}
                       for name, script in scripts.items()]
        self.relay = Relay(self.agents, env={'AGENT_RELAY_MAX_ACTIVE': 8})
        self.addCleanup(self.relay.close)

    def submit(self, *steps, **fields):
        status, run = self.relay.request('POST', '/v1/workflows', {'steps': list(steps), **fields})
        self.assertEqual(status, 202, run)
        return run['id']

    def view(self, run, query=''):
        status, view = self.relay.request('GET', f'/v1/workflows/{run}{query}')
        self.assertEqual(status, 200, view)
        return view

    def until(self, run, condition):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            view = self.view(run)
            steps = {step['id']: step for step in view['steps']}
            if condition(view, steps):
                return view, steps
            time.sleep(.02)
        self.fail(view)

    def finish(self, run):
        return self.until(run, lambda view, steps: view['status'] in ENDED)

    def run_steps(self, *steps, **fields):
        return self.finish(self.submit(*steps, **fields))

    def events(self, session, after=0):
        status, feed = self.relay.request('GET', f'/v1/workflows/events?sessionId={session}&after={after}')
        self.assertEqual(status, 200, feed)
        return feed['events']


class Order(WorkflowCase):
    def test_independent_steps_run_at_the_same_time_and_a_dependent_one_after_them(self):
        left, right = self.folder / 'left', self.folder / 'right'
        view, steps = self.run_steps(step('left', 'meet', f'{left} {right}'), step('right', 'meet', f'{right} {left}'),
                                     step('after', needs=['left', 'right']))
        self.assertEqual(view['status'], 'completed')
        for name in ('left', 'right'):
            self.assertLessEqual(steps[name]['startedAt'], steps[name]['finishedAt'])
            self.assertLessEqual(steps[name]['finishedAt'], steps['after']['startedAt'])
        sessions = {task['sessionId'] for task in self.relay.request('GET', '/v1/tasks')[1]['tasks']}
        self.assertEqual(sessions, {view['sessionId']})

    def test_a_step_that_needs_any_branch_runs_with_what_finished_and_names_what_did_not(self):
        gate = self.folder / 'gate'
        fields = '{{good}} <{{late.output}}> <{{stopped.output}}> <{{skipped.output}}> <{{open.output}}>'
        run = self.submit(
            step('good', text='ok'), step('late', 'sleep', timeoutMs=300), step('stopped', 'sleep'),
            step('open', 'wait', str(gate)), step('bad', text='BLOCKED', failIfOutputMatches='^BLOCKED'),
            step('skipped', needs=['bad', 'open']), step('none', needs=['bad', 'late'], needsPolicy='any'),
            step('pick', text=fields, needs=['good', 'late', 'stopped', 'skipped'], needsPolicy='any'),
            step('last', text='{{pick}} + <{{late.output}}>', needs=['pick'], needsPolicy='all'))
        _, steps = self.until(run, lambda view, steps: steps['stopped']['status'] == 'running')
        self.relay.request('DELETE', f"/v1/tasks/{steps['stopped']['taskIds'][0]}")
        _, steps = self.until(run, lambda view, steps: steps['last']['status'] in ENDED)
        picked = ('ok <[late did not complete: status=failed error=Agent exceeded 300 ms]> '
                  '<[stopped did not complete: status=cancelled error=task_cancelled]> '
                  '<[skipped did not complete: status=skipped error=dependency_not_completed]> <>')
        self.assertEqual((steps['open']['status'], steps['pick']['output']), ('running', picked))
        self.assertEqual(steps['last']['output'], picked + ' + <>')
        self.assertEqual((steps['none']['status'], steps['none']['error'], steps['none']['taskIds']),
                         ('skipped', 'dependency_not_completed', []))
        gate.touch()
        self.assertEqual(self.finish(run)[0]['status'], 'cancelled')


class Loops(WorkflowCase):
    def test_repeat_runs_a_step_until_its_output_matches_and_fails_at_the_limit(self):
        for limit, expected in ((3, ('completed', 2, 'round 2', None)), (1, ('failed', 1, 'round 1', 'repeat_limit_reached'))):
            with self.subTest(limit=limit):
                self.runs.write_text('')
                _, steps = self.run_steps(step('check', 'count', repeat={'max': limit, 'untilOutputMatches': 'round 2'}))
                check = steps['check']
                self.assertEqual((check['status'], check['attempts'], check['output'], check.get('error')), expected)

    def test_retries_stop_at_the_first_success_and_each_attempt_has_its_own_times(self):
        _, steps = self.run_steps(step('work', 'flaky', retries=3))
        work = steps['work']
        self.assertEqual((work['status'], work['attempts'], work['output']), ('completed', 2, 'recovered'))
        first, second = work['attemptTimes']
        self.assertEqual(sorted([first['startedAt'], first['finishedAt'], second['startedAt'], second['finishedAt']]),
                         [first['startedAt'], first['finishedAt'], second['startedAt'], second['finishedAt']])

    def test_an_attempt_that_is_refused_counts_no_attempt(self):
        _, steps = self.run_steps(step('work', readOnly=True), step('after', needs=['work']))
        self.assertEqual((steps['work']['status'], steps['work']['attempts'], steps['work']['attemptTimes']), ('failed', 0, []))
        self.assertTrue(steps['work']['error'].startswith('read_only_unsupported'), steps['work'])
        self.assertIsNotNone(steps['work']['finishedAt'])
        self.assertEqual((steps['after']['status'], steps['after']['startedAt']), ('skipped', None))


class Failures(WorkflowCase):
    def test_an_output_that_matches_the_fail_pattern_fails_the_step_and_skips_what_needs_it(self):
        blocked = {'failIfOutputMatches': '^BLOCKED'}
        _, steps = self.run_steps(
            step('bad', text='BLOCKED: no socket', **blocked), step('ship', needs=['bad']),
            step('fine', text='DONE, not BLOCKED', **blocked),
            step('fan', text='{{item}}', foreach=['BLOCKED', 'ok'], **blocked), step('collect', needs=['fan']),
            step('plain', text='{{item}}', foreach=['two', 'one'], failIfOutputMatches=r'^\['),
            step('use', text='got {{plain}}', needs=['plain']))
        self.assertEqual({name: entry['status'] for name, entry in steps.items()}, {
            'bad': 'failed', 'ship': 'skipped', 'fine': 'completed', 'fan': 'failed', 'collect': 'skipped',
            'plain': 'completed', 'use': 'completed'})
        for name, output in (('bad', 'BLOCKED: no socket'), ('fan', '["BLOCKED","ok"]')):
            self.assertEqual((steps[name]['error'], steps[name]['output']), ('output_matched_fail_pattern', output))
        self.assertEqual(steps['use']['output'], 'got ["two","one"]')

    def test_a_failed_step_keeps_what_it_printed_and_shows_the_last_lines_as_the_cause(self):
        view, steps = self.run_steps(step('one', 'noisy', 'bad'), step('fan', 'noisy', '{{item}}', foreach=['good', 'bad']))
        for name, output in (('one', 'partial bad'), ('fan', '["partial good","partial bad"]')):
            with self.subTest(step=name):
                failed = steps[name]
                self.assertEqual((failed['status'], failed['output']), ('failed', output))
                self.assertTrue(failed['error'].startswith('banner 3\nbanner 4\nERROR: no space left xxx'), failed['error'])
                self.assertTrue(failed['error'].endswith('\npartial bad'))
                self.assertLess(len(failed['error']), 400)
                self.assertTrue(failed['errorDetail'].startswith('banner 0\n'))
                self.assertGreater(len(failed['errorDetail']), 9000)
        self.assertLess(len(view['error']), 500)

    def test_a_cause_is_called_agent_quota_only_when_the_task_error_reports_a_limit(self):
        limited = ['HTTP 429 too many requests', 'HTTP/1.1 429', 'status:429', 'Usage limit', 'rate-limit', 'quota reached',
                   'quota exceeded\ntrace 1\ntrace 2\ntrace 3\ntrace 4']
        other = ['src/app.py:429:1: E501 line too long', 'Editing quota and rate-limiter docs']
        view, steps = self.run_steps(
            *(step(f'limited{number}', 'complain', text) for number, text in enumerate(limited)),
            *(step(f'other{number}', 'complain', text) for number, text in enumerate(other)),
            step('printed', 'noisy', '429 too many requests'), step('late', 'stall', '429 too many requests', timeoutMs=2000))
        named = {name for name, entry in steps.items() if entry['error'].startswith('agent_quota: ')}
        self.assertEqual(named, {*(f'limited{number}' for number in range(len(limited))), 'late'})
        self.assertEqual(steps['limited6']['error'], 'agent_quota: trace 2\ntrace 3\ntrace 4')
        self.assertEqual((steps['late']['error'], steps['late']['errorDetail']),
                         ('agent_quota: Agent exceeded 2000 ms', 'Agent exceeded 2000 ms\n429 too many requests'))
        self.assertEqual(view['error'], 'step limited0 failed: agent_quota: HTTP 429 too many requests')


class Reading(WorkflowCase):
    def test_a_run_can_be_read_in_short_or_one_step_at_a_time(self):
        long = 'first line\n' + 'x' * 3000
        run = self.submit(step('one', text=long), step('wide', text='y' * 201), step('two', needs=['one']))
        self.finish(run)
        short = self.view(run, '?view=summary&waitMs=8000')
        self.assertLess(len(json.dumps(short)), 3000)
        self.assertEqual([(entry['firstLine'], entry['outputChars'], 'output' in entry) for entry in short['steps']],
                         [('first line', len(long), False), ('y' * 199 + '…', 201, False), ('x', 1, False)])
        only = self.view(run, '?step=one')['steps']
        self.assertEqual([(entry['id'], entry['output']) for entry in only], [('one', long)])

    def test_an_unknown_step_is_refused_before_a_long_wait(self):
        run = self.submit(step('slow', 'sleep'))
        started = time.monotonic()
        status, answer = self.relay.request('GET', f'/v1/workflows/{run}?step=absent&waitMs=8000')
        self.assertEqual((status, answer['error']), (404, 'not_found'))
        self.assertLess(time.monotonic() - started, 4)


class Resuming(WorkflowCase):
    def resume(self, run, body=None):
        return self.relay.request('POST', f'/v1/workflows/{run}/resume', body)

    def test_a_run_that_a_crash_stopped_goes_on_with_the_lost_steps_only(self):
        gate = self.folder / 'gate'
        spec = {'requestId': 'once', 'sessionId': 'night', 'steps': [
            step('first', 'count', 'first'), step('second', 'wait', str(gate), needs=['first']),
            step('third', 'count', 'third', needs=['second'])]}
        run = self.submit(*spec['steps'], requestId='once', sessionId='night')
        _, before = self.until(run, lambda view, steps: steps['second']['status'] == 'running')
        self.relay.kill()
        self.relay.start()
        view, steps = self.finish(run)
        self.assertEqual((view['status'], view['error'], steps['third']['status']), ('failed', 'relay_restarted', 'pending'))
        self.assertEqual(self.resume(run, '[]')[0], 202)
        gate.touch()
        view, steps = self.finish(run)
        self.assertEqual((view['status'], steps['second']['output']), ('completed', 'released'))
        self.assertEqual(self.runs.read_text().split(), ['first', 'third'])
        for field in ('output', 'attempts', 'startedAt', 'finishedAt', 'attemptTimes', 'taskIds'):
            self.assertEqual(steps['first'][field], before['first'][field], field)
        self.assertNotIn('first', [event['stepId'] for event in self.events('night')])
        status, replay = self.relay.request('POST', '/v1/workflows', spec)
        self.assertEqual((status, replay['id']), (200, run))

    def test_a_resumed_run_tells_only_what_is_new(self):
        run = self.submit(step('kept'), step('retry', 'flaky', needs=['kept']), sessionId='feed')
        self.assertEqual(self.finish(run)[0]['status'], 'failed')
        told = self.events('feed')
        self.assertIn(('kept', 'completed'), [(event['stepId'], event['newStatus']) for event in told])
        self.assertEqual(self.resume(run)[0], 202)
        self.assertEqual(self.finish(run)[0]['status'], 'completed')
        new = self.events('feed', told[-1]['seq'])
        self.assertNotIn('kept', [event['stepId'] for event in new])
        self.assertEqual([event['newStatus'] for event in new if event['stepId'] == 'retry'][-1], 'completed')
        self.assertEqual(self.resume(run)[1]['status'], 'completed')
        self.assertEqual(self.events('feed', new[-1]['seq']), [])
        self.assertEqual(self.resume('wf-' + '0' * 32)[0], 404)


class Capacity(WorkflowCase):
    def test_the_relay_holds_a_hundred_unfinished_runs_and_a_replay_still_answers(self):
        failed = self.submit(step('work', 'flaky'))
        self.finish(failed)
        runs = [self.submit(step('slow', 'sleep'), requestId=str(number)) for number in range(100)]
        full = (503, {'error': 'workflow_capacity_reached'})
        self.assertEqual(self.relay.request('POST', '/v1/workflows', {'steps': [step('more')]}), full)
        self.assertEqual(self.relay.request('POST', f'/v1/workflows/{failed}/resume'), full)
        status, replay = self.relay.request('POST', '/v1/workflows', {'steps': [step('slow', 'sleep')], 'requestId': '7'})
        self.assertEqual((status, replay['id']), (200, runs[7]))
        self.relay.request('DELETE', f'/v1/workflows/{runs[0]}')
        self.assertEqual(self.finish(runs[0])[0]['status'], 'cancelled')
        self.submit(step('more'))


if __name__ == '__main__':
    unittest.main()
