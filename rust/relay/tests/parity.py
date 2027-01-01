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
import http.client
import json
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
import threading
import time
import unittest
import urllib.parse
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

from helper import (BINARY, PYTHON, ROOT, TOKEN, Doorway, Relay, Service, Teams, assert_python_answer, call, free_port,
                    python_answers, send_json, start_http_server, stop_http_server)
from tool_parity import (SessionPressureTools, WorkflowEventTools, UpdateFeedbackTools, AdminReload, WorkflowStepFields,
                         Limits, ServerVersion, ArtifactTools, Autostart, McpParallel, PostTeamMessageKindParity)

if (ROOT / 'src').is_dir():
    from drain import Rehearsal
    from transaction_status import Status


class Parity(unittest.TestCase):
    def setUp(self):
        self.relay = Relay({'id': 'echo', 'command': PYTHON, 'args': ['-c', "print('done')"]})
        self.addCleanup(self.relay.close)
        self.env = dict(self.relay.env, AGENT_RELAY_URL=self.relay.base)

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
        self.relay.stop()
        self.assertEqual(self.cli('inspect', 'tasks', '--json'), tasks)
        self.assertEqual(self.cli('inspect', 'usage', '--json'), usage)
        for args, expected in pages:
            self.assertEqual(self.cli('inspect', 'tasks', '--json', *args), expected)

    def test_worker_refusal(self):
        for variable in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
            env = dict(self.env, **{variable: 'synthetic'})
            for args in (('inbox', 'peek', '--as', 'owner'), ('inspect', 'tasks'), ('inspect', 'usage')):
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

        def refuse_to_wait(request):
            request.rfile.read(int(request.headers.get('Content-Length') or 0))
            requests.append('healthz' if request.path == '/healthz' else request.command)
            if request.command == 'POST':
                send_json(request, 202, {'id': 'task-1', 'status': 'queued'})
            else:
                send_json(request, 400, {'error': 'invalid_wait', 'message': 'secret\nunsafe'})

        server, port = start_http_server(refuse_to_wait)
        self.addCleanup(stop_http_server, server)
        env = dict(self.env, AGENT_RELAY_URL='http://127.0.0.1:%d' % port)
        result = self.mcp_tool('delegate', {'agentId': 'echo', 'input': 'test', 'waitMs': 10}, env)
        self.assertEqual(requests, ['POST', 'GET', 'healthz'])  # is the wait above its limit?
        self.assertEqual(result['id'], 'task-1')
        self.assertTrue(result['waitFailed'])
        self.assertEqual(result['waitError']['error'], 'invalid_wait')
        self.assertNotIn('secret', result['waitError']['message'])

    def test_mcp_worker_scope(self):
        rendezvous = str(self.relay.folder / 'credential.json')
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
        self.assertEqual([a['id'] for a in self.mcp_tool('list_agents', env=env)['agents']], ['helper'])
        self.mcp_tool('get_usage', env=env)
        self.mcp_tool('get_delegation_policy', env=env)
        child = self.mcp_tool('delegate', {'agentId': 'helper', 'input': 'child'}, env)
        self.assertEqual((child['parentTaskId'], child['rootTaskId']), (root['id'], root['id']))
        self.assertEqual(self.mcp_tool('get_task', {'taskId': child['id']}, env)['id'], child['id'])
        self.assertEqual({t['id'] for t in self.mcp_tool('list_tasks', env=env)['tasks']}, {child['id']})
        self.assertEqual(self.mcp_tool('wait_task', {'taskId': child['id'], 'maxWaitMs': 10}, env)['id'], child['id'])
        self.mcp_tool('cancel_task', {'taskId': child['id']}, env)
        for limit, refusal in (({'maxDepth': 0}, 'delegation_depth_exceeded'),
                               ({'maxTasks': 1}, 'delegation_budget_exhausted')):
            with self.subTest(limit=limit):
                (self.relay.folder / 'preferences.json').write_text(json.dumps(
                    {'version': 1, 'revision': 1, 'policies': {'global': {'changes': limit}},
                     'history': [], 'proposals': []}))
                self.assertEqual(self.mcp_tool('list_agents', env=env)['agents'], [])
                self.assertEqual(self.relay.request('POST', '/v1/tasks', {'agentId': 'helper', 'input': 'child'},
                                                    info['token'])[1], {'error': refusal})
        empty = dict(env, AGENT_RELAY_WORKER_TOKEN='', AGENT_RELAY_TOKEN=TOKEN)
        request = {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/list'}
        p = subprocess.run([str(BINARY), 'mcp'], input=json.dumps(request) + '\n',
                           env=empty, capture_output=True, text=True, timeout=15)
        self.assertNotEqual(p.returncode, 0)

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
    """`localhost` relay URLs, which the command line and the MCP server accept."""

    def env(self, url, **extra):
        return dict(os.environ, AGENT_RELAY_URL=url, AGENT_RELAY_TOKEN=TOKEN, **extra)

    def sessions(self, env):
        p = subprocess.run([str(BINARY), 'sessions', 'list'], env=env, capture_output=True, text=True, timeout=15)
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
                status, listed = self.sessions(env)
                self.assertEqual((status, json.loads(listed)), (0, {'sessions': []}))
        p = subprocess.run([str(BINARY), 'mcp'], env=self.env(f'http://localhost:{relay.port}', HTTP_PROXY=through),
                           input=json.dumps({'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call',
                                             'params': {'name': 'list_sessions', 'arguments': {}}}) + '\n',
                           capture_output=True, text=True, timeout=15)
        self.assertFalse(json.loads(p.stdout.splitlines()[0])['result'].get('isError'), p.stdout)
        self.assertEqual(proxied, [])

    def test_localhost_never_sends_the_token_to_another_listener(self):
        seen = []

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                seen.append(self.headers.get('authorization'))
                send_json(self, 200, {'sessions': []})

            def log_message(self, *args):
                pass

        class V6(HTTPServer):
            address_family = socket.AF_INET6

        # A listener on ::1, where `localhost` often resolves first, with no relay on 127.0.0.1.
        server = V6(('::1', 0), Handler)
        self.addCleanup(server.server_close)
        threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True).start()
        self.addCleanup(server.shutdown)
        status, _ = self.sessions(self.env(f'http://localhost:{server.server_port}'))
        self.assertNotEqual(status, 0)
        self.assertEqual(seen, [])

    def test_a_native_relay_listening_on_localhost_is_reached_by_that_name(self):
        relay = Relay({'id': 'echo', 'command': 'x'}, env={'AGENT_RELAY_HOST': 'localhost'})
        self.addCleanup(relay.close)
        self.assertEqual(self.sessions(self.env(f'http://localhost:{relay.port}'))[0], 0)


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
        relay = Relay({'id': 'echo', 'command': 'x'})
        self.addCleanup(relay.close)
        paths = ('/board', '/board/', '/board/index.html', '/board/board.css', '/board/board.js',
                 '/board/?x=1&x=2', '/board/missing', '/board/../server.py', '/board/%2e%2e/server.py',
                 '/board//etc/passwd')
        assets = ROOT / 'rust/relay/src/web/board'
        for headers in ({}, {'Authorization': 'Bearer ' + TOKEN}, {'Authorization': 'Bearer unknown-worker-or-participant'}):
            served = {}
            for method in ('GET', 'POST', 'DELETE'):
                for path in paths:
                    status, kept, body = self.fetch(relay, method, path, headers)
                    if status == 200:
                        name = path.split('?')[0].removeprefix('/board/') or 'index.html'
                        self.assertEqual(body, (assets / name).read_bytes(), path)
                    served[method + ' ' + path] = [status, kept] if status in (200, 301) else [status, json.loads(body)]
            with self.subTest(headers=headers):
                assert_python_answer(self, 'board', served)
        self.assertEqual(self.fetch(relay, 'GET', '/board/', {'Origin': 'http://evil.example'})[0], 403)


