"""Exercise native release updates on a disposable service switched from Python."""
import contextlib
import json
import os
from pathlib import Path
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.request

from native_update import NativeFixture, NativeUpdateRegressions
from service_switch_from_python import BINARY, ROOT, Services


@unittest.skipUnless(sys.platform.startswith('linux'), 'fixture provides only a Linux service manager')
class SwitchedNativeUpdate(unittest.TestCase):
    def test_update_and_switch_back(self):
        # The switch installer and manager execute real processes, confined to this HOME.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            fixture_root = root / 'release'
            fixture_root.mkdir(mode=0o700)
            old = BINARY.read_bytes()
            fixture = NativeFixture(self, fixture_root, old, old + b'\n# switched update fixture\n')
            home = root / 'home'
            (config := home / '.config/agent-relay').mkdir(parents=True)
            (config / 'agents.json').write_text(json.dumps({'agents': [
                {'id': 'echo', 'type': 'command', 'command': '/bin/echo'}]}))
            package = fixture.old_package
            services = Services(home, 'Linux')
            control = root / 'switch.sock'

            class Handler(socketserver.StreamRequestHandler):
                def handle(self):
                    data = json.loads(self.rfile.readline())
                    status = services.handle(data['args'], data['caller'])
                    self.wfile.write(json.dumps([status, []]).encode() + b'\n')

            server = socketserver.UnixStreamServer(str(control), Handler)
            threading.Thread(target=server.serve_forever, daemon=True).start()
            fake = root / 'bin'
            fake.mkdir()
            (fake / 'python3').symlink_to(sys.executable)
            manager = fake / 'systemctl'
            manager.write_text(f'#!{sys.executable}\nimport json, os, socket, sys\n'
                f's = socket.socket(socket.AF_UNIX)\ns.connect({str(control)!r})\n'
                "s.sendall(json.dumps({'args': sys.argv[1:], 'caller': os.getppid()}).encode() + b'\\n')\n"
                "status, _ = json.loads(s.makefile('rb').readline())\nsys.exit(status)\n")
            manager.chmod(0o755)
            with socket.socket() as sock:
                sock.bind(('127.0.0.1', 0))
                port = sock.getsockname()[1]
            env = {'HOME': str(home), 'PATH': f'{fake}:/usr/bin:/bin', 'A2A_RELAY_PORT': str(port),
                   'AGENT_RELAY_DIR': str(ROOT), 'AGENT_RELAY_RUNTIME': 'python', 'AGENT_RELAY_PYTHON': sys.executable}
            installer = package / 'install-native-service.sh'
            def run(*args):
                return subprocess.run([str(installer), *args], env=env, capture_output=True, text=True, timeout=90)
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
            def request(path, body=None):
                token = (config / 'token').read_text().strip()
                req = urllib.request.Request(f'http://127.0.0.1:{port}{path}',
                    json.dumps(body).encode() if body is not None else None,
                    {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
                with opener.open(req, timeout=3) as response:
                    return json.load(response)
            def wait(predicate):
                deadline = time.monotonic() + 15
                while time.monotonic() < deadline:
                    with contextlib.suppress(OSError):
                        if predicate():
                            return
                    time.sleep(.05)
                self.fail('service did not become ready')
            def submit(text):
                task = request('/v1/tasks', {'agentId': 'echo', 'input': text})['id']
                wait(lambda: request('/v1/tasks/' + task)['status'] == 'completed')
                return task
            python_id, native_id = 'agent-relay.service', 'agent-relay-native-switched.service'
            try:
                installed = subprocess.run(['bash', str(ROOT / 'scripts/install-service.sh')], env=env,
                                           capture_output=True, text=True, timeout=30)
                self.assertEqual(installed.returncode, 0, installed.stderr)
                wait(lambda: 'schema' not in request('/healthz'))
                first = submit('before switch')
                switched = run('switch')
                self.assertEqual(switched.returncode, 0, switched.stderr)
                second = submit('before update')
                native_unit = services.definition(native_id)
                original = native_unit.read_bytes()
                fixture.installed = package / 'agent-relay'
                fixture.service_port = port
                fixture.env.update(HOME=str(home), PATH=f'{fake}:/usr/bin:/bin',
                    AGENT_RELAY_URL=f'http://127.0.0.1:{port}',
                    AGENT_RELAY_TOKEN=(config / 'token').read_text().strip())
                # Release commands use their own fake manager, which restarts this exact switched unit.
                fixture.env['AGENT_RELAY_TEST_SERVICE_MANAGER'] = str(fixture.manager)
                fixture.start_active = lambda: (services.stop(native_id), services.start(native_id))
                fixture.stop_active = lambda: services.stop(native_id)
                fixture.write_release('1.3.0')
                NativeUpdateRegressions.approve_candidate(self, fixture, '1.3.0', schema=1)
                # A changed definition and an ordinary native unit must both be refused without restarting.
                for conflict in ('changed', 'ordinary'):
                    other = services.definition('agent-relay-native.service')
                    if conflict == 'changed':
                        native_unit.write_bytes(original + b'\n# tampered\n')
                    else:
                        other.write_text('conflicting service\n')
                    before = services.running[native_id]
                    refused = fixture.cli(*fixture.prepare_args('1.3.0'), check=None)
                    self.assertNotEqual(refused.returncode, 0, refused.stdout)
                    self.assertIs(services.running[native_id], before)
                    self.assertEqual(fixture.installed.read_bytes(), old)
                    native_unit.write_bytes(original)
                    other.unlink(missing_ok=True)
                transaction = fixture.prepare('1.3.0')
                blocked = run('switch-back')
                self.assertNotEqual(blocked.returncode, 0)
                self.assertIn('recover the native update', blocked.stderr)
                before = services.running[native_id]
                applied = fixture.cli('release', 'apply-native', '--transaction-id', transaction, '--wait-seconds', '5')
                self.assertEqual(json.loads(applied.stdout)['phase'], 'activated')
                self.assertIsNot(services.running[native_id], before)
                self.assertEqual(fixture.installed.read_bytes(), fixture.candidate_bytes)
                self.assertEqual(native_unit.read_bytes(), original)
                third = submit('after update')
                returned = run('switch-back')
                self.assertEqual(returned.returncode, 0, returned.stderr)
                wait(lambda: 'schema' not in request('/healthz'))
                history = [item['id'] for item in request('/v1/history/tasks')['tasks']]
                for task in (first, second, third):
                    self.assertEqual(history.count(task), 1)
                self.assertIn(python_id, services.running)
                self.assertNotIn(native_id, services.running)
                self.assertFalse(native_unit.exists())
            finally:
                for name in list(services.running):
                    services.stop(name)
                server.shutdown()
                server.server_close()
                fixture.server.shutdown()
                fixture.thread.join(timeout=5)
                fixture.server.server_close()


if __name__ == '__main__':
    unittest.main()
