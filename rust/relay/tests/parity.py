#!/usr/bin/env python3
"""Exercise the native client against an isolated live relay."""
import json
import os
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'test'))
from relay_helpers import Relay, TOKEN, PYTHON  # noqa: E402

BINARY = ROOT / 'rust/relay/target/debug/agent-relay'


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
            for args in (('inbox', 'peek', '--as', 'owner'), ('inspect', 'tasks'), ('inspect', 'usage')):
                with self.subTest(variable=variable, args=args):
                    p = subprocess.run([str(BINARY), *args], env=env, capture_output=True, text=True)
                    self.assertNotEqual(p.returncode, 0)
                    self.assertIn('owner', p.stderr)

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


if __name__ == '__main__':
    unittest.main()