RELEASES = 'https://github.com/Ami-Khokhar/agent-relay/releases/tag/'


class ReleaseDiscoveryParity(unittest.TestCase):
    KEYS = ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID')

    def test_check_refuses_worker_and_invalid_version(self):
        env = dict(os.environ)
        for key in self.KEYS:
            proc = subprocess.run([str(BINARY), 'release', 'check', '--installed', '1.0.0'],
                                  env={**env, key: 'test'}, capture_output=True, text=True, timeout=15)
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn('only to the relay owner', proc.stderr)
        proc = subprocess.run([str(BINARY), 'release', 'check', '--installed', '01.0.0'],
                              env=env, capture_output=True, text=True, timeout=15)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn('not semantic versioning', proc.stderr)



ARGV = ['-c', 'import json, os, sys; print(json.dumps([os.getcwd(), sys.argv[1:]]))']
ADAPTER = ['-c', 'import json, sys; request = json.load(sys.stdin); request["task"].pop("id"); '
           'request["task"].pop("sessionId"); print(json.dumps({"protocolVersion": "relay.adapter/v1", '
           '"status": "completed", "output": json.dumps(request, sort_keys=True)}))']


class RegistryParity(unittest.TestCase):
    maxDiff = None

    def start(self, document, **options):
        relay = Relay(document, **options)
        self.addCleanup(relay.close)
        return relay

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
        agent = {'id': 'echo', 'command': PYTHON, 'args': ['-c', 'import os; print(os.environ["AGENT_RELAY_URL"])']}
        port = free_port()
        relay = self.start(agent, port=port, env={'AGENT_RELAY_PORT': '', 'A2A_RELAY_PORT': port, 'AGENT_RELAY_HOST': ''})
        self.assertEqual(relay.run_task(agentId='echo', input='x')['output'].strip(), relay.base)

    def test_full_registry_lists_and_runs_like_python(self):
        registry = self.registry()
        relay = self.start(registry, files={'planner.md': 'Plan first.\n'})
        seen = {query: relay.request('GET', '/v1/agents' + query)[1]['agents']
                for query in ('', '?tag=fast', '?tag=fast&tag=review', '?tag=none')}
        self.assertNotIn('synthetic-secret', json.dumps(seen))
        for agent in ('reviewer~1', 'planner', 'slow'):
            task = relay.run_task(agentId=agent, input='synthetic')
            seen[agent] = {key: task.get(key) or None for key in ('status', 'role', 'rolePromptSha256', 'timeoutMs', 'output')}
        assert_python_answer(self, 'full registry', seen, HOME=registry['agents'][0]['cwd'])
        status, refused = relay.submit(agentId='reviewer~1', input='x' * 65530)
        self.assertEqual((status, refused['error']), (413, 'role_input_too_large'))
        self.assertGreater(refused['actualBytes'], refused['allowedBytes'])

    def test_invalid_registries_are_refused_like_python(self):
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
        self.assert_refused(documents, 'refused registries')

    def assert_refused(self, documents, answers):
        answers = python_answers()[answers]
        self.assertEqual(len(documents), len(answers))
        for document, answer in zip(documents, answers):
            with self.subTest(document=str(document)[:200]):
                self.assertIn(answer, self.refusal(document))

    def refusal(self, document):
        with self.assertRaises(RuntimeError) as refused:
            self.start(document)
        self.assertIn(' exited with ', str(refused.exception))
        return str(refused.exception)

    def test_fields_the_native_relay_cannot_honor_are_named(self):
        for field, value in (('allowInsecureHttp', True), ('surprise', 1)):
            self.assertIn(field, self.refusal({'id': 'a', 'command': 'x', field: value}))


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
    """`serve` in an empty HOME."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.home = self.root / 'home'
        self.token = self.home / '.config/agent-relay/token'

    def checkout(self, registry='checkout'):
        """A source tree with the program in it, so that it finds the tree's own config/agents.json."""
        (self.root / 'rust/relay').mkdir(parents=True)
        (self.root / 'rust/relay/Cargo.toml').touch()
        shutil.copy2(BINARY, self.root / 'agent-relay')
        (self.root / 'config').mkdir()
        if registry:
            (self.root / 'config/agents.json').write_text(json.dumps({'agents': [{'id': registry, 'command': 'x'}]}))

    def start(self, token=None):
        relay = Relay([], folder=self.root, token=token, binary=self.root / 'agent-relay', env={
            'HOME': self.home, 'XDG_CONFIG_HOME': None, 'AGENT_RELAY_AGENTS_FILE': None})
        self.addCleanup(relay.stop)
        return relay

    def refusal(self):
        with self.assertRaises(RuntimeError) as refused:
            self.start()
        self.assertIn(' exited with ', str(refused.exception))
        return str(refused.exception)

    def agents(self, relay):
        return [agent['id'] for agent in relay.request('GET', '/v1/agents')[1]['agents']]

    def test_a_token_that_cannot_be_written_leaves_no_file(self):
        self.checkout()
        env = dict(os.environ, HOME=str(self.home), AGENT_RELAY_PORT=str(free_port()),
                   AGENT_RELAY_STATE_DIR=str(self.root / 'state'))

        def no_file_space():
            signal.signal(signal.SIGXFSZ, signal.SIG_IGN)  # so the write fails instead of the process
            resource.setrlimit(resource.RLIMIT_FSIZE, (0, 0))
        done = subprocess.run([str(self.root / 'agent-relay'), 'serve'], env=env, capture_output=True, text=True,
                              timeout=15, preexec_fn=no_file_space)
        self.assertNotEqual(done.returncode, 0)
        self.assertIn('cannot create the token file', done.stderr)
        self.assertFalse(self.token.exists())

    def test_an_empty_token_file_is_named_with_what_to_do_like_python(self):
        self.checkout()
        self.token.parent.mkdir(parents=True)
        self.token.touch(mode=0o600)
        self.assertIn(f'token file {self.token} is empty; delete it to generate a new token, '
                      'or set AGENT_RELAY_TOKEN', self.refusal())

    def test_the_token_file_is_created_once_and_privately(self):
        self.checkout()
        relay = self.start()
        text = self.token.read_text()
        self.assertRegex(text, r'\A[A-Za-z0-9_-]{43}\n\Z')
        self.assertEqual(self.token.stat().st_mode & 0o777, 0o600)
        self.assertEqual(self.token.parent.stat().st_mode & 0o777, 0o700)
        relay.token = text.strip()
        self.assertEqual(self.agents(relay), ['checkout'])
        relay.kill()
        relay.start()
        self.assertEqual(self.token.read_text(), text)
        self.assertNotIn(text.strip(), relay.output())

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

        self.checkout()
        self.token.parent.mkdir(parents=True)
        for make in (shared, link, empty):
            with self.subTest(case=make.__name__):
                make(self.token)
                before = left(self.token)
                self.assertIn('token', self.refusal())
                self.assertEqual(left(self.token), before)
                self.assertFalse(self.token.with_name('elsewhere').exists())
            self.token.unlink()

    def test_the_user_registry_wins_over_the_checkout_one(self):
        self.checkout()
        self.token.parent.mkdir(parents=True)
        self.token.with_name('agents.json').write_text(json.dumps({'agents': [{'id': 'user', 'command': 'x'}]}))
        self.assertEqual(self.agents(self.start(TOKEN)), ['user'])
        self.assertFalse(self.token.exists())

    def test_no_registry_names_the_file_to_create(self):
        self.checkout(registry=None)
        self.assertIn(f'create {self.home}/.config/agent-relay/agents.json', self.refusal())
        self.assertFalse(self.token.exists())


