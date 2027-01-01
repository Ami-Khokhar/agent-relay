"""Each MCP tool and route still answers what the Python service answered, frozen in fixtures/python-answers.json."""
import errno
import json
import os
import queue
import re
import select
import signal
import socket
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path
from urllib.request import urlopen

from helper import (BINARY, PYTHON, ROOT, TOKEN, Artifactd, Relay, assert_python_answer, free_port, send_json,
                    start_http_server, stop_http_server)

MACHINE = {
    'sysctl': """#!/bin/sh
case "$2" in
  vm.memory_pressure) echo 0 ;;
  kern.memorystatus_level) echo 60 ;;
  vm.swapusage) echo "total = 2048.00M  used = 100.00M  free = 1948.00M  (encrypted)" ;;
  *) exit 1 ;;
esac
""",
    'pmset': """#!/bin/sh
echo "Note: No thermal warning level has been recorded"
"""}


class ToolParity(unittest.TestCase):
    """One disposable daemon, driven by its own MCP server."""

    agent = {'id': 'echo', 'command': PYTHON, 'args': ['-c', "print('done')"]}
    relay_env = {}
    maxDiff = None

    def setUp(self):
        self.relay = Relay(self.agent, env=self.relay_env)
        self.addCleanup(self.relay.close)
        self.tmp = Path(self.relay.env['HOME'])
        self.tmp.mkdir(exist_ok=True)

    def rpc(self, method, params=None, env=None):
        env = {**os.environ, 'HOME': str(self.tmp), 'AGENT_RELAY_URL': self.relay.base, 'AGENT_RELAY_TOKEN': TOKEN,
               **(env or {})}
        request = {'jsonrpc': '2.0', 'id': 1, 'method': method, 'params': params or {}}
        done = subprocess.run([str(BINARY), 'mcp'], input=json.dumps(request) + '\n', env=env,
                              capture_output=True, text=True, timeout=30)
        self.assertEqual(done.returncode, 0, done.stderr)
        return json.loads(done.stdout.splitlines()[0])

    def call(self, name, args=None, env=None):
        """(rpc error code, None) or (isError, structuredContent)."""
        reply = self.rpc('tools/call', {'name': name, 'arguments': args or {}}, env)
        if 'error' in reply:
            return reply['error']['code'], None
        result = reply['result']
        value = result.get('structuredContent')
        if value is not None:
            self.assertEqual(json.loads(result['content'][0]['text']), value)
        return bool(result.get('isError')), value

    def listed(self, env=None):
        return {tool['name']: tool for tool in self.rpc('tools/list', env=env)['result']['tools']}

    def assert_same_definitions(self, names):
        actual = self.listed()
        for name in names:
            with self.subTest(tool=name):
                assert_python_answer(self, 'tool ' + name, actual.get(name))

    def assert_refused_to_credentials(self, name, args):
        worker = {'AGENT_RELAY_WORKER_TOKEN': 'synthetic', 'AGENT_RELAY_PARENT_TASK_ID': 'synthetic'}
        team = {'AGENT_RELAY_TEAM_TOKEN': 'synthetic'}
        for env in (worker, team):
            with self.subTest(tool=name, env=sorted(env)):
                self.assertNotIn(name, self.listed(env))
        self.assertEqual(self.call(name, args, worker), (-32602, None))


def stable(value):
    """Replace the ids and clocks that two daemons cannot share."""
    text = json.dumps(value, sort_keys=True)
    text = re.sub(r'[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}', 'ID', text)
    text = text.replace('"leaseLeft": 29', '"leaseLeft": 30')
    return json.loads(re.sub(r'\d{4}-\d\d-\d\dT[0-9:.]+Z', 'TIME', text))


class ServerVersion(ToolParity):
    def test_initialize_reports_the_installed_version_like_python(self):
        params = {'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': {'name': 't', 'version': '1'}}
        installed = re.search(r'^version = "([^"]+)"', (ROOT / 'pyproject.toml').read_text(), re.M).group(1)
        self.assertEqual(self.rpc('initialize', params)['result']['serverInfo'],
                         {'name': 'agent-relay', 'version': installed})


class SessionPressureTools(ToolParity):
    NAMES = ('create_session', 'list_sessions', 'rename_session', 'get_pressure')

    def test_definitions_match_python(self):
        self.assert_same_definitions(self.NAMES)

    def test_session_tools_answer_like_python(self):
        seen = [self.call('create_session', {'name': ' First '})]
        first = seen[0][1]['sessionId']
        # Several sessions, so an order other than creation order shows.
        for name in ('second', 'third', 'fourth'):
            time.sleep(.01)  # distinct createdAt stamps
            seen.append(self.call('create_session', {'name': name}))
        seen += [self.call(*case) for case in (
            ('list_sessions', {}),
            ('list_sessions', {'name': 'FIRST'}),
            ('rename_session', {'sessionId': first, 'name': 'renamed'}),
            ('list_sessions', {'name': 'renamed'}),
            ('create_session', {'name': 'x' * 101}),
            ('create_session', {'name': '  '}),
            ('create_session', {}),
            ('create_session', {'name': 'a', 'extra': 1}),
            ('list_sessions', {'name': ''}),
            ('rename_session', {'sessionId': 'unknown', 'name': 'x'}),
            ('rename_session', {'sessionId': 'a/b', 'name': 'x'}),
            ('rename_session', {'sessionId': '..', 'name': 'x'}),
            ('rename_session', {'sessionId': 'x' * 129, 'name': 'x'}),
            ('rename_session', {'sessionId': first}),
        )]
        assert_python_answer(self, 'session tools', stable(seen))

    def test_a_session_id_with_a_dot_is_refused_like_python(self):
        self.assertEqual(self.relay.request('POST', '/v1/sessions/a.b/rename', {'name': 'x'}),
                         (400, {'error': 'invalid_session_id'}))

    def test_pressure_answers_like_python(self):
        probes = {}
        for name, text in MACHINE.items():
            (self.tmp / name).write_text(text)
            (self.tmp / name).chmod(0o755)
            probes['AGENT_RELAY_' + name.upper()] = self.tmp / name
        self.relay.stop()
        self.relay = Relay(self.agent, env=dict(probes, AGENT_RELAY_PRESSURE_GUARD='0'))
        self.addCleanup(self.relay.close)
        assert_python_answer(self, 'pressure', stable(self.call('get_pressure')))
        self.assertEqual(self.call('get_pressure', {'extra': 1}), (-32602, None))

    def test_credentials_are_refused(self):
        for name in self.NAMES:
            self.assert_refused_to_credentials(name, {})
        self.assertEqual(self.call('get_pressure', env={'AGENT_RELAY_TEAM_TOKEN': 'synthetic'}), (-32602, None))


