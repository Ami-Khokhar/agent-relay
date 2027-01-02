from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import threading
import time
import unittest

from helper import BINARY, PYTHON, Relay, free_port, send_json, start_http_server, stop_http_server

LARGE_INPUT = 'x' * 300_000
SLEEP = 'import time; time.sleep(30)'
FAMILY = ('import os, subprocess, sys, time\n'
          'child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])\n'
          'path = sys.argv[-1] if sys.argv[1:] else os.environ["FAMILY"]\n'
          'open(path + ".new", "w").write(f"{os.getpid()} {child.pid}")\n'
          'os.rename(path + ".new", path)\n'
          'time.sleep(30)\n')


def python(name, script, **agent):
    return {'id': name, 'command': PYTHON, 'args': ['-c', script], **agent}


def wait_until(condition, timeout=10):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if condition():
            return True
        time.sleep(.02)
    return False


def runs(pid):
    state = subprocess.run(['/bin/ps', '-o', 'stat=', '-p', str(pid)], capture_output=True, text=True).stdout.strip()
    return bool(state) and not state.startswith('Z')


class RelayCase(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name).resolve()

    def start(self, agents, **env):
        relay = Relay(agents, env=env)
        self.addCleanup(relay.close)
        return relay

    def family(self, name='family'):
        path = self.folder / name
        self.assertTrue(wait_until(path.exists), name)
        return [int(pid) for pid in path.read_text().split()]

    def assert_stopped(self, pids):
        self.assertTrue(wait_until(lambda: not any(map(runs, pids)), 3), pids)

    def active(self, relay):
        return relay.request('GET', '/v1/status')[1]['active']


class RunningOutOfTime(RelayCase):
    def test_a_late_worker_keeps_its_last_output_and_says_how_long_it_ran(self):
        talk = ('import sys, time\nprint("half done", flush=True)\nprint("waiting for the lock", file=sys.stderr, '
                'flush=True)\ntime.sleep(30)')
        relay = self.start([python('command', talk), python('stdio', talk, type='stdio')])
        for agent in ('command', 'stdio'):
            with self.subTest(agent=agent):
                task = relay.run_task(agentId=agent, input='x', timeoutMs=700)
                self.assertEqual((task['status'], task['output'], task['outputTruncated']),
                                 ('timed_out', 'half done', False))
                self.assertEqual(task['error'], 'Agent exceeded 700 ms\nhalf done\nwaiting for the lock')

    def test_the_last_words_survive_an_output_that_is_over_the_limit(self):
        relay = self.start(python('chatty', 'import time\nprint("FIRST" + "x" * (2 << 20) + "LAST", flush=True)\n'
                                            'time.sleep(30)'))
        task = relay.run_task(agentId='chatty', input='x', timeoutMs=1500)
        self.assertEqual((task['status'], task['outputTruncated'], len(task['output'])), ('timed_out', True, 1 << 20))
        self.assertTrue(task['output'].startswith('FIRST'))
        self.assertTrue(task['error'].endswith('xLAST'))
        self.assertLess(len(task['error']), 5000)

    def test_the_deadline_holds_while_a_worker_does_not_read_its_input(self):
        relay = self.start(python('deaf', SLEEP, type='stdio'))
        started = time.monotonic()
        task = relay.run_task(agentId='deaf', input=LARGE_INPUT, timeoutMs=300)
        self.assertEqual(task['status'], 'timed_out', task)
        self.assertLess(time.monotonic() - started, 5)


