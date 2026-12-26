import os
from pathlib import Path
import subprocess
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
        (self.checkout / 'config/agents.example.json').write_text('{"agents": []}\n')
        self.bin = self.root / 'bin'
        self.bin.mkdir()
        self.executable(self.bin / 'systemctl', '#!/bin/sh\nexit 0\n')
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
mkdir -p "$HOME/.config/systemd/user"
printf '# installed by agent-relay native service installer v1\\n' > "$HOME/.config/systemd/user/agent-relay-native.service"
INSTALL
chmod +x "$p/agent-relay" "$p/artifactd" "$p/install-native-service.sh"
tar -czf "$out/package.tar.gz" -C "$out" agent-relay-native-linux-x86_64
rm -rf "$p"
''')
        self.env = dict(os.environ, HOME=str(self.home), AGENT_RELAY_DIR=str(self.checkout),
                        PATH=str(self.bin) + os.pathsep + os.environ['PATH'])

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
        self.assertEqual(subprocess.check_output([str(command), 'mcp'], text=True), 'mcp\n')
        original = token.read_text()
        again = self.run_install('--no-update-timer')
        self.assertEqual(again.returncode, 0, again.stderr)
        self.assertEqual(token.read_text(), original)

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
