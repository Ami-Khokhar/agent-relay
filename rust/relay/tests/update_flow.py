#!/usr/bin/env python3
"""The update flow as the owner, workers and running tasks see it (#721, #722)."""
import contextlib
import json
import os
from pathlib import Path
import pty
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
# Imported as modules so that running this file does not run their tests again.
import native_update  # noqa: E402
import release_rehearsal  # noqa: E402
import release_updates  # noqa: E402
from doorway_dispatch import BINARY  # noqa: E402

T0 = release_updates.T0

# A task that stays running until the file named by its input exists. It also ends with that
# file's folder, so that a failed test leaves no process behind.
GATE = '''import os, sys, time
release = sys.argv[-1]
print('first half', flush=True)
while not os.path.exists(release) and os.path.isdir(os.path.dirname(release)):
    time.sleep(0.02)
print('second half')
'''


def run_on_terminal(command, env, typed=b'', stdout_pipe=False):
    """Run with stdin and stderr on a terminal; return (exit code, terminal bytes, stdout)."""
    master, slave = pty.openpty()
    proc = subprocess.Popen(command, env=env, stdin=slave, stderr=slave,
                            stdout=subprocess.PIPE if stdout_pipe else slave)
    os.close(slave)
    terminal = b''
    try:
        if typed:
            os.write(master, typed)
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            chunk = release_updates.read_pty(master)
            if chunk == b'':
                break
            terminal += chunk or b''
        stdout = proc.communicate(timeout=10)[0] or b''
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
        os.close(master)
    return proc.returncode, terminal, stdout


