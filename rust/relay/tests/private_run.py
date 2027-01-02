#!/usr/bin/env python3
import os
from pathlib import Path
import pwd
import signal
import subprocess
import time
import unittest

from helper import BINARY, PYTHON, RUN, artifactd_binary

RUN_WITH_A_BUSY_WORKER = '''import sys, time
sys.path.insert(0, %r)
from helper import PYTHON, RUN, Relay, os
relay = Relay({'id': 'slow', 'type': 'stdio', 'command': PYTHON, 'args': ['-c', 'import time; time.sleep(60)'],
               'cwd': os.environ[RUN]})
task = relay.submit(agentId='slow', input='x')[1]
while relay.request('GET', '/v1/tasks/' + task['id'])[1]['status'] != 'running':
    time.sleep(.02)
print(os.environ[RUN], flush=True)
sys.stdin.read()
''' % str(Path(__file__).parent)


def processes_in(run):
    listed = subprocess.run(['ps', '-axwwE', '-o', 'pid=,command='] if os.uname().sysname == 'Darwin' else
                            ['ps', 'axwwe', '-o', 'pid=,command='], capture_output=True, text=True, errors='replace')
    return [line for line in listed.stdout.splitlines() if f'={run}/' in line]


class PrivateRun(unittest.TestCase):
    def test_a_command_finds_neither_the_installed_relay_nor_the_real_home(self):
        run = os.environ[RUN]
        told = subprocess.run([str(BINARY), 'info'], capture_output=True, text=True, timeout=15)
        self.assertEqual(told.returncode, 0, told.stderr)
        shown = dict(line.split(': ', 1) for line in told.stdout.splitlines())
        self.assertEqual(shown['relay'], 'http://127.0.0.1:1')
        self.assertTrue(shown['token'].startswith(run + '/home/'), shown)
        self.assertEqual(sorted(name for name in os.environ if name.startswith(('AGENT_RELAY_', 'A2A_', 'XDG_'))
                                and name != 'AGENT_RELAY_NATIVE_BIN'), ['A2A_RELAY_AUTOSTART', 'A2A_RELAY_PORT'])
        self.assertNotEqual(subprocess.run([str(BINARY), 'status'], capture_output=True, timeout=15).returncode, 0)

    def test_a_development_build_refuses_the_real_home(self):
        own = pwd.getpwuid(os.getuid()).pw_dir
        for command in ([BINARY, 'info'], [artifactd_binary(), 'list']):
            for home, refused in ((own, True), (own + '/', True), (os.environ['HOME'], False)):
                with self.subTest(command=command, home=home):
                    told = subprocess.run([str(part) for part in command], env={**os.environ, 'HOME': home},
                                          capture_output=True, text=True, timeout=15)
                    self.assertEqual('this is a development build' in told.stderr, refused, told)
                    self.assertTrue(told.returncode or not refused)

    def test_no_process_and_no_folder_outlives_a_run_that_ends_or_is_killed(self):
        env = {name: value for name, value in os.environ.items() if name != RUN}
        for killed in (False, True):
            with self.subTest(killed=killed):
                runner = subprocess.Popen([PYTHON, '-c', RUN_WITH_A_BUSY_WORKER], env=env, text=True,
                                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                run = runner.stdout.readline().strip()
                self.assertGreaterEqual(len(processes_in(run)), 2)
                if killed:
                    runner.send_signal(signal.SIGKILL)
                runner.communicate(timeout=30)
                deadline = time.monotonic() + 15
                while (processes_in(run) or Path(run).exists()) and time.monotonic() < deadline:
                    time.sleep(.05)
                self.assertEqual((processes_in(run), Path(run).exists()), ([], False))


if __name__ == '__main__':
    unittest.main()
