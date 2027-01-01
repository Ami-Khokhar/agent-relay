"""Exercise native release updates on a disposable service switched from Python."""
import contextlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import unittest
import urllib.request

from earlier_installers import write_python
from fake_services import Services
from helper import BINARY, ROOT, free_port
import native_update


class SwitchedNativeUpdate(unittest.TestCase):
    def test_update_and_switch_back(self):
        # The switch installer and manager execute real processes, confined to this HOME.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            fixture_root = root / 'release'
            fixture_root.mkdir(mode=0o700)
            old = BINARY.read_bytes()
            fixture = native_update.NativeFixture(self, fixture_root, old, old + b'\n# switched update fixture\n')
            home = root / 'home'
            (config := home / '.config/agent-relay').mkdir(parents=True)
            (config / 'agents.json').write_text(json.dumps({'agents': [
                {'id': 'echo', 'type': 'command', 'command': '/bin/echo'}]}))
            package = fixture.old_package
            services = Services(self, root, home)
            port = free_port()
            env = services.environment()
            shutil.copy2(ROOT / 'scripts/install-native-service.sh', package / 'install-native-service.sh')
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
            python_id, native_id, other_id = (
                ('com.agent-relay', 'com.agent-relay.native.switched', 'com.agent-relay.native') if services.mac
                else ('agent-relay.service', 'agent-relay-native-switched.service', 'agent-relay-native.service'))
            try:
                for name in write_python(home, port):
                    services.start(name)
                wait(lambda: 'schema' not in request('/healthz'))
                first = submit('before switch')
                switched = run('switch')
                self.assertEqual(switched.returncode, 0, switched.stderr)
                second = submit('before update')
                native_unit = services.definition(native_id)
                original = native_unit.read_bytes()
                fixture.installed = package / 'agent-relay'
                fixture.service_port = port
                fixture.env.update(env, AGENT_RELAY_URL=f'http://127.0.0.1:{port}',
                                   AGENT_RELAY_TOKEN=(config / 'token').read_text().strip())
                fixture.write_release('1.3.0')
                native_update.NativeUpdateRegressions.approve_candidate(self, fixture, '1.3.0', schema=1)
                # A changed definition and an ordinary native unit must both be refused without restarting.
                for conflict in ('changed', 'ordinary'):
                    other = services.definition(other_id)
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
                fixture.server.shutdown()
                fixture.thread.join(timeout=5)
                fixture.server.server_close()


if __name__ == '__main__':
    unittest.main()
