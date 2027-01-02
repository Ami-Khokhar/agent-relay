import http.client
import json
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

from helper import BINARY, ROOT, TOKEN, Artifactd, Doorway, Relay, artifactd_binary, call
from verify_command import load_verify

CALLERS = {'owner': None, 'worker': 'AGENT_RELAY_WORKER_TOKEN', 'team member': 'AGENT_RELAY_TEAM_TOKEN',
           'project agent': 'AGENT_RELAY_PROJECT_TOKEN'}
METHODS = ('GET', 'POST', 'PUT', 'PATCH', 'DELETE')
TOOLS = {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/list'}
ANSWER_LIKE_AN_UNKNOWN_ADDRESS = {
    *(f'address POST /v1/peer/{name}' for name in ('cancel', 'confirm', 'deliver', 'events', 'pair', 'ping', 'tasks')),
    *(f'address {line}' for line in (
        'GET /v1/output-references/x/inspect', 'GET /v1/output-references/x/metadata', 'POST /v1/output-references/x/pin',
        'POST /v1/output-references/x/unpin', 'GET /v1/projects/x/inbox', 'POST /v1/peers/x/confirm', 'POST /v1/peers/x/revoke',
        'POST /v1/sessions/x/harness-bindings/x/revoke'))}


def names(answer):
    return [tool['name'] for tool in answer['result']['tools']]


class Offers(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder, self.verify = Path(folder.name), load_verify()
        self.env = {'HOME': folder.name, 'PATH': '/usr/bin:/bin', 'A2A_RELAY_URL': 'http://127.0.0.1:1'}

    def listed(self, *kinds):
        return {line for line in self.verify.offered(ROOT) if line.startswith(kinds)}

    def run_relay(self, *args, **options):
        done = subprocess.run([str(BINARY), *args], capture_output=True, text=True, timeout=20, **{'env': self.env, **options})
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout

    def commands(self, *parents):
        told = self.run_relay(*parents, '--help')
        below = re.search(r'^Commands:\n((?:  .*\n)+)', told, re.M)
        actions = re.search(r'^Arguments:\n  <\w+> .*\[possible values: (.*)\]$', told, re.M)
        for action in actions[1].split(', ') if actions else []:
            yield ' '.join(('command agent-relay', *parents, action))
        for name in re.findall(r'^  (\w\S*)', below[1], re.M) if below else []:
            if name != 'help':
                yield ' '.join(('command agent-relay', *parents, name))
                yield from self.commands(*parents, name)

    def artifact_commands(self):
        told = subprocess.run([str(artifactd_binary()), '--help'], capture_output=True, text=True, timeout=20, env=self.env).stdout
        for line in re.search(r'^Commands:\n((?:  .*\n)+)', told, re.M)[1].splitlines():
            yield from (f'command artifactd {part.split()[0]}' for part in line.split(' | '))

    def doorway(self, name, command, **profiles):
        doorway = Doorway(self.folder / name, **profiles)
        token, _ = doorway.add_key({'serve': 'key-add', 'serve-inbox': 'inbox-key-add'}[command], 'app', 'safe')
        if command == 'serve-inbox':
            doorway.write_private('runner.key', 'runner_' + 'x' * 43)
        service = doorway.serve(command)
        self.addCleanup(service.stop)
        return service.base, token

    def profile(self):
        return {'profiles': {'safe': {'agentId': 'echo', 'cwd': str(self.folder), 'input': 'x'}}}

    def tools(self):
        for caller, variable in CALLERS.items():
            env = {**self.env, **({variable: 'x'} if variable else {})}
            answer = json.loads(self.run_relay('mcp', input=json.dumps(TOOLS) + '\n', env=env))
            yield from (f'tool of {caller}: {name}' for name in names(answer))
        base, token = self.doorway('app', 'serve', **self.profile())
        yield from (f'tool of connected app: {name}' for name in names(call(base, 'POST', '/mcp', TOOLS, token)[1]))

    def test_the_list_says_which_commands_and_tools_the_programs_offer(self):
        real = {*self.commands(), *self.artifact_commands(), *self.tools()}
        self.assertGreater(len(real), 150)
        listed = self.listed('command ', 'tool ')
        self.assertEqual(self.verify.list_problem(real - listed, listed - real), [])

    def answer(self, base, token, method, path):
        connection = http.client.HTTPConnection(base.split('//')[1], timeout=10)
        try:
            connection.request(method, path, None if method == 'GET' else '{}', {
                'Authorization': f'Bearer {token}', 'Content-Type': 'application/json', 'X-Artifacts-Client': '1'})
            response = connection.getresponse()
            return response.status, b'' if response.status == 200 else response.read()
        finally:
            connection.close()

    def serves(self, server, method, path):
        above, last = path.rsplit('/', 1)
        nowhere = ['/v1/no-such-address'] + ([] if last == 'x' else [above + '/no-such-address'])

        def ask(each, address):
            status, told = self.answer(*server, each, address)
            return status, told.replace(last.encode(), b'').replace(b'no-such-address', b'')
        found = {each: ask(each, path) for each in METHODS}
        known = any(all(ask(each, other) != answer for other in nowhere) for each, answer in found.items())
        return known and found[method][0] != 405

    def test_each_address_of_the_list_is_served(self):
        relay = Relay([])
        self.addCleanup(relay.close)
        artifacts = Artifactd(self.folder / 'artifacts')
        self.addCleanup(artifacts.stop)
        servers = [(relay.base, TOKEN), (artifacts.base, ''), self.doorway('app', 'serve', **self.profile()),
                   self.doorway('inbox', 'serve-inbox', advertised=['safe'])]
        listed = self.listed('address ')
        silent = {line for line in listed if not any(self.serves(server, *line.split()[1:]) for server in servers)}
        self.assertEqual(self.verify.list_problem((), silent - ANSWER_LIKE_AN_UNKNOWN_ADDRESS), [])
        self.assertEqual(silent, ANSWER_LIKE_AN_UNKNOWN_ADDRESS)


if __name__ == '__main__':
    unittest.main()
