import json
import os
from pathlib import Path
import re
import socket
import subprocess
import tempfile
import time
import unittest

from helper import BINARY, PYTHON, ROOT, TOKEN, Relay, free_port, send_json, start_http_server, stop_http_server
from update_flow import run_on_terminal

ROUTE = re.compile(r'\b(GET|POST|PUT|PATCH|DELETE) (/v1/[\w/:{}<>-]+)')


def documented_routes():
    documents = [*(ROOT / 'docs').glob('*.md'), *(ROOT / 'skills/agent-relay/references').glob('*.md')]
    text = ''.join(path.read_text() for path in documents)
    return sorted({(method, re.sub(r':\w+|\{\w+\}|<\w+>', 'x', path)) for method, path in ROUTE.findall(text)})


class AccessCase(unittest.TestCase):
    def start(self, **env):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.marker = Path(folder.name) / 'ran'
        relay = Relay({'id': 'probe', 'command': PYTHON, 'args': ['-c', 'import sys; open(sys.argv[1], "w").close()']}, env=env)
        self.addCleanup(relay.close)
        return relay


class Requests(AccessCase):
    def test_every_documented_route_needs_the_token(self):
        relay = self.start()
        routes = documented_routes()
        self.assertGreater(len(routes), 60)
        routes.remove(takes_a_code := ('POST', '/v1/page/sessions'))
        self.assertEqual(relay.request(*takes_a_code, {'code': TOKEN}, token=None)[0], 401)
        for method, path in [*routes, ('POST', '/v1/admin/reload'), ('GET', '/v1/no-such-route')]:
            body = None if method == 'GET' else {}
            with self.subTest(route=f'{method} {path}'):
                for headers in ({}, {'Authorization': TOKEN}):
                    self.assertEqual(relay.request(method, path, body, token=None, headers=headers),
                                     (401, {'error': 'unauthorized'}))
                for token in ('wrong', ' ', TOKEN[:-1]):
                    self.assertIn(relay.request(method, path, body, token=None, headers={'Authorization': f'Bearer {token}'}),
                                  ((401, {'error': 'unauthorized'}), (403, {'error': 'forbidden'})))
        status, health = relay.request('GET', '/healthz', token=None)
        self.assertEqual(status, 200)
        self.assertNotIn(TOKEN, json.dumps(health))

    def test_the_page_of_another_site_cannot_use_the_relay_unless_the_owner_lists_its_origin(self):
        relay = self.start(AGENT_RELAY_ALLOWED_ORIGINS='https://tool.example, https://other.example')
        body = json.dumps({'agentId': 'probe', 'input': str(self.marker)})
        for headers in ({'Origin': 'https://evil.example'}, {'Origin': 'null'}, {'Origin': relay.base.replace('127.0.0.1', 'localhost')}, {'Origin': f'http://127.0.0.1:{relay.port + 1}'},
                        {'Host': f'evil.example:{relay.port}'}, {'Host': 'evil.example'}):
            for token in (None, TOKEN):
                with self.subTest(headers=headers, token=bool(token)):
                    answer = relay.request('POST', '/v1/tasks', body, token, {'Content-Type': 'text/plain', **headers})
                    self.assertEqual(answer, (403, {'error': 'forbidden'}))
        for origin in ('https://tool.example', 'https://other.example'):
            self.assertEqual(relay.request('GET', '/v1/agents', headers={'Origin': origin})[0], 200)
        for token, status in ((None, 401), (TOKEN, 200)):
            self.assertEqual(relay.request('GET', '/v1/agents', token=token, headers={'Origin': relay.base})[0], status)
        self.assertEqual(relay.request('GET', '/v1/tasks')[1], {'tasks': []})
        self.assertFalse(self.marker.exists())

    def test_a_known_route_with_the_wrong_method_is_told_apart_from_an_unknown_one(self):
        relay = self.start()
        task = relay.submit(agentId='probe', input=str(self.marker))[1]['id']
        run = relay.request('POST', '/v1/workflows', {'steps': [{'id': 'a', 'agentId': 'probe', 'input': str(self.marker)}]})[1]['id']
        for method, path in (('POST', '/healthz'), ('PUT', '/v1/tasks'), ('POST', f'/v1/tasks/{task}'), ('GET', f'/v1/tasks/{task}/cancel'),
                             ('DELETE', '/v1/agents'), ('POST', '/v1/status'), ('POST', '/v1/delegation/policy'),
                             ('POST', '/v1/delegation/usage'), ('DELETE', '/v1/workflows'), ('PUT', f'/v1/workflows/{run}'),
                             ('GET', f'/v1/workflows/{run}/resume')):
            with self.subTest(route=f'{method} {path}'):
                self.assertEqual(relay.request(method, path), (405, {'error': 'method_not_allowed'}))
        for path in ('/nothing', '/v1/nothing', '/v1/agentsx'):
            self.assertEqual(relay.request('PUT', path), (404, {'error': 'not_found'}))

    def test_the_body_of_a_refused_request_is_never_read_as_the_next_request(self):
        relay = self.start(AGENT_RELAY_MAX_BODY_BYTES=40)
        host = f'Host: 127.0.0.1:{relay.port}\r\n'
        hidden = f'GET /healthz HTTP/1.1\r\n{host}\r\n'
        owner = f'Authorization: Bearer {TOKEN}\r\n'
        last = f'GET /v1/nothing HTTP/1.1\r\n{host}Connection: close\r\n\r\n'
        for name, method, path, headers, status in (
                ('no token', 'POST', '/v1/tasks', '', 401), ('other origin', 'POST', '/v1/tasks', owner + 'Origin: null\r\n', 403),
                ('no such route', 'POST', '/nothing', owner, 404), ('too large', 'POST', '/v1/tasks', owner, 413),
                ('wrong method', 'PUT', '/v1/workflows', owner, 413)):
            with self.subTest(refused=name):
                request = f'{method} {path} HTTP/1.1\r\n{host}{headers}Content-Length: {len(hidden)}\r\n\r\n{hidden}{last}'
                answers = b''
                with socket.create_connection(('127.0.0.1', relay.port), timeout=5) as connection:
                    connection.sendall(request.encode())
                    try:
                        for chunk in iter(lambda: connection.recv(65536), b''):
                            answers += chunk
                    except ConnectionResetError:
                        pass
                self.assertTrue(answers.startswith(f'HTTP/1.1 {status} '.encode()), answers)
                self.assertNotIn(b'"revision"', answers)


    def test_requests_that_never_send_their_body_do_not_keep_others_waiting(self):
        relay = self.start(AGENT_RELAY_BODY_READ_TIMEOUT_MS=500)
        head = f'POST /v1/page/sessions HTTP/1.1\r\nHost: 127.0.0.1:{relay.port}\r\nContent-Length: 5000\r\n\r\n'
        silent = []
        for _ in range(64):
            silent.append(socket.create_connection(('127.0.0.1', relay.port), timeout=10))
            self.addCleanup(silent[-1].close)
            silent[-1].sendall(head.encode())
        begun = time.monotonic()
        self.assertEqual(relay.request('GET', '/v1/status')[0], 200)
        self.assertLess(time.monotonic() - begun, 8)
        self.assertTrue(silent[0].recv(100).startswith(b'HTTP/1.1 408 '))


