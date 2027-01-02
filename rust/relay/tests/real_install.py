import os
from pathlib import Path
import signal
import subprocess
import sys
import time
import unittest

if (os.environ.get('RUNNER_ENVIRONMENT'), os.environ.get('RELAY_REAL_INSTALL')) != ('github-hosted', 'yes'):
    raise unittest.SkipTest('installs for real, so only the install job runs it, on a throwaway GitHub machine')

REAL = dict(os.environ)
from fake_services import in_terminal
from helper import ROOT

HOME = Path(REAL['HOME'])
COMMAND = HOME / '.local/bin/agent-relay'
SERVICE = 'com.agent-relay.native' if sys.platform == 'darwin' else 'agent-relay-native.service'
KEPT = [HOME / '.config/agent-relay/token', HOME / '.config/agent-relay/agents.json',
        HOME / '.local/state/agent-relay']


def install():
    return subprocess.run([str(ROOT / 'scripts/install-service.sh')], capture_output=True, text=True, env=REAL, timeout=1200)


def ask(*args):
    return subprocess.run([str(COMMAND), *args], capture_output=True, text=True, env=REAL, timeout=30)


def service_pid():
    asked = (['launchctl', 'print', f'gui/{os.getuid()}/{SERVICE}'] if sys.platform == 'darwin' else
             ['systemctl', '--user', 'show', SERVICE, '--property=MainPID'])
    lines = subprocess.run(asked, capture_output=True, text=True, env=REAL, timeout=30).stdout.splitlines()
    values = dict(line.strip().replace(' = ', '=').split('=', 1) for line in lines if '=' in line)
    return int(values.get('pid') or values.get('MainPID') or 0)


def git(*args):
    return subprocess.check_output(['git', '-C', str(ROOT), *args], text=True).strip()


class RealInstall(unittest.TestCase):
    def runs(self, commit):
        shown = ask('diagnose').stdout
        self.assertIn(f'commit {commit} runs on', shown)
        self.assertEqual(ask('status').returncode, 0)

    def test_install_crash_update_rollback_and_uninstall(self):
        done = install()
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr[-3000:])
        commit = git('rev-parse', '--short=12', 'HEAD')
        self.assertIn(commit, done.stdout)
        first = service_pid()
        self.assertTrue(first)
        status = ask('status')
        self.assertEqual(status.returncode, 0, status.stdout + status.stderr)

        os.kill(first, signal.SIGKILL)
        deadline = time.monotonic() + 30
        while ask('status').returncode:
            self.assertLess(time.monotonic(), deadline, 'the service manager did not start the relay again')
            time.sleep(.2)
        self.assertNotIn(service_pid(), (0, first))

        again = install()
        self.assertEqual(again.returncode, 0, again.stdout + again.stderr[-3000:])
        self.assertIn('Nothing was changed', again.stdout)

        git('-c', 'user.name=test', '-c', 'user.email=test@example.invalid', 'commit', '-q', '--allow-empty', '-m', 'The next version')
        updated = in_terminal([ROOT / 'scripts/install-service.sh'], REAL, timeout=900)
        self.assertEqual(updated.returncode, 0, updated.stdout[-3000:])
        following = git('rev-parse', '--short=12', 'HEAD')
        self.runs(following)
        for expected in (commit, following):
            returned = in_terminal([COMMAND, 'rollback'], REAL)
            self.assertEqual(returned.returncode, 0, returned.stdout)
            self.runs(expected)

        removed = in_terminal([COMMAND, 'uninstall'], REAL)
        self.assertEqual(removed.returncode, 0, removed.stdout)
        self.assertFalse(service_pid())
        self.assertFalse(COMMAND.exists())
        for path in KEPT:
            self.assertTrue(path.exists(), path)


if __name__ == '__main__':
    unittest.main()