class TaskFieldParity(unittest.TestCase):
    start, maxDiff = RegistryParity.start, None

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
        relay = self.start(self.agents)
        allowed = self.root / 'allowed'
        cases = [{'cwd': str(allowed / 'inner')}, {'cwd': str(allowed / 'inner/..')}, {'cwd': None},
                 {'cwd': str(self.root / 'outside')}, {'cwd': str(allowed / 'escape')},
                 {'cwd': str(allowed / '../outside')}, {'cwd': str(allowed / 'missing')},
                 {'cwd': str(allowed / 'file')}, {'cwd': ''}, {'cwd': 1}, {'cwd': 'a\0b'},
                 {'readOnly': True}, {'readOnly': False}, {'readOnly': None}, {'readOnly': 'true'},
                 {'readOnly': True, 'input': '--write'},
                 {'readOnly': True, 'input': '--write', 'agentId': 'separated'},
                 {'readOnly': True, 'agentId': 'plain'},
                 # An empty cwd must not turn the relay's own directory into an allowed root.
                 {'agentId': 'rootless', 'cwd': str(relay.folder)}]
        seen = []
        for case in cases:
            status, task = relay.submit(**{'agentId': 'guarded', 'input': 'synthetic', **case})
            if status == 202:
                task = relay.wait_task(task['id'])
                task = {key: task.get(key) for key in ('status', 'output', 'cwd', 'readOnly')}
            seen.append([status, task])
        assert_python_answer(self, 'cwd and readOnly', seen, RELAY=relay.folder, ROOT=self.root)
        replay = {'agentId': 'guarded', 'input': 'once', 'requestId': 'replay', 'readOnly': False}
        first = relay.submit(**replay)[1]['id']
        del replay['readOnly']
        self.assertEqual(relay.submit(**replay)[1].get('id'), first)
        self.assertEqual(relay.submit(**dict(replay, cwd=str(allowed)))[0], 409)

    def test_a_sandboxed_agent_is_read_only_only_where_the_sandbox_exists(self):
        relay = self.start(self.agents)
        status, task = relay.submit(agentId='sandboxed', input='--write', readOnly=True)
        if SANDBOX:
            task = relay.wait_task(task['id'])
            self.assertEqual((task['status'], json.loads(task['output'])),
                             ('completed', [str(self.root / 'home'), ['--write']]))
        else:
            self.assertEqual((status, task), (400, {
                'error': 'read_only_unsupported',
                'message': 'agent sandboxed runs read-only tasks under sandbox-exec, which is available on macOS only'}))

    def test_read_only_and_restricted_parents_get_what_python_gives(self):
        relay = self.start(self.agents)
        seen = []
        for read_only, child in ((True, {}), (False, {}), (False, {'readOnly': True}),
                                 (False, {'cwd': str(self.root / 'outside')}),
                                 (False, {'cwd': str(self.root / 'allowed/escape')})):
            body = json.dumps({'agentId': 'plain', 'input': 'child', **child})
            status, answer = json.loads(relay.run_task(agentId='parent', readOnly=read_only, input=body)['output'])
            seen.append([status, answer.get('error')])
        assert_python_answer(self, 'children of read-only and restricted parents', seen)

    def test_approved_doorway_job_runs_once_on_the_native_relay(self):
        relay = self.start(self.agents)
        door = Doorway(self.root / 'doorway', {'safe': {
            'agentId': 'guarded', 'cwd': str(self.root / 'allowed'), 'input': 'synthetic'}})
        job = door.add_job(door.add_key('key-add', 'synthetic', 'safe')[1], 'safe', 'once')
        approve = '--relay-port', relay.port, 'approve', job, door.approval(job)[1]
        approved = door.run(*approve)
        self.assertEqual(approved.returncode, 0, approved.stderr)
        self.assertNotEqual(door.run(*approve).returncode, 0)
        self.assertEqual(door.status(job), 'queued')
        tasks = relay.request('GET', '/v1/tasks')[1]['tasks']
        self.assertEqual(len(tasks), 1, tasks)
        task = relay.wait_task(tasks[0]['id'])
        self.assertEqual((task['status'], task['readOnly']), ('completed', True), task)
        self.assertEqual(json.loads(task['output']), [str(self.root / 'allowed'), ['--ro', 'synthetic']])

    def test_child_cwd_does_not_move_it_out_of_the_parents_policy_scope(self):
        silent = {'version': 1, 'proposals': [], 'policies': {
            f"workspace:{self.root / 'allowed'}": {'changes': {'notificationMode': 'silent'}}}}
        native = self.start(self.agents, files={'preferences.native.json': json.dumps(silent)})
        cwd = str(self.root / 'allowed')
        self.assertEqual(native.submit(agentId='plain', input='owner', cwd=cwd)[1]['notify'], 'silent')
        body = json.dumps({'agentId': 'plain', 'input': 'child', 'cwd': cwd})
        parent = native.run_task(agentId='parent', input=body)
        self.assertEqual(json.loads(parent['output'])[1].get('notify'), 'all', parent)


