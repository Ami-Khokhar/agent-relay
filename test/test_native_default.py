import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class NativeDefaultTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.home = self.root / 'home'
        self.home.mkdir()
        self.checkout = self.root / 'checkout'
        for folder in ('scripts', 'src', 'config'):
            (self.checkout / folder).mkdir(parents=True)
        (self.checkout / 'src/server.py').touch()
        (self.checkout / 'src/release_discovery.py').write_text('pass\n')
        (self.checkout / 'config/agents.example.json').write_text('{"agents": []}\n')
        self.bin = self.root / 'bin'
        self.bin.mkdir()
        self.executable(self.bin / 'uname', '#!/bin/sh\ncase "$1" in -s) echo "$TEST_PLATFORM" ;; -m) echo x86_64 ;; *) exit 1 ;; esac\n')
        self.executable(self.bin / 'launchctl', """#!/bin/sh
printf '%s\n' "$*" >> "$HOME/launchctl-calls"
if [ "$1" = print ]; then
  case "$2" in gui/*/*) exit 1 ;; *) exit 0 ;; esac
fi
exit 0
""")
        self.executable(self.bin / 'systemctl', """#!/bin/sh
if [ "$2" = show ]; then
  property=$3
  name=$5
  case "$property" in
    -p) property=$4; name=$6 ;;
  esac
  case "$property" in
    LoadState|--property=LoadState) if [ -f "$HOME/.config/systemd/user/$name" ]; then echo loaded; else echo not-found; fi ;;
    FragmentPath) echo "$HOME/.config/systemd/user/$name" ;;
    DropInPaths) echo ;;
    ActiveState) echo inactive ;;
  esac
fi
exit 0
""")
        self.executable(self.checkout / 'scripts/package-native.sh', '''#!/bin/bash
set -eu
out=$2
mkdir "$out/agent-relay-native-linux-x86_64"
p="$out/agent-relay-native-linux-x86_64"
printf '#!/bin/sh\\nprintf "%%s\\n" "$@"\\n' > "$p/agent-relay"
printf '#!/bin/sh\\nexit 0\\n' > "$p/artifactd"
cat > "$p/install-native-service.sh" <<'INSTALL'
#!/bin/sh
printf '%s\\n' "$@" > "$HOME/install-args"
if [ "$(uname -s)" = Darwin ]; then
  unit="$HOME/Library/LaunchAgents/com.agent-relay.native.plist"
else
  unit="$HOME/.config/systemd/user/agent-relay-native.service"
fi
if [ "$1" = uninstall ]; then
  rm -f "$unit"
  exit 0
fi
mkdir -p "$(dirname "$unit")"
printf '# installed by agent-relay native service installer v1\\n' > "$unit"
INSTALL
chmod +x "$p/agent-relay" "$p/artifactd" "$p/install-native-service.sh"
tar -czf "$out/package.tar.gz" -C "$out" agent-relay-native-linux-x86_64
rm -rf "$p"
''')
        self.env = {'HOME': str(self.home), 'AGENT_RELAY_DIR': str(self.checkout),
                    'TEST_PLATFORM': 'Linux',
                    'PATH': os.pathsep.join((str(self.bin), str(Path(sys.executable).parent), os.defpath))}

    def executable(self, path, contents):
        path.write_text(contents)
        path.chmod(0o755)

    def run_install(self, *args, env=None):
        return subprocess.run(['bash', str(ROOT / 'scripts/install-service.sh'), *args],
                              env=env or self.env, text=True, capture_output=True)

    def test_fresh_install_creates_private_configuration_and_native_command(self):
        result = self.run_install('--no-update-timer')
        self.assertEqual(result.returncode, 0, result.stderr)
        args = (self.home / 'install-args').read_text().splitlines()
        self.assertEqual(args[0], 'install')
        self.assertIn('--artifacts', args)
        self.assertEqual(args[args.index('--port') + 1], '43124')
        token = self.home / '.config/agent-relay/token'
        self.assertEqual(token.stat().st_mode & 0o777, 0o600)
        self.assertTrue((self.home / '.config/agent-relay/agents.json').is_file())
        command = self.home / '.local/bin/agent-relay'
        self.assertEqual(subprocess.check_output([str(command), 'mcp'], text=True, env=self.env), 'mcp\n')
        original = token.read_text()
        again = self.run_install('--no-update-timer')
        self.assertEqual(again.returncode, 0, again.stderr)
        self.assertEqual(token.read_text(), original)

    def test_native_default_installer_does_not_invoke_python(self):
        self.executable(self.bin / 'python3', '#!/bin/sh\nexit 99\n')
        result = self.run_install('--no-update-timer')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((self.home / '.config/agent-relay/token').is_file())
        self.assertEqual(subprocess.check_output(
            [str(self.home / '.local/bin/agent-relay'), 'mcp'], text=True, env=self.env), 'mcp\n')

    def test_token_generator_failure_does_not_leave_empty_token(self):
        self.executable(self.bin / 'openssl', '#!/bin/sh\nprintf partial\nexit 1\n')
        result = self.run_install('--no-update-timer')
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.home / '.config/agent-relay/token').exists())
        self.assertEqual(list((self.home / '.config/agent-relay').glob('.token.*')), [])

    def test_wrapper_creation_does_not_overwrite_a_competing_file(self):
        self.executable(self.bin / 'ln', '''#!/bin/sh
case "$2" in
  */.local/bin/agent-relay) printf 'other owner\n' > "$2" ;;
esac
exec /bin/ln "$@"
''')
        result = self.run_install('--no-update-timer')
        self.assertNotEqual(result.returncode, 0)
        command = self.home / '.local/bin/agent-relay'
        self.assertEqual(command.read_text(), 'other owner\n')
        self.assertEqual(list(command.parent.glob('.agent-relay.*')), [])

    def test_existing_native_wrapper_is_reused_when_unit_is_missing(self):
        self.assertEqual(self.run_install('--no-update-timer').returncode, 0)
        (self.home / '.config/systemd/user/agent-relay-native.service').unlink()
        result = self.run_install('--no-update-timer')
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_owned_native_timer_is_retired_without_restarting_service(self):
        self.assertEqual(self.run_install('--no-update-timer').returncode, 0)
        units = self.home / '.config/systemd/user'
        timer = units / 'agent-relay-update.timer'
        job = units / 'agent-relay-update.service'
        timer.write_text('# installed by agent-relay native default timer v1\n[Unit]\nDescription=Run the agent-relay release check periodically\n\n[Timer]\nOnBootSec=10min\nOnUnitActiveSec=21600\n\n[Install]\nWantedBy=timers.target\n')
        job.write_text('# installed by agent-relay native default timer v1\n[Unit]\nDescription=agent-relay metadata-only release check\n\n[Service]\nType=oneshot\nEnvironment="PATH=/usr/bin"\nExecStart="/usr/bin/python3" "/tmp/checkout/src/release_discovery.py" --cache-offer\n')
        service = units / 'agent-relay-native.service'
        before = service.read_bytes()
        original_timer, original_job = timer.read_bytes(), job.read_bytes()
        result = self.run_install('--update-timer-only')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(timer.exists())
        self.assertFalse(job.exists())
        backups = list((self.home / '.local/state/agent-relay/retired-timers').iterdir())
        self.assertEqual(len(backups), 1)
        self.assertEqual((backups[0] / timer.name).read_bytes(), original_timer)
        self.assertEqual((backups[0] / job.name).read_bytes(), original_job)
        self.assertIn(str(backups[0]), result.stdout)
        self.assertEqual(before, service.read_bytes())

    def test_macos_owned_native_timer_is_retired(self):
        env = dict(self.env, TEST_PLATFORM='Darwin')
        self.assertEqual(self.run_install('--no-update-timer', env=env).returncode, 0)
        timer = self.home / 'Library/LaunchAgents/com.agent-relay.update.plist'
        timer.write_text('''<?xml version="1.0" encoding="UTF-8"?>
<!-- installed by agent-relay native default timer v1 -->
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>com.agent-relay.update</string>
  <key>ProgramArguments</key>
  <array>
    <string>/usr/bin/python3</string>
    <string>/tmp/checkout/src/release_discovery.py</string>
    <string>--cache-offer</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key><string>/usr/bin</string>
  </dict>
  <key>StartInterval</key><integer>21600</integer>
  <key>RunAtLoad</key><true/>
  <key>StandardOutPath</key><string>/tmp/update.log</string>
  <key>StandardErrorPath</key><string>/tmp/update.log</string>
</dict>
</plist>
''')
        result = self.run_install('--update-timer-only', env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(timer.exists())

    def test_modified_owned_timer_is_preserved(self):
        self.assertEqual(self.run_install('--no-update-timer').returncode, 0)
        units = self.home / '.config/systemd/user'
        timer = units / 'agent-relay-update.timer'
        job = units / 'agent-relay-update.service'
        timer.write_text('# installed by agent-relay native default timer v1\ncustom\n')
        job.write_text('# installed by agent-relay native default timer v1\ncustom\n')
        result = self.run_install('--update-timer-only')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('modified', result.stderr)
        self.assertIn('custom', timer.read_text())
        self.assertIn('custom', job.read_text())

    def test_default_install_uses_native_checks_without_creating_timer(self):
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('native service handles signed release checks', result.stdout)
        units = self.home / '.config/systemd/user'
        self.assertFalse((units / 'agent-relay-update.timer').exists())
        self.assertFalse((units / 'agent-relay-update.service').exists())
        again = self.run_install()
        self.assertEqual(again.returncode, 0, again.stderr)

    def test_uninstall_preserves_foreign_timer(self):
        result = self.run_install('--no-update-timer')
        self.assertEqual(result.returncode, 0, result.stderr)
        timer = self.home / '.config/systemd/user/agent-relay-update.timer'
        timer.write_text('foreign timer\n')
        result = self.run_install('--uninstall')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(timer.read_text(), 'foreign timer\n')

    def test_checkout_registry_is_used_when_user_registry_is_absent(self):
        registry = self.checkout / 'config/agents.json'
        registry.write_text('{"agents": []}\n')
        result = self.run_install('--no-update-timer')
        self.assertEqual(result.returncode, 0, result.stderr)
        args = (self.home / 'install-args').read_text().splitlines()
        self.assertEqual(args[args.index('--agents-file') + 1], str(registry))
        self.assertFalse((self.home / '.config/agent-relay/agents.json').exists())

    def test_macos_default_install_uses_fake_launchd(self):
        env = dict(self.env, TEST_PLATFORM='Darwin')
        result = self.run_install(env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        units = self.home / 'Library/LaunchAgents'
        self.assertTrue((units / 'com.agent-relay.native.plist').is_file())
        timer = units / 'com.agent-relay.update.plist'
        self.assertFalse(timer.exists())
        result = self.run_install('--uninstall', env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(timer.exists())

    def test_python_and_timer_only_use_legacy_default_checkout(self):
        checkout = self.home / '.local/share/agent-relay'
        (checkout / 'src').mkdir(parents=True)
        (checkout / 'src/server.py').touch()
        (checkout / 'src/release_discovery.py').write_text('pass\n')
        env = dict(self.env)
        del env['AGENT_RELAY_DIR']
        result = self.run_install('--python', '--no-update-timer', env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        unit = self.home / '.config/systemd/user/agent-relay.service'
        self.assertIn('WorkingDirectory=' + str(checkout), unit.read_text())
        result = self.run_install('--update-timer-only', env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        job = self.home / '.config/systemd/user/agent-relay-update.service'
        self.assertIn(str(checkout / 'src/release_discovery.py'), job.read_text())

    def test_macos_no_timer_does_not_call_launchctl(self):
        env = dict(self.env, TEST_PLATFORM='Darwin')
        result = self.run_install('--no-update-timer', env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('no release-check timer installed', result.stdout)
        self.assertFalse((self.home / 'launchctl-calls').exists())

    def test_uninstall_refuses_unowned_package(self):
        unit = self.home / '.config/systemd/user/agent-relay-native.service'
        unit.parent.mkdir(parents=True)
        unit.write_text('# installed by agent-relay native service installer v1\n')
        package = self.home / '.local/share/agent-relay-native'
        package.mkdir(parents=True)
        self.executable(package / 'install-native-service.sh',
                        '#!/bin/sh\ntouch "$HOME/executed"\n')
        result = self.run_install('--uninstall')
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.home / 'executed').exists())
        self.assertTrue(unit.exists())

    def test_worker_context_refuses_before_changes(self):
        env = dict(self.env, AGENT_RELAY_WORKER_TOKEN='worker')
        result = self.run_install('--no-update-timer', env=env)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('owner context', result.stderr)
        self.assertFalse((self.home / '.local').exists())

    def test_foreign_native_service_is_not_overwritten(self):
        unit = self.home / '.config/systemd/user/agent-relay-native.service'
        unit.parent.mkdir(parents=True)
        unit.write_text('foreign\n')
        result = self.run_install('--no-update-timer')
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(unit.read_text(), 'foreign\n')


if __name__ == '__main__':
    unittest.main()
