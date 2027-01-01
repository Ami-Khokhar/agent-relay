#!/usr/bin/env python3
"""Exercise the native client against an isolated live relay."""
from doorway_read import DoorwayRead
from doorway_dispatch import DoorwayDispatch
from doorway_inbox import DoorwayInbox
from doorway_lifecycle import DoorwayLifecycle
from doorway_sync import DoorwaySync
from doorway_mcp import DoorwayMcp
from doorway_authority import DoorwayAuthority
from console import ConsoleTests
from console_controls import ConsoleControls
import json
import hashlib
import http.client
import http.server
import threading
import os
import re
import resource
import shlex
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.request
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'test'))
from relay_helpers import (Relay, TOKEN, PYTHON, free_port, send_json, start_http_server,  # noqa: E402
                           stop_http_server)
from drain import Rehearsal  # noqa: E402,F401
from transaction_status import Status  # noqa: E402,F401
from tool_parity import SessionPressureTools, WorkflowEventTools, UpdateFeedbackTools, AdminReload, WorkflowStepFields, Limits, ServerVersion, ArtifactTools, Autostart, McpParallel  # noqa: E402,F401

def _native_binary():
    override = os.environ.get('AGENT_RELAY_NATIVE_BIN')
    if override:
        return Path(override)
    target = Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'rust/relay/target'))
    return target / 'debug/agent-relay'


BINARY = _native_binary()


class ReleaseApproval(unittest.TestCase):
    def test_approval_refuses_noninteractive_and_worker_invocations(self):
        env = os.environ.copy()
        variables = ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID')
        for variable in variables:
            env.pop(variable, None)
        args = [str(BINARY), 'release', 'approve', '--tag', 'invalid', '--installation', '/nonexistent-installation']
        for variable in (None, *variables):
            with self.subTest(variable=variable):
                child_env = dict(env)
                if variable:
                    child_env[variable] = 'synthetic'
                result = subprocess.run(args, stdin=subprocess.DEVNULL, capture_output=True,
                                        text=True, env=child_env, timeout=15)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('owner' if variable else 'interactive terminal', result.stderr)