class Addresses(AccessCase):
    def test_the_relay_listens_on_this_computer_only(self):
        for host in ('0.0.0.0', '::', '192.0.2.1', 'relay.example'):
            with self.subTest(host=host):
                result = subprocess.run([str(BINARY), 'serve'], capture_output=True, text=True, timeout=15, env={
                    **os.environ, 'AGENT_RELAY_HOST': host, 'AGENT_RELAY_PORT': str(free_port()), 'AGENT_RELAY_TOKEN': TOKEN,
                    'AGENT_RELAY_UNSAFE_ALLOW_NON_LOOPBACK': '1'})
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('requires loopback host', result.stderr)


class Clients(AccessCase):
    def call_mcp(self, url, method, params):
        request = {'jsonrpc': '2.0', 'id': 1, 'method': method, 'params': params}
        done = subprocess.run([str(BINARY), 'mcp'], input=json.dumps(request) + '\n', capture_output=True, text=True,
                              timeout=30, env={**os.environ, 'AGENT_RELAY_URL': url, 'AGENT_RELAY_TOKEN': TOKEN})
        self.assertEqual(done.returncode, 0, done.stderr)
        return json.loads(done.stdout.splitlines()[0])['result']

    def ask(self, url, tool, arguments):
        return self.call_mcp(url, 'tools/call', {'name': tool, 'arguments': arguments})

    def serve(self, handler):
        server, port = start_http_server(handler)
        self.addCleanup(stop_http_server, server)
        return f'http://127.0.0.1:{port}'

    def test_a_tool_answers_with_an_object_because_mcp_clients_refuse_a_list(self):
        relay = self.start()
        readers = [tool['name'] for tool in self.call_mcp(relay.base, 'tools/list', {})['tools']
                   if tool['name'].startswith(('get_', 'list_')) and not tool['inputSchema'].get('required')
                   and 'artifact' not in tool['name']]
        self.assertGreater(len(readers), 8)
        for name in readers:
            with self.subTest(tool=name):
                self.assertIsInstance(self.ask(relay.base, name, {})['structuredContent'], dict)

    def test_a_client_does_not_carry_the_token_to_the_target_of_a_redirect(self):
        seen = []

        def target(request):
            seen.append(request.headers.get('Authorization'))
            send_json(request, 200, {'agents': []})
        elsewhere = self.serve(target)

        def redirect(request):
            request.send_response(302)
            request.send_header('Location', elsewhere + '/v1/agents')
            request.send_header('Content-Length', '0')
            request.end_headers()
        self.assertTrue(self.ask(self.serve(redirect), 'list_agents', {}).get('isError'))
        self.assertEqual(seen, [])

    def test_a_submission_that_may_have_arrived_is_not_sent_twice_and_says_where_to_look(self):
        received = []

        def cut_off(answer):
            def handle(request):
                received.append((request.command, request.path))
                request.rfile.read(int(request.headers.get('Content-Length') or 0))
                request.wfile.write(answer)
                request.close_connection = True
                request.connection.shutdown(socket.SHUT_RDWR)
            return handle
        submissions = (('delegate', {'agentId': 'probe', 'input': 'x'}, '/v1/tasks', 'list_tasks by requestId or sessionId'),
                       ('run_workflow', {'spec': {'steps': []}}, '/v1/workflows', 'list_workflows by sessionId'))
        for answer in (b'', b'HTTP/1.1 202 Accepted\r\nContent-Length: 90\r\n\r\n{"id": "a'):
            url = self.serve(cut_off(answer))
            for tool, arguments, path, advice in submissions:
                with self.subTest(tool=tool, answer=answer):
                    told = self.ask(url, tool, arguments)
                    self.assertTrue(told.get('isError'), told)
                    self.assertEqual(told['structuredContent']['error'], 'relay_request_failed')
                    self.assertIn('may already have accepted', told['structuredContent']['message'])
                    self.assertIn(advice, told['structuredContent']['message'])
                    time.sleep(.3)
                    self.assertEqual([call for call in received if call[0] == 'POST'], [('POST', path)])
                    received.clear()

    def test_every_tool_names_the_error_code_and_the_status_of_a_refusal(self):
        relay = self.start()
        for tool, arguments, code in (
                ('get_task', {'taskId': 'x'}, 'unknown_task'), ('get_workflow', {'workflowId': 'x'}, 'not_found'),
                ('get_team', {'teamId': 'x'}, 'run_not_found'), ('rename_session', {'sessionId': 'x', 'name': 'n'}, 'unknown_session')):
            with self.subTest(tool=tool):
                told = self.ask(relay.base, tool, arguments)
                self.assertTrue(told['isError'])
                self.assertEqual((told['structuredContent']['error'], told['structuredContent']['status']), (code, 404))
                self.assertEqual(json.loads(told['content'][0]['text']), told['structuredContent'])