class TeamRoleParity(unittest.TestCase):
    """A team uses agents that declare roles, composed once. Stored approvals depend on the exact prompts."""
    start, maxDiff = RegistryParity.start, None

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
        gate = os.path.join(both['cwd'], 'gate')
        wait = 'import os,sys,time\nwhile not os.path.exists(sys.argv[-1]): time.sleep(.02)'
        registry['agents'].append({'id': 'blocker', 'command': PYTHON, 'args': ['-c', wait]})
        after = json.loads(json.dumps(registry))
        after['agents'][1]['roles'] = ['reviewer']  # the queued participant is a planner
        after['agents'][2]['communication'] = 'none'
        after['roles']['reviewer']['prompt'] = 'CHANGED'
        after['roles']['planner']['prompt'] = 'CHANGED'
        relay = self.start(registry, env={'AGENT_RELAY_MAX_ACTIVE': '1'})
        relay.submit(agentId='blocker', input=gate)
        run = self.team(relay, [{'id': 'both'}, {'id': 'plain'}, {'id': 'reviewer'}])[0]
        tasks = [self.submit(relay, run, p)[1]['attempt']['task_id'] for p in ('both', 'plain', 'reviewer')]
        relay.write_registry(after)
        self.assertEqual(relay.reload()[0], 200)
        Path(gate).touch()
        seen = [self.outcome(relay, tasks[0]), relay.wait_task(tasks[1])['error'], self.outcome(relay, tasks[2])]
        self.assertEqual((seen[0][0], seen[0][2]['instructions']), ('planner', 'PLAN FIRST'))
        self.assertIn('REVIEW ONLY', seen[2][3])
        self.assertTrue(seen[1].startswith('team_communication_changed: '), seen[1])
        assert_python_answer(self, 'queued team tasks after a reload', seen)

    def test_team_roles_are_chosen_refused_and_composed_like_python(self):
        relay = self.start(self.registry())
        refused = [self.team(relay, [item]) for item in (
            {'id': 'reviewer', 'role': 'planner'}, {'id': 'plain', 'role': 'absent'}, {'id': 'plain', 'role': 'planner'},
            {'id': 'plain', 'role': ' '}, {'id': 'plain', 'role': 'lead'}, {'id': 'two', 'role': 'planner'})]
        self.assertEqual([status for status, _ in refused], [400] * 6)
        roster = [{'id': 'reviewer'}, {'id': 'both'}, {'id': 'second', 'agentId': 'both', 'role': 'reviewer'},
                  {'id': 'plain'}, {'id': 'two', 'role': 'worker'}]
        run, roles = self.team(relay, roster)
        view = self.view(relay, run)
        prompts = {item['id']: self.dispatch(relay, run, item['id']) for item in roster}
        for name, (_, _, _, prompt) in prompts.items():
            self.assertEqual(prompt.count('REVIEW ONLY') + prompt.count('DEFAULT WORKER'), 0 if name == 'both' else 1, prompt)
        assert_python_answer(self, 'team roles', [refused, roles, view, prompts])

    def test_a_message_wakes_the_worker_with_its_role_once(self):
        relay = self.start(self.registry())
        run = self.team(relay, [{'id': 'reviewer'}])[0]
        self.dispatch(relay, run, 'reviewer')
        self.view(relay, run)  # reading the run records the finished attempt
        status, body = relay.request('POST', f'/v1/teams/{run}/messages', {'recipientId': 'reviewer', 'body': 'again'})
        self.assertEqual(body['wake'][0]['status'], 'dispatched', body['wake'])
        woken = self.outcome(relay, body['wake'][0]['attempt']['task_id'])
        self.assertEqual(woken[3].count('REVIEW ONLY'), 1)
        assert_python_answer(self, 'team worker woken by a message', woken)

    def test_a_role_that_left_the_registry_is_reported_like_python(self):
        relay = self.start(self.registry())
        run = self.team(relay, [{'id': 'plain'}, {'id': 'reviewer'}])[0]
        db = sqlite3.connect(relay.state / 'teams.sqlite3')
        with db:
            db.execute("UPDATE participants SET role='gone' WHERE id IN ('plain','reviewer')")
        db.close()
        seen = self.view(relay, run), self.dispatch(relay, run, 'plain'), self.dispatch(relay, run, 'reviewer')
        self.assertIn('roleUnresolved.\n', seen[1][3])
        self.assertEqual((seen[2][0], seen[2][1]['error']), (409, 'role_not_supported'))
        assert_python_answer(self, 'team role that left the registry', seen)