class StoppingTheRelay(RelayCase):
    def test_a_stopped_relay_leaves_no_worker_behind_and_reports_the_lost_work(self):
        for number in (signal.SIGTERM, signal.SIGINT):
            with self.subTest(signal=number.name):
                names = [f'{number.name}-{index}' for index in range(3)]
                relay = self.start(python('parent', FAMILY), AGENT_RELAY_MAX_ACTIVE=2)
                tasks = [relay.submit(agentId='parent', input=str(self.folder / name))[1]['id'] for name in names]
                workers = self.family(names[0]) + self.family(names[1])
                relay.proc.send_signal(number)
                self.assertEqual(relay.proc.wait(10), -number)
                self.assert_stopped(workers)
                self.assertFalse((self.folder / names[2]).exists())
                relay.write_registry(python('parent', 'print(1)'))
                relay.start()
                history = relay.request('GET', '/v1/history/tasks')[1]['tasks']
                self.assertEqual({task['id']: task['status'] for task in history}, dict.fromkeys(tasks, 'interrupted'))

    def test_a_relay_that_is_stopped_right_after_a_submission_leaves_no_worker_behind(self):
        relay = self.start(python('parent', FAMILY), AGENT_RELAY_MAX_ACTIVE=4)
        for index in range(4):
            relay.submit(agentId='parent', input=str(self.folder / str(index)))
        relay.proc.terminate()
        relay.proc.wait(10)
        time.sleep(.5)
        started = [self.family(path.name) for path in self.folder.iterdir() if path.suffix != '.new']
        self.assertEqual([pid for pids in started for pid in pids if runs(pid)], [])


class Cancelling(RelayCase):
    def test_cancel_stops_everything_the_worker_started(self):
        ignore = 'import signal\nsignal.signal(signal.SIGTERM, signal.SIG_IGN)\n'
        relay = self.start(python('parent', ignore + FAMILY))
        task = relay.submit(agentId='parent', input=str(self.folder / 'family'))[1]['id']
        workers = self.family()
        status, cancelled = relay.request('DELETE', f'/v1/tasks/{task}')
        self.assertEqual((status, cancelled['status'], cancelled['cancellation']), (200, 'cancelled', 'process_signal'))
        self.assert_stopped(workers)
        self.assertTrue(wait_until(lambda: self.active(relay) == 0))

    def test_cancelling_a_worker_that_does_not_read_frees_its_place_for_the_next_task(self):
        relay = self.start([python('deaf', SLEEP, type='stdio'), python('quick', 'print("next")')],
                           AGENT_RELAY_MAX_ACTIVE=1)
        blocked = relay.submit(agentId='deaf', input=LARGE_INPUT)[1]['id']
        self.assertTrue(wait_until(lambda: self.active(relay) == 1))
        waiting = relay.submit(agentId='quick', input='x')[1]
        self.assertEqual(waiting['status'], 'queued')
        relay.request('DELETE', f'/v1/tasks/{blocked}')
        self.assertEqual(relay.wait_task(waiting['id'])['output'], 'next')

    def test_a_queued_task_that_is_cancelled_never_starts(self):
        relay = self.start([python('slow', SLEEP), python('parent', FAMILY)], AGENT_RELAY_MAX_ACTIVE=1)
        slow = relay.submit(agentId='slow', input='x')[1]['id']
        queued = relay.submit(agentId='parent', input=str(self.folder / 'family'))[1]['id']
        self.assertEqual(relay.request('DELETE', f'/v1/tasks/{queued}')[1]['status'], 'cancelled')
        relay.request('DELETE', f'/v1/tasks/{slow}')
        self.assertTrue(wait_until(lambda: self.active(relay) == 0))
        self.assertFalse((self.folder / 'family').exists())

    def test_a_cancelled_request_to_an_http_worker_drops_its_late_answer(self):
        answer = threading.Event()

        def handler(request):
            answer.wait(10)
            send_json(request, 200, {'protocolVersion': 'relay.adapter/v1', 'status': 'completed', 'output': 'late'})
        server, port = start_http_server(handler)
        self.addCleanup(stop_http_server, server)
        relay = self.start({'id': 'web', 'type': 'http', 'url': f'http://127.0.0.1:{port}'})
        task = relay.submit(agentId='web', input='x')[1]['id']
        self.assertTrue(wait_until(lambda: relay.request('GET', f'/v1/tasks/{task}')[1]['status'] == 'running'))
        cancelled = relay.request('DELETE', f'/v1/tasks/{task}')[1]
        answer.set()
        self.assertEqual((cancelled['status'], cancelled['cancellation']), ('cancelled', 'request_only'))
        time.sleep(.2)
        final = relay.request('GET', f'/v1/tasks/{task}')[1]
        self.assertEqual((final['status'], final.get('output')), ('cancelled', None))