class WorkflowEventTools(ToolParity):
    """The change feed: same events, order, parameters and refusals as the Python service."""

    agent = [ToolParity.agent,
             {'id': 'fail', 'command': PYTHON, 'args': ['-c', 'raise SystemExit(1)']},
             {'id': 'slow', 'command': PYTHON, 'args': ['-c', 'import time; time.sleep(30)']}]

    def run_workflow(self, session, *steps, wait=True):
        steps = [{'id': step[0], 'agentId': step[1], 'input': 'x', **(step[2] if step[2:] else {})}
                 for step in steps]
        args = {'spec': {'sessionId': session, 'steps': steps}}
        if wait:
            args['waitMs'] = 20000
        failed, value = self.call('run_workflow', args)
        self.assertFalse(failed, value)
        return value['id']

    def feed(self, session, **args):
        failed, value = self.call('wait_workflow_events', dict(args, sessionId=session))
        self.assertFalse(failed, value)
        return value

    def feed_until_run_ends(self, session):
        """The whole feed, once it holds the end of every step it started."""
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            events = self.feed(session)['events']
            latest = {event['stepId']: event['newStatus'] for event in events}
            if None in latest and not {'pending', 'running'} & set(latest.values()):
                return events
            time.sleep(.05)
        self.fail('the run never ended')

    def changes(self, events):
        self.assertEqual([event['seq'] for event in events], sorted({event['seq'] for event in events}))
        return [{key: value for key, value in event.items() if key not in ('seq', 'workflowId')}
                for event in events]

    def test_definitions_match_python(self):
        self.assert_same_definitions(['wait_workflow_events'])

    def test_feed_lists_changes_like_python(self):
        run = self.run_workflow('chain', ('a', 'echo'), ('b', 'echo', {'needs': ['a']}))
        events = self.feed('chain')['events']
        self.assertEqual({event['workflowId'] for event in events}, {run})
        after = self.feed('chain', after=events[1]['seq'])['events']
        self.assertEqual(after, events[2:])
        self.assertEqual(self.feed('chain', after=2 ** 63), {'events': []})
        self.run_workflow('broken', ('a', 'fail', {'retries': 1}),
                          ('b', 'echo', {'needs': ['a']}))
        assert_python_answer(self, 'workflow feed', [self.changes(events), self.changes(self.feed('broken')['events'])])

    def test_feed_reports_a_cancelled_run_like_python(self):
        run = self.run_workflow('stop', ('a', 'slow'), ('b', 'echo', {'needs': ['a']}),
                                wait=False)
        first = self.feed('stop', maxWaitMs=10000)['events']
        deadline = time.monotonic() + 10
        while len(self.feed('stop')['events']) < 2 and time.monotonic() < deadline:
            time.sleep(.05)
        self.assertFalse(self.call('cancel_workflow', {'workflowId': run})[0])
        self.assertTrue(first)
        assert_python_answer(self, 'feed of a cancelled workflow', self.changes(self.feed_until_run_ends('stop')))

    def test_wait_blocks_for_the_next_change_and_clamps_like_python(self):
        started = time.monotonic()
        self.assertEqual(self.feed('late', maxWaitMs=600), {'events': []})
        self.assertGreaterEqual(time.monotonic() - started, .6)
        seen = {}
        waiter = threading.Thread(
            target=lambda: seen.update(self.feed('late', maxWaitMs=20000)))
        started = time.monotonic()
        waiter.start()
        time.sleep(.5)
        self.assertTrue(waiter.is_alive())
        self.run_workflow('late', ('a', 'echo'))
        waiter.join(30)
        self.assertTrue(seen['events'])
        self.assertLess(time.monotonic() - started, 18)
        clamped = self.feed('late', maxWaitMs=900000)
        self.assertEqual((clamped['waitMs'], clamped['waitClamped']), (600000, True))

    def test_route_and_tool_refusals_match_python(self):
        paths = ['', '?sessionId=', '?sessionId=' + 'x' * 129, '?sessionId=s&after=-1',
                 '?sessionId=s&after=x', '?sessionId=s&after=', '?sessionId=s&waitMs=0',
                 '?sessionId=s&waitMs=abc', '?sessionId=s&waitMs=600001', '?sessionId=s']
        seen = [self.relay.request('GET', '/v1/workflows/events' + path) for path in paths]
        seen.append(self.relay.request('POST', '/v1/workflows/events', {}))
        seen += [self.call('wait_workflow_events', args) for args in (
            {}, {'sessionId': 'x' * 129}, {'sessionId': 's', 'after': -1},
            {'sessionId': 's', 'after': True}, {'sessionId': 's', 'maxWaitMs': 0},
            {'sessionId': 's', 'extra': 1})]
        assert_python_answer(self, 'workflow feed refusals', seen)

    def test_credentials_are_refused(self):
        self.assert_refused_to_credentials('wait_workflow_events', {'sessionId': 's'})


RELEASE_TAG = 'https://github.com/Ami-Khokhar/agent-relay/releases/tag/'

class UpdateFeedbackTools(ToolParity):
    DRAFT = {'category': 'crash', 'operation': 'delegate', 'system': 'macOS', 'version': '1.2.3',
             'blockedAction': 'Relay dropped the call ~ * + & = # \u00e9 \U0001f600',
             'workaround': 'Ran it again'}

    def setUp(self):
        super().setUp()
        self.feed_dir = self.tmp.resolve() / 'feed'
        self.feed_dir.mkdir(mode=0o700)
        self.feed_env = {'AGENT_RELAY_RELEASE_FEED_DIR': str(self.feed_dir),
                         'AGENT_RELAY_RELEASE_TRUST_FILE': str(self.tmp / 'unused-trust')}

    def release(self, tag, prerelease=False, body='notes'):
        return {'tag_name': tag, 'draft': False, 'prerelease': prerelease,
                'html_url': RELEASE_TAG + tag, 'body': body}

    def test_definitions_match_python(self):
        self.assert_same_definitions(['check_updates', 'prepare_feedback'])

    def test_check_updates_answers_like_python(self):
        seen = []
        for releases in ([], [self.release('v0.0.1')],
                         [self.release('v99.0.0', body='a\u200b\x1b\n' + 'x' * 2100),
                          self.release('v100.0.0-rc.1', True)], 'broken'):
            (self.feed_dir / 'releases.json').write_text('broken{' if releases == 'broken' else json.dumps(releases))
            seen += [self.call('check_updates', args, self.feed_env) for args in (
                {}, {'includePrereleases': True}, {'includePrereleases': 'yes'}, {'extra': 1})]
        installed = self.rpc('initialize')['result']['serverInfo']['version']
        assert_python_answer(self, 'update checks', seen, INSTALLED=installed)

    def test_prepare_feedback_answers_like_python(self):
        cases = [{}, {'extra': 1}, {'category': 'nope'}, {'operation': 'nope'},
                 {'system': 'BeOS'}, {'blockedAction': None}, {'workaround': '   '},
                 {'blockedAction': '  padded  '}, {'blockedAction': 'x' * 250},
                 {'blockedAction': '\U0001f600' * 250}, {'blockedAction': 'x' * 251},
                 {'workaround': 'tab\there'}, {'workaround': 'bidi\u202eflip'}, {'category': 7},
                 {'category': 'incorrect_behavior'}]
        cases += [{'version': v} for v in ('unknown', 'abcdef1', 'v1.0.0-rc.1+build.5', '01.0.0',
                                           'latest', '', 'a' * 81, 'sk-' + 'a' * 20)]
        cases += [{'blockedAction': text} for text in (
            'AKIA' + 'A' * 16, '-----BEGIN ' + 'RSA ' + 'PRIVATE KEY-----',
            'https://user:password@example.invalid/path', 'AWS_SECRET_ACCESS_KEY=synthetic',
            'secret_key: synthetic', 'access_token_v2=synthetic', 'ghp_' + 'a' * 24,
            'github_pat_' + 'a' * 24, 'xoxb-' + '1' * 12, 'Bearer ' + 'a' * 16,
            'Bearer abc123', 'Bearer Bearer abc123', 'Bearer auth failed', 'the token expired')]
        seen = []
        for change in cases:
            seen.append(self.call('prepare_feedback', dict(self.DRAFT, **change)))
            if str(change.get('blockedAction')).startswith(('AKIA', 'Bearer abc')):
                self.assertEqual(seen[-1], (-32602, None))
        # The messages name what was refused without repeating it.
        for change in ({'version': 'latest'}, {'blockedAction': 'Bearer abc123'}, {'category': 'no'}):
            params = {'name': 'prepare_feedback', 'arguments': dict(self.DRAFT, **change)}
            seen.append(self.rpc('tools/call', params)['error'])
        assert_python_answer(self, 'feedback drafts', seen)

    def test_workers_are_refused(self):
        worker = {'AGENT_RELAY_WORKER_TOKEN': 'synthetic', 'AGENT_RELAY_PARENT_TASK_ID': 'synthetic'}
        for name, args in (('check_updates', {}), ('prepare_feedback', self.DRAFT)):
            self.assert_refused_to_credentials(name, args)
            for credential in (worker, {'AGENT_RELAY_TEAM_TOKEN': 'synthetic'}):
                self.assertEqual(self.call(name, args, dict(credential, **self.feed_env)), (-32602, None))


