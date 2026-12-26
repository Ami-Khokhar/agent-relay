"""#698: each ported MCP tool, called the same way on the Python and Rust runtimes."""
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'test'))
sys.path.insert(0, str(ROOT / 'src'))
from relay_helpers import MCP_SERVER, PYTHON, Relay, SERVER, TOKEN  # noqa: E402
import mcp_server  # noqa: E402

BINARY = Path(os.environ.get('AGENT_RELAY_NATIVE_BIN') or
              Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'rust/relay/target')) / 'debug/agent-relay')
RUNTIMES = ('python', 'rust')


class NativeRelay(Relay):
    def _wait_ready(self):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and self.proc.poll() is None:
            try:
                if self.request('GET', '/healthz')[0] == 200:
                    return
            except OSError:
                time.sleep(.02)
        raise RuntimeError('native relay did not start')


class ToolParity(unittest.TestCase):
    """One disposable daemon per runtime, each driven by that runtime's own MCP server."""

    agent = {'id': 'echo', 'command': PYTHON, 'args': ['-c', "print('done')"]}
    relay_env = {}

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        native = self.tmp / 'native_server.py'
        native.write_text('import os\nos.execv(%r, [%r, "serve"])\n' % (str(BINARY), str(BINARY)))
        self.relays = {}
        for runtime, kind, server in zip(RUNTIMES, (Relay, NativeRelay), (SERVER, str(native))):
            self.relays[runtime] = kind(self.agent, server=server, env=dict(self.relay_env, HOME=tmp.name))
            self.addCleanup(self.relays[runtime].close)

    def rpc(self, runtime, method, params=None, env=None):
        base = {k: v for k, v in os.environ.items() if not k.startswith(('AGENT_RELAY_', 'A2A_'))}
        base.update(HOME=str(self.tmp), AGENT_RELAY_URL=self.relays[runtime].base,
                    AGENT_RELAY_TOKEN=TOKEN, AGENT_RELAY_AUTOSTART='0', **(env or {}))
        command = [PYTHON, MCP_SERVER] if runtime == 'python' else [str(BINARY), 'mcp']
        request = {'jsonrpc': '2.0', 'id': 1, 'method': method, 'params': params or {}}
        done = subprocess.run(command, input=json.dumps(request) + '\n', env=base,
                              capture_output=True, text=True, timeout=30)
        self.assertEqual(done.returncode, 0, done.stderr)
        return json.loads(done.stdout.splitlines()[0])

    def call(self, runtime, name, args=None, env=None):
        """(rpc error code, None) or (isError, structuredContent)."""
        reply = self.rpc(runtime, 'tools/call', {'name': name, 'arguments': args or {}}, env)
        if 'error' in reply:
            return reply['error']['code'], None
        result = reply['result']
        value = result.get('structuredContent')
        if value is not None:
            self.assertEqual(json.loads(result['content'][0]['text']), value)
        return bool(result.get('isError')), value

    def listed(self, runtime, env=None):
        return {tool['name']: tool for tool in self.rpc(runtime, 'tools/list', env=env)['result']['tools']}

    def assert_same_definitions(self, names):
        expected = {tool['name']: tool for tool in mcp_server.TOOLS}
        actual = self.listed('rust')
        for name in names:
            with self.subTest(tool=name):
                self.assertEqual(actual.get(name), expected[name])

    def assert_refused_to_credentials(self, name, args):
        worker = {'AGENT_RELAY_WORKER_TOKEN': 'synthetic', 'AGENT_RELAY_PARENT_TASK_ID': 'synthetic'}
        team = {'AGENT_RELAY_TEAM_TOKEN': 'synthetic'}
        for runtime in RUNTIMES:
            for env in (worker, team):
                with self.subTest(tool=name, runtime=runtime, env=sorted(env)):
                    self.assertNotIn(name, self.listed(runtime, env))
            self.assertEqual(self.call(runtime, name, args, worker), (-32602, None), runtime)


def stable(value):
    """Replace the ids and clocks that two daemons cannot share."""
    text = json.dumps(value, sort_keys=True)
    text = re.sub(r'[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}', 'ID', text)
    return json.loads(re.sub(r'\d{4}-\d\d-\d\dT[0-9:.]+Z', 'TIME', text))


class SessionPressureTools(ToolParity):
    NAMES = ('create_session', 'list_sessions', 'rename_session', 'get_pressure')

    def test_definitions_match_python(self):
        self.assert_same_definitions(self.NAMES)

    def test_session_tools_answer_like_python(self):
        def flow(runtime):
            seen = [self.call(runtime, 'create_session', {'name': ' First '})]
            first = seen[0][1]['sessionId']
            # Several sessions, so an order other than creation order shows.
            for name in ('second', 'third', 'fourth'):
                time.sleep(.01)  # distinct createdAt stamps
                seen.append(self.call(runtime, 'create_session', {'name': name}))
            seen += [self.call(runtime, *case) for case in (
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
            return stable(seen)
        self.assertEqual(flow('rust'), flow('python'))

    def test_pressure_answers_like_python(self):
        python, rust = (self.call(runtime, 'get_pressure') for runtime in RUNTIMES)
        self.assertEqual(stable(rust), stable(python))
        self.assertEqual(rust[1]['verdict'], 'ok')
        for runtime in RUNTIMES:
            self.assertEqual(self.call(runtime, 'get_pressure', {'extra': 1}), (-32602, None))

    def test_credentials_are_refused(self):
        for name in self.NAMES:
            self.assert_refused_to_credentials(name, {})
        # A team credential: Rust refuses the call itself, Python lets the daemon refuse it.
        team = {'AGENT_RELAY_TEAM_TOKEN': 'synthetic'}
        self.assertEqual(self.call('rust', 'get_pressure', env=team), (-32602, None))
        failed, payload = self.call('python', 'get_pressure', env=team)
        self.assertEqual((failed, payload['status']), (True, 401))