class DetachedChildren(RelayCase):
    def test_a_detached_child_that_keeps_a_pipe_open_does_not_hold_the_task(self):
        leave = ('import subprocess, sys\nsubprocess.Popen([sys.executable, "-c", "import time; time.sleep(4)"], '
                 'start_new_session=True)\nprint("done")')
        relay = self.start([python('output', leave), python('input', leave, type='stdio')])
        started = time.monotonic()
        self.assertEqual(relay.run_task(agentId='output', input='x')['output'], 'done')
        self.assertEqual(relay.run_task(agentId='input', input=LARGE_INPUT)['status'], 'failed')
        self.assertLess(time.monotonic() - started, 3)


class BadAnswers(RelayCase):
    def test_a_stdio_worker_that_breaks_the_protocol_fails_with_the_reason(self):
        failure = """print('{"protocolVersion": "relay.adapter/v1", "status": "failed"%s}')"""
        cases = {
            'reported': (failure % ', "error": "no disk"', 'no disk'),
            'silent': (failure % '', 'invalid relay.adapter/v1 response'),
            'garbage': ('print("not json")', 'invalid JSON'),
            'early': ('pass', 'invalid JSON'),
            'huge': ('print("x" * (2 << 20))', 'exceeded output limit'),
            'crash': ('raise SystemExit("broken on purpose")', 'broken on purpose')}
        relay = self.start([python(name, 'import sys\nsys.stdin.read()\n' + script, type='stdio')
                            for name, (script, _) in cases.items()])
        for name, (_, reason) in cases.items():
            with self.subTest(worker=name):
                task = relay.run_task(agentId=name, input='work')
                self.assertEqual(task['status'], 'failed', task)
                self.assertIn(reason, task['error'])

    def test_a_command_worker_that_prints_over_the_limit_is_cut_and_marked(self):
        relay = self.start(python('chatty', 'print("x" * (2 << 20))'))
        task = relay.run_task(agentId='chatty', input='x')
        self.assertEqual((task['status'], len(task['output']), task['outputTruncated']), ('completed', 1 << 20, True))

    def test_events_that_somebody_publishes_never_block_the_end_of_a_task(self):
        relay = self.start(python('quick', 'print("done")'))
        publish = {'kind': 'custom.note', 'scopeKind': 'task', 'scopeId': 'x', 'payload': {}}
        with ThreadPoolExecutor(12) as pool:
            events = [pool.submit(relay.request, 'POST', '/v1/events', publish) for _ in range(300)]
            tasks = [pool.submit(relay.run_task, agentId='quick', input='x') for _ in range(40)]
            self.assertEqual({task.result(60)['status'] for task in tasks}, {'completed'})
            self.assertLess(max(event.result(60)[0] for event in events), 300)

    def test_a_worker_that_reports_much_progress_keeps_its_answer(self):
        talk = 'import sys\nprint("x" * (2 << 20), file=sys.stderr, flush=True)\nprint("THE ANSWER")'
        relay = self.start(python('chatty', talk))
        task = relay.run_task(agentId='chatty', input='x')
        self.assertEqual((task['status'], task['output'], task['outputTruncated']), ('completed', 'THE ANSWER', False))

    def test_an_http_worker_cannot_redirect_hang_or_flood_the_relay(self):
        stop, redirected = threading.Event(), []
        self.addCleanup(stop.set)

        def drip(request, data):
            for byte in data:
                request.wfile.write(bytes([byte]))
                request.wfile.flush()
                if stop.wait(.1):
                    return

        def handler(request):
            request.rfile.read(int(request.headers.get('Content-Length') or 0))
            path = request.path.strip('/')
            try:
                if path == 'target':
                    redirected.append(dict(request.headers))
                    send_json(request, 200, {})
                elif path == 'redirect':
                    request.send_response(307)
                    request.send_header('Location', '/target')
                    request.send_header('Content-Length', '0')
                    request.end_headers()
                elif path == 'large':
                    send_json(request, 200, b'"' + b'x' * (2 << 20) + b'"')
                elif path == 'cut':
                    request.send_response(500)
                    request.send_header('Content-Length', '100')
                    request.end_headers()
                    request.wfile.write(b'short')
                    request.close_connection = True
                elif path == 'slow-headers':
                    drip(request, b'HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 1\r\n\r\nx')
                else:
                    request.send_response(500 if path == 'slow-error' else 200)
                    request.end_headers()
                    drip(request, b'x' * 50)
            except OSError:
                pass
        server, port = start_http_server(handler)
        self.addCleanup(stop_http_server, server)
        cases = {'redirect': ('failed', 'redirects are not followed'),
                 'large': ('failed', 'exceeded output limit'),
                 'cut': ('failed', 'response read failed'),
                 'slow-headers': ('timed_out', 'Agent exceeded 600 ms'),
                 'slow-body': ('timed_out', 'Agent exceeded 600 ms'),
                 'slow-error': ('timed_out', 'Agent exceeded 600 ms')}
        relay = self.start([{'id': name, 'type': 'http', 'url': f'http://127.0.0.1:{port}/{name}'} for name in cases])
        for name, (status, reason) in cases.items():
            with self.subTest(worker=name):
                started = time.monotonic()
                task = relay.run_task(agentId=name, input='x', timeoutMs=600 if status == 'timed_out' else 9000)
                self.assertEqual(task['status'], status, task)
                self.assertIn(reason, task['error'])
                self.assertLess(time.monotonic() - started, 4)
        self.assertEqual(redirected, [])


