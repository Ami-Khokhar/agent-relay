import ast
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest

from helper import ROOT, steps_from_python

SERVER = ROOT / 'src/server.py'
MCP = ROOT / 'src/mcp_server.py'


class PythonMessages(unittest.TestCase):
    def run_file(self, file, text=''):
        with tempfile.TemporaryDirectory() as home:
            done = subprocess.run([sys.executable, str(file)], input=text, capture_output=True, text=True, timeout=10,
                                  cwd=home, env={'HOME': home, 'PATH': '/nowhere'})
            self.assertFalse([path for path in Path(home).rglob('*relay*')])
            return done

    def ask(self, *requests):
        done = self.run_file(MCP, ''.join(json.dumps(request) + '\n' for request in requests))
        self.assertEqual((done.returncode, done.stderr), (0, ''))
        return [json.loads(line) for line in done.stdout.splitlines()]

    def test_the_old_server_says_the_steps_of_the_readme_and_ends_without_an_error_so_that_systemd_leaves_it(self):
        done = self.run_file(SERVER)
        self.assertEqual((done.returncode, done.stdout), (0, ''))
        self.assertIn('no longer runs on Python', done.stderr)
        printed = [line.strip() for line in done.stderr.splitlines() if line.startswith('  ')]
        restart = printed.pop(2)
        self.assertRegex(restart, r'launchctl kickstart .*com\.agent-relay$|systemctl --user restart agent-relay$')
        self.assertEqual(printed, steps_from_python())

    @unittest.skipUnless(sys.platform == 'darwin', 'only launchd starts a service again that ended without an error')
    def test_the_old_server_stays_when_launchd_started_it_so_that_its_log_does_not_grow(self):
        as_launchd = ('import os, sys, time\npid = os.fork()\nif pid:\n    print(pid, flush=True)\n    os._exit(0)\n'
                      'while os.getppid() != 1:\n    time.sleep(.01)\nos.execv(sys.executable, [sys.executable, sys.argv[1]])\n')
        with tempfile.TemporaryFile() as log:
            started = subprocess.Popen([sys.executable, '-c', as_launchd, str(SERVER)], stdout=subprocess.PIPE, stderr=log)
            server = int(started.stdout.readline())
            self.addCleanup(os.kill, server, signal.SIGKILL)
            started.wait(timeout=10)
            started.stdout.close()
            deadline = time.monotonic() + 10
            while not os.fstat(log.fileno()).st_size:
                self.assertLess(time.monotonic(), deadline)
                time.sleep(.02)
            time.sleep(.5)
            os.kill(server, 0)

    def test_the_old_mcp_server_answers_every_request_of_a_client_with_the_message(self):
        started, listed, called, ping, other = self.ask(
            {'jsonrpc': '2.0', 'id': 0, 'method': 'initialize', 'params': {
                'protocolVersion': '2025-11-25', 'capabilities': {}, 'clientInfo': {'name': 'client', 'version': '1'}}},
            {'jsonrpc': '2.0', 'method': 'notifications/initialized'},
            {'jsonrpc': '2.0', 'id': 'two', 'method': 'tools/list'},
            {'jsonrpc': '2.0', 'id': 3, 'method': 'tools/call', 'params': {'name': 'agent_relay_moved', 'arguments': {}}},
            {'jsonrpc': '2.0', 'id': 4, 'method': 'ping'},
            {'jsonrpc': '2.0', 'id': 5, 'method': 'resources/list'})
        message = started['result']['instructions']
        self.assertIn('no longer runs on Python', message)
        self.assertIn('agent-relay setup', message)
        self.assertEqual((started['id'], started['result']['protocolVersion']), (0, '2025-11-25'))
        self.assertEqual((listed['id'], [tool['description'] for tool in listed['result']['tools']]), ('two', [message]))
        self.assertEqual(called['result'], {'content': [{'type': 'text', 'text': message}], 'isError': True})
        self.assertEqual((ping['id'], ping['result']), (4, {}))
        self.assertEqual((other['id'], other['error']['code']), (5, -32601))

    def test_they_need_only_the_library_of_any_python_3_and_are_the_only_files_left(self):
        self.assertEqual({path.name for path in (ROOT / 'src').glob('*.py')}, {SERVER.name, MCP.name})
        for file in (SERVER, MCP):
            tree = ast.parse(file.read_text(), feature_version=(3, 4))
            names = {alias.name for node in ast.walk(tree) if isinstance(node, ast.Import) for alias in node.names}
            self.assertLessEqual(names, {'json', 'os', 'sys', 'time'})
            self.assertFalse(any(isinstance(node, ast.ImportFrom) for node in ast.walk(tree)))


if __name__ == '__main__':
    unittest.main()
