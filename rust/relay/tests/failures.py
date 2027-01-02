#!/usr/bin/env python3
import json
import os
import socket
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from helper import BINARY, PYTHON, TOKEN, Relay, free_port, send_json, start_http_server, stop_http_server
from update_flow import run_on_terminal

CHILD = '''import json, os, urllib.error, urllib.request
request = urllib.request.Request(os.environ["AGENT_RELAY_URL"] + "/v1/tasks", json.dumps({"agentId": "ecko", "input": "x"}).encode(),
    {"Authorization": "Bearer " + os.environ["AGENT_RELAY_WORKER_TOKEN"], "Content-Type": "application/json"})
try:
    urllib.request.urlopen(request)
except urllib.error.HTTPError as refused:
    print(refused.read().decode())'''


class Failures(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name).resolve()
        self.port = free_port()
        self.address = f'http://127.0.0.1:{self.port}'
        self.registry = self.home / '.config/agent-relay/agents.json'
        self.token = self.registry.with_name('token')
        self.env = {**{name: value for name, value in os.environ.items() if not name.startswith(('AGENT_', 'A2A_', 'XDG_'))},
                    'HOME': str(self.home), 'AGENT_RELAY_PORT': str(self.port), 'AGENT_RELAY_STATE_DIR': str(self.home / 'state')}

    def relay(self, **env):
        relay = Relay([{'id': 'echo', 'command': PYTHON, 'args': ['-c', 'print("done")'], 'cwd': str(self.home)},
                       {'id': 'lead', 'command': PYTHON, 'args': ['-c', CHILD], 'cwd': str(self.home), 'delegateTo': ['echo']},
                       {'id': 'payroll', 'command': PYTHON, 'args': ['-c', ''], 'cwd': str(self.home)}], env=env)
        self.addCleanup(relay.close)
        return relay

    def run_(self, *args, env=None, **options):
        return subprocess.run([str(BINARY), *args], env=env or self.env, capture_output=True, text=True, timeout=20,
                              **{'stdin': subprocess.DEVNULL, **options})

    def refused(self, *args, env=None):
        done = self.run_(*args, env=env)
        self.assertNotEqual(done.returncode, 0, done.stdout)
        return done.stderr

    def tool(self, name, arguments=None, **env):
        request = {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call', 'params': {'name': name, 'arguments': arguments or {}}}
        done = self.run_('mcp', env={**self.env, **env}, stdin=None, input=json.dumps(request) + '\n')
        return json.loads(done.stdout)['result']['structuredContent']

    def test_a_refused_command_prints_the_sentence_of_relay_and_keeps_the_code_word(self):
        relay = self.relay()
        done = relay.run_task(agentId='echo', input='x', requestId='taken')
        for args, sentence, code in (
                (('tasks', 'submit', '--agent', 'ecko', '--input', 'x'), 'No agent has the ID "ecko". Use one of these: echo, lead, payroll.', '404: unknown_agent'),
                (('tasks', 'submit', '--agent', 'echo', '--input', 'x', '--cwd', '/etc'), 'cwd is not inside an allowed root for agent echo', '400: cwd_not_allowed'),
                (('tasks', 'submit', '--agent', 'echo', '--input', 'y', '--request-id', 'taken'), 'send new work with a new requestId', '409: request_id_conflict'),
                (('tasks', 'status', 'gone'), 'Relay holds no task with the ID "gone".', '404: unknown_task'),
                (('status', '--since', '5x'), 'such as 45m, 12h or 3d', '400: invalid_since'),
                (('status', '--project', 'sho'), 'There is no project "sho".', '404: project_not_found'),
                (('sessions', 'rename', 'gone', 'new'), 'There is no session with the ID "gone".', '404: unknown_session')):
            with self.subTest(args=args):
                said = self.refused(*args, env=relay.env)
                self.assertIn(sentence, said)
                self.assertIn(f'(HTTP {code})', said)
        self.assertEqual(done['status'], 'completed')
        status, answer = relay.request('POST', '/v1/tasks', {'agentId': 'ecko', 'input': 'x'})
        self.assertEqual((status, answer['error']), (404, 'unknown_agent'))
        self.assertEqual(self.tool('delegate', {'agentId': 'ecko', 'input': 'x'}, **relay.env)['message'], answer['message'])
        self.assertIn(answer['message'], self.run_('diagnose', '--agent', 'ecko', env=relay.env).stdout)

    def test_a_worker_learns_only_the_agents_that_it_may_use(self):
        refusal = json.loads(self.relay().run_task(agentId='lead', input='x')['output'])
        self.assertEqual(refusal, {'error': 'unknown_agent', 'message': 'No agent has the ID "ecko". Use one of these: echo.'})

    def test_an_answer_with_the_credential_is_not_printed(self):
        server, port = start_http_server(lambda request: send_json(request, 400, {'error': 'invalid_request', 'message': 'not ' + TOKEN}))
        self.addCleanup(stop_http_server, server)
        said = self.refused('sessions', 'list', env={**self.env, 'AGENT_RELAY_URL': f'http://127.0.0.1:{port}', 'AGENT_RELAY_TOKEN': TOKEN})
        self.assertNotIn(TOKEN, said)
        self.assertIn('HTTP 400: invalid_request', said)

    def test_every_command_says_that_relay_is_stopped_and_how_to_start_it(self):
        commands = (('tasks', 'submit', '--agent', 'echo', '--input', 'x'), ('tasks', 'status', 'x'), ('inbox', 'peek', '--as', 'owner'),
                    ('history', 'tasks'), ('usage',), ('sessions', 'list'), ('sessions', 'create', 'x'), ('status',), ('ask', 'Which one?'))
        for token in ({}, {'AGENT_RELAY_TOKEN': TOKEN}):
            for args in commands:
                with self.subTest(args=args, token=bool(token)):
                    said = self.refused(*args, env={**self.env, **token})
                    self.assertIn(f'Relay is not running at {self.address}.\nStart it with `agent-relay serve`', said)
                    self.assertIn('agent-relay diagnose', said)
        for name in ('get_relay_status', 'list_agents', 'list_sessions'):
            answer = self.tool(name, AGENT_RELAY_AUTOSTART='0', AGENT_RELAY_TOKEN=TOKEN)
            self.assertEqual(answer['error'], 'relay_unreachable')
            self.assertIn(f'Relay is not running at {self.address}.', answer['message'])
        for args in (('tasks', 'status', 'x'), ('ask', 'Which one?'), ('status',)):
            worker = self.refused(*args, env={**self.env, 'AGENT_RELAY_WORKER_TOKEN': 'worker', 'AGENT_RELAY_PARENT_TASK_ID': 'x'})
            self.assertIn('Only its owner can start it', worker)
            for useless in ('serve', 'diagnose'):
                self.assertNotIn(useless, worker)
        self.assertFalse((self.home / 'state').exists())

    def test_a_stopped_service_is_started_by_install_and_not_by_serve(self):
        name = 'Library/LaunchAgents/com.agent-relay.native.plist' if sys.platform == 'darwin' else '.config/systemd/user/agent-relay-native.service'
        (self.home / name).parent.mkdir(parents=True)
        (self.home / name).write_text('synthetic')
        for args in (('status',), ('open',), ('usage',)):
            said = self.refused(*args, env={**self.env, 'AGENT_RELAY_TOKEN': TOKEN})
            self.assertIn('Start it with `agent-relay install`', said)
            self.assertNotIn('serve', said)

    def test_diagnose_asks_relay_before_it_speaks_about_the_token(self):
        first = self.run_('diagnose').stdout
        self.assertIn(f'No relay answers on {self.address}.', first)
        self.assertIn('next: Start Relay with `agent-relay serve`, or as a service with `agent-relay install`. The first start creates the token file.', first)
        relay = self.relay()
        token = self.home / 'token'
        token.write_text(TOKEN)
        token.chmod(0o644)
        env = {**relay.env, 'AGENT_RELAY_TOKEN': '', 'AGENT_RELAY_TOKEN_FILE': str(token)}
        said = self.run_('diagnose', env=env).stdout
        self.assertRegex(said, rf'^Relay .* runs on {relay.base}')
        self.assertIn('daemon: reachable=true healthy=true', said)
        self.assertIn(f'next: unsafe relay token file {token}: others can read it. Run `chmod 600 \'{token}\'`', said)
        self.assertNotIn(TOKEN, said)
        token.chmod(0o600)
        self.assertIn('next: No action needed.', self.run_('diagnose', env=env).stdout)

    def test_a_mistake_in_the_registry_names_the_file_and_the_agent(self):
        self.registry.parent.mkdir(parents=True)
        for text, said in (('{"agents": [],}', f'{self.registry}: trailing comma at line 1'),
                           ('{"agents": [{"id": "pi", "command": "x", "bogus": 1}]}', f'{self.registry}: agent pi: unsupported agent field: bogus'),
                           ('{"agents": [{"id": "pi", "command": "x", "readOnly": {}}]}', f'{self.registry}: invalid readOnly profile: pi')):
            self.registry.write_text(text)
            self.assertIn(said, self.refused('serve'))

    def test_setup_makes_the_registry_that_a_missing_one_points_to(self):
        named = self.home / 'mine/agents.json'
        for env, path in ((self.env, self.registry), ({**self.env, 'AGENT_RELAY_AGENTS_FILE': str(named)}, named)):
            with self.subTest(path=path):
                said = self.refused('serve', env=env)
                self.assertIn(str(path), said)
                self.assertIn('`agent-relay setup`', said)
                done = self.run_('setup', env=env)
                self.assertIn(f'created {path} from the example', done.stdout)
                self.assertTrue(json.loads(path.read_text())['agents'])

    def test_a_taken_port_is_named_and_leaves_no_state_folder(self):
        self.registry.parent.mkdir(parents=True)
        self.registry.write_text('{"agents": []}')
        relay = self.relay()
        said = self.refused('serve', env={**self.env, 'AGENT_RELAY_PORT': str(relay.port)})
        self.assertIn(f'a relay already runs at {relay.base}', said)
        with socket.create_server(('127.0.0.1', self.port)) as other:
            other.settimeout(0)
            said = self.refused('serve')
        self.assertIn(f'another program uses {self.address}. Choose another port with AGENT_RELAY_PORT', said)
        self.assertFalse((self.home / 'state').exists())
        self.assertFalse(self.token.exists())

    def test_preferences_show_the_limits_that_relay_enforces_and_each_change_before_the_yes(self):
        relay = self.relay()
        limits = ('concurrency', 'maxTasks', 'maxDepth', 'timeoutMs')

        def agree():
            done = self.run_('preferences', 'show', env=relay.env)
            shown, held = json.loads(done.stdout), relay.request('GET', '/v1/delegation/policy')[1]
            self.assertEqual({key: shown[key] for key in limits}, {key: held['policy'][key] for key in limits})
            self.assertEqual('not configured' in done.stderr, not held['configured'])
            return tuple(shown[key] for key in limits[:3])
        self.assertEqual(agree(), (4, 20, 2))
        change = [str(BINARY), 'preferences', 'set', 'routing', '{"light":"echo"}']
        for typed, after in ((b'no\n', (4, 20, 2)), (b'yes\n', (3, 6, 1))):
            _, shown, _ = run_on_terminal(change, relay.env, typed)
            asked = shown.decode().split('Type "yes"')[0]
            for line in ('concurrency: 4 -> 3', 'maxTasks: 20 -> 6', 'maxDepth: 2 -> 1'):
                self.assertIn(line, asked)
            self.assertEqual(agree(), after)
        _, shown, _ = run_on_terminal([str(BINARY), 'preferences', 'reset'], relay.env, b'yes\n')
        asked, done = shown.decode().split('Type "yes"')
        self.assertIn('concurrency: 3 -> 4', asked)
        self.assertIn('not configured', done)
        self.assertEqual(agree(), (4, 20, 2))

    def test_preferences_show_the_lower_limit_of_this_computer(self):
        relay = self.relay(AGENT_RELAY_MAX_ACTIVE='2')
        _, shown, _ = run_on_terminal([str(BINARY), 'preferences', 'set', 'routing', '{"light":"echo"}'], relay.env, b'yes\n')
        self.assertIn('concurrency: 2 -> 2 (a limit of this computer allows no more)', shown.decode())
        held = relay.request('GET', '/v1/delegation/policy')[1]['policy']['concurrency']
        self.assertEqual((json.loads(self.run_('preferences', 'show', env=relay.env).stdout)['concurrency'], held), (2, 2))

    def test_a_build_without_a_release_key_says_how_to_update_and_not_to_check(self):
        for args in (('release', 'updates'), ('release', 'updates', '--check')):
            said = self.run_(*args).stdout
            self.assertIn('This build has no release key', said)
            self.assertIn('scripts/install-service.sh', said)
            for untrue in ('Update checks: on', 'release updates --check', 'contains no keys'):
                self.assertNotIn(untrue, said)


if __name__ == '__main__':
    unittest.main()