class Submitting(RelayCase):
    def test_a_full_relay_refuses_new_work_and_makes_room_only_from_finished_work(self):
        relay = self.start([python('slow', SLEEP), python('quick', 'print(1)')],
                           AGENT_RELAY_MAX_TASKS=2, AGENT_RELAY_MAX_ACTIVE=2)
        done = relay.run_task(agentId='quick', input='x')['id']
        kept = [relay.submit(agentId='slow', input=text)[1]['id'] for text in ('one', 'two')]
        self.assertEqual(relay.request('GET', f'/v1/tasks/{done}')[0], 404)
        self.assertEqual(relay.submit(agentId='slow', input='three'), (429, {'error': 'queue_full'}))
        self.assertEqual({task['id'] for task in relay.request('GET', '/v1/tasks')[1]['tasks']}, set(kept))

    def test_the_old_name_of_the_limit_on_running_tasks_still_works(self):
        relay = self.start(python('quick', 'print(1)'), A2A_RELAY_MAX_ACTIVE=2)
        self.assertEqual(relay.request('GET', '/healthz')[1]['limits']['maxActive'], 2)

    def test_a_submission_that_cannot_be_stored_is_refused_and_creates_nothing(self):
        relay = self.start([python('echo', 'print(1)'), python('stdio', 'print(1)', type='stdio')],
                           AGENT_RELAY_MAX_WAIT_MS=2000)
        cases = [('{"agentId": "echo", "input": "x", "unsupported": true}', 'unknown_field'),
                 ('{"agentId": "echo", "input": "\\ud800"}', 'invalid_json'),
                 ('{"agentId": "stdio", "input": "\\ud800"}', 'invalid_json'),
                 ('{"agentId": "echo", "input": "x", "cwd": "/tmp/a\\u0000b"}', 'invalid_cwd'),
                 *((json.dumps({'agentId': 'echo', 'input': 'x', 'waitMs': wait}), 'invalid_wait')
                   for wait in (2001, 0, -5, 'soon', 1.5, True)),
                 ('{"agentId": "echo", "input": "x", "timeoutMs": -1}', 'invalid_timeout')]
        for body, code in cases:
            with self.subTest(body=body):
                status, answer = relay.request('POST', '/v1/tasks', body)
                self.assertEqual((status, answer['error']), (400, code))
                if code == 'invalid_wait':
                    self.assertIn('from 1 to 2000', answer['message'])
        self.assertEqual(relay.request('GET', '/v1/tasks')[1]['tasks'], [])
        task = relay.submit(agentId='echo', input='x')[1]['id']
        status, answer = relay.request('GET', f'/v1/tasks/{task}?waitMs=2001')
        self.assertEqual((status, answer['error']), (400, 'invalid_wait'))
        self.assertIn('from 1 to 2000', answer['message'])

    def test_a_wait_says_when_it_ended_before_the_task(self):
        gate = self.folder / 'gate'
        relay = self.start(python('slow', 'import os, sys, time\nwhile not os.path.exists(sys.argv[-1]): '
                                          'time.sleep(.02)\nprint("done")'), AGENT_RELAY_MAX_WAIT_MS=5000)
        path = f"/v1/tasks/{relay.submit(agentId='slow', input=str(gate))[1]['id']}"
        status, early = relay.request('GET', path + '?waitMs=200')
        self.assertEqual((status, early['waitExpired'], early['waitedMs']), (200, True, 200))
        self.assertIn('wait_task again', early['hint'])
        self.assertNotIn('waitExpired', relay.request('GET', path)[1])
        self.assertEqual(relay.request('GET', path + '?waitMs=5001')[0], 400)
        gate.touch()
        status, final = relay.request('GET', path + '?waitMs=5000')
        self.assertEqual((status, final['status'], final['output']), (200, 'completed', 'done'))
        self.assertNotIn('waitExpired', final)