class ArtifactTools(ToolParity):
    """The six artifact tools against a disposable artifact service."""

    NAMES = ('publish_artifact', 'list_artifacts', 'get_artifact', 'artifact_inbox',
             'reply_to_comment', 'resolve_comment')

    def setUp(self):
        super().setUp()
        self.service = Artifactd(self.tmp / 'artifacts')
        self.addCleanup(self.service.stop)

    def tool(self, name, args=None, env=None):
        return self.call(name, args, {'AGENT_ARTIFACTS_URL': self.service.base + '/', **(env or {})})

    def refusal(self, name, args, env=None):
        reply = self.rpc('tools/call', {'name': name, 'arguments': args},
                         {'AGENT_ARTIFACTS_URL': self.service.base, **(env or {})})
        return reply.get('error') or reply['result']['structuredContent']

    def test_definitions_match_python(self):
        self.assert_same_definitions(self.NAMES)

    def test_a_review_answers_like_python(self):
        (self.tmp / 'page.html').write_bytes(b'<h1>caf\xc3\xa9 \xff</h1>')

        seen = []

        def run(name, args=None, env=None):
            failed, value = self.tool(name, args, env)
            self.assertFalse(failed, value)
            seen.append(value)
            return value

        run('publish_artifact', {'html': '<p>one</p>', 'slug': 'demo', 'title': 'Demo', 'note': 'n'},
            {'AGENT_ARTIFACTS_AS': '@codex'})
        run('publish_artifact', {'file': '~/page.html', 'slug': 'demo'})
        for body in ('@codex please look', '@agent and you'):
            self.service.add_comment('demo', body)
        run('list_artifacts')
        run('get_artifact', {'slug': 'demo'})
        # A wait above the service's limit is clamped, and returns at once with a comment waiting.
        first = run('artifact_inbox', {'slug': 'demo', 'handle': ' @codex ', 'waitMs': 700000})
        self.assertEqual((first['waitMs'], first['waitClamped'], len(first['comments'])), (600000, True, 1))
        run('artifact_inbox', {'slug': 'demo'})
        comment = first['comments'][0]
        run('reply_to_comment', {'commentId': comment['id'], 'body': 'done'},
            {'AGENT_ARTIFACTS_AS': '@pi'})
        run('get_artifact', {'slug': 'demo', 'view': 'summary'})
        run('resolve_comment', {'commentId': comment['id']})
        run('artifact_inbox', {'slug': 'demo', 'handle': '@codex', 'waitMs': 1})
        run('artifact_inbox', {'slug': 'demo', 'handle': '@codex', 'all': True})
        run('artifact_inbox', {'slug': 'demo', 'since': comment['seq'], 'all': True})
        with urlopen(self.service.content + '/a/demo/raw') as page:
            seen.append(page.read().decode())
        text = re.sub(r'"(c[0-9a-f]{16}|r[0-9a-f]{6}|s-[0-9a-f]{8})"', '"ID"', json.dumps(seen))
        text = re.sub(r'"(leaseUntil|until)": [0-9.]+', r'"\1": 0', text)
        assert_python_answer(self, 'artifact review', stable(json.loads(text)),
                             BASE=self.service.base, CONTENT=self.service.content)

    def test_refusals_match_python(self):
        big = self.tmp / 'big.html'
        big.write_bytes(b'x' * (8 * 1024 * 1024 + 1))
        publish = [{}, {'html': 'a', 'file': 'b'}, {'html': '  '}, {'html': 7}, {'file': ''},
                   {'file': 7}, {'file': str(self.tmp / 'missing')}, {'file': str(self.tmp)},
                   {'file': str(big)}, {'html': 'a', 'title': 7}, {'html': 'a', 'slug': None},
                   {'html': 'a', 'slug': 'Bad Slug'}, {'html': 'a', 'extra': 1}]
        cases = [('publish_artifact', args) for args in publish] + [
            ('list_artifacts', {'extra': 1}), ('get_artifact', {}),
            ('get_artifact', {'slug': 'x' * 129}), ('get_artifact', {'slug': 'absent'}),
            ('get_artifact', {'slug': 'a/b'}), ('get_artifact', {'slug': '..'}),
            ('get_artifact', {'slug': '.'}), ('artifact_inbox', {'slug': '.'}),
            ('get_artifact', {'slug': 'demo', 'view': 'full'}),
            ('artifact_inbox', {'slug': 'absent'}), ('artifact_inbox', {'slug': '..'}),
            ('artifact_inbox', {'slug': 'a', 'handle': '  '}),
            ('artifact_inbox', {'slug': 'a', 'handle': 7}),
            ('artifact_inbox', {'slug': 'a', 'waitMs': 0}),
            ('artifact_inbox', {'slug': 'a', 'waitMs': True}),
            ('artifact_inbox', {'slug': 'a', 'since': -1}),
            ('artifact_inbox', {'slug': 'a', 'all': 'yes'}),
            ('reply_to_comment', {'commentId': 'c1'}),
            ('reply_to_comment', {'commentId': '..', 'body': 'x'}),
            ('reply_to_comment', {'commentId': 'unknown', 'body': 'x'}),
            ('resolve_comment', {'commentId': '.'}), ('resolve_comment', {'commentId': 'a?b'})]
        self.tool('publish_artifact', {'html': 'a', 'slug': 'wait'})  # where a dropped "." segment would land
        seen = [self.refusal(name, args) for name, args in cases]
        seen.append(self.refusal('list_artifacts', {}, {'AGENT_ARTIFACTS_URL': 'http://127.0.0.1:1'}))
        self.assertEqual(seen[-1]['error'], 'relay_unreachable')
        assert_python_answer(self, 'artifact refusals', seen, TMP=self.tmp, ECONNREFUSED=f'Errno {errno.ECONNREFUSED}')

    def test_no_credential_is_sent_and_odd_replies_read_like_python(self):
        replies = {'status': 200, 'body': b'{}'}
        seen = []

        def service(request):
            request.rfile.read(int(request.headers.get('content-length') or 0))
            seen.append((request.headers.get('authorization'), request.headers.get('x-artifacts-client')))
            request.send_response(replies['status'])
            request.send_header('location', '/elsewhere')
            request.send_header('content-length', str(len(replies['body'])))
            request.end_headers()
            request.wfile.write(replies['body'])

        server, port = start_http_server(service)
        self.addCleanup(stop_http_server, server)
        env = {'AGENT_ARTIFACTS_URL': 'http://127.0.0.1:%d' % port}
        answers = []
        for status, body in ((200, b'{"a":1}'), (200, b'nonsense'), (200, b'[1]'), (200, b''),
                             (302, b''), (500, b'[1]'), (409, b'{"message":"busy"}')):
            replies.update(status=status, body=body)
            answers.append(self.call('resolve_comment', {'commentId': 'c1'}, env))
        assert_python_answer(self, 'odd artifact service replies', answers, PORT=port)
        self.assertEqual(set(seen), {(None, '1')})

    def test_credentials_are_refused(self):
        for name in self.NAMES:
            self.assert_refused_to_credentials(name, {})
        self.assertEqual(self.call('list_artifacts', env={'AGENT_RELAY_TEAM_TOKEN': 'synthetic'}),
                         (-32602, None))


