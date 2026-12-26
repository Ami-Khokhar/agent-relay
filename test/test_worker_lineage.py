"""Worker credentials enforce task lineage on the real HTTP interface."""
import json
import os
import sys
import tempfile
import time
import unittest
from urllib import error as urlerror
from urllib import request as urlrequest

sys.path.insert(0, os.path.dirname(__file__))
from relay_helpers import PYTHON, McpClient, Relay

# This process is a real relay worker. Its private rendezvous file allows the test to use
# its capability while it is alive, without putting the credential in a task result or log.
WORKER = r'''
import json, os, time
path = os.environ['RENDEZVOUS']
info = {'token': os.environ.get('AGENT_RELAY_WORKER_TOKEN'),
        'parent': os.environ.get('AGENT_RELAY_PARENT_TASK_ID'),
        'owner': [name for name in ('AGENT_RELAY_TOKEN', 'A2A_RELAY_TOKEN',
                                    'AGENT_RELAY_TOKEN_FILE') if name in os.environ]}
fd = os.open(path + '.tmp', os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
with os.fdopen(fd, 'w') as out:
    json.dump(info, out)
os.replace(path + '.tmp', path)
while not os.path.exists(path + '.release'):
    time.sleep(0.01)
'''
SLEEP = ['-c', 'import time; time.sleep(30)']


class WorkerLineageTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.rendezvous = os.path.join(self.temp.name, 'worker.json')
        agents = [
            {'id': 'lead', 'command': PYTHON, 'args': ['-c', WORKER],
             'env': {'RENDEZVOUS': self.rendezvous},
             'inheritEnv': ['AGENT_RELAY_TOKEN'], 'delegateTo': ['helper']},
            {'id': 'helper', 'command': PYTHON, 'args': SLEEP},
            {'id': 'other', 'command': PYTHON, 'args': SLEEP},
        ]
        self.relay = Relay(agents, env={'AGENT_RELAY_MAX_DELEGATED_TASKS': '1'})
        self.addCleanup(self.relay.close)
        status, self.root = self.relay.submit(agentId='lead', input='work', sessionId='session-one')
        self.assertEqual(status, 202)
        deadline = time.monotonic() + 10
        while not os.path.exists(self.rendezvous) and time.monotonic() < deadline:
            time.sleep(0.01)
        self.assertTrue(os.path.exists(self.rendezvous), 'worker did not start')
        with open(self.rendezvous, encoding='utf-8') as handle:
            self.info = json.load(handle)
        self.assertTrue(self.info['token'], 'worker did not receive its own credential')
        self.assertEqual(self.info['parent'], self.root['id'])
        self.assertEqual(self.info['owner'], [])

    def request(self, method, path, body=None):
        return self.relay.request(method, path, body, token=self.info['token'])

    def test_worker_is_bound_to_its_parent_and_direct_children(self):
        status, agents = self.request('GET', '/v1/agents')
        self.assertEqual(status, 200)
        self.assertEqual({agent['id'] for agent in agents['agents']}, {'helper'})
        status, other = self.relay.submit(agentId='other', input='independent')
        self.assertEqual(status, 202)
        status, forbidden = self.request('POST', '/v1/tasks', {
            'agentId': 'helper', 'input': 'forged', 'parentTaskId': other['id']})
        self.assertEqual(status, 403, forbidden)
        status, child = self.request('POST', '/v1/tasks', {'agentId': 'helper', 'input': 'child'})
        self.assertEqual(status, 202, child)
        self.assertEqual((child['parentTaskId'], child['depth']), (self.root['id'], 1))
        self.assertEqual(child['rootTaskId'], self.root['id'])
        self.assertEqual(child['sessionId'], 'session-one')
        status, exhausted = self.request('POST', '/v1/tasks', {'agentId': 'helper', 'input': 'again'})
        self.assertEqual((status, exhausted['error']), (429, 'delegation_budget_exhausted'))
        status, usage = self.request('GET', '/v1/delegation/usage')
        self.assertEqual((status, usage['tree']['used'], usage['tree']['remaining']), (200, 1, 0))
        self.assertEqual((usage['tree']['depth'], usage['tree']['remainingDepth']), (0, 2))
        self.assertEqual(self.request('GET', '/v1/agents')[1]['agents'], [])
        self.assertEqual(self.request('GET', '/v1/delegation/usage?taskId=' + other['id'])[0], 403)
        status, listing = self.request('GET', '/v1/tasks')
        self.assertEqual(status, 200)
        self.assertEqual({item['id'] for item in listing['tasks']}, {child['id']})
        self.assertEqual(self.request('GET', '/v1/tasks/' + child['id'])[0], 200)
        for task in (self.root, other):
            for method in ('GET', 'DELETE'):
                self.assertEqual(self.request(method, '/v1/tasks/' + task['id'])[0], 404)
        self.assertIn(self.relay.request('GET', '/v1/tasks/' + other['id'])[1]['status'],
                      ('queued', 'running'))
        self.assertEqual(self.request('DELETE', '/v1/tasks/' + child['id'])[0], 200)
        for method, path in [('POST', '/v1/admin/reload'), ('GET', '/v1/delegation/history'),
                             ('POST', '/v1/teams'), ('POST', '/v1/doorway-tasks')]:
            self.assertEqual(self.request(method, path)[0], 403, path)

    def test_worker_credential_reaches_public_paths(self):
        status, health = self.request('GET', '/healthz')
        self.assertEqual(status, 200, health)
        self.assertIs(health['ok'], True)

        class NoRedirect(urlrequest.HTTPRedirectHandler):
            def redirect_request(self, *args, **kwargs):
                return None

        opener = urlrequest.build_opener(NoRedirect)
        board = urlrequest.Request(
            self.relay.base + '/board', method='GET',
            headers={'authorization': f"Bearer {self.info['token']}"})
        try:
            with opener.open(board, timeout=10) as response:
                status = response.status
        except urlerror.HTTPError as exc:
            status = exc.code
        self.assertNotEqual(status, 403, 'worker allow-list must not gate public /board')

    def test_stdio_adapter_receives_worker_credential_and_parent(self):
        script = r"""
import json, os, sys
json.load(sys.stdin)
result = {'hasWorkerToken': bool(os.environ.get('AGENT_RELAY_WORKER_TOKEN')),
          'parent': os.environ.get('AGENT_RELAY_PARENT_TASK_ID'),
          'hasOwnerToken': bool(os.environ.get('AGENT_RELAY_TOKEN'))}
print(json.dumps({'protocolVersion': 'relay.adapter/v1', 'status': 'completed',
                  'output': json.dumps(result)}))
"""
        relay = Relay({'id': 'stdio', 'type': 'stdio', 'command': PYTHON,
                       'args': ['-c', script], 'inheritEnv': ['AGENT_RELAY_TOKEN']})
        self.addCleanup(relay.close)
        status, submitted = relay.submit(agentId='stdio', input='work')
        self.assertEqual(status, 202)
        task = relay.wait_task(submitted['id'])
        self.assertEqual(task['status'], 'completed', task)
        self.assertEqual(json.loads(task['output']), {
            'hasWorkerToken': True, 'parent': submitted['id'], 'hasOwnerToken': False})

    def test_stdio_mcp_delegates_with_worker_credential(self):
        client = McpClient(self.relay.base, env={
            'AGENT_RELAY_WORKER_TOKEN': self.info['token'],
            'AGENT_RELAY_PARENT_TASK_ID': self.root['id'],
            'AGENT_RELAY_TOKEN': '', 'A2A_RELAY_TOKEN': '',
            'A2A_RELAY_AUTOSTART': '0',
        })
        self.addCleanup(client.close)
        result = client.call_tool('delegate', {'agentId': 'helper', 'input': 'via mcp'})
        child = result['structuredContent']
        self.assertEqual((child['parentTaskId'], child['rootTaskId']),
                         (self.root['id'], self.root['id']))
        self.assertEqual(child['sessionId'], 'session-one')
        status, recorded = self.relay.request('GET', '/v1/tasks/' + child['id'])
        self.assertEqual((status, recorded['parentTaskId']), (200, self.root['id']))

    def test_credential_expires_when_worker_completes(self):
        self.assertEqual(self.request('GET', '/v1/agents')[0], 200)
        open(self.rendezvous + '.release', 'w').close()
        self.assertEqual(self.relay.wait_task(self.root['id'])['status'], 'completed')
        self.assertEqual(self.request('GET', '/v1/agents')[0], 401)
        self.assertEqual(self.request('POST', '/v1/tasks', {'agentId': 'helper', 'input': 'late'})[0], 401)

    def test_credential_expires_when_worker_is_cancelled(self):
        self.assertEqual(self.relay.request('DELETE', '/v1/tasks/' + self.root['id'])[0], 200)
        self.assertEqual(self.request('GET', '/v1/agents')[0], 401)


if __name__ == '__main__':
    unittest.main()
