"""Exercise per-user installer with fake managers and temporary HOME only."""
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[3]
INSTALLER = ROOT / 'scripts/install-native-service.sh'


class NativeServiceInstall(unittest.TestCase):
    def test_linux_and_macos_install_uninstall_without_live_manager(self):
        for platform in ('Linux', 'Darwin'):
            with self.subTest(platform=platform), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                home = root / 'home with space & percent%'
                home.mkdir(mode=0o700)
                package = root / 'package with space & percent%'
                package.mkdir()
                script = package / 'install-native-service.sh'
                shutil.copy2(INSTALLER, script)
                binary = package / 'agent-relay'
                binary.write_text('#!/bin/sh\nexit 0\n')
                binary.chmod(0o755)
                token = home / 'secret token'
                token.write_text('fixture-secret-should-not-appear\n')
                token.chmod(0o600)
                agents = home / 'agents.json'
                agents.write_text('{"agents": []}')
                log = root / 'manager.log'
                fake = root / 'fake-bin'
                fake.mkdir()
                def command(name, body):
                    file = fake / name
                    file.write_text('#!/bin/sh\n' + body + '\n')
                    file.chmod(0o755)
                command('uname', 'echo ' + platform)
                command('systemctl', 'printf "%s\\n" "$*" >> "$FAKE_MANAGER_LOG"\ncase "$*" in *" show "*) echo not-found;; *" enable --now "*) [ "${FAIL_INSTALL:-0}" != 1 ] || exit 1;; *" disable --now "*) [ "${FAIL_CLEAN:-0}" != 1 ] || exit 1;; esac')
                command('launchctl', 'printf "%s\\n" "$*" >> "$FAKE_MANAGER_LOG"\ncase "$*" in *"/com.agent-relay.native") exit 1;; bootstrap*) [ "${FAIL_INSTALL:-0}" != 1 ] || exit 1;; esac\nexit 0')
                if platform == 'Darwin' and os.uname().sysname != 'Darwin':
                    command('stat', 'case "$2" in %u) exec /usr/bin/stat -c %u "$3";; %Lp) exec /usr/bin/stat -c %a "$3";; %z) exec /usr/bin/stat -c %s "$3";; esac\nexit 1')
                if platform == 'Linux' and os.uname().sysname == 'Darwin':
                    command('stat', 'case "$2" in %u) exec /usr/bin/stat -f %u "$3";; %a) exec /usr/bin/stat -f %Lp "$3";; %s) exec /usr/bin/stat -f %z "$3";; esac\nexit 1')
                env = dict(os.environ, HOME=str(home), PATH=str(fake) + os.pathsep + os.environ['PATH'],
                           FAKE_MANAGER_LOG=str(log), AGENT_RELAY_TOKEN='inherited-owner-secret',
                           A2A_RELAY_TOKEN='inherited-legacy-secret')
                for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                    env.pop(key, None)
                def run(*args, context=env):
                    return subprocess.run([str(script), *args], env=context, text=True, capture_output=True, timeout=10)
                unit = (home / '.config/systemd/user/agent-relay-native.service' if platform == 'Linux'
                        else home / 'Library/LaunchAgents/com.agent-relay.native.plist')
                python_unit = (home / '.config/systemd/user/agent-relay.service' if platform == 'Linux'
                               else home / 'Library/LaunchAgents/com.agent-relay.plist')
                python_unit.parent.mkdir(parents=True)
                python_unit.write_text('unrelated Python service')
                args = ('install', '--token-file', str(token), '--agents-file', str(agents))
                if platform == 'Linux':
                    dollar_package = root / 'package $name'
                    dollar_package.mkdir()
                    dollar_script = dollar_package / script.name
                    shutil.copy2(script, dollar_script)
                    shutil.copy2(binary, dollar_package / binary.name)
                    result = subprocess.run([str(dollar_script), *args], env=env, text=True,
                                            capture_output=True, timeout=10)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn('cannot contain $', result.stderr)
                    self.assertFalse(log.exists())
                    self.assertFalse(unit.exists())
                worker = run(*args, context=dict(env, AGENT_RELAY_WORKER_TOKEN='worker'))
                self.assertNotEqual(worker.returncode, 0)
                self.assertFalse(log.exists())
                token.chmod(0o644)
                self.assertNotEqual(run(*args).returncode, 0)
                self.assertFalse(log.exists())
                token.chmod(0o600)
                failed = run(*args, context=dict(env, FAIL_INSTALL='1'))
                self.assertNotEqual(failed.returncode, 0)
                self.assertFalse(unit.exists())
                if platform == 'Linux':
                    failed = run(*args, context=dict(env, FAIL_INSTALL='1', FAIL_CLEAN='1'))
                    self.assertNotEqual(failed.returncode, 0)
                    self.assertTrue(unit.exists())
                    self.assertIn('definition retained', failed.stderr)
                    self.assertEqual(run('uninstall').returncode, 0)
                result = run(*args)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn('Authenticated startup was not verified', result.stdout)
                contents = unit.read_text()
                self.assertNotIn('fixture-secret-should-not-appear', contents)
                self.assertNotIn('inherited-owner-secret', contents)
                self.assertNotIn('inherited-legacy-secret', contents)
                self.assertIn('agent-relay-native-service', contents)
                if platform == 'Darwin':
                    config = plistlib.loads(unit.read_bytes())
                    self.assertEqual(config['EnvironmentVariables']['AGENT_RELAY_TOKEN'], '')
                    self.assertEqual(config['EnvironmentVariables']['A2A_RELAY_TOKEN'], '')
                    self.assertEqual(config['EnvironmentVariables']['AGENT_RELAY_TOKEN_FILE'], str(token))
                    self.assertEqual(config['ProgramArguments'], [str(binary.resolve()), 'serve'])
                else:
                    self.assertIn('UnsetEnvironment=AGENT_RELAY_TOKEN A2A_RELAY_TOKEN', contents)
                    self.assertIn('AGENT_RELAY_PORT=43125', contents)
                    self.assertIn('percent%%', contents)
                    analyzer = shutil.which('systemd-analyze')
                    if analyzer and os.uname().sysname == 'Linux':
                        checked = subprocess.run([analyzer, 'verify', str(unit)], capture_output=True, text=True)
                        self.assertEqual(checked.returncode, 0, checked.stderr)
                self.assertNotEqual(run(*args).returncode, 0)
                self.assertEqual(run('uninstall').returncode, 0)
                self.assertFalse(unit.exists())
                self.assertEqual(token.read_text(), 'fixture-secret-should-not-appear\n')
                self.assertEqual(python_unit.read_text(), 'unrelated Python service')
                unit.write_text('unrelated native-name service')
                before = log.read_text()
                self.assertNotEqual(run('uninstall').returncode, 0)
                self.assertNotEqual(run(*args).returncode, 0)
                self.assertEqual(unit.read_text(), 'unrelated native-name service')
                self.assertEqual(log.read_text(), before)


if __name__ == '__main__':
    unittest.main()