class Parity(unittest.TestCase):
    def setUp(self):
        self.relay = Relay({'id': 'echo', 'command': PYTHON, 'args': ['-c', "print('done')"]})
        self.addCleanup(self.relay.close)
        self.env = os.environ.copy()
        for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
            self.env.pop(key, None)
        self.env.update(AGENT_RELAY_URL=self.relay.base, AGENT_RELAY_TOKEN=TOKEN,
                        AGENT_RELAY_STATE_DIR=os.path.join(self.relay.dir, 'state'))

    def cli(self, *args, env=None):
        p = subprocess.run([str(BINARY), *args], env=env or self.env, text=True, capture_output=True, timeout=15)
        self.assertEqual(p.returncode, 0, p.stderr)
        return json.loads(p.stdout)

    def test_live_and_offline(self):
        created = self.cli('sessions', 'create', 'parity')
        sid = created['sessionId']
        self.assertEqual(self.cli('sessions', 'list'), self.relay.request('GET', '/v1/sessions')[1])
        renamed = self.cli('sessions', 'rename', sid, 'renamed')
        self.assertEqual(renamed, self.relay.request('GET', '/v1/sessions?name=renamed')[1]['sessions'][0])
        task = self.relay.run_task(agentId='echo', sessionId=sid, input='synthetic')
        self.assertEqual(task['status'], 'completed')
        self.assertEqual(self.relay.run_task(agentId='echo', sessionId=sid, input='second')['status'], 'completed')
        tasks = self.relay.request('GET', '/v1/history/tasks')[1]
        usage = self.relay.request('GET', '/v1/history/usage')[1]
        self.assertEqual(self.cli('history', 'tasks', '--json'), tasks)
        self.assertEqual(self.cli('usage', '--json'), usage)
        self.assertEqual(self.cli('inspect', 'tasks', '--json'), tasks)
        self.assertEqual(self.cli('inspect', 'usage', '--json'), usage)
        self.assertEqual(self.cli('inbox', 'peek', '--as', 'owner', '--json'),
                         self.relay.request('POST', '/v1/inbox/peek', {'recipient': 'owner'})[1])
        pages = []
        cursor = None
        while True:
            suffix = '?limit=1' + ('&cursor=' + cursor if cursor else '')
            expected = self.relay.request('GET', '/v1/history/tasks' + suffix)[1]
            args = ['--limit', '1'] + (['--cursor', cursor] if cursor else [])
            self.assertEqual(self.cli('history', 'tasks', '--json', *args), expected)
            self.assertEqual(self.cli('inspect', 'tasks', '--json', *args), expected)
            pages.append((args, expected))
            cursor = expected.get('nextCursor')
            if not cursor:
                break
        self.assertEqual(sum(len(page['tasks']) for _, page in pages), 2)
        self.relay.proc.terminate()
        self.relay.proc.wait(timeout=5)
        self.assertEqual(self.cli('inspect', 'tasks', '--json'), tasks)
        self.assertEqual(self.cli('inspect', 'usage', '--json'), usage)
        for args, expected in pages:
            self.assertEqual(self.cli('inspect', 'tasks', '--json', *args), expected)

    def test_worker_refusal(self):
        for variable in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
            env = dict(self.env, **{variable: 'synthetic'})
            for args in (('inbox', 'peek', '--as', 'owner'), ('inspect', 'tasks'), ('inspect', 'usage'),
                         ('release', 'discover', '--installed', '1.0.0')):
                with self.subTest(variable=variable, args=args):
                    p = subprocess.run([str(BINARY), *args], env=env, stdin=subprocess.DEVNULL,
                                       capture_output=True, text=True, timeout=15)
                    self.assertNotEqual(p.returncode, 0)
                    self.assertIn('owner', p.stderr)

    def mcp(self, method, params=None, env=None):
        request = {'jsonrpc': '2.0', 'id': 1, 'method': method}
        if params is not None:
            request['params'] = params
        p = subprocess.run([str(BINARY), 'mcp'], input=json.dumps(request) + '\n',
                           env=env or self.env, capture_output=True, text=True, timeout=15)
        self.assertEqual(p.returncode, 0, p.stderr)
        return json.loads(p.stdout.splitlines()[0])

    def mcp_tool(self, name, args=None, env=None):
        reply = self.mcp('tools/call', {'name': name, 'arguments': args or {}}, env)
        self.assertNotIn('error', reply, reply)
        self.assertFalse(reply['result'].get('isError'), reply)
        return reply['result']['structuredContent']

    def test_mcp_owner_task_tools(self):
        self.assertTrue(self.mcp_tool('list_agents')['agents'])
        self.mcp_tool('get_usage')
        self.mcp_tool('get_delegation_policy')
        task = self.mcp_tool('delegate', {'agentId': 'echo', 'input': 'owner'})
        task_id = task['id']
        clamped = self.mcp_tool('wait_task', {'taskId': task_id, 'maxWaitMs': 900000})
        self.assertEqual((clamped['waitMs'], clamped['waitClamped']), (600000, True))
        args = {'agentId': 'echo', 'input': 'replay', 'requestId': 'parity-replay'}
        first = self.mcp_tool('delegate', args)
        second = self.mcp_tool('delegate', args)
        self.assertEqual(first['id'], second['id'])
        self.assertEqual(sum(t['id'] == first['id'] for t in self.mcp_tool('list_tasks')['tasks']), 1)
        self.assertEqual(self.mcp_tool('wait_task', {'taskId': task_id, 'maxWaitMs': 5000})['id'], task_id)
        self.assertEqual(self.mcp_tool('get_task', {'taskId': task_id})['id'], task_id)
        self.assertEqual(self.mcp_tool('get_task', {'taskId': task_id, 'includeInput': True})['input'], 'owner')
        self.assertIn(task_id, {t['id'] for t in self.mcp_tool('list_tasks')['tasks']})
        completed = self.mcp_tool('list_tasks', {'status': 'completed'})['tasks']
        self.assertIn(task_id, {t['id'] for t in completed})
        self.assertTrue(all(t['status'] == 'completed' for t in completed))
        # Cancel a live task, so cancellation has an observable effect.
        self.relay.write_registry({'id': 'slow', 'command': PYTHON, 'args': ['-c', 'import time; time.sleep(30)']})
        self.relay.reload()
        slow = self.mcp_tool('delegate', {'agentId': 'slow', 'input': 'cancel'})
        self.mcp_tool('cancel_task', {'taskId': slow['id']})
        self.assertEqual(self.relay.wait_task(slow['id'])['status'], 'cancelled')

    def test_delegate_preserves_task_after_wait_failure(self):
        requests = []
        class Handler(http.server.BaseHTTPRequestHandler):
            def do_POST(self):
                requests.append('POST')
                self.rfile.read(int(self.headers['Content-Length']))
                self.respond(202, {'id': 'task-1', 'status': 'queued'})

            def do_GET(self):
                requests.append('healthz' if self.path == '/healthz' else 'GET')
                self.respond(400, {'error': 'invalid_wait', 'message': 'secret\nunsafe'})

            def respond(self, status, value):
                data = json.dumps(value).encode()
                self.send_response(status)
                self.send_header('Content-Length', str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def log_message(self, *args):
                pass

        server = http.server.HTTPServer(('127.0.0.1', 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            env = dict(self.env, AGENT_RELAY_URL='http://127.0.0.1:%d' % server.server_port)
            result = self.mcp_tool('delegate', {'agentId': 'echo', 'input': 'test', 'waitMs': 10}, env)
            self.assertEqual(requests, ['POST', 'GET', 'healthz'])  # is the wait above its limit?
            self.assertEqual(result['id'], 'task-1')
            self.assertTrue(result['waitFailed'])
            self.assertEqual(result['waitError']['error'], 'invalid_wait')
            self.assertNotIn('secret', result['waitError']['message'])
        finally:
            server.shutdown()
            thread.join()
            server.server_close()

    def test_mcp_worker_scope(self):
        rendezvous = os.path.join(self.relay.dir, 'credential.json')
        script = "import os,json,time; json.dump({'token':os.environ['AGENT_RELAY_WORKER_TOKEN'], 'parent':os.environ['AGENT_RELAY_PARENT_TASK_ID']}, open(os.environ['RENDEZVOUS'],'w')); time.sleep(30)"
        self.relay.write_registry([
            {'id': 'lead', 'command': PYTHON, 'args': ['-c', script],
             'env': {'RENDEZVOUS': rendezvous}, 'delegateTo': ['helper']},
            {'id': 'helper', 'command': PYTHON, 'args': ['-c', 'import time; time.sleep(30)']},
        ])
        self.relay.reload()
        status, root = self.relay.submit(agentId='lead', input='root')
        self.assertEqual(status, 202)
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            try:
                with open(rendezvous, encoding='utf-8') as f:
                    info = json.load(f)
                break
            except (FileNotFoundError, json.JSONDecodeError):
                time.sleep(0.02)
        else:
            self.fail('worker credential was not created')
        env = dict(self.env, AGENT_RELAY_WORKER_TOKEN=info['token'],
                   AGENT_RELAY_PARENT_TASK_ID=info['parent'], AGENT_RELAY_TOKEN='')
        expected = {'list_agents', 'delegate', 'get_task', 'list_tasks', 'wait_task',
                    'cancel_task', 'get_usage', 'get_delegation_policy',
                    'preview_task', 'read_output_page', 'inspect_output'}
        tools = self.mcp('tools/list', env=env)['result']['tools']
        self.assertEqual({t['name'] for t in tools}, expected)
        forbidden = self.mcp('tools/call', {'name': 'get_usage_summary', 'arguments': {}}, env)
        self.assertTrue('error' in forbidden or forbidden.get('result', {}).get('isError'), forbidden)
        self.mcp_tool('list_agents', env=env)
        self.mcp_tool('get_usage', env=env)
        self.mcp_tool('get_delegation_policy', env=env)
        child = self.mcp_tool('delegate', {'agentId': 'helper', 'input': 'child'}, env)
        self.assertEqual((child['parentTaskId'], child['rootTaskId']), (root['id'], root['id']))
        self.assertEqual(self.mcp_tool('get_task', {'taskId': child['id']}, env)['id'], child['id'])
        self.assertEqual({t['id'] for t in self.mcp_tool('list_tasks', env=env)['tasks']}, {child['id']})
        self.assertEqual(self.mcp_tool('wait_task', {'taskId': child['id'], 'maxWaitMs': 10}, env)['id'], child['id'])
        self.mcp_tool('cancel_task', {'taskId': child['id']}, env)
        empty = dict(env, AGENT_RELAY_WORKER_TOKEN='', AGENT_RELAY_TOKEN=TOKEN)
        request = {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/list'}
        p = subprocess.run([str(BINARY), 'mcp'], input=json.dumps(request) + '\n',
                           env=empty, capture_output=True, text=True, timeout=15)
        self.assertNotEqual(p.returncode, 0)

    def test_team_schemas_match_python(self):
        sys.path.insert(0, str(ROOT / 'src'))
        sys.path.insert(0, str(ROOT / 'scripts'))
        try:
            import generate_team_schemas
            import mcp_server
            native = self.mcp('tools/list')['result']['tools']
            generated = json.loads(generate_team_schemas.render())
            names = {tool['name'] for tool in mcp_server.TEAM_TOOLS}
            expected = {tool['name']: tool['inputSchema'] for tool in generated if tool['name'] in names}
            actual = {tool['name']: tool['inputSchema'] for tool in native if tool['name'] in names}
            self.assertEqual(actual, expected)
            py_kinds = next(t for t in mcp_server.TEAM_TOOLS if t['name'] == 'post_team_message')['inputSchema']['properties']['kind']['enum']
            self.assertEqual(
                actual['post_team_message']['properties']['kind']['enum'],
                [*py_kinds, *generate_team_schemas.NATIVE_ONLY_MESSAGE_KINDS],
            )
        finally:
            sys.path.remove(str(ROOT / 'scripts'))
            sys.path.remove(str(ROOT / 'src'))

    def test_mcp_tools(self):
        requests = [
            {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/list'},
            {'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call', 'params': {'name': 'get_usage_summary', 'arguments': {}}},
            {'jsonrpc': '2.0', 'id': 3, 'method': 'tools/call', 'params': {'name': 'get_inbox', 'arguments': {'recipient': 'owner'}}},
        ]
        p = subprocess.run([str(BINARY), 'mcp'], input=''.join(json.dumps(x) + '\n' for x in requests),
                           env=self.env, capture_output=True, text=True, timeout=15)
        self.assertEqual(p.returncode, 0, p.stderr)
        replies = {r['id']: r for r in map(json.loads, p.stdout.splitlines())}
        self.assertTrue(replies[1]['result']['tools'])
        self.assertEqual(replies[2]['result']['structuredContent'], self.relay.request('GET', '/v1/history/usage')[1])
        self.assertEqual(replies[3]['result']['structuredContent'], self.relay.request('POST', '/v1/inbox/peek', {'recipient': 'owner'})[1])


class LocalhostParity(unittest.TestCase):
    """`localhost` relay URLs, which src/cli.py and src/mcp_server.py accept."""

    def env(self, url, **extra):
        env = {k: v for k, v in os.environ.items() if not k.startswith(('AGENT_', 'A2A_'))}
        return dict(env, AGENT_RELAY_URL=url, AGENT_RELAY_TOKEN=TOKEN, A2A_RELAY_AUTOSTART='0', **extra)

    def sessions(self, command, env):
        p = subprocess.run([*command, 'sessions', 'list'], env=env, capture_output=True, text=True, timeout=15)
        return p.returncode, p.stdout

    def test_both_clients_reach_a_relay_named_localhost_without_the_proxy(self):
        relay = Relay({'id': 'echo', 'command': 'x'})
        self.addCleanup(relay.close)
        proxied = []
        proxy, proxy_port = start_http_server(lambda request: (proxied.append(1), send_json(request, 200, {})))
        self.addCleanup(stop_http_server, proxy)
        through = f'http://127.0.0.1:{proxy_port}'
        for spelling in ('localhost', 'LOCALHOST', '[::ffff:127.0.0.1]'):
            env = self.env(f'http://{spelling}:{relay.port}', http_proxy=through, HTTP_PROXY=through,
                           ALL_PROXY=through, no_proxy='', NO_PROXY='')
            with self.subTest(spelling=spelling):
                # The Python CLI honours proxy settings for owner requests; the native one never does.
                python = self.sessions([PYTHON, str(ROOT / 'src/cli.py')], self.env(f'http://{spelling}:{relay.port}'))
                native = self.sessions([str(BINARY)], env)
                self.assertEqual(native[0], 0)
                self.assertEqual(python[0], 0)
                self.assertEqual(json.loads(native[1]), json.loads(python[1]))
        p = subprocess.run([str(BINARY), 'mcp'], env=self.env(f'http://localhost:{relay.port}', HTTP_PROXY=through),
                           input=json.dumps({'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call',
                                             'params': {'name': 'list_sessions', 'arguments': {}}}) + '\n',
                           capture_output=True, text=True, timeout=15)
        self.assertFalse(json.loads(p.stdout.splitlines()[0])['result'].get('isError'), p.stdout)
        self.assertEqual(proxied, [])

    def test_localhost_never_sends_the_token_to_another_listener(self):
        seen = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                seen.append(self.headers.get('authorization'))
                send_json(self, 200, {'sessions': []})

            def log_message(self, *args):
                pass

        class V6(http.server.HTTPServer):
            address_family = socket.AF_INET6

        # A listener on ::1, where `localhost` often resolves first, with no relay on 127.0.0.1.
        server = V6(('::1', 0), Handler)
        self.addCleanup(server.server_close)
        threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True).start()
        self.addCleanup(server.shutdown)
        status, _ = self.sessions([str(BINARY)], self.env(f'http://localhost:{server.server_port}'))
        self.assertNotEqual(status, 0)
        self.assertEqual(seen, [])

    def test_a_native_relay_listening_on_localhost_is_reached_by_that_name(self):
        relay = NativeRelay({'id': 'echo', 'command': 'x'}, env={'AGENT_RELAY_HOST': 'localhost'})
        self.addCleanup(relay.close)
        self.assertEqual(self.sessions([str(BINARY)], self.env(f'http://localhost:{relay.port}'))[0], 0)


class BoardParity(unittest.TestCase):
    """The team board page under /board/, which needs no credential of its own."""

    def fetch(self, relay, method, path, headers):
        connection = http.client.HTTPConnection('127.0.0.1', relay.port, timeout=10)
        self.addCleanup(connection.close)
        connection.request(method, path, headers=headers)
        response = connection.getresponse()
        kept = {name: response.getheader(name) for name in ('content-type', 'cache-control', 'location')}
        return response.status, kept, response.read()

    def test_the_board_is_served_like_python(self):
        agent = {'id': 'echo', 'command': 'x'}
        python, native = (start_relay(self, kind, agent) for kind in (Relay, NativeRelay))
        paths = ('/board', '/board/', '/board/index.html', '/board/board.css', '/board/board.js',
                 '/board/?x=1&x=2', '/board/missing', '/board/../server.py', '/board/%2e%2e/server.py',
                 '/board//etc/passwd')
        credentials = [{}, {'Authorization': 'Bearer ' + TOKEN}, {'Authorization': 'Bearer unknown-worker-or-participant'}]
        for headers in credentials:
            for method in ('GET', 'POST', 'DELETE'):
                for path in paths:
                    with self.subTest(method=method, path=path, headers=headers):
                        expected, actual = [self.fetch(r, method, path, headers) for r in (python, native)]
                        self.assertEqual(actual[0], expected[0])
                        if expected[0] in (200, 301):
                            self.assertEqual(actual[1:], expected[1:])
                        else:
                            self.assertEqual(json.loads(actual[2]), json.loads(expected[2]))
        self.assertEqual(self.fetch(native, 'GET', '/board/board.js', {})[2],
                         (ROOT / 'src/team_board/board.js').read_bytes())
        foreign = {'Origin': 'http://evil.example'}
        self.assertEqual([self.fetch(r, 'GET', '/board/', foreign)[0] for r in (python, native)], [403, 403])


class ReleaseDiscoveryParity(unittest.TestCase):
    KEYS = ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID')

    def setUp(self):
        self.env = {k: v for k, v in os.environ.items() if k not in self.KEYS}

    def test_check_refuses_worker_and_invalid_version(self):
        env = self.env
        for key in self.KEYS:
            proc = subprocess.run([str(BINARY), 'release', 'check', '--installed', '1.0.0'],
                                  env={**env, key: 'test'}, capture_output=True, text=True, timeout=15)
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn('only to the relay owner', proc.stderr)
        proc = subprocess.run([str(BINARY), 'release', 'check', '--installed', '01.0.0'],
                              env=env, capture_output=True, text=True, timeout=15)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn('not semantic versioning', proc.stderr)


    def test_installed_release_discovery(self):
        sys.path.insert(0, str(ROOT / 'src'))
        try:
            import release_discovery
            releases = [
                {'tag_name': 'v1.2.0', 'draft': False, 'prerelease': False,
                 'html_url': 'https://github.com/Ami-Khokhar/agent-relay/releases/tag/v1.2.0', 'body': 'stable'},
                {'tag_name': 'v1.3.0-rc.1', 'draft': False, 'prerelease': True,
                 'html_url': 'https://github.com/Ami-Khokhar/agent-relay/releases/tag/v1.3.0-rc.1'},
                {'tag_name': 'v9.0.0', 'draft': False, 'prerelease': False, 'html_url': 'https://evil.example/release'},
                {'tag_name': 'not-semver', 'draft': False, 'prerelease': False, 'html_url': 'https://evil.example/release'},
                {'tag_name': 'v1.1.0', 'draft': False, 'prerelease': False,
                 'html_url': 'https://github.com/Ami-Khokhar/agent-relay/releases/tag/v1.1.0'},
                None,
            ]
            for include in (False, True):
                args = ['release', 'discover', '--installed', '1.0.0']
                if include:
                    args.append('--include-prereleases')
                proc = subprocess.run([str(BINARY), *args], input=json.dumps(releases), env=self.env,
                                      capture_output=True, text=True, timeout=15)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertEqual(json.loads(proc.stdout),
                                 release_discovery.discover('1.0.0', include, releases))
            no_update = [{'tag_name': 'v1.0.0', 'draft': False, 'prerelease': False,
                          'html_url': 'https://github.com/Ami-Khokhar/agent-relay/releases/tag/v1.0.0'}]
            proc = subprocess.run([str(BINARY), 'release', 'discover', '--installed', '1.0.0'],
                                  input=json.dumps(no_update), env=self.env, capture_output=True, text=True,
                                  timeout=15)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(json.loads(proc.stdout), release_discovery.discover('1.0.0', False, no_update))
        finally:
            sys.path.remove(str(ROOT / 'src'))


class ReleaseManifestParity(unittest.TestCase):
    def test_verify_inventory_cli_and_owner_restriction(self):
        import hashlib
        import tempfile
        tag, commit = 'v1.2.3', 'a' * 40
        manifest = {'schema': 'agent-relay.update/v1', 'repository': 'Ami-Khokhar/agent-relay',
                    'tag': tag, 'version': tag, 'commit': commit,
                    'files': [{'path': 'a', 'mode': '100644', 'sha256': hashlib.sha256(b'hello').hexdigest()}]}
        with tempfile.TemporaryDirectory() as stage:
            Path(stage, 'a').write_bytes(b'hello')
            args = [str(BINARY), 'release', 'verify-inventory', '--stage', stage, '--tag', tag, '--commit', commit]
            proc = subprocess.run(args, input=json.dumps(manifest), text=True, capture_output=True)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(json.loads(proc.stdout)['fileCount'], 1)
            env = dict(os.environ, AGENT_RELAY_WORKER_TOKEN='worker')
            proc = subprocess.run(args, input=json.dumps(manifest), text=True, capture_output=True, env=env)
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn('owner', proc.stderr)

    def test_manifest_schema_and_digest(self):
        sys.path.insert(0, str(ROOT / 'src'))
        try:
            import release_identity
            tag = 'v1.2.3'
            commit = 'a' * 40
            identity = {'repository': release_identity.REPOSITORY, 'tag': tag, 'commit': commit}
            manifest = {'schema': release_identity.MANIFEST_SCHEMA, **identity, 'version': tag,
                        'files': [{'path': 'src/main.rs', 'mode': '100644', 'sha256': 'b' * 64}]}
            cases = [json.dumps(manifest, indent=2).encode()]
            for key in ('schema', 'repository', 'tag', 'version', 'commit', 'files'):
                changed = dict(manifest, **{key: None})
                cases.append(json.dumps(changed).encode())
            for key, value in (('path', '../bad'), ('mode', '100777'), ('sha256', 'A' * 64)):
                entry = dict(manifest['files'][0], **{key: value})
                cases.append(json.dumps(dict(manifest, files=[entry])).encode())
            raw = cases[0]
            cases.append(raw.replace(b'"schema":', b'"schema": "wrong", "schema":', 1))
            env = os.environ.copy()
            for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                env.pop(key, None)
            for raw in cases:
                with self.subTest(raw=raw):
                    try:
                        parsed = release_identity.strict_json(raw, 'manifest')
                        release_identity.validate_manifest(parsed, identity)
                        accepted = True
                    except release_identity.UpdateError:
                        accepted = False
                    proc = subprocess.run([str(BINARY), 'release', 'validate-manifest', '--tag', tag,
                                           '--commit', commit], input=raw, capture_output=True, env=env, timeout=15)
                    self.assertEqual(proc.returncode == 0, accepted, proc.stderr)
                    if accepted:
                        self.assertEqual(json.loads(proc.stdout),
                                         {'sha256': hashlib.sha256(raw).hexdigest(), 'fileCount': 1})
            for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                proc = subprocess.run([str(BINARY), 'release', 'validate-manifest', '--tag', tag,
                                       '--commit', commit], input=cases[0], capture_output=True,
                                      env=dict(env, **{key: 'synthetic'}), timeout=15)
                self.assertNotEqual(proc.returncode, 0)
                self.assertIn(b'owner', proc.stderr)
        finally:
            sys.path.remove(str(ROOT / 'src'))


ARGV = ['-c', 'import json, os, sys; print(json.dumps([os.getcwd(), sys.argv[1:]]))']
ADAPTER = ['-c', 'import json, sys; request = json.load(sys.stdin); request["task"].pop("id"); '
           'request["task"].pop("sessionId"); print(json.dumps({"protocolVersion": "relay.adapter/v1", '
           '"status": "completed", "output": json.dumps(request, sort_keys=True)}))']


class NativeRelay(Relay):
    """The same registry, environment and requests as Relay, served by the native daemon."""

    def __init__(self, document, **kwargs):
        # The update barrier is read from XDG_STATE_HOME: never the developer's.
        with tempfile.TemporaryDirectory() as tmp:
            kwargs['env'] = {'XDG_STATE_HOME': str(Path(tmp).resolve()), **(kwargs.get('env') or {})}
            shim = Path(tmp) / 'serve.py'
            shim.write_text(f'import os\nos.execv({str(BINARY)!r}, [{str(BINARY)!r}, "serve"])\n')
            super().__init__(document, server=str(shim), **kwargs)

    def _wait_ready(self):
        deadline = time.time() + 15
        while time.time() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(f'relay exited: {self.proc.communicate()[1].decode()}')
            try:
                if self.request('GET', '/v1/status')[0] == 200:
                    return
            except OSError:
                time.sleep(0.02)
        raise RuntimeError('relay did not start')


def start_relay(test, kind, document, **kwargs):
    relay = kind(document, **kwargs)
    test.addCleanup(relay.close)
    return relay


class RegistryParity(unittest.TestCase):
    def pair(self, document, **kwargs):
        return [start_relay(self, kind, document, **kwargs) for kind in (Relay, NativeRelay)]

    def test_a_relay_is_stopped_when_its_partner_cannot_start(self):
        started, wait_ready = [], Relay._wait_ready

        def remember(relay):
            started.append(relay)
            wait_ready(relay)

        case = RegistryParity()
        with patch.object(Relay, '_wait_ready', remember), patch(__name__ + '.BINARY', '/usr/bin/false'):
            with self.assertRaisesRegex(RuntimeError, 'relay exited'):
                case.pair({'id': 'echo', 'command': 'x'})
        self.addCleanup(started[0].close)
        case.doCleanups()
        self.assertIsNotNone(started[0].proc.poll(), 'the Python relay is still running')

    def registry(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        base = {'command': PYTHON, 'cwd': tmp.name, 'env': {'PRIVATE': 'synthetic-secret'}}
        return {
            'roles': {'reviewer': {'description': ' Reviews ', 'prompt': ' Review only. ',
                                   'inputHeader': 'Task:'},
                      'planner': {'description': 'Plans', 'promptFile': 'planner.md', 'delivery': 'adapter'}},
            'agents': [
                {**base, 'id': 'reviewer~1', 'name': 'Reviewer', 'description': 'reads', 'args': ARGV,
                 'role': 'reviewer', 'model': ' small ', 'tags': [' review ', 'fast'], 'delegateTo': ['planner'],
                 'allowedRoots': [tmp.name], 'timeoutMs': 20000, 'readOnly': {'args': ['--ro']},
                 'capabilities': {'custom': True}},
                {**base, 'id': 'planner', 'type': 'stdio', 'args': ADAPTER, 'roles': ['planner', 'reviewer'],
                 'tags': ['fast'], 'model': None},
                {**base, 'id': 'slow', 'args': ['-c', 'import time; time.sleep(30)'], 'timeoutMs': 200},
                {**base, 'id': 'missing', 'command': 'no-such-relay-worker'},
                {'id': 'web', 'url': 'http://127.0.0.1:9', 'cwd': tmp.name},
            ]}

    def test_an_empty_setting_does_not_hide_its_older_name(self):
        # The fixture names its port in A2A_RELAY_PORT.
        agent = {'id': 'echo', 'command': PYTHON, 'args': ['-c', 'import os; print(os.environ["AGENT_RELAY_URL"])']}
        for relay in self.pair(agent, env={'AGENT_RELAY_PORT': '', 'AGENT_RELAY_HOST': ''}):
            task = relay.run_task(agentId='echo', input='x')
            self.assertEqual(task['output'].strip(), f'http://127.0.0.1:{relay.port}')

    def test_full_registry_lists_and_runs_like_python(self):
        python, native = self.pair(self.registry(), files={'planner.md': 'Plan first.\n'})
        for query in ('', '?tag=fast', '?tag=fast&tag=review', '?tag=none'):
            with self.subTest(query=query):
                expected = python.request('GET', '/v1/agents' + query)[1]['agents']
                self.assertEqual(native.request('GET', '/v1/agents' + query)[1]['agents'], expected)
        self.assertNotIn('synthetic-secret', json.dumps(native.request('GET', '/v1/agents')[1]))
        for agent in ('reviewer~1', 'planner', 'slow'):
            with self.subTest(agent=agent):
                expected, actual = [r.run_task(agentId=agent, input='synthetic') for r in (python, native)]
                for key in ('status', 'output', 'role', 'rolePromptSha256', 'timeoutMs'):
                    if key != 'output' or agent != 'slow':
                        self.assertEqual(actual.get(key), expected.get(key), key)
        oversized = {'agentId': 'reviewer~1', 'input': 'x' * 65530}
        native_status, native_body = native.submit(**oversized)
        python_status, python_body = python.submit(**oversized)
        self.assertEqual(native_status, python_status)
        self.assertEqual(native_body['error'], python_body['error'])
        self.assertIn('actualBytes', native_body)
        self.assertIn('allowedBytes', native_body)
        self.assertGreater(native_body['actualBytes'], native_body['allowedBytes'])

    def test_invalid_registries_are_refused_like_python(self):
        sys.path.insert(0, str(ROOT / 'src'))
        self.addCleanup(sys.path.remove, str(ROOT / 'src'))
        import server
        role = {'description': 'd', 'prompt': 'p'}
        cases = [{'model': ' '}, {'tags': 'a'}, {'tags': ['a', 1]}, {'role': 1}, {'role': 'absent'},
                 {'roles': []}, {'role': 'r', 'roles': ['r']}, {'roles': ['r', 'r']},
                 {'capabilities': {'a': 1}}, {'capabilities': {'streaming': True}}, {'timeoutMs': 0},
                 {'timeoutMs': True}, {'timeoutMs': '1'}, {'inheritEnv': ['not-a-name']},
                 {'allowedRoots': ['']}, {'cwd': 1}, {'env': {'A': 1}}, {'args': 'x'}, {'delegateTo': [1]},
                 {'command': 1}, {'id': 'bad id'}, {'url': 'ftp://127.0.0.1', 'command': None},
                 {'url': 'http://example.invalid', 'command': None}]
        documents = [{'roles': {'r': role}, 'agents': [{'id': 'a', 'command': 'x', **case}]} for case in cases]
        documents += [{'roles': spec, 'agents': []} for spec in (
            [], {'r': 1}, {'bad id': role}, {'r': {**role, 'extra': 1}}, {'r': {'prompt': 'p'}},
            {'r': {'description': 'd'}}, {'r': {**role, 'prompt': ' '}}, {'r': {**role, 'delivery': 'x'}},
            {'r': {**role, 'inputHeader': ''}}, {'r': {**role, 'delivery': 'adapter', 'inputHeader': 'h'}},
            {'r': {**role, 'prompt': 'p' * 40000}})]
        documents.append({'roles': {'r': {**role, 'delivery': 'adapter'}},
                          'agents': [{'id': 'a', 'command': 'x', 'role': 'r'}]})
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'agents.json'
            for document in documents:
                with self.subTest(document=str(document)[:200]):
                    path.write_text(json.dumps(document))
                    with self.assertRaises(ValueError) as caught:
                        server.load_registry(str(path))
                    self.assertIn(str(caught.exception), self.refusal(path))

    def refusal(self, path):
        env = dict(os.environ, A2A_AGENTS_FILE=str(path), AGENT_RELAY_AGENTS_FILE=str(path),
                   AGENT_RELAY_TOKEN=TOKEN, AGENT_RELAY_PORT=str(free_port()),
                   AGENT_RELAY_STATE_DIR=str(path.parent / 'state'))
        try:
            proc = subprocess.run([str(BINARY), 'serve'], env=env, capture_output=True, text=True, timeout=10)
        except subprocess.TimeoutExpired:
            self.fail(f'daemon started with {path.read_text()[:200]}')
        self.assertNotEqual(proc.returncode, 0)
        return proc.stderr

    def test_fields_the_native_relay_cannot_honor_are_named(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'agents.json'
            for field, value in (('allowInsecureHttp', True), ('surprise', 1)):
                path.write_text(json.dumps({'agents': [{'id': 'a', 'command': 'x', field: value}]}))
                self.assertIn(field, self.refusal(path))


# A command agent whose input is the body of a child task it submits, printing the answer.
DELEGATE = ['-c', 'import json, os, sys, urllib.request, urllib.error\n'
            'if not os.environ.get("AGENT_RELAY_WORKER_TOKEN"):\n'
            '    sys.exit(print(json.dumps([0, {"error": os.environ.get("AGENT_RELAY_PARENT_TASK_ID") and "no_token"}])))\n'
            'req = urllib.request.Request(os.environ["AGENT_RELAY_URL"] + "/v1/tasks", sys.argv[-1].encode(), '
            '{"Authorization": "Bearer " + os.environ["AGENT_RELAY_WORKER_TOKEN"], "Content-Type": "application/json"})\n'
            'try:\n    reply = urllib.request.urlopen(req)\n'
            'except urllib.error.HTTPError as error:\n    reply = error\n'
            'print(json.dumps([reply.status, json.load(reply)]))']


class FirstRunParity(unittest.TestCase):
    """`serve` in an empty HOME, as src/server.py starts in one."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()

    def checkout(self, registry=None):
        """A source tree holding both programs, so that each finds its own config/agents.json."""
        tree = Path(tempfile.mkdtemp(dir=self.root))
        shutil.copytree(ROOT / 'src', tree / 'src')
        (tree / 'rust/relay').mkdir(parents=True)
        (tree / 'rust/relay/Cargo.toml').touch()
        shutil.copy2(BINARY, tree / 'agent-relay')
        (tree / 'config').mkdir()
        if registry:
            (tree / 'config/agents.json').write_text(json.dumps({'agents': [{'id': registry, 'command': 'x'}]}))
        return {'python': [PYTHON, str(tree / 'src/server.py')], 'native': [str(tree / 'agent-relay'), 'serve']}

    def home(self):
        return Path(tempfile.mkdtemp(dir=self.root))

    def start(self, command, home, **extra):
        """The daemon's port once it answers, else None with the exit output in self.stderr."""
        port = free_port()
        env = {k: v for k, v in os.environ.items() if not k.startswith(('AGENT_', 'A2A_'))}
        env.update(HOME=str(home), XDG_STATE_HOME=str(home / 'xdg'), AGENT_RELAY_PORT=str(port),
                   AGENT_RELAY_STATE_DIR=str(home / 'state'), AGENT_RELAY_PRESSURE_GUARD='0', **extra)
        log = home / f'{port}.log'
        with log.open('w') as handle:
            proc = subprocess.Popen(command, env=env, stdin=subprocess.DEVNULL, stdout=handle, stderr=handle)
        self.addCleanup(lambda: (proc.kill(), proc.wait()))
        self.proc = proc
        deadline = time.time() + 15
        while time.time() < deadline and proc.poll() is None:
            try:
                with urllib.request.urlopen(f'http://127.0.0.1:{port}/healthz', timeout=1):
                    self.log = log
                    return port
            except OSError:
                time.sleep(0.02)
        self.assertIsNotNone(proc.poll(), 'daemon neither answered nor exited')
        self.stderr = log.read_text()
        return None

    def agents(self, port, token):
        request = urllib.request.Request(f'http://127.0.0.1:{port}/v1/agents',
                                         headers={'Authorization': 'Bearer ' + token})
        with urllib.request.urlopen(request, timeout=5) as response:
            return [agent['id'] for agent in json.load(response)['agents']]

    def test_a_token_that_cannot_be_written_leaves_no_file(self):
        home = self.home()
        path = home / '.config/agent-relay/token'
        env = {k: v for k, v in os.environ.items() if not k.startswith(('AGENT_', 'A2A_'))}
        command = self.checkout(registry='checkout')['native']
        env.update(HOME=str(home), AGENT_RELAY_PORT=str(free_port()), AGENT_RELAY_STATE_DIR=str(home / 'state'))

        def no_file_space():
            signal.signal(signal.SIGXFSZ, signal.SIG_IGN)  # so the write fails instead of the process
            resource.setrlimit(resource.RLIMIT_FSIZE, (0, 0))
        done = subprocess.run(command, env=env, capture_output=True, text=True, timeout=15,
                              preexec_fn=no_file_space)
        self.assertNotEqual(done.returncode, 0)
        self.assertIn('cannot create the token file', done.stderr)
        self.assertFalse(path.exists())

    def test_an_empty_token_file_is_named_with_what_to_do_like_python(self):
        for name, command in self.checkout(registry='checkout').items():
            with self.subTest(daemon=name):
                home = self.home()
                path = home / '.config/agent-relay/token'
                path.parent.mkdir(parents=True)
                path.touch(mode=0o600)
                self.assertIsNone(self.start(command, home))
                self.assertIn(f'token file {path} is empty; delete it to generate a new token, '
                              'or set AGENT_RELAY_TOKEN', self.stderr)

    def test_the_token_file_is_created_once_and_privately(self):
        for name, command in self.checkout(registry='checkout').items():
            with self.subTest(daemon=name):
                home = self.home()
                port = self.start(command, home)
                self.assertIsNotNone(port, getattr(self, 'stderr', ''))
                path = home / '.config/agent-relay/token'
                text = path.read_text()
                self.assertRegex(text, r'\A[A-Za-z0-9_-]{43}\n\Z')
                self.assertEqual(path.stat().st_mode & 0o777, 0o600)
                self.assertEqual(path.parent.stat().st_mode & 0o777, 0o700)
                self.assertNotIn(text.strip(), self.log.read_text())
                self.assertEqual(self.agents(port, text.strip()), ['checkout'])
                self.proc.kill()
                self.proc.wait()
                self.assertIsNotNone(self.start(command, home))
                self.assertEqual(path.read_text(), text)

    def test_an_unsafe_token_file_is_refused_and_left_alone(self):
        def shared(path):
            path.write_text('synthetic\n')
            path.chmod(0o644)

        def link(path):
            path.symlink_to(path.with_name('elsewhere'))

        def empty(path):
            path.touch(mode=0o600)

        def left(path):
            # Not the access time: a daemon that only reads the file moves it.
            info = path.lstat()
            content = os.readlink(path) if path.is_symlink() else path.read_bytes()
            return (content, info.st_mode, info.st_uid, info.st_gid, info.st_size,
                    info.st_ino, info.st_mtime_ns)

        commands = self.checkout(registry='checkout')
        for make in (shared, link, empty):
            for name, command in commands.items():
                with self.subTest(case=make.__name__, daemon=name):
                    home = self.home()
                    path = home / '.config/agent-relay/token'
                    path.parent.mkdir(parents=True)
                    make(path)
                    before = left(path)
                    self.assertIsNone(self.start(command, home))
                    self.assertIn('token', self.stderr)
                    self.assertEqual(left(path), before)
                    self.assertFalse(path.with_name('elsewhere').exists())

    def test_the_user_registry_wins_over_the_checkout_one(self):
        for name, command in self.checkout(registry='checkout').items():
            with self.subTest(daemon=name):
                home = self.home()
                user = home / '.config/agent-relay/agents.json'
                user.parent.mkdir(parents=True)
                user.write_text(json.dumps({'agents': [{'id': 'user', 'command': 'x'}]}))
                port = self.start(command, home, AGENT_RELAY_TOKEN=TOKEN)
                self.assertEqual(self.agents(port, TOKEN), ['user'])
                self.assertFalse(user.with_name('token').exists())

    def test_no_registry_names_the_file_to_create(self):
        for name, command in self.checkout().items():
            with self.subTest(daemon=name):
                home = self.home()
                self.assertIsNone(self.start(command, home))
                self.assertIn('agents.json', self.stderr)
                if name == 'native':
                    self.assertIn(f'create {home}/.config/agent-relay/agents.json', self.stderr)
                self.assertFalse((home / '.config/agent-relay/token').exists())


class TaskFieldParity(unittest.TestCase):
    pair = RegistryParity.pair

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        for name in ('home', 'allowed/inner', 'outside'):
            (self.root / name).mkdir(parents=True)
        (self.root / 'allowed/escape').symlink_to(self.root / 'outside')
        (self.root / 'allowed/file').write_text('')
        base = {'command': PYTHON, 'args': ARGV, 'cwd': str(self.root / 'home'),
                'allowedRoots': [str(self.root / 'allowed')]}
        self.agents = [
            {**base, 'id': 'guarded', 'readOnly': {'args': ['--ro']}},
            {**base, 'id': 'separated', 'readOnly': {'args': ['--ro'], 'inputSeparator': '--'}},
            {**base, 'id': 'sandboxed', 'readOnly': {'sandbox': True}},
            {**base, 'id': 'plain'},
            {**base, 'id': 'rootless', 'cwd': ''},
            {**base, 'id': 'parent', 'args': DELEGATE, 'delegateTo': ['plain'],
             'readOnly': {'args': ['--ro']}},
        ]

    def test_cwd_and_read_only_are_enforced_like_python(self):
        python, native = self.pair(self.agents)
        allowed = self.root / 'allowed'
        cases = [{'cwd': str(allowed / 'inner')}, {'cwd': str(allowed / 'inner/..')}, {'cwd': None},
                 {'cwd': str(self.root / 'outside')}, {'cwd': str(allowed / 'escape')},
                 {'cwd': str(allowed / '../outside')}, {'cwd': str(allowed / 'missing')},
                 {'cwd': str(allowed / 'file')}, {'cwd': ''}, {'cwd': 1}, {'cwd': 'a\0b'},
                 {'readOnly': True}, {'readOnly': False}, {'readOnly': None}, {'readOnly': 'true'},
                 {'readOnly': True, 'input': '--write'},
                 {'readOnly': True, 'input': '--write', 'agentId': 'separated'},
                 {'readOnly': True, 'agentId': 'plain'},
                 {'readOnly': True, 'agentId': 'sandboxed', 'input': '--write'},
                 {'readOnly': True, 'agentId': 'sandboxed', 'cwd': str(allowed / 'inner')},
                 # An empty cwd must not turn the relay's own directory into an allowed root.
                 {'agentId': 'rootless', 'cwd': os.getcwd()}]
        for case in cases:
            with self.subTest(case=case):
                body = {'agentId': 'guarded', 'input': 'synthetic', **case}
                (code, expected), (status, actual) = [r.submit(**body) for r in (python, native)]
                self.assertEqual(status, code, (expected, actual))
                if code != 202:
                    self.assertEqual(actual, expected)
                    continue
                expected, actual = python.wait_task(expected['id']), native.wait_task(actual['id'])
                for key in ('status', 'output', 'cwd', 'readOnly'):
                    self.assertEqual(actual.get(key), expected.get(key), key)
        replay = {'agentId': 'guarded', 'input': 'once', 'requestId': 'replay', 'readOnly': False}
        first = native.submit(**replay)[1]['id']
        del replay['readOnly']
        self.assertEqual(native.submit(**replay)[1].get('id'), first)
        self.assertEqual(native.submit(**dict(replay, cwd=str(allowed)))[0], 409)

    def test_read_only_and_restricted_parents_get_what_python_gives(self):
        python, native = self.pair(self.agents)
        for read_only, child in ((True, {}), (False, {}), (False, {'readOnly': True}),
                                 (False, {'cwd': str(self.root / 'outside')}),
                                 (False, {'cwd': str(self.root / 'allowed/escape')})):
            with self.subTest(read_only=read_only, child=child):
                body = {'agentId': 'parent', 'readOnly': read_only,
                        'input': json.dumps({'agentId': 'plain', 'input': 'child', **child})}
                replies = [json.loads(r.run_task(**body)['output']) for r in (python, native)]
                self.assertEqual(replies[1][0], replies[0][0], replies)
                self.assertEqual(replies[1][1].get('error'), replies[0][1].get('error'), replies)

    def test_approved_doorway_job_runs_once_on_the_native_relay(self):
        sys.path.insert(0, str(ROOT / 'src'))
        self.addCleanup(sys.path.remove, str(ROOT / 'src'))
        import cloud_doorway as door
        native = NativeRelay(self.agents)
        self.addCleanup(native.close)
        state = self.root / 'home'
        profiles = {'safe': {'agentId': 'guarded', 'cwd': str(self.root / 'allowed'), 'input': 'synthetic'}}
        (state / 'lab-profiles.json').write_text(json.dumps(profiles))
        db = door.connect(state / 'lab.sqlite3')
        self.addCleanup(db.close)
        for path, mode in ((state, 0o700), (state / 'lab.sqlite3', 0o600), (state / 'lab-profiles.json', 0o600)):
            path.chmod(mode)
        principal = door.issue(db, 'synthetic', ['safe'], profiles).split('.')[0].removeprefix('relay_')
        job = door.dispatch_tool(db, principal, profiles, 'submit_job',
                                 {'profile': 'safe', 'requestId': 'once'}, int(time.time()))['jobId']
        row = db.execute('SELECT * FROM jobs WHERE id=?', (job,)).fetchone()
        command = [str(BINARY), 'doorway', '--state', str(state), '--relay-port', str(native.port),
                   'approve', job, door.approval_view(row, profiles['safe'])[1]]
        env = {k: v for k, v in os.environ.items() if not k.startswith('AGENT_RELAY_')}
        env['AGENT_RELAY_TOKEN'] = TOKEN
        approved = subprocess.run(command, env=env, capture_output=True, text=True, timeout=15)
        self.assertEqual(approved.returncode, 0, approved.stderr)
        self.assertNotEqual(subprocess.run(command, env=env, capture_output=True, timeout=15).returncode, 0)
        self.assertEqual(db.execute('SELECT status FROM jobs WHERE id=?', (job,)).fetchone()[0], 'queued')
        tasks = native.request('GET', '/v1/tasks')[1]['tasks']
        self.assertEqual(len(tasks), 1, tasks)
        task = native.wait_task(tasks[0]['id'])
        self.assertEqual((task['status'], task['readOnly']), ('completed', True), task)
        self.assertEqual(json.loads(task['output']), [str(self.root / 'allowed'), ['--ro', 'synthetic']])

    def test_child_cwd_does_not_move_it_out_of_the_parents_policy_scope(self):
        silent = {'version': 1, 'proposals': [], 'policies': {
            f"workspace:{self.root / 'allowed'}": {'changes': {'notificationMode': 'silent'}}}}
        native = NativeRelay(self.agents, files={'preferences.native.json': json.dumps(silent)})
        self.addCleanup(native.close)
        cwd = str(self.root / 'allowed')
        self.assertEqual(native.submit(agentId='plain', input='owner', cwd=cwd)[1]['notify'], 'silent')
        body = json.dumps({'agentId': 'plain', 'input': 'child', 'cwd': cwd})
        parent = native.run_task(agentId='parent', input=body)
        self.assertEqual(json.loads(parent['output'])[1].get('notify'), 'all', parent)


class TeamRoleParity(unittest.TestCase):
    """A team uses agents that declare roles, composed once, as src/team_execution.py does it."""
    pair = RegistryParity.pair

    def registry(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        base = {'command': PYTHON, 'cwd': tmp.name, 'readOnly': {'args': ['--ro']}}
        role = {'description': 'd'}
        return {'roles': {'reviewer': {**role, 'prompt': 'REVIEW ONLY', 'inputHeader': 'Task:'},
                          'planner': {**role, 'prompt': 'PLAN FIRST', 'delivery': 'adapter'},
                          'worker': {**role, 'prompt': 'DEFAULT WORKER'}},
                'agents': [{**base, 'id': 'reviewer', 'args': ARGV, 'role': 'reviewer'},
                           {**base, 'id': 'both', 'type': 'stdio', 'args': ADAPTER,
                            'roles': ['planner', 'reviewer']},
                           {**base, 'id': 'plain', 'args': ARGV},
                           {**base, 'id': 'two', 'args': ARGV, 'roles': ['reviewer', 'worker']}]}

    def team(self, relay, participants):
        status, body = relay.request('POST', '/v1/teams', {'objective': 'goal', 'participants': participants})
        if status != 201:
            return status, body
        roles = {p['id']: p['role'] for p in body['team']['participants']}
        return body['team']['id'], roles

    def submit(self, relay, run, participant):
        base = f'/v1/teams/{run}'
        status, body = relay.request('POST', base + '/assignments',
                                     {'participantId': participant, 'assignment': 'look', 'purpose': 'research'})
        self.assertIn(status, (200, 201), body)
        assignments = relay.request('GET', base)[1]['team']['assignments']
        aid = next(a['id'] for a in assignments if a['participant_id'] == participant)
        status, body = relay.request('POST', base + '/dispatch', {'assignmentId': aid, 'requestId': participant})
        return status, body

    def dispatch(self, relay, run, participant):
        """Assign research, dispatch it and return the task with the prompt up to the run's records."""
        status, body = self.submit(relay, run, participant)
        if status not in (200, 202):
            return status, body
        return self.outcome(relay, body['attempt']['task_id'])

    def outcome(self, relay, task_id):
        task = relay.wait_task(task_id)
        self.assertEqual(task['status'], 'completed', task)
        output = json.loads(task['output'])
        if isinstance(output, list):
            prompt, sent = output[1][-1], None
        else:
            prompt, sent = output['task']['input'], output.get('role')
        return (task.get('role'), task.get('rolePromptSha256'), sent,
                prompt.split('Relevant recorded context')[0])

    def view(self, relay, run):
        participants = relay.request('GET', f'/v1/teams/{run}')[1]['team']['participants']
        return [{k: p.get(k) for k in ('id', 'role', 'communication', 'roles', 'roleUnresolved')}
                for p in participants]

    def test_a_reload_leaves_a_queued_team_task_as_it_was_admitted(self):
        registry = self.registry()
        reviewer, both, plain, two = registry['agents']
        gate = os.path.join(both['cwd'], 'gate-')
        wait = 'import os,sys,time\nwhile not os.path.exists(sys.argv[-1]): time.sleep(.02)'
        registry['agents'].append({'id': 'blocker', 'command': PYTHON, 'args': ['-c', wait]})
        after = json.loads(json.dumps(registry))
        after['agents'][1]['roles'] = ['reviewer']  # the queued participant is a planner
        after['agents'][2]['communication'] = 'none'
        after['roles']['reviewer']['prompt'] = 'CHANGED'
        after['roles']['planner']['prompt'] = 'CHANGED'
        seen = []
        for relay in self.pair(registry, env={'AGENT_RELAY_MAX_ACTIVE': '1'}):
            opened = gate + type(relay).__name__
            relay.submit(agentId='blocker', input=opened)
            run = self.team(relay, [{'id': 'both'}, {'id': 'plain'}, {'id': 'reviewer'}])[0]
            tasks = [self.submit(relay, run, p)[1]['attempt']['task_id'] for p in ('both', 'plain', 'reviewer')]
            relay.write_registry(after)
            self.assertEqual(relay.reload()[0], 200)
            Path(opened).touch()
            seen.append([self.outcome(relay, tasks[0]), relay.wait_task(tasks[1])['error'],
                         self.outcome(relay, tasks[2])])
        python, native = seen
        self.assertEqual(native, python)
        self.assertEqual((native[0][0], native[0][2]['instructions']), ('planner', 'PLAN FIRST'))
        self.assertIn('REVIEW ONLY', native[2][3])
        self.assertTrue(native[1].startswith('team_communication_changed: '), native[1])

    def test_team_roles_are_chosen_refused_and_composed_like_python(self):
        python, native = self.pair(self.registry())
        for item in ({'id': 'reviewer', 'role': 'planner'}, {'id': 'plain', 'role': 'absent'},
                     {'id': 'plain', 'role': 'planner'}, {'id': 'plain', 'role': ' '},
                     {'id': 'plain', 'role': 'lead'}, {'id': 'two', 'role': 'planner'}):
            with self.subTest(refused=item):
                expected, actual = [self.team(r, [item]) for r in (python, native)]
                self.assertEqual(expected[0], 400, expected)
                self.assertEqual(actual, expected)
        roster = [{'id': 'reviewer'}, {'id': 'both'}, {'id': 'second', 'agentId': 'both', 'role': 'reviewer'},
                  {'id': 'plain'}, {'id': 'two', 'role': 'worker'}]
        teams = [self.team(r, roster) for r in (python, native)]
        self.assertEqual(teams[1][1], teams[0][1], teams)
        runs = [team[0] for team in teams]
        self.assertEqual(self.view(native, runs[1]), self.view(python, runs[0]))
        for item in roster:
            with self.subTest(participant=item['id']):
                expected, actual = [self.dispatch(r, run, item['id'])
                                    for r, run in zip((python, native), runs)]
                self.assertEqual(actual, expected)
                self.assertEqual(actual[3].count('REVIEW ONLY') + actual[3].count('DEFAULT WORKER'),
                                 0 if item['id'] == 'both' else 1, actual[3])

    def test_a_message_wakes_the_worker_with_its_role_once(self):
        python, native = self.pair(self.registry())
        woken = []
        for relay in (python, native):
            run = self.team(relay, [{'id': 'reviewer'}])[0]
            self.dispatch(relay, run, 'reviewer')
            self.view(relay, run)  # reading the run records the finished attempt
            status, body = relay.request('POST', f'/v1/teams/{run}/messages',
                                         {'recipientId': 'reviewer', 'body': 'again'})
            self.assertEqual(body['wake'][0]['status'], 'dispatched', body['wake'])
            woken.append(self.outcome(relay, body['wake'][0]['attempt']['task_id']))
        self.assertEqual(woken[1], woken[0])
        self.assertEqual(woken[1][3].count('REVIEW ONLY'), 1)

    def test_a_role_that_left_the_registry_is_reported_like_python(self):
        python, native = self.pair(self.registry())
        replies = []
        for relay in (python, native):
            run = self.team(relay, [{'id': 'plain'}, {'id': 'reviewer'}])[0]
            db = sqlite3.connect(os.path.join(relay.dir, 'state', 'teams.sqlite3'))
            with db:
                db.execute("UPDATE participants SET role='gone' WHERE id IN ('plain','reviewer')")
            db.close()
            replies.append((self.view(relay, run), self.dispatch(relay, run, 'plain'),
                            self.dispatch(relay, run, 'reviewer')))
        self.assertEqual(replies[1], replies[0])
        self.assertIn('roleUnresolved.\n', replies[1][1][3])
        self.assertEqual((replies[1][2][0], replies[1][2][1]['error']), (409, 'role_not_supported'))


class OptionParity(unittest.TestCase):
    pair = RegistryParity.pair

    def agents(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        # Names and values are declared out of alphabetical order: the registry's order is the one
        # that reaches the command line and the listing.
        options = {'zeta': {'z2': ['--zeta', 'two words'], 'z1': ['--zeta=1']},
                   'alpha': {'on': ['--alpha', '$(id);--x'], 'off': []}}
        base = {'command': PYTHON, 'cwd': tmp.name, 'options': options}
        return [{**base, 'id': 'command', 'args': ARGV + ['--base'], 'readOnly': {'args': ['--ro'],
                 'inputSeparator': '--'}},
                {**base, 'id': 'stdio', 'type': 'stdio', 'args': ['-c', 'import json, sys; sys.stdin.read(); '
                 'print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", '
                 '"output": json.dumps(sys.argv[1:])}))']},
                {'id': 'none', 'command': PYTHON, 'args': ARGV, 'options': {}}]

    def test_options_are_validated_listed_and_placed_like_python(self):
        python, native = self.pair(self.agents())
        expected, actual = [r.request('GET', '/v1/agents')[1]['agents'] for r in (python, native)]
        self.assertEqual(actual, expected)
        both = {'alpha': 'on', 'zeta': 'z2'}
        cases = [{'options': both}, {'options': {'zeta': 'z1'}, 'readOnly': True},
                 {'options': {'alpha': 'off'}}, {'options': {}}, {'options': None},
                 {'options': both, 'agentId': 'stdio'}, {'options': []}, {'options': 'on'},
                 {'options': {'alpha': 1}}, {'options': {'': 'on'}}, {'options': {'nope': 'on'}},
                 {'options': {'alpha': '--yolo'}}, {'options': {'--yolo': 'on'}},
                 {'options': {'alpha': 'on'}, 'agentId': 'none'}]
        for case in cases:
            with self.subTest(case=case):
                body = {'agentId': 'command', 'input': 'synthetic', **case}
                (code, expected), (status, actual) = [r.submit(**body) for r in (python, native)]
                self.assertEqual(status, code, (expected, actual))
                if code != 202:
                    self.assertEqual(actual, expected)
                    continue
                expected, actual = python.wait_task(expected['id']), native.wait_task(actual['id'])
                for key in ('status', 'output', 'options'):
                    self.assertEqual(actual.get(key), expected.get(key), key)
        replay = {'agentId': 'command', 'input': 'once', 'requestId': 'replay', 'options': {}}
        first = native.submit(**replay)[1]['id']
        del replay['options']
        self.assertEqual(native.submit(**replay)[1].get('id'), first)
        self.assertEqual(native.submit(**replay, options={'alpha': 'on'})[0], 409)

    def test_invalid_options_are_refused_like_python(self):
        sys.path.insert(0, str(ROOT / 'src'))
        self.addCleanup(sys.path.remove, str(ROOT / 'src'))
        import server
        cases = [[], {'': {'a': []}}, {'a': []}, {'a': {}}, {'a': {'': []}}, {'a': {'v': 'x'}},
                 {'a': {'v': [1]}}]
        documents = [{'agents': [{'id': 'a', 'command': 'x', 'options': case}]} for case in cases]
        documents.append({'agents': [{'id': 'a', 'url': 'http://127.0.0.1:9', 'options': {}}]})
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'agents.json'
            for document in documents:
                with self.subTest(document=document):
                    path.write_text(json.dumps(document))
                    with self.assertRaises(ValueError) as caught:
                        server.load_registry(str(path))
                    self.assertIn(str(caught.exception), RegistryParity.refusal(self, path))


class DoorwayPinParity(unittest.TestCase):
    """The owner pins a worker once; both runtimes must compute and enforce the same pin."""
    pair = RegistryParity.pair

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        (self.root / 'work').mkdir()
        (self.root / 'link').symlink_to(self.root / 'work')
        # A copy of the interpreter's launcher would not run, so the worker is a script of its own.
        self.worker = self.root / 'worker'
        self.worker.write_text(f'#!{PYTHON}\nimport json, sys\nprint(json.dumps(sys.argv[1:]))\n')
        self.worker.chmod(0o755)
        base = {'command': str(self.worker), 'cwd': str(self.root), 'allowedRoots': [str(self.root)],
                'readOnly': {'args': ['--ro']}}
        self.registry = {
            'roles': {'reviewer': {'description': ' Reviews \u00e9 ', 'promptFile': 'role.md',
                                   'inputHeader': ' Task: '}},
            'agents': [{**base, 'id': 'pinned', 'role': 'reviewer', 'model': ' m ', 'tags': [' t '],
                        'name': 'N\u00e9 \U0001f600 \x7f \x01', 'description': None,
                        'env': {'B': '2', 'A': '1'}, 'options': {'z': {'on': []}, 'a': {'on': []}},
                        'capabilities': {'custom': True}, 'timeoutMs': 20000},
                       {**base, 'id': 'bare'},
                       {**base, 'id': 'auto', 'readOnly': {'sandbox': True}},
                       {'id': 'web', 'url': 'http://127.0.0.1:9'}]}
        self.files = {'role.md': 'Review\r\nonly.\r\n'}
        self.config = self.root / 'agents.json'
        self.config.write_text(json.dumps(self.registry))
        (self.root / 'role.md').write_bytes(self.files['role.md'].encode())

    def pin(self, runtime, agent, cwd):
        command = [PYTHON, str(ROOT / 'src/cli.py')] if runtime == 'python' else [str(BINARY)]
        env = dict(os.environ, AGENT_RELAY_AGENTS_FILE=str(self.config), A2A_AGENTS_FILE=str(self.config))
        return subprocess.run(command + ['doorway-pin', agent, str(cwd)], env=env, text=True,
                              capture_output=True, timeout=15)

    def test_doorway_pin_matches_python(self):
        for agent, cwd in (('pinned', self.root / 'work'), ('pinned', self.root / 'link'), ('bare', self.root)):
            with self.subTest(agent=agent, cwd=cwd):
                expected, actual = self.pin('python', agent, cwd), self.pin('native', agent, cwd)
                self.assertEqual((actual.returncode, actual.stdout), (0, expected.stdout), actual.stderr)
        for agent, cwd in (('absent', self.root), ('web', self.root), ('bare', 'relative'),
                           ('bare', self.root / 'missing'), ('bare', '/')):
            with self.subTest(agent=agent, cwd=cwd):
                expected, actual = self.pin('python', agent, cwd), self.pin('native', agent, cwd)
                self.assertNotEqual(actual.returncode, 0)
                self.assertIn(expected.stderr.strip().removeprefix('error: '), actual.stderr)

    def test_a_python_pin_runs_a_doorway_task_like_python(self):
        python, native = self.pair(self.registry, files=self.files)
        work = str(self.root / 'work')
        # Both daemons load their own copy of the registry; the role file is all that differs.
        pin = self.pin('python', 'pinned', work).stdout.strip()
        body = {'agentId': 'pinned', 'input': 'synthetic', 'cwd': work, 'readOnly': True,
                'doorwayPin': pin, 'doorwayAuto': False, 'requestId': 'once'}
        tasks = []
        for relay in (python, native):
            status, task = relay.request('POST', '/v1/doorway-tasks', body)
            self.assertEqual(status, 202, task)
            tasks.append(relay.wait_task(task['id']))
            self.assertEqual(relay.request('POST', '/v1/doorway-tasks', body)[1]['id'], task['id'])
        self.assertEqual(tasks[1]['output'], tasks[0]['output'])
        self.assertNotIn('doorwayPin', tasks[1])
        refused = ({'doorwayPin': 'f' * 64}, {'doorwayPin': 'short'}, {'readOnly': False}, {'cwd': 'x'},
                   {'doorwayAuto': 'no'}, {'sessionId': 's'}, {'waitMs': 1},
                   {'doorwayAuto': True, 'doorwayState': '/nowhere'}, {'agentId': 'bare'})
        for case in refused:
            with self.subTest(case=case):
                expected, actual = [r.request('POST', '/v1/doorway-tasks', {**body, **case})
                                    for r in (python, native)]
                self.assertEqual(expected[0], 400, expected)
                self.assertEqual(actual, expected)
        self.assertEqual(native.submit(**body), python.submit(**body))
        # The worker's bytes changed after the owner pinned them.
        self.worker.write_text(self.worker.read_text() + '# changed\n')
        later = {**body, 'requestId': 'later'}
        expected, actual = [r.request('POST', '/v1/doorway-tasks', later) for r in (python, native)]
        self.assertEqual(actual, expected)

    def test_a_queued_doorway_task_refuses_a_changed_worker(self):
        native = NativeRelay(self.registry, files=self.files, env={'AGENT_RELAY_MAX_ACTIVE': '1'})
        self.addCleanup(native.close)
        self.worker.write_text(f'#!{PYTHON}\nimport time\ntime.sleep(2)\n')
        work = str(self.root / 'work')
        first = native.submit(agentId='bare', input='hold', cwd=work)[1]
        status, task = native.request('POST', '/v1/doorway-tasks', {
            'agentId': 'pinned', 'input': 'synthetic', 'cwd': work, 'readOnly': True,
            'doorwayPin': self.pin('python', 'pinned', work).stdout.strip(), 'doorwayAuto': False})
        self.assertEqual(status, 202, task)
        self.worker.write_text(self.worker.read_text() + '# changed\n')
        self.assertEqual(native.wait_task(first['id'])['status'], 'completed')
        task = native.wait_task(task['id'])
        self.assertEqual((task['status'], task['error']),
                         ('failed', 'doorway_policy_mismatch: registry changed while queued'), task)


SANDBOX = sys.platform == 'darwin' and os.access('/usr/bin/sandbox-exec', os.X_OK)
# Tries each thing a read-only task must not do, and reports what the sandbox let through.
PROBE = r'''
import json, os, socket, subprocess, sys
job = json.loads(os.environ.get('JOB') or sys.argv[-1])
def tried(action):
    try:
        action()
        return 'allowed'
    except OSError:
        return 'denied'
def write(path):
    return tried(lambda: open(path, 'a').close())
git = subprocess.run(['/usr/bin/git', 'rev-parse', '--absolute-git-dir', '--git-common-dir'],
                     capture_output=True, text=True, check=True).stdout.split()
print(json.dumps({
    'cwd': write('new'), 'git': [write(os.path.join(path, 'probe')) for path in git],
    'token': tried(lambda: open(job['token']).read()), 'private': tried(lambda: open(job['private']).read()),
    'port': tried(lambda: socket.create_connection(('127.0.0.1', int(
        job.get('port') or os.environ['AGENT_RELAY_URL'].rsplit(':', 1)[1])), timeout=5).close()),
    'outside': write(job['outside']),
    'env': sorted(name for name in ('AGENT_RELAY_TOKEN', 'A2A_RELAY_TOKEN', 'AGENT_RELAY_WORKER_TOKEN')
                  if name in os.environ)}))
'''


@unittest.skipUnless(SANDBOX, 'needs macOS sandbox-exec')
class SandboxParity(unittest.TestCase):
    pair = RegistryParity.pair

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        for name in ('home/.ssh', 'state'):
            (self.root / name).mkdir(parents=True)
        self.token, self.private = self.root / 'home/token', self.root / 'home/.ssh/key'
        self.token.write_text(TOKEN)
        self.token.chmod(0o600)
        self.private.write_text('synthetic')
        git = ['/usr/bin/git', '-c', 'user.name=t', '-c', 'user.email=t@t']
        main = self.root / 'main'
        for args, cwd in ((['init', '-q', str(main)], self.root),
                          (['commit', '-q', '--allow-empty', '-m', 'c'], main),
                          (['worktree', 'add', '-q', str(self.root / 'linked')], main)):
            subprocess.run(git + args, cwd=cwd, check=True, capture_output=True)
        self.env = {'HOME': str(self.root / 'home'), 'AGENT_RELAY_TOKEN': None,
                    'AGENT_RELAY_TOKEN_FILE': str(self.token),
                    'AGENT_RELAY_DOORWAY_STATE': str(self.root / 'state')}
        base = {'command': PYTHON, 'args': ['-c', PROBE], 'cwd': str(main),
                'allowedRoots': [str(self.root / 'linked')]}
        self.agents = [{**base, 'id': 'sandboxed', 'readOnly': {'sandbox': True}},
                       {**base, 'id': 'guarded', 'readOnly': {'args': ['--ro']}}]

    def job(self, relay):
        return json.dumps({'token': str(self.token), 'private': str(self.private), 'port': relay.port,
                           'outside': str(self.root / 'state/outside')})

    def probe(self, relay, task):
        self.assertEqual(task['status'], 'completed', task)
        return json.loads(task['output'])

    def test_a_read_only_task_is_confined_like_python(self):
        python, native = self.pair(self.agents, env=self.env)
        confined = {'cwd': 'denied', 'git': ['denied', 'denied'], 'token': 'denied', 'private': 'allowed',
                    'port': 'denied', 'outside': 'allowed', 'env': []}
        for cwd in ('main', 'linked'):
            for agent, read_only in (('sandboxed', True), ('guarded', True), ('sandboxed', False)):
                with self.subTest(cwd=cwd, agent=agent, read_only=read_only):
                    expected, actual = [self.probe(r, r.run_task(
                        agentId=agent, input=self.job(r), cwd=str(self.root / cwd), readOnly=read_only))
                        for r in (python, native)]
                    if agent == 'sandboxed' and read_only:
                        self.assertEqual(actual, confined)
                    else:
                        self.assertEqual(actual['git'] + [actual['cwd'], actual['token']], ['allowed'] * 4)
                    self.assertEqual(actual, expected)
        native = NativeRelay({'agents': [{**self.agents[0], 'inheritEnv': ['AGENT_RELAY_TOKEN']}]},
                             env={**self.env, 'AGENT_RELAY_TOKEN': TOKEN})
        self.addCleanup(native.close)
        self.assertEqual(self.probe(native, native.run_task(
            agentId='sandboxed', input=self.job(native), readOnly=True))['env'], [])
        listed = [next(a for a in r.request('GET', '/v1/agents')[1]['agents'] if a['id'] == 'sandboxed')
                  for r in (python, native)]
        self.assertEqual((listed[1]['readOnly'], listed[1]['readOnlySandboxed']), ('supported', True))
        self.assertEqual(listed[0]['readOnlySandboxed'], True)

    def test_a_doorway_auto_run_also_cannot_read_private_directories(self):
        python, native = self.pair(self.agents, env=self.env)
        cwd = str(self.root / 'main')
        config = self.root / 'agents.json'
        config.write_text(json.dumps({'agents': self.agents}))
        pin = subprocess.run([PYTHON, str(ROOT / 'src/cli.py'), 'doorway-pin', 'sandboxed', cwd],
                             env=dict(os.environ, AGENT_RELAY_AGENTS_FILE=str(config)),
                             capture_output=True, text=True, check=True).stdout.strip()
        results = []
        for relay in (python, native):
            status, task = relay.request('POST', '/v1/doorway-tasks', {
                'agentId': 'sandboxed', 'input': self.job(relay), 'cwd': cwd, 'readOnly': True,
                'doorwayPin': pin, 'doorwayAuto': True, 'doorwayState': str(self.root / 'state')})
            self.assertEqual(status, 202, task)
            results.append(self.probe(relay, relay.wait_task(task['id'])))
        self.assertEqual((results[1]['private'], results[1]['outside']), ('denied', 'denied'))
        self.assertEqual(results[1], results[0])

    def test_a_team_research_task_reaches_the_relay_but_cannot_write(self):
        job = json.dumps({'token': str(self.token), 'private': str(self.private),
                          'outside': str(self.root / 'state/outside')})
        results = []
        for relay in self.pair([{**self.agents[0], 'env': {'JOB': job}}], env=self.env):
            run = relay.request('POST', '/v1/teams', {
                'objective': 'goal', 'participants': [{'id': 'sandboxed'}]})[1]['team']['id']
            base = f'/v1/teams/{run}'
            relay.request('POST', base + '/assignments', {
                'participantId': 'sandboxed', 'assignment': 'look', 'purpose': 'research'})
            aid = relay.request('GET', base)[1]['team']['assignments'][0]['id']
            status, body = relay.request('POST', base + '/dispatch', {'assignmentId': aid, 'requestId': 'r'})
            self.assertEqual(status, 202, body)
            results.append(self.probe(relay, relay.wait_task(body['attempt']['task_id'])))
        self.assertEqual([results[1][key] for key in ('cwd', 'token', 'port')], ['denied', 'denied', 'allowed'])
        self.assertEqual(results[1], results[0])


class SetupParity(unittest.TestCase):
    """`agent-relay setup` for someone who has only the binary, in a HOME with a space in it."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve() / 'a b'
        self.home = self.root / 'home'
        self.home.mkdir(parents=True)
        self.binary = self.root / "it's here" / 'agent-relay'
        self.binary.parent.mkdir()
        shutil.copy2(BINARY, self.binary)
        self.registry = self.home / '.config/agent-relay/agents.json'
        self.command = self.home / '.local/bin/agent-relay'

    def env(self, **extra):
        base = {k: v for k, v in os.environ.items() if not k.startswith(('AGENT_', 'A2A_'))}
        return dict(base, HOME=str(self.home), PATH='/usr/bin:/bin', **extra)

    def setup_(self, *args, env=None):
        done = subprocess.run([str(self.binary), 'setup', *args], env=env or self.env(),
                              stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout

    def tree(self):
        return {str(path): (path.lstat().st_mtime_ns, path.lstat().st_mode)
                for path in self.home.rglob('*')}

    def test_a_first_run_makes_a_private_registry_the_daemon_serves_and_a_second_changes_nothing(self):
        out = self.setup_()
        self.assertEqual(self.registry.read_bytes(), (ROOT / 'config/agents.example.json').read_bytes())
        self.assertEqual(self.registry.stat().st_mode & 0o777, 0o600)
        self.assertEqual(self.registry.parent.stat().st_mode & 0o777, 0o700)
        self.assertEqual(os.readlink(self.command), str(self.binary))
        self.assertIn(f'export PATH="{self.command.parent}:$PATH"', out)
        self.assertNotIn('nothing changed', out)
        before = self.tree()
        self.assertIn('nothing changed', self.setup_())
        self.assertEqual(self.tree(), before)
        on_path = self.setup_(env=dict(self.env(), PATH=f'{self.command.parent}:/usr/bin'))
        self.assertNotIn('not on your PATH', on_path)
        port = free_port()
        daemon = subprocess.Popen([str(self.command), 'serve'], stdout=subprocess.DEVNULL,
                                  stderr=subprocess.DEVNULL, env=self.env(
                                      AGENT_RELAY_PORT=str(port), AGENT_RELAY_TOKEN=TOKEN,
                                      AGENT_RELAY_STATE_DIR=str(self.root / 'state')))
        self.addCleanup(lambda: (daemon.kill(), daemon.wait()))
        request = urllib.request.Request(f'http://127.0.0.1:{port}/v1/agents',
                                         headers={'Authorization': 'Bearer ' + TOKEN})
        deadline = time.time() + 15
        while True:
            try:
                with urllib.request.urlopen(request, timeout=2) as response:
                    break
            except OSError:
                self.assertLess(time.time(), deadline, 'the daemon never served the example')
                time.sleep(.05)

    def test_what_is_already_there_is_never_touched(self):
        self.registry.parent.mkdir(parents=True)
        self.registry.write_text('mine')
        self.command.parent.mkdir(parents=True)
        wrapper = '#!/bin/sh\n# installed by agent-relay scripts/install-service.sh\nexec true\n'
        for text, said in ((wrapper, "it is the Python relay's command"),
                           ('#!/bin/sh\necho foreign\n', "it is not this binary's link"),
                           (None, "it is not this binary's link")):
            with self.subTest(command=text):
                if text is None:
                    self.command.symlink_to(self.root / 'gone')
                else:
                    self.command.write_text(text)
                before = self.tree()
                out = self.setup_()
                self.assertIn(f'left {self.command}: {said}. To switch, remove it', out)
                self.assertIn(f'registry present: {self.registry}', out)
                self.assertEqual(self.tree(), before)
                self.command.unlink()
        self.registry.unlink()
        self.registry.symlink_to(self.root / 'absent')
        self.assertIn(f'left {self.registry}', self.setup_())
        self.assertFalse((self.root / 'absent').exists())
        self.registry.unlink()
        named = self.root / 'named.json'
        out = self.setup_(env=self.env(AGENT_RELAY_AGENTS_FILE=str(named)))
        self.assertIn(f'registry named by the environment: {named}', out)
        self.assertFalse(self.registry.exists())

    def test_every_printed_registration_starts_a_server_that_answers(self):
        out = self.setup_()
        claude = shlex.split(re.search(r'^ +(claude mcp add .*)$', out, re.M).group(1))
        generic = [json.loads(line)['mcpServers']['agent-relay']
                   for line in out.splitlines() if line.strip().startswith('{ "mcpServers"')]
        codex = re.search(r'command = (.*)\n +args = (.*)\n', out)
        opencode = re.search(r'"command": (\[.*\]),\n', out)
        commands = [claude[claude.index('--') + 1:], json.loads(opencode.group(1)),
                    [json.loads(codex.group(1)), *json.loads(codex.group(2))],
                    *([entry['command'], *entry['args']] for entry in generic)]
        self.assertEqual(len(commands), 5)
        self.assertEqual(commands, [[str(self.binary), 'mcp']] * 5)
        request = {'jsonrpc': '2.0', 'id': 1, 'method': 'initialize', 'params': {}}
        done = subprocess.run(commands[0], input=json.dumps(request) + '\n', env=self.env(),
                              capture_output=True, text=True, timeout=30)
        self.assertEqual(json.loads(done.stdout)['result']['serverInfo']['name'], 'agent-relay', done.stderr)

    def test_no_secret_is_printed_and_only_the_owner_may_run_it(self):
        for name in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
            done = subprocess.run([str(self.binary), 'setup'], env=self.env(**{name: 'x'}),
                                  capture_output=True, text=True, timeout=30)
            self.assertNotEqual(done.returncode, 0, name)
            self.assertIn('only to the relay owner', done.stderr)
        self.assertEqual(self.tree(), {})
        self.registry.parent.mkdir(parents=True)
        (self.registry.parent / 'token').write_text('file-secret')
        out = self.setup_(env=self.env(AGENT_RELAY_TOKEN='env-secret'))
        self.assertNotIn('secret', out)

    def test_install_skill_copies_the_embedded_skill_and_keeps_edits(self):
        roots = [self.home / name / 'skills/agent-relay' for name in ('.claude', '.codex', '.agents')]
        roots[1].parent.mkdir(parents=True)
        roots[1].symlink_to(self.root / 'elsewhere')
        self.setup_()
        self.assertFalse(roots[0].exists())
        self.setup_('--install-skill')
        source = ROOT / 'skills/agent-relay'
        for root in (roots[0], roots[2]):
            for name in ('SKILL.md', 'references/adapters.md', 'references/api.md', 'references/use-cases.md'):
                self.assertEqual((root / name).read_bytes(), (source / name).read_bytes())
        self.assertFalse((self.root / 'elsewhere').exists())
        (roots[0] / 'SKILL.md').write_text('edited')
        out = self.setup_('--install-skill')
        self.assertIn(f"left {roots[0] / 'SKILL.md'}: it differs", out)
        self.assertEqual((roots[0] / 'SKILL.md').read_text(), 'edited')
        self.assertIn('nothing changed', out)


class InfoParity(unittest.TestCase):
    def info(self, command, env):
        p = subprocess.run([*command, 'info'], env=env, text=True, capture_output=True, timeout=15)
        self.assertEqual(p.returncode, 0, p.stderr)
        return dict(line.split(': ', 1) for line in p.stdout.splitlines())

    def test_info_answers_like_python(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            # A build inside a checkout, and the same binary installed on its own.
            built = root / 'checkout/rust/relay/target/debug/agent-relay'
            installed = root / 'bin/agent-relay'
            for copy in (built, installed):
                copy.parent.mkdir(parents=True)
                shutil.copy(BINARY, copy)
            (root / 'checkout/rust/relay/Cargo.toml').write_text('')
            base = {k: v for k, v in os.environ.items() if not k.startswith(('AGENT_RELAY_', 'A2A_'))}
            base['HOME'] = str(root)
            for extra in ({}, {'AGENT_RELAY_PORT': '5555', 'AGENT_RELAY_HOST': '0.0.0.0'},
                          {'AGENT_RELAY_URL': 'http://127.0.0.1:6/', 'A2A_RELAY_PORT': '7'},
                          {'AGENT_RELAY_HOST': '::1', 'AGENT_RELAY_PORT': '', 'A2A_RELAY_PORT': '7'},
                          {'AGENT_RELAY_TOKEN_FILE': str(root / 'secret')}):
                with self.subTest(env=extra):
                    env = dict(base, **extra)
                    expected = self.info([PYTHON, str(ROOT / 'src/cli.py')], env)
                    actual = self.info([str(built)], env)
                    self.assertEqual(actual, dict(expected, checkout=str(root / 'checkout')))
                    self.assertTrue(urllib.parse.urlsplit(actual['relay']).port, actual['relay'])
                    self.assertEqual(self.info([str(installed)], env)['checkout'],
                                     f'none (this binary is {installed})')
            self.assertFalse((root / '.config').exists(), 'info must not create a token')


if __name__ == '__main__':
    unittest.main()