class Starting(RelayCase):
    def refused(self, agents, **env):
        registry = self.folder / 'agents.json'
        registry.write_text(json.dumps({'agents': agents}))
        settings = {'AGENT_RELAY_AGENTS_FILE': registry, 'AGENT_RELAY_STATE_DIR': self.folder / 'state',
                    'AGENT_RELAY_PORT': free_port(), **env}
        result = subprocess.run([str(BINARY), 'serve'], stdin=subprocess.DEVNULL, capture_output=True, text=True,
                                env={**os.environ, **{name: str(value) for name, value in settings.items()}}, timeout=15)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn('panicked', result.stderr)
        self.assertEqual(len(result.stderr.strip().splitlines()), 1, result.stderr)
        return result.stderr

    def test_a_relay_that_cannot_start_says_why_in_one_line(self):
        worker = python('echo', 'print(1)')
        relay = self.start(worker)
        cases = [([worker], {'AGENT_RELAY_PORT': relay.port}, f'a relay already runs at {relay.base}'),
                 ([worker], {'AGENT_RELAY_MAX_WAIT_MS': '0'}, 'AGENT_RELAY_MAX_WAIT_MS must be a positive integer'),
                 ([worker], {'AGENT_RELAY_ADMIT_BELOW': 'hot'}, 'must be one of ok, warn or critical'),
                 ([dict(worker, timeoutMs=5000)], {'AGENT_RELAY_MAX_TIMEOUT_MS': '1000'}, 'timeoutMs exceeds'),
                 ([dict(worker, args='wrong')], {}, 'echo')]
        for agents, env, reason in cases:
            with self.subTest(reason=reason):
                self.assertIn(reason, self.refused(agents, **env))


if __name__ == '__main__':
    unittest.main()