class Owner(unittest.TestCase):
    def test_only_a_person_at_a_terminal_who_types_yes_changes_the_delegation_policy(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / 'preferences.json'
            env = {**os.environ, 'AGENT_RELAY_PREFERENCES_FILE': str(path)}
            change = [str(BINARY), 'preferences', 'set', 'concurrency', '7']
            piped = subprocess.run(change, env=env, input='yes\n', capture_output=True, text=True, timeout=15)
            self.assertNotEqual(piped.returncode, 0)
            self.assertIn('terminal', piped.stderr)
            for typed in (b'no\n', b'y\n', b'\n'):
                with self.subTest(typed=typed):
                    self.assertNotEqual(run_on_terminal(change, env, typed)[0], 0)
                    self.assertFalse(path.exists())
            self.assertEqual(run_on_terminal(change, env, b'yes\n')[0], 0)
            self.assertEqual(json.loads(path.read_text())['policies']['global']['changes'], {'concurrency': 7})

    def test_the_owner_chooses_how_much_to_delegate_with_one_enter_or_field_by_field(self):
        with tempfile.TemporaryDirectory() as folder:
            path, registry = Path(folder) / 'preferences.json', Path(folder) / 'agents.json'
            registry.write_text('{"agents": [{"id": "worker", "command": "/bin/echo"}]}')
            env = {**os.environ, 'AGENT_RELAY_PREFERENCES_FILE': str(path), 'AGENT_RELAY_AGENTS_FILE': str(registry)}
            configure = [str(BINARY), 'preferences', 'configure']

            def chosen():
                return json.loads(path.read_text())['policies']['global']['changes']
            for refused, extra in ((b'\nyes\n', {'AGENT_RELAY_PARENT_TASK_ID': 'task'}), (b'\nno\n', {}), (b'huge\nyes\n', {}),
                                   (b'customize\n\nstranger\n', {})):
                with self.subTest(typed=refused):
                    self.assertNotEqual(run_on_terminal(configure, {**env, **extra}, refused)[0], 0)
                    self.assertFalse(path.exists())
            self.assertEqual(run_on_terminal(configure, env, b'\nyes\n')[0], 0)
            medium = {'mode': 'balanced', 'concurrency': 3, 'maxTasks': 6, 'maxDepth': 1, 'timeoutMs': 900000,
                      'retries': 1, 'reviewers': 1}
            self.assertEqual(chosen(), {'profile': 'medium', **medium})
            typed = b'customize\naggressive\nworker\n\n\n2\n\n\n10\n\n\nAsk first\nyes\n'
            code, shown, _ = run_on_terminal(configure, env, typed)
            self.assertEqual(code, 0, shown)
            named = {'routing': {'light': 'worker'}, 'concurrency': 2, 'timeoutMs': 600000, 'guidance': 'Ask first'}
            self.assertEqual(chosen(), {'profile': 'aggressive', 'mode': 'proactive', 'maxTasks': 15, 'maxDepth': 2,
                                        'retries': 2, 'reviewers': 2, **named})


if __name__ == '__main__':
    unittest.main()