class UpdateFlow(unittest.TestCase):
    def feed_fixture(self):
        fx = release_updates.ReleaseUpdates()
        fx.setUp()
        self.addCleanup(fx.tearDown)
        return fx

    def test_worker_and_team_tokens_cannot_decide_an_update(self):
        fx = self.feed_fixture()
        fx.check()
        notice = fx.updates()['pending'][0]
        store = fx.state_home / 'agent-relay/release-notices.sqlite3'

        def stored():
            with contextlib.closing(sqlite3.connect(store)) as db:
                return list(db.iterdump())

        where = ['--installation', str(fx.install)]
        which = ['--identity-digest', notice['identityDigest'], *where]
        commands = [['approve-release', *which],
                    *[['notice', '--action', action, *which] for action in ('snooze', 'skip', 'cancel')],
                    ['updates-disable', *where], ['updates-enable', *where]]
        # What the owner would type: a command that got past the gate would record consent.
        answers = f'{notice["version"]}\n{notice["commit"]}\napprove\n'.encode()
        for token in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN'):
            for command in commands:
                with self.subTest(token=token, command=command[:3]):
                    if command[0] == 'updates-enable':
                        fx.cli('release', 'updates-disable', *where)
                    before = stored()
                    code, terminal, _ = run_on_terminal(
                        [str(BINARY), 'release', *command], fx.env(**{token: 'fixture'}),
                        typed=answers if command[0] == 'approve-release' else b'')
                    self.assertNotEqual(code, 0, terminal)
                    self.assertIn(b'available only to the relay owner', terminal)
                    self.assertEqual(stored(), before)
                    if command[0] == 'updates-enable':
                        fx.cli('release', 'updates-enable', *where)

    def test_a_pending_release_changes_no_mcp_pipe_or_json_output(self):
        fx = self.feed_fixture()
        (fx.feed / 'releases.json').write_text('[]')
        registry = fx.root / 'agents.json'
        registry.write_text(json.dumps({'agents': [{'id': 'echo', 'type': 'command', 'command': '/bin/echo'}]}))
        port = native_update.free_port()
        env = fx.env(AGENT_RELAY_TOKEN='fixture-owner-token', AGENT_RELAY_PORT=str(port),
                     AGENT_RELAY_URL=f'http://127.0.0.1:{port}', AGENT_RELAY_AGENTS_FILE=str(registry),
                     AGENT_RELAY_STATE_DIR=str(fx.root / 'service-state'))
        daemon = subprocess.Popen([str(BINARY), 'serve'], env=env,
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

        def stop():
            daemon.terminate()
            daemon.wait(timeout=10)

        self.addCleanup(stop)
        requests = ''.join(json.dumps({'jsonrpc': '2.0', 'id': i, 'method': method, 'params': params}) + '\n'
                           for i, (method, params) in enumerate([
                               ('initialize', {'protocolVersion': '2025-06-18', 'capabilities': {}}),
                               ('tools/list', {}),
                               ('tools/call', {'name': 'list_agents', 'arguments': {}})], 1))

        def piped(*args, stdin=''):
            r = subprocess.run([str(BINARY), *args], env=env, input=stdin.encode(),
                               capture_output=True, timeout=30)
            self.assertEqual(r.returncode, 0, r.stderr)
            return r.stdout, r.stderr

        def outputs():
            code, terminal, stdout = run_on_terminal(
                [str(BINARY), 'status', '--json'], env, stdout_pipe=True)
            self.assertEqual(code, 0, terminal)
            return {'mcp': piped('mcp', stdin=requests),
                    'status': piped('status'),
                    'sessions': piped('sessions', 'list'),
                    'status --json': piped('status', '--json'),
                    'status --json at a terminal': (stdout, terminal)}

        deadline = time.monotonic() + 10
        while subprocess.run([str(BINARY), 'sessions', 'list'], env=env,
                             capture_output=True, timeout=30).returncode:
            self.assertLess(time.monotonic(), deadline, 'relay did not start')
            time.sleep(0.05)
        without = outputs()
        self.assertEqual(len(without['mcp'][0].splitlines()), 3)

        fx.set_feed(version='1.3.0', sequence=13, severity='routine', category='feature',
                    affected=[], now=T0)
        fx.cli('release', 'updates', '--check', '--json')
        listing = json.loads(fx.cli('release', 'updates', '--json').stdout)
        self.assertEqual([n['version'] for n in listing['pending']], ['1.3.0'])
        for name, output in outputs().items():
            with self.subTest(output=name):
                self.assertEqual(output, without[name])
        # The notice was due all along: a person at a terminal does get it.
        code, terminal, _ = run_on_terminal([str(BINARY), 'status'], env)
        self.assertEqual(code, 0, terminal)
        self.assertIn(b'Update available: 1.3.0', terminal)

    def approved_update(self):
        """An installed relay with a slow agent and an owner-approved release 1.2.3."""
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name).resolve()
        current = native_update.DEFAULT_BINARY.read_bytes()
        fixture = native_update.NativeFixture(self, root, current, current + b'\n# update flow candidate\n')
        self.addCleanup(fixture.cleanup)
        gate = root / 'gate.py'
        gate.write_text(GATE)
        native_update.write_private(fixture.agents, json.dumps({'agents': [
            {'id': 'echo', 'type': 'command', 'command': '/bin/echo'},
            {'id': 'gated', 'type': 'command', 'command': sys.executable, 'args': [str(gate)]}]}))
        fixture.install()
        fixture.wait_ready()
        rehearsal = release_rehearsal.ReleaseRehearsal()
        rehearsal.publish_native_candidate(fixture, '1.2.3', 50)
        rehearsal.approve_signed_candidate(fixture, '1.2.3')
        return fixture

    def start_gated_task(self, fixture):
        release = fixture.root / 'release-task'
        status, task = fixture.request('POST', '/v1/tasks', {'agentId': 'gated', 'input': str(release)})
        self.assertIn(status, (200, 202), task)
        return task['id'], release

    def task(self, fixture, task_id):
        return fixture.request('GET', '/v1/tasks/' + task_id)[1]

    def start_waiting_prepare(self, fixture):
        """Start prepare-native and return it once it has been waiting on the busy relay."""
        prepare = subprocess.Popen(
            [str(fixture.installed), *fixture.prepare_args('v1.2.3'), '--wait-seconds', '60'],
            env=fixture.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)

        def stop():
            if prepare.poll() is None:
                prepare.kill()
            prepare.communicate(timeout=10)

        self.addCleanup(stop)
        deadline = time.monotonic() + 20
        while not (fixture.update_dir / 'acquisition-intent.json').exists():
            self.assertIsNone(prepare.poll(), 'prepare did not wait for the running task')
            self.assertLess(time.monotonic(), deadline, 'prepare never started waiting')
            time.sleep(0.02)
        with self.assertRaises(subprocess.TimeoutExpired, msg='prepare did not wait for the running task'):
            prepare.wait(timeout=1)
        self.assertFalse((fixture.update_dir / 'transaction.json').exists())
        return prepare

    def finish_prepare(self, prepare):
        stdout, stderr = prepare.communicate(timeout=60)
        self.assertEqual(prepare.returncode, 0, stdout + stderr)
        return ['release', 'apply-native', '--transaction-id', json.loads(stdout)['transactionId'],
                '--wait-seconds', '10']

    def apply_update(self, fixture, apply):
        self.assertEqual(json.loads(fixture.cli(*apply).stdout)['phase'], 'activated')
        fixture.wait_ready(fixture.target_commit)

    def test_an_update_waits_for_the_running_task_then_applies_once(self):
        fixture = self.approved_update()
        task_id, release = self.start_gated_task(fixture)
        prepare = self.start_waiting_prepare(fixture)
        self.assertEqual(self.task(fixture, task_id)['status'], 'running')

        def restarts():
            return sum(a[:2] == ['--user', 'restart'] or a[:1] == ['kickstart'] for a in fixture.manager_log)

        before = restarts()
        release.touch()
        apply = self.finish_prepare(prepare)
        # Task results live in memory, so read them from the relay the update will replace.
        task = self.task(fixture, task_id)
        self.assertEqual((task['status'], task['output'].splitlines()),
                         ('completed', ['first half', 'second half']), task)
        self.apply_update(fixture, apply)
        self.assertEqual(restarts() - before, 1)
        self.assertEqual(fixture.installed.read_bytes(), fixture.candidate_bytes)
        again = fixture.cli(*apply, check=None)
        self.assertNotEqual(again.returncode, 0, again.stdout)
        self.assertEqual(restarts() - before, 1)

    def test_a_task_that_outlasts_the_wait_defers_the_update_and_keeps_running(self):
        fixture = self.approved_update()
        task_id, release = self.start_gated_task(fixture)
        deferred = fixture.cli(*fixture.prepare_args('v1.2.3'), '--wait-seconds', '2', check=None)
        self.assertNotEqual(deferred.returncode, 0, deferred.stdout)
        self.assertIn('deferred', deferred.stderr)
        self.assertEqual(self.task(fixture, task_id)['status'], 'running')
        fixture.submit('new work after the deferral')
        self.assertEqual(fixture.installed.read_bytes(), fixture.installed_bytes)
        release.touch()
        deadline = time.monotonic() + 8
        while self.task(fixture, task_id)['status'] == 'running' and time.monotonic() < deadline:
            time.sleep(0.05)
        self.assertEqual(self.task(fixture, task_id)['status'], 'completed')

    def test_outcomes_survive_an_update_restart_and_acknowledged_ones_stay_gone(self):
        fixture = self.approved_update()
        acked, unread, later = (fixture.submit(text) for text in ('acked', 'unread', 'later'))

        def pending(query=''):
            status, body = fixture.request('GET', '/v1/outcomes/pending' + query)
            self.assertEqual(status, 200, body)
            return [row['taskId'] for row in body['outcomes']], body['nextCursor']

        def ack(task_id):
            status, body = fixture.request('POST', '/v1/outcomes/ack', {'eventId': 'task-outcome:' + task_id})
            self.assertEqual(status, 200, body)

        ack(acked)
        first_page, cursor = pending('?limit=1')
        self.assertEqual(first_page, [unread])
        running, release = self.start_gated_task(fixture)
        prepare = self.start_waiting_prepare(fixture)
        # From here until the new relay answers, nothing asks for outcomes.
        release.touch()
        self.apply_update(fixture, self.finish_prepare(prepare))

        self.assertEqual(pending()[0], [unread, later, running])
        self.assertEqual(pending('?cursor=' + cursor)[0], [later, running])
        ack(unread)
        ack(running)
        self.assertEqual(pending()[0], [later])
        self.assertEqual(pending('?cursor=' + cursor)[0], [later])
        ack(later)
        fixture.start_active()
        fixture.wait_ready(fixture.target_commit)
        self.assertEqual(pending()[0], [])
        self.assertEqual(pending('?cursor=' + cursor)[0], [])
        # The unfiltered history lists every outcome, acknowledged or not, once each.
        status, history = fixture.request('GET', '/v1/outcomes')
        self.assertEqual(status, 200, history)
        self.assertEqual([row['taskId'] for row in history['outcomes']], [acked, unread, later, running])


if __name__ == '__main__':
    unittest.main(verbosity=2)