class OptionParity(unittest.TestCase):
    start, refusal, assert_refused = RegistryParity.start, RegistryParity.refusal, RegistryParity.assert_refused
    maxDiff = None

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
        agents = self.agents()
        relay = self.start(agents)
        seen = [relay.request('GET', '/v1/agents')[1]['agents']]
        both = {'alpha': 'on', 'zeta': 'z2'}
        cases = [{'options': both}, {'options': {'zeta': 'z1'}, 'readOnly': True},
                 {'options': {'alpha': 'off'}}, {'options': {}}, {'options': None},
                 {'options': both, 'agentId': 'stdio'}, {'options': []}, {'options': 'on'},
                 {'options': {'alpha': 1}}, {'options': {'': 'on'}}, {'options': {'nope': 'on'}},
                 {'options': {'alpha': '--yolo'}}, {'options': {'--yolo': 'on'}},
                 {'options': {'alpha': 'on'}, 'agentId': 'none'}]
        for case in cases:
            status, task = relay.submit(**{'agentId': 'command', 'input': 'synthetic', **case})
            if status == 202:
                task = relay.wait_task(task['id'])
                task = {key: task.get(key) for key in ('status', 'output', 'options')}
            seen.append([status, task])
        assert_python_answer(self, 'options', seen, HOME=agents[0]['cwd'], RELAY=relay.folder)
        replay = {'agentId': 'command', 'input': 'once', 'requestId': 'replay', 'options': {}}
        first = relay.submit(**replay)[1]['id']
        del replay['options']
        self.assertEqual(relay.submit(**replay)[1].get('id'), first)
        self.assertEqual(relay.submit(**replay, options={'alpha': 'on'})[0], 409)

    def test_invalid_options_are_refused_like_python(self):
        cases = [[], {'': {'a': []}}, {'a': []}, {'a': {}}, {'a': {'': []}}, {'a': {'v': 'x'}},
                 {'a': {'v': [1]}}]
        documents = [{'agents': [{'id': 'a', 'command': 'x', 'options': case}]} for case in cases]
        documents.append({'agents': [{'id': 'a', 'url': 'http://127.0.0.1:9', 'options': {}}]})
        self.assert_refused(documents, 'refused options')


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
    start = RegistryParity.start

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
                    'AGENT_RELAY_TOKEN_FILE': str(self.token)}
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
        relay = self.start(self.agents, env=self.env)
        confined = {'cwd': 'denied', 'git': ['denied', 'denied'], 'token': 'denied', 'private': 'allowed',
                    'port': 'denied', 'outside': 'allowed', 'env': []}
        free = {**confined, 'cwd': 'allowed', 'git': ['allowed', 'allowed'], 'token': 'allowed', 'port': 'allowed',
                'env': ['AGENT_RELAY_WORKER_TOKEN']}
        for cwd in ('main', 'linked'):
            for agent, read_only, expected in (('sandboxed', True, confined), ('guarded', True, {**free, 'env': []}),
                                               ('sandboxed', False, free)):
                with self.subTest(cwd=cwd, agent=agent, read_only=read_only):
                    self.assertEqual(self.probe(relay, relay.run_task(
                        agentId=agent, input=self.job(relay), cwd=str(self.root / cwd), readOnly=read_only)), expected)
        listed = next(a for a in relay.request('GET', '/v1/agents')[1]['agents'] if a['id'] == 'sandboxed')
        self.assertEqual((listed['readOnly'], listed['readOnlySandboxed']), ('supported', True))
        relay = self.start({**self.agents[0], 'inheritEnv': ['AGENT_RELAY_TOKEN']}, env={**self.env, 'AGENT_RELAY_TOKEN': TOKEN})
        self.assertEqual(self.probe(relay, relay.run_task(
            agentId='sandboxed', input=self.job(relay), readOnly=True))['env'], [])

    def test_a_team_research_task_reaches_the_relay_but_cannot_write(self):
        job = json.dumps({'token': str(self.token), 'private': str(self.private),
                          'outside': str(self.root / 'state/outside')})
        relay = self.start({**self.agents[0], 'env': {'JOB': job}}, env=self.env)
        team = Teams(relay)
        run = team.create_run('goal', [{'id': 'sandboxed'}])['id']
        assignment = team.assign(run, 'sandboxed', 'look', purpose='research')
        attempt = team.ask('POST', f'/{run}/dispatch', {'assignmentId': assignment, 'requestId': 'r'})['attempt']
        self.assertEqual(self.probe(relay, relay.wait_task(attempt['task_id'])), {
            'cwd': 'denied', 'git': ['denied', 'denied'], 'token': 'denied', 'private': 'allowed',
            'port': 'allowed', 'outside': 'allowed', 'env': []})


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
        return dict(os.environ, HOME=str(self.home), PATH='/usr/bin:/bin', **extra)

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
        daemon = Service([str(self.command), 'serve'], self.root, self.env(
            AGENT_RELAY_PORT=str(port), AGENT_RELAY_TOKEN=TOKEN, AGENT_RELAY_STATE_DIR=str(self.root / 'state')), port)
        self.addCleanup(daemon.stop)
        daemon.start()
        status, listed = call(daemon.base, 'GET', '/v1/agents', token=TOKEN)
        self.assertEqual((status, [agent['id'] for agent in listed['agents']]),
                         (200, [agent['id'] for agent in json.loads(self.registry.read_text())['agents']]))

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
    maxDiff = None

    def info(self, command, env):
        p = subprocess.run([command, 'info'], env=env, text=True, capture_output=True, timeout=15)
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
            seen = []
            for extra in ({'A2A_RELAY_PORT': ''}, {'AGENT_RELAY_PORT': '5555', 'AGENT_RELAY_HOST': '0.0.0.0'},
                          {'AGENT_RELAY_URL': 'http://127.0.0.1:6/', 'A2A_RELAY_PORT': '7'},
                          {'AGENT_RELAY_HOST': '::1', 'AGENT_RELAY_PORT': '', 'A2A_RELAY_PORT': '7'},
                          {'A2A_RELAY_PORT': '', 'AGENT_RELAY_TOKEN_FILE': str(root / 'secret')}):
                with self.subTest(env=extra):
                    env = dict(os.environ, HOME=str(root), AGENT_ARTIFACTS_URL='', **extra)
                    seen.append(self.info(built, env))
                    self.assertEqual(seen[-1].pop('checkout'), str(root / 'checkout'))
                    self.assertTrue(urllib.parse.urlsplit(seen[-1]['relay']).port, seen[-1]['relay'])
                    self.assertEqual(self.info(installed, env)['checkout'], f'none (this binary is {installed})')
            assert_python_answer(self, 'info', seen, HOME=root)
            self.assertFalse((root / '.config').exists(), 'info must not create a token')


if __name__ == '__main__':
    unittest.main()