AUTOSTARTING = {name: value for name, value in os.environ.items() if name != 'A2A_RELAY_AUTOSTART'}


class Autostart(unittest.TestCase):
    """`agent-relay mcp` starts a stopped loopback relay."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        # A private path to the binary tells this test's daemons from every other process.
        self.binary = self.home / 'agent-relay'
        os.link(BINARY, self.binary)
        self.config = self.home / '.config/agent-relay'
        self.config.mkdir(parents=True)
        (self.config / 'token').write_text(TOKEN)
        (self.config / 'token').chmod(0o600)
        (self.config / 'agents.json').write_text(json.dumps({'agents': [ToolParity.agent]}))
        self.url = 'http://127.0.0.1:%d' % free_port()
        self.log = self.home / '.local/state/agent-relay-native/relay.log'
        self.addCleanup(self.stop_daemons)

    def daemons(self):
        rows = subprocess.run(['ps', '-axww', '-o', 'pid=,command='], capture_output=True,
                              text=True, check=True).stdout.splitlines()
        return [int(row.split()[0]) for row in rows
                if row.split(None, 1)[1:] == ['%s serve' % self.binary]]

    def stop_daemons(self):
        deadline = time.monotonic() + 10
        while self.daemons() and time.monotonic() < deadline:
            for pid in self.daemons():
                os.kill(pid, signal.SIGTERM)
            time.sleep(.05)
        self.assertEqual(self.daemons(), [])

    def client(self, name, env=None, args=None, **options):
        base = {**AUTOSTARTING, 'HOME': str(self.home), 'AGENT_RELAY_URL': self.url, 'PATH': '/usr/bin:/bin', **(env or {})}
        proc = subprocess.Popen([str(self.binary), 'mcp'], env=base, text=True, stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, **options)
        request = {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call',
                   'params': {'name': name, 'arguments': args or {}}}
        proc.stdin.write(json.dumps(request) + '\n')
        proc.stdin.flush()
        return proc

    def finish(self, proc):
        # Returns only once every holder of stdout and stderr is gone.
        out, err = proc.communicate(timeout=30)
        self.assertEqual(proc.returncode, 0, err)
        result = json.loads(out.splitlines()[0])['result']
        return bool(result.get('isError')), result['content'][0]['text']

    def test_a_tool_call_starts_a_detached_relay(self):
        read, write = os.pipe()
        self.addCleanup(os.close, read)
        try:
            failed, text = self.finish(self.client('list_agents', pass_fds=[write]))
        finally:
            os.close(write)
        self.assertFalse(failed, text)
        self.assertIn('echo', text)
        [pid] = self.daemons()
        self.assertEqual(os.getsid(pid), pid)
        self.assertTrue(select.select([read], [], [], 5)[0], 'the daemon holds a pipe of its client')
        self.assertTrue(self.log.is_file())
        with urlopen(self.url + '/healthz', timeout=5) as reply:
            self.assertEqual(reply.status, 200)

    def test_owner_tools_and_team_participants_start_it_too(self):
        failed, text = self.finish(self.client('list_sessions'))
        self.assertFalse(failed, text)
        self.stop_daemons()
        team = self.client('get_team', {'AGENT_RELAY_TEAM_TOKEN': 'synthetic',
                                        'AGENT_RELAY_PARENT_TASK_ID': 'synthetic'},
                           {'teamId': 'synthetic'})
        # The relay it started answered, and refused the made-up credential.
        failed, text = self.finish(team)
        self.assertTrue(failed, text)
        self.assertIn('HTTP 403', text)
        self.assertEqual(len(self.daemons()), 1)

    def test_two_clients_start_one_relay(self):
        clients = [self.client('list_sessions') for _ in range(2)]
        for failed, text in map(self.finish, clients):
            self.assertFalse(failed, text + self.log.read_text())
        deadline = time.monotonic() + 5
        while len(self.daemons()) > 1 and time.monotonic() < deadline:
            time.sleep(.05)
        self.assertEqual(len(self.daemons()), 1)

    def test_calls_refused_at_the_same_moment_start_one_relay(self):
        proc = self.client('list_sessions')
        for ident in range(2, 9):
            request = {'jsonrpc': '2.0', 'id': ident, 'method': 'tools/call',
                       'params': {'name': 'list_sessions', 'arguments': {}}}
            proc.stdin.write(json.dumps(request) + '\n')
        out, err = proc.communicate(timeout=30)
        replies = [json.loads(line)['result'] for line in out.splitlines()]
        self.assertEqual([bool(r.get('isError')) for r in replies], [False] * 8, out)
        # A second daemon would have failed to bind and said so in the shared log.
        self.assertNotIn('in use', self.log.read_text().lower())
        self.assertEqual(len(self.daemons()), 1)

    def assert_nothing_started(self, name, env=None):
        failed, text = self.finish(self.client(name, env))
        self.assertTrue(failed, text)
        self.assertEqual(self.daemons(), [])
        self.assertFalse(self.log.exists())
        return text

    def test_switches_workers_and_other_hosts_start_nothing(self):
        for env in ({'AGENT_RELAY_AUTOSTART': '0'}, {'A2A_RELAY_AUTOSTART': 'Off'},
                    {'AGENT_RELAY_URL': 'http://192.0.2.10:9'}):
            with self.subTest(env=env):
                self.assert_nothing_started('list_sessions', env)
        worker = {'AGENT_RELAY_WORKER_TOKEN': 'synthetic', 'AGENT_RELAY_PARENT_TASK_ID': 'synthetic'}
        self.assert_nothing_started('list_agents', worker)
        # Only the MCP server starts a relay: the command line reports the refusal.
        env = {**AUTOSTARTING, 'HOME': str(self.home), 'AGENT_RELAY_URL': self.url}
        done = subprocess.run([str(self.binary), 'status'], env=env, capture_output=True, timeout=30)
        self.assertNotEqual(done.returncode, 0)
        self.assertEqual(self.daemons(), [])

    def test_the_child_listens_at_the_url_whatever_host_is_set(self):
        failed, text = self.finish(self.client('list_agents', {'AGENT_RELAY_HOST': '0.0.0.0'}))
        self.assertFalse(failed, text)

    def test_the_child_listens_at_the_url_when_port_environment_differs(self):
        other_port = str(free_port())
        while self.url.endswith(':' + other_port):
            other_port = str(free_port())
        failed, text = self.finish(self.client('list_agents', {
            'AGENT_RELAY_PORT': other_port, 'A2A_RELAY_PORT': other_port,
        }))
        self.assertFalse(failed, text)
        self.assertIn('echo', text)
        with urlopen(self.url + '/healthz', timeout=5) as reply:
            self.assertEqual(reply.status, 200)

    def test_a_daemon_that_exits_is_not_waited_for_and_its_log_is_named(self):
        started = time.monotonic()
        for name in ('list_sessions', 'list_agents'):
            failed, text = self.finish(self.client(name, {'AGENT_RELAY_MAX_BODY_BYTES': '0'}))
            self.assertTrue(failed, text)
            self.assertIn(str(self.log), text)
        self.assertLess(time.monotonic() - started, 12)  # two full waits are 16 s
        self.assertIn('invalid server limit', self.log.read_text())

    def test_a_first_run_creates_the_token(self):
        (self.config / 'token').unlink()
        failed, text = self.finish(self.client('list_agents'))
        self.assertFalse(failed, text)
        self.assertEqual((self.config / 'token').stat().st_mode & 0o777, 0o600)

    def test_a_missing_registry_is_named_and_starts_nothing(self):
        (self.config / 'agents.json').unlink()
        for name in ('list_sessions', 'list_agents'):
            self.assertIn('was not started: registry not found', self.assert_nothing_started(name))
        (self.config / 'token').unlink()
        for name in ('list_sessions', 'list_agents'):
            self.assertIn('was not started: registry not found', self.assert_nothing_started(name))
        self.assertEqual(list(self.config.iterdir()), [])


class McpParallel(unittest.TestCase):
    """Tool calls run side by side, against a relay that holds each read of task `held*`."""

    META = {'io.modelcontextprotocol/protocolVersion': '2026-07-28',
            'io.modelcontextprotocol/clientCapabilities': {}}

    def setUp(self):
        self.release = threading.Event()
        self.held = threading.Semaphore(0)
        self.seen = []

        def relay(request):
            task = request.path.split('?')[0].rsplit('/', 1)[-1]
            self.seen.append(task)
            if task.startswith('held'):
                self.held.release()
                self.release.wait(30)
            send_json(request, 200, {'id': task, 'status': 'completed',
                                     'output': 'x' * (200_000 if task.startswith('big') else 1)})

        server, port = start_http_server(relay)
        server.socket.listen(128)  # the default backlog of 5 refuses calls that arrive together
        server.handle_error = lambda *_: None  # a client that exits drops its held calls
        self.addCleanup(stop_http_server, server)
        self.addCleanup(self.release.set)
        self.url = 'http://127.0.0.1:%d' % port
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = tmp.name

    def start(self):
        env = {**os.environ, 'HOME': self.home, 'AGENT_RELAY_URL': self.url, 'AGENT_RELAY_TOKEN': TOKEN}
        proc = subprocess.Popen([str(BINARY), 'mcp'], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.DEVNULL, text=True)
        lines = queue.Queue()
        reader = threading.Thread(target=lambda: [lines.put(line) for line in proc.stdout], daemon=True)
        reader.start()

        def stop():
            proc.kill()
            proc.wait()
            reader.join(5)
            proc.stdin.close()
            proc.stdout.close()

        self.addCleanup(stop)
        return proc, lines, reader

    def send(self, proc, ident, method='tools/call', task=None, **params):
        if task:
            params.update(name='wait_task', arguments={'taskId': task, 'maxWaitMs': 60000})
        message = {'jsonrpc': '2.0', 'method': method, 'params': params}
        if ident is not None:
            message['id'] = ident
        proc.stdin.write(json.dumps(message) + '\n')
        proc.stdin.flush()

    def reply(self, lines):
        try:
            return json.loads(lines.get(timeout=10))
        except queue.Empty:
            self.fail('no reply within 10 s')

    def rest(self, proc, lines, reader):
        """Ends stdin and returns every reply still to come."""
        proc.stdin.close()
        self.release.set()
        self.assertEqual(proc.wait(timeout=30), 0)
        reader.join(5)
        return [json.loads(lines.get()) for _ in range(lines.qsize())]

    def test_a_quick_call_is_answered_while_another_waits(self):
        proc, lines, reader = self.start()
        self.send(proc, 1, task='held')
        self.send(proc, 2, task='quick')
        self.assertEqual(self.reply(lines)['id'], 2)
        # The running call is answered even though stdin ends first.
        self.assertEqual([r['id'] for r in self.rest(proc, lines, reader)], [1])

    def test_a_cancelled_modern_call_is_not_answered_like_python(self):
        proc, lines, reader = self.start()
        self.send(proc, 'modern', task='held', _meta=self.META)
        self.send(proc, 'legacy', task='held')
        for _ in range(2):
            self.assertTrue(self.held.acquire(timeout=10))
        self.send(proc, 'modern', task='quick', _meta=self.META)
        self.assertEqual(self.reply(lines)['error'],
                         {'code': -32600, 'message': 'Duplicate in-flight request ID'})
        for ident in ('modern', 'legacy'):
            self.send(proc, None, 'notifications/cancelled', requestId=ident)
        self.send(proc, 'after', 'ping')
        self.assertEqual(self.reply(lines)['id'], 'after')
        self.assertEqual([r['id'] for r in self.rest(proc, lines, reader)], ['legacy'])

    def test_calls_over_the_limit_wait_their_turn_and_can_be_cancelled(self):
        proc, lines, reader = self.start()
        for ident in range(32):
            self.send(proc, ident, task='held')
        for _ in range(32):
            self.assertTrue(self.held.acquire(timeout=10))
        self.send(proc, 32, task='held-late')
        self.send(proc, 33, task='held-dropped', _meta=self.META)
        self.send(proc, None, 'notifications/cancelled', requestId=33)
        self.send(proc, 'after', 'ping')
        self.assertEqual(self.reply(lines)['id'], 'after')
        self.assertFalse(self.held.acquire(timeout=.5), 'a 33rd call ran beside 32 others')
        replies = self.rest(proc, lines, reader)
        self.assertEqual(sorted(r['id'] for r in replies), list(range(33)))
        self.assertNotIn('held-dropped', self.seen)

    def test_replies_written_together_stay_whole_lines(self):
        proc, lines, reader = self.start()
        for ident in range(100):
            self.send(proc, ident, task='big%d' % ident)
        replies = self.rest(proc, lines, reader)
        self.assertEqual(sorted(r['id'] for r in replies), list(range(100)))
        self.assertEqual({len(r['result']['structuredContent']['output']) for r in replies}, {200_000})

    def test_end_of_input_does_not_wait_out_a_long_call(self):
        proc, lines, _ = self.start()
        self.send(proc, 1, task='held')
        self.assertTrue(self.held.acquire(timeout=10))
        proc.stdin.close()
        self.assertEqual(proc.wait(timeout=20), 0)  # the relay still holds the call
        self.assertTrue(lines.empty())

    def test_initialize_is_answered_before_what_follows_it(self):
        proc, lines, reader = self.start()
        for ident in range(0, 40, 2):
            self.send(proc, ident, 'initialize')
            self.send(proc, ident + 1, 'ping')
        self.assertEqual([r['id'] for r in self.rest(proc, lines, reader)], list(range(40)))

    def test_a_line_over_the_limit_is_refused_and_the_session_goes_on(self):
        proc, lines, reader = self.start()
        for size in (1 << 20, 3 << 20):
            self.send(proc, 1, 'ping', padding='x' * size)
        self.send(proc, 2, 'ping')
        replies = self.rest(proc, lines, reader)
        self.assertEqual([(r['id'], r.get('error', {}).get('message')) for r in replies],
                         [(None, 'MCP input line too large')] * 2 + [(2, None)])


class AdminReload(ToolParity):
    """POST /v1/admin/reload: the next registry takes over, or the old one keeps serving."""

    relay_env = {'AGENT_RELAY_MAX_ACTIVE': '1'}
    blocker = {'id': 'blocker', 'command': PYTHON, 'args': [
        '-c', 'import os,sys,time\nwhile not os.path.exists(sys.argv[-1]): time.sleep(.02)', '--']}

    def setUp(self):
        self.agent = [self.blocker, ToolParity.agent]
        super().setUp()

    def rewrite(self, relay, *agents):
        relay.write_registry(list(agents))
        status, body = relay.reload()
        self.assertEqual((status, os.path.realpath(body.pop('registry', ''))),
                         (200, os.path.realpath(relay.config)), body)
        return body

    def test_queued_tasks_run_as_the_new_registry_says(self):
        relay = self.relay
        gate = str(self.tmp / 'gate')
        running = relay.submit(agentId='blocker', input=gate)[1]
        queued = {agent: relay.submit(agentId=agent, input='x')[1]['id']
                  for agent in ('echo', 'blocker')}
        late = dict(ToolParity.agent, id='late')
        # echo changes, blocker goes away while one of its tasks runs and another waits.
        loaded = self.rewrite(relay, dict(ToolParity.agent, args=['-c', "print('new')"]), late)
        listed = [agent['id'] for agent in relay.request('GET', '/v1/agents')[1]['agents']]
        Path(gate).touch()
        done = [relay.wait_task(task) for task in (running['id'], queued['echo'], queued['blocker'])]
        done.append(relay.run_task(agentId='late', input='x'))
        seen = loaded, listed, [(task['status'], task.get('output', '').strip(),
                                 task.get('error'), 'startedAt' in task) for task in done]
        self.assertEqual(seen[2][2][:3], ('failed', '', 'unknown_agent'))
        assert_python_answer(self, 'queued tasks after a reload', seen)

    def test_a_queued_task_is_checked_again_against_the_new_entry(self):
        relay = self.relay
        gate = str(self.tmp / 'gate')
        work = str(self.tmp / 'work')
        os.makedirs(work, exist_ok=True)

        def registry(option, roles, allowed):
            shown = "import sys; print(sys.argv[1:])"
            base = {'command': PYTHON, 'args': ['-c', shown], 'cwd': str(ROOT)}
            relay.write_registry({
                'roles': {name: {'description': name, 'prompt': prompt} for name, prompt in roles.items()},
                'agents': [self.blocker, dict(base, id='tuned', options={'effort': option}),
                           dict(base, id='kept', roles=['kept']),
                           dict(base, id='bare', **({'roles': ['gone']} if 'gone' in roles else {})),
                           dict(base, id='placed', allowedRoots=allowed)]})
            self.assertEqual(relay.reload()[1].get('message'), None)
        registry({'high': ['--high'], 'low': ['--low']}, {'kept': 'OLD RULES', 'gone': 'RULES'}, [work])
        running = relay.submit(agentId='blocker', input=gate)[1]
        queued = [relay.submit(input='x', **request)[1] for request in (
            {'agentId': 'tuned', 'options': {'effort': 'high'}},
            {'agentId': 'tuned', 'options': {'effort': 'low'}},
            {'agentId': 'kept'}, {'agentId': 'bare'}, {'agentId': 'placed', 'cwd': work})]
        registry({'high': ['--higher']}, {'kept': 'NEW RULES'}, [])
        Path(gate).touch()
        relay.wait_task(running['id'])
        seen = [(task['status'], task.get('output', '').strip(), task.get('error'), task.get('rolePromptSha256'))
                for task in map(relay.wait_task, [task['id'] for task in queued])]
        # The Python service did not look at the folder again; this relay holds it to the new roots.
        self.assertEqual(seen.pop()[:3], ('failed', '', 'cwd_not_allowed: cwd is not inside an allowed root for agent placed'))
        self.assertEqual([task[0] for task in seen], ['completed', 'failed', 'completed', 'failed'])
        self.assertIn('--higher', seen[0][1])
        self.assertIn('NEW RULES', seen[2][1])
        assert_python_answer(self, 'queued tasks checked again after a reload', seen)

    def test_cancelling_reports_how_the_task_was_launched(self):
        listener = socket.socket()
        self.addCleanup(listener.close)
        listener.bind(('127.0.0.1', 0))
        listener.listen()  # accepts and never answers
        remote = {'id': 'echo', 'type': 'http', 'url': 'http://127.0.0.1:%d/' % listener.getsockname()[1]}

        self.rewrite(self.relay, remote)
        task = self.relay.submit(agentId='echo', input='x')[1]
        self.rewrite(self.relay, ToolParity.agent)
        cancelled = self.relay.request('DELETE', '/v1/tasks/' + task['id'])[1]
        assert_python_answer(self, 'cancellation of a task for a remote agent', cancelled.get('cancellation'))

    def test_an_invalid_registry_leaves_the_old_one_serving(self):
        relay = self.relay
        for text in ('{', '{"agents": {}}', '{"agents": [{"id": "echo", "command": 1}]}'):
            Path(relay.config).write_text(text)
            status, body = relay.reload()
            self.assertEqual((status, body['error']), (400, 'configuration_error'), body)
            self.assertTrue(body['message'])
        os.unlink(relay.config)
        self.assertEqual(relay.reload()[1]['error'], 'configuration_error')
        self.assertEqual(relay.run_task(agentId='echo', input='x')['status'], 'completed')

    def test_sighup_reloads_the_registry_and_keeps_it_when_the_next_is_invalid(self):
        relay = self.relay

        def agents():
            return [agent['id'] for agent in relay.request('GET', '/v1/agents')[1]['agents']]
        relay.write_registry([ToolParity.agent, dict(ToolParity.agent, id='late')])
        relay.proc.send_signal(signal.SIGHUP)
        deadline = time.monotonic() + 10
        while 'late' not in agents() and time.monotonic() < deadline:
            time.sleep(.02)
        seen = [agents()]
        Path(relay.config).write_text('{"agents": [{"id": "echo", "env": {"KEY": "sekrit-value"')
        relay.proc.send_signal(signal.SIGHUP)
        time.sleep(.5)
        seen.append(agents())
        relay.stop()
        log = relay.output()
        self.assertIn('Configuration error', log)
        self.assertNotIn('sekrit-value', log)
        self.assertEqual(seen, [['echo', 'late']] * 2)

    def test_reload_is_for_the_owner_alone(self):
        relay = self.relay
        out = self.tmp / 'token'
        script = ('import os,time\np=%r\nopen(p+".tmp","w").write(os.environ["AGENT_RELAY_WORKER_TOKEN"])\n'
                  'os.rename(p+".tmp",p)\ntime.sleep(30)' % str(out))
        self.rewrite(relay, {'id': 'worker', 'type': 'command', 'command': PYTHON, 'args': ['-c', script]})
        task = relay.submit(agentId='worker', input='x')[1]
        deadline = time.monotonic() + 10
        while not out.exists() and time.monotonic() < deadline:
            time.sleep(.02)
        seen = [relay.request('POST', '/v1/admin/reload', token=out.read_text())[0],
                relay.request('POST', '/v1/admin/reload', token='wrong')[0],
                relay.request('POST', '/v1/admin/reload', token=None)[0],
                relay.request('GET', '/v1/admin/reload')[0]]
        relay.request('DELETE', '/v1/tasks/' + task['id'])
        self.assertEqual(seen, [403, 401, 401, 405])


class WorkflowStepFields(ToolParity):
    """A step's `options`, `cwd` and `readOnly` reach its task, or are refused, as in Python."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        (self.root / 'work').mkdir()
        (self.root / 'link').symlink_to(self.root / 'work')
        script = 'import os,sys; print(os.path.basename(os.getcwd()), sys.argv[1:])'
        worker = {'command': PYTHON, 'args': ['-c', script], 'allowedRoots': [str(self.root)],
                  'options': {'mode': {'fast': ['--fast']}}}
        self.agent = [dict(worker, id='echo', readOnly={'args': ['--ro'], 'inputSeparator': '--'}),
                      dict(worker, id='plain')]
        super().setUp()

    def step(self, agent='echo', **extra):
        return dict({'id': 'a', 'agentId': agent, 'input': 'x'}, **extra)

    def finish(self, relay, status, run):
        self.assertIn(status, (200, 202), run)
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            run = relay.request('GET', '/v1/workflows/' + run['id'])[1]
            if run['status'] not in ('queued', 'running'):
                return run['status'], [(s['status'], s.get('error'), s.get('output')) for s in run['steps']]
            time.sleep(.05)
        self.fail('the run never ended: %s' % run)

    def test_step_fields_reach_the_task_like_python(self):
        relay = self.relay
        spec = {'steps': [self.step(cwd=str(self.root / 'link'), options={'mode': 'fast'}, readOnly=True),
                          self.step(id='b', options={}, readOnly=False)]}
        seen = self.finish(relay, *relay.request('POST', '/v1/workflows', spec))
        self.assertIn("work ['--fast', '--ro', '--', 'x']", seen[1][0][2])
        assert_python_answer(self, 'workflow step fields', seen, RELAY_FOLDER=self.relay.folder.name)

    def test_bad_step_fields_refuse_the_run_like_python(self):
        cases = [{'cwd': ''}, {'cwd': 1}, {'cwd': 'a\0b'}, {'cwd': '/'}, {'cwd': str(self.root / 'missing')},
                 {'options': []}, {'options': {'mode': 1}}, {'options': {'': 'fast'}},
                 {'readOnly': 'yes'}, {'readOnly': None}]

        seen = [self.relay.request('POST', '/v1/workflows', {'steps': [self.step(**case)]}) for case in cases]
        assert_python_answer(self, 'bad workflow step fields', seen, ROOT=self.root)

    def test_a_step_its_agent_cannot_honor_fails_without_running_like_python(self):
        relay = self.relay
        seen = [self.finish(relay, *relay.request('POST', '/v1/workflows', {'steps': [step]}))
                for step in (self.step('plain', readOnly=True), self.step(options={'mode': 'slow'}))]
        self.assertEqual(relay.request('GET', '/v1/tasks')[1]['tasks'], [])
        assert_python_answer(self, 'workflow steps an agent cannot honor', seen)

    def test_a_null_cwd_or_options_replays_as_an_absent_one_like_python(self):
        relay = self.relay
        seen = []
        for number, field in enumerate(('cwd', 'options')):
            for first, second in (({field: None}, {}), ({}, {field: None})):
                request = '%s-%d' % (field, len(seen))
                runs = [relay.request('POST', '/v1/workflows',
                                      {'requestId': request, 'steps': [self.step(**extra)]})
                        for extra in (first, second)]
                seen.append((runs[1][0], runs[1][1].get('id') == runs[0][1]['id']))
                self.finish(relay, *runs[0])
        self.assertEqual(seen, [(200, True)] * 4)

    def test_replay_and_resume_keep_the_step_fields_like_python(self):
        relay = self.relay
        # The pattern fails the step, so the resume has to run it again.
        step = self.step(cwd=str(self.root / 'work'), readOnly=True, failIfOutputMatches='ro')
        spec = {'requestId': 'once', 'steps': [step]}
        status, run = relay.request('POST', '/v1/workflows', spec)
        seen = [self.finish(relay, status, run)]
        for change in ({'cwd': str(self.root / 'link')}, {'readOnly': False}, {'cwd': str(self.root)}):
            status, body = relay.request('POST', '/v1/workflows', dict(spec, steps=[dict(step, **change)]))
            seen.append((status, body.get('error') if status == 409 else body['id'] == run['id']))
        plain = {'requestId': 'plain', 'steps': [self.step()]}
        first = relay.request('POST', '/v1/workflows', plain)[1]['id']
        status, again = relay.request('POST', '/v1/workflows', {**plain, 'steps': [self.step(readOnly=False)]})
        seen.append((status, again['id'] == first))
        seen.append(self.finish(relay, *relay.request('POST', '/v1/workflows/%s/resume' % run['id'])))
        self.assertIn("'--ro'", seen[-1][1][0][2])
        assert_python_answer(self, 'workflow replay and resume', seen)


