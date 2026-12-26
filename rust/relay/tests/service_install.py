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
                artifactd = package / 'artifactd'
                shutil.copy2(binary, artifactd)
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
                # Stands in for the port probes: a service answers once its definition
                # exists. 7 is curl's "connection refused".
                command('curl', 'for last; do :; done\n'
                        'case "$last" in *":${BUSY_PORT:-none}/"*) exit 0;; *":${DEAD_PORT:-none}/"*) exit 7;; esac\n'
                        'for file in "$HOME"/.config/systemd/user/agent-relay-native* "$HOME"/Library/LaunchAgents/com.agent-relay.native*; do\n'
                        '  [ ! -e "$file" ] || exit 0\ndone\nexit 7')
                command('sleep', 'exit 0')
                command('systemctl', 'printf "%s\\n" "$*" >> "$FAKE_MANAGER_LOG"\ncase "$*" in *" show "*) echo not-found;; *" enable --now "*"-artifacts.service") [ "${FAIL_ARTIFACTS:-0}" != 1 ] || exit 1;; *" enable --now "*) [ "${FAIL_INSTALL:-0}" != 1 ] || exit 1;; *" disable --now "*) [ "${FAIL_CLEAN:-0}" != 1 ] || exit 1;; esac')
                command('launchctl', 'printf "%s\\n" "$*" >> "$FAKE_MANAGER_LOG"\ncase "$*" in *"/com.agent-relay.native"|*"/com.agent-relay.native.artifacts") exit 1;; bootstrap*artifacts.plist) [ "${FAIL_ARTIFACTS:-0}" != 1 ] || exit 1;; bootstrap*) [ "${FAIL_INSTALL:-0}" != 1 ] || exit 1;; esac\nexit 0')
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
                taken = run(*args, context=dict(env, BUSY_PORT='43131'))
                self.assertIn('Something already answers on port 43131', taken.stderr)
                self.assertFalse(unit.exists())
                silent = run(*args, context=dict(env, DEAD_PORT='43131'))
                self.assertEqual(silent.returncode, 3, silent.stderr)
                self.assertIn('Relay service does not answer /healthz on port 43131', silent.stderr)
                self.assertTrue(unit.exists(), 'a silent service is reported, not removed')
                self.assertEqual(run('uninstall').returncode, 0)
                result = run(*args)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn('Relay service answers /healthz on port 43131', result.stdout)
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
                    self.assertIn('AGENT_RELAY_PORT=43131', contents)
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
                unit.unlink()
                self.check_artifacts(platform, home, unit, run, args, env, artifactd, log)
                unit.write_text('unrelated native-name service')
                before = log.read_text()
                self.assertNotEqual(run('uninstall').returncode, 0)
                self.assertNotEqual(run(*args).returncode, 0)
                self.assertEqual(unit.read_text(), 'unrelated native-name service')
                self.assertEqual(log.read_text(), before)

    def check_artifacts(self, platform, home, unit, run, args, env, artifactd, log):
        other = (home / '.config/systemd/user/agent-relay-native-artifacts.service' if platform == 'Linux'
                 else home / 'Library/LaunchAgents/com.agent-relay.native.artifacts.plist')
        args = (*args, '--artifacts')
        for port in ('43126', '43127'):
            busy = run(*args, context=dict(env, BUSY_PORT=port))
            self.assertNotEqual(busy.returncode, 0)
            self.assertIn(f'Port {port} is in use. Stop the Python artifact service first', busy.stderr)
            self.assertFalse(unit.exists() or other.exists())
        clash = run(*args, '--port', '43127')
        self.assertIn('belongs to the artifact service', clash.stderr)
        failed = run(*args, context=dict(env, FAIL_ARTIFACTS='1'))
        self.assertNotEqual(failed.returncode, 0)
        self.assertFalse(unit.exists() or other.exists(), 'a failed install must be undone')
        if platform == 'Linux':
            stuck = run(*args, context=dict(env, FAIL_ARTIFACTS='1', FAIL_CLEAN='1'))
            self.assertNotEqual(stuck.returncode, 0)
            self.assertTrue(unit.exists() and other.exists(), 'a unit that cannot be stopped is retained')
            self.assertIn('Cleanup failed; run uninstall', stuck.stderr)
            self.assertEqual(run('uninstall').returncode, 0)
            self.assertFalse(unit.exists() or other.exists())
        result = run(*args, context=dict(env, AGENT_ARTIFACTS_ALLOW_REMOTE='1',
                                         AGENT_ARTIFACTS_HOST='0.0.0.0', AGENT_ARTIFACTS_DIR='/elsewhere'))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('Artifact service answers /healthz on port 43126', result.stdout)
        contents = other.read_text()
        self.assertNotIn('AGENT_ARTIFACTS_DIR', contents)
        self.assertNotIn('0.0.0.0', contents)
        self.assertNotIn('secret', contents)
        if platform == 'Darwin':
            config = plistlib.loads(other.read_bytes())
            self.assertEqual(config['Label'], 'com.agent-relay.native.artifacts')
            self.assertEqual(config['ProgramArguments'], [str(artifactd.resolve()), 'serve'])
            self.assertEqual(config['EnvironmentVariables'], {
                'AGENT_ARTIFACTS_HOST': '127.0.0.1', 'AGENT_ARTIFACTS_PORT': '43126',
                'AGENT_ARTIFACTS_CONTENT_PORT': '43127', 'AGENT_ARTIFACTS_ALLOW_REMOTE': ''})
        else:
            self.assertIn('artifactd" serve\n', contents)
            self.assertIn('Environment="AGENT_ARTIFACTS_HOST=127.0.0.1"', contents)
            self.assertIn('UnsetEnvironment=AGENT_ARTIFACTS_ALLOW_REMOTE\n', contents)
            self.assertNotIn('ALLOW_REMOTE=', contents)
        self.assertEqual(run('uninstall').returncode, 0)
        self.assertFalse(unit.exists() or other.exists())
        # The fake probe treats 43126 as dead only after the port check has passed.
        silent = run(*args, context=dict(env, DEAD_PORT='43126'))
        self.assertEqual(silent.returncode, 3, silent.stderr)
        self.assertIn('Artifact service does not answer /healthz on port 43126', silent.stderr)
        self.assertIn('Relay service answers', silent.stdout)
        self.assertTrue(unit.exists() and other.exists())
        self.assertEqual(run('uninstall').returncode, 0)

        # An unrelated file or a symlink under the artifact name is left alone,
        # and so is everything else.
        for linked in (False, True):
            if linked:
                other.symlink_to(home / 'nowhere')
            else:
                other.write_text('unrelated artifact service')
            before = log.read_text()
            self.assertNotEqual(run(*args).returncode, 0)
            self.assertFalse(unit.exists())
            self.assertNotEqual(run('uninstall').returncode, 0)
            self.assertTrue(other.is_symlink() if linked else other.read_text() == 'unrelated artifact service')
            self.assertNotIn('disable', log.read_text()[len(before):])
            self.assertNotIn('bootout', log.read_text()[len(before):])
            other.unlink()
        artifactd.unlink()
        missing = run(*args)
        self.assertIn('Package artifactd unavailable', missing.stderr)
        self.assertFalse(unit.exists())


if __name__ == '__main__':
    unittest.main()
