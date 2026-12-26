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

    def test_default_install_creates_and_uninstall_removes_owned_timer(self):
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('alongside the native services', result.stdout)
        self.assertNotIn('services were not restarted', result.stdout)
        units = self.home / '.config/systemd/user'
        timer = units / 'agent-relay-update.timer'
        job = units / 'agent-relay-update.service'
        self.assertIn('installed by agent-relay native default timer v1', timer.read_text())
        self.assertIn('release_discovery.py', job.read_text())
        again = self.run_install()
        self.assertEqual(again.returncode, 0, again.stderr)
        result = self.run_install('--uninstall')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(timer.exists())
        self.assertFalse(job.exists())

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
        self.assertIn('installed by agent-relay native default timer v1', timer.read_text())
        self.assertIn('bootstrap', (self.home / 'launchctl-calls').read_text())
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