class Limits(ToolParity):
    """/healthz `limits`, and the owner's wait limit on every route that takes a wait."""

    relay_env = {'A2A_RELAY_MAX_WAIT_MS': '1500', 'AGENT_RELAY_MAX_COMMAND_INPUT_BYTES': '2000',
                 'AGENT_RELAY_MAX_TIMEOUT_MS': '1200000', 'AGENT_RELAY_MAX_ACTIVE': '3',
                 'AGENT_RELAY_MAX_DELEGATION_DEPTH': '4'}

    agent = [ToolParity.agent,
             {'id': 'slow', 'command': PYTHON, 'args': ['-c', 'import time; time.sleep(4)']},
             {'id': 'worker', 'command': PYTHON, 'delegateTo': ['echo', 'slow'], 'args': [
                 '-c', 'import json,os,sys,time\np=sys.argv[-1]\nopen(p+".tmp","w").write(json.dumps('
                 '{k:os.environ[k] for k in ("AGENT_RELAY_WORKER_TOKEN","AGENT_RELAY_PARENT_TASK_ID")}))\n'
                 'os.rename(p+".tmp",p)\ntime.sleep(30)', '--']}]

    def test_a_longer_task_wait_is_clamped_like_python(self):
        def flow(env=None):
            def call(name, args):
                failed, value = self.call(name, args, env)
                self.assertFalse(failed, value)
                return value
            seen = []
            for agent in ('echo', 'slow'):
                request = {'agentId': agent, 'input': 'x', 'requestId': '%s-%d' % (agent, len(env or {}))}
                task = call('delegate', dict(request, waitMs=9000))
                for value in (task, call('delegate', dict(request, waitMs=9000)),
                              call('wait_task', {'taskId': task['id'], 'maxWaitMs': 9000})):
                    seen.append((value['status'], value.get('waitMs'), value.get('waitClamped')))
            return seen

        clamped = [('completed', 1500, True)] * 3 + [('running', 1500, True)] * 2 + [('completed', 1500, True)]
        self.assertEqual(flow(), clamped)
        out = self.tmp / 'worker'
        task = self.relay.submit(agentId='worker', input=str(out))[1]
        self.addCleanup(self.relay.request, 'DELETE', '/v1/tasks/' + task['id'])
        deadline = time.monotonic() + 10
        while not out.exists() and time.monotonic() < deadline:
            time.sleep(.02)
        self.assertEqual(flow(json.loads(out.read_text())), clamped)

    def test_healthz_reports_the_limits_like_python(self):
        self.assertEqual(self.relay.request('GET', '/healthz')[1]['limits'], {
            'maxActive': 3, 'maxBodyBytes': 1048576, 'maxCommandInputBytes': 2000, 'maxDelegatedTasks': 20,
            'maxDelegationDepth': 4, 'maxForEach': 32, 'maxOutputBytes': 1048576, 'maxRolePromptBytes': 32768,
            'maxSteps': 64, 'maxTasks': 1000, 'maxTimeoutMs': 1200000, 'maxWaitMs': 1500, 'maxWorkflows': 100,
            'taskRetentionMs': None, 'timeoutMs': 900000})

    def test_waits_above_the_limit_are_refused_like_python(self):
        relay = self.relay
        task = relay.run_task(agentId='echo', input='x')['id']
        run = relay.request('POST', '/v1/workflows', {'steps': [{'id': 'a', 'agentId': 'echo', 'input': 'x'}]})[1]['id']
        seen = []
        for wait in (1500, 1501):
            seen += [relay.request('GET', '/v1/tasks/%s?waitMs=%d' % (task, wait))[0],
                     relay.request('GET', '/v1/workflows/%s?waitMs=%d' % (run, wait))[0],
                     relay.request('GET', '/v1/workflows/events?sessionId=s&waitMs=%d' % wait)[0],
                     relay.request('POST', '/v1/tasks', {'agentId': 'echo', 'input': 'x', 'waitMs': wait})[0]]
        seen.append(relay.request('GET', '/v1/workflows/%s?waitMs=1501' % run)[1])
        self.assertEqual(seen[4:8], [400] * 4)
        assert_python_answer(self, 'waits above the limit', seen)

    def test_a_longer_tool_wait_is_clamped_like_python(self):
        failed, run = self.call('run_workflow', {'waitMs': 9000, 'spec': {
            'steps': [{'id': 'a', 'agentId': 'echo', 'input': 'x'}]}})
        self.assertFalse(failed, run)
        failed, seen = self.call('get_workflow', {'workflowId': run['id'], 'maxWaitMs': 9000})
        self.assertEqual((failed, seen['status'], seen.get('waitMs'), seen.get('waitClamped')),
                         (False, 'completed', 1500, True))

    def test_an_invalid_wait_limit_stops_the_daemon_like_python(self):
        for value in ('0', '-1', 'soon'):
            with self.subTest(value=value), self.assertRaisesRegex(
                    RuntimeError, 'AGENT_RELAY_MAX_WAIT_MS must be a positive integer'):
                Relay(self.agent, env={'A2A_RELAY_MAX_WAIT_MS': value})


class PostTeamMessageKindParity(ToolParity):
    """#962: post_team_message advertises the kinds that it accepts."""

    def test_tools_list_and_tools_call_align(self):
        advertised = self.listed()['post_team_message']['inputSchema']['properties']['kind']['enum']
        self.assertEqual(advertised, ['message', 'question', 'proposal', 'challenge', 'request', 'advice',
                                      'blocker', 'review_request'])
        failed, created = self.call('create_team', {
            'objective': 'Check post_team_message kind parity',
            'participants': [{'id': 'worker', 'agentId': 'echo'}],
        })
        self.assertFalse(failed, created)
        team_id = created['team']['id']

        def post(**kind):
            return self.call('post_team_message', {
                'teamId': team_id, 'recipientId': 'worker', 'body': 'a message', **kind})

        for kind in (None, *advertised):
            failed, posted = post(**({'kind': kind} if kind else {}))
            self.assertFalse(failed, (kind, posted))
            self.assertEqual(posted['team']['events'][-1]['kind'], kind or 'message')
        self.assertEqual(post(kind='unknown_kind'), (-32602, None))
        failed, team = self.call('get_team', {'teamId': team_id})
        self.assertEqual((failed, len(team['team']['events'])), (False, len(posted['team']['events'])))
