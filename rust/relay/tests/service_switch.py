"""Exercise service path switching with real binaries and a fake manager."""
import json
import os
from pathlib import Path
import shlex
import shutil
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.error
import urllib.request

from service_switch_from_python import SwitchFromPython  # noqa: F401 (CI runs this file)
from service_switch_native_update import SwitchedNativeUpdate  # noqa: F401 (CI runs this file)

ROOT = Path(__file__).resolve().parents[3]
BINARY = Path(os.environ.get('RELAY_NATIVE_BINARY', ROOT / 'rust/relay/target/debug/agent-relay'))
INSTALLER = ROOT / 'scripts/install-native-service.sh'


@unittest.skipUnless(sys.platform.startswith('linux'), 'Linux systemd fixture')
class NativeServiceSwitch(unittest.TestCase):
    def test_service_switch_and_failed_install_rollback(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            home = root / 'home'
            home.mkdir(mode=0o700)
            token = home / 'token'
            token.write_text('fixture-owner-token\n')
            token.chmod(0o600)
            registry = home / 'agents.json'
            registry.write_text(json.dumps({'agents': [{'id': 'echo', 'type': 'command', 'command': '/bin/echo'}]}))
            old_python_state = home / '.local/state/agent-relay'
            old_python_state.mkdir(parents=True)
            (old_python_state / 'keep').write_text('unchanged')
            previous = os.environ.get('RELAY_PREVIOUS_NATIVE_BINARY')
            if previous is not None:
                self.assertTrue(previous, 'RELAY_PREVIOUS_NATIVE_BINARY must name a distinct binary')
                old_binary = Path(previous)
                self.assertNotEqual(old_binary.resolve(), BINARY.resolve(), 'previous binary path must be distinct')
                self.assertNotEqual(old_binary.read_bytes(), BINARY.read_bytes(), 'previous binary contents must be distinct')
            else:
                old_binary = BINARY
            packages = []
            for name, binary in (('old-package', old_binary), ('new-package', BINARY)):
                package = root / name
                package.mkdir()
                shutil.copy2(INSTALLER, package / 'install-native-service.sh')
                shutil.copy2(binary, package / 'agent-relay')
                packages.append(package)
            if previous is None:
                self.assertEqual((packages[0] / 'agent-relay').read_bytes(), (packages[1] / 'agent-relay').read_bytes())
            with socket.socket() as sock:
                sock.bind(('127.0.0.1', 0))
                port = sock.getsockname()[1]
            unit = home / '.config/systemd/user/agent-relay-native.service'
            control = root / 'manager.sock'
            manager_log = []
            children = []
            active = [None]
            class Manager(socketserver.StreamRequestHandler):
                def handle(self):
                    data = json.loads(self.rfile.readline())
                    args, fail = data['args'], data['fail']
                    manager_log.append(args)
                    status, output = 0, ''
                    if 'show' in args:
                        output = 'not-found\n' if active[0] is None else 'loaded\n'
                    elif 'enable' in args:
                        if fail:
                            status = 1
                        else:
                            lines = unit.read_text().splitlines()
                            command = next(line[len('ExecStart='):] for line in lines if line.startswith('ExecStart='))
                            command = shlex.split(command.replace('%%', '%'))
                            child_env = os.environ.copy()
                            child_env.update(HOME=str(home), AGENT_RELAY_TOKEN='wrong-inherited-token',
                                             A2A_RELAY_TOKEN='wrong-legacy-token')
                            for line in lines:
                                if line.startswith('Environment='):
                                    key, value = shlex.split(line[len('Environment='):])[0].replace('%%', '%').split('=', 1)
                                    child_env[key] = value
                                elif line.startswith('UnsetEnvironment='):
                                    for key in line[len('UnsetEnvironment='):].split():
                                        child_env.pop(key, None)
                            child = subprocess.Popen(command, env=child_env, stdout=subprocess.DEVNULL,
                                                     stderr=subprocess.DEVNULL)
                            active[0] = child
                            children.append(child)
                    elif 'disable' in args and active[0] is not None:
                        active[0].terminate()
                        try:
                            active[0].wait(timeout=8)
                        except subprocess.TimeoutExpired:
                            active[0].kill()
                            active[0].wait(timeout=5)
                        active[0] = None
                    self.wfile.write(json.dumps({'status': status, 'output': output}).encode() + b'\n')
            server = socketserver.UnixStreamServer(str(control), Manager)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            fake_bin = root / 'fake-bin'
            fake_bin.mkdir()
            manager = fake_bin / 'systemctl'
            manager.write_text(f'''#!{sys.executable}
import json, os, socket, sys
s = socket.socket(socket.AF_UNIX)
s.connect(os.environ['FAKE_MANAGER_SOCKET'])
s.sendall(json.dumps({{'args': sys.argv[1:], 'fail': os.environ.get('FAIL_INSTALL') == '1'}}).encode() + b'\\n')
r = json.loads(s.makefile('rb').readline())
sys.stdout.write(r['output'])
sys.exit(r['status'])
''')
            manager.chmod(0o755)
            env = dict(os.environ, HOME=str(home), PATH=str(fake_bin) + os.pathsep + os.environ['PATH'],
                       FAKE_MANAGER_SOCKET=str(control), AGENT_RELAY_TOKEN='wrong-inherited-token',
                       A2A_RELAY_TOKEN='wrong-legacy-token')
            for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                env.pop(key, None)
            def install(package, fail=False):
                return subprocess.run([str(package / 'install-native-service.sh'), 'install', '--token-file', str(token),
                                       '--agents-file', str(registry), '--port', str(port)], env=dict(env, FAIL_INSTALL='1' if fail else '0'),
                                      capture_output=True, text=True, timeout=15)
            def uninstall(package):
                return subprocess.run([str(package / 'install-native-service.sh'), 'uninstall'], env=env,
                                      capture_output=True, text=True, timeout=15)
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
            def request(method, path, body=None, bearer='fixture-owner-token'):
                headers = {'Authorization': 'Bearer ' + bearer, 'Content-Type': 'application/json'}
                req = urllib.request.Request(f'http://127.0.0.1:{port}' + path, method=method, headers=headers,
                                             data=json.dumps(body).encode() if body is not None else None)
                try:
                    with opener.open(req, timeout=3) as response:
                        return response.status, json.load(response)
                except urllib.error.HTTPError as exc:
                    return exc.code, json.loads(exc.read())
            def ready():
                deadline = time.monotonic() + 10
                while time.monotonic() < deadline:
                    if active[0] is not None and active[0].poll() is not None:
                        self.fail('native daemon exited during startup')
                    try:
                        if request('GET', '/v1/agents')[0] == 200:
                            return
                    except (OSError, urllib.error.URLError):
                        time.sleep(.05)
                self.fail('native daemon did not start')
            def check_persisted(task_id):
                self.assertEqual(request('GET', '/v1/agents', bearer='wrong-inherited-token')[0], 401)
                self.assertEqual(request('GET', '/v1/agents', bearer='wrong-legacy-token')[0], 401)
                self.assertEqual(request('GET', '/v1/agents')[0], 200)
                self.assertNotIn('fixture-owner-token', unit.read_text())
                status, history = request('GET', '/v1/history/tasks')
                self.assertEqual(status, 200)
                stored = next(item for item in history['tasks'] if item['id'] == task_id)
                self.assertEqual(stored['status'], 'completed')
            def submit_and_wait(text):
                status, task = request('POST', '/v1/tasks', {'agentId': 'echo', 'input': text})
                self.assertIn(status, (200, 202))
                task_id = task['id']
                deadline = time.monotonic() + 8
                while time.monotonic() < deadline:
                    if request('GET', '/v1/tasks/' + task_id)[1]['status'] == 'completed':
                        return task_id
                    time.sleep(.05)
                self.fail('fixture task did not complete')
            try:
                result = install(packages[0])
                self.assertEqual(result.returncode, 0, result.stderr)
                ready()
                self.assertEqual(request('GET', '/v1/agents', bearer='wrong-inherited-token')[0], 401)
                task_id = submit_and_wait('old revision task')
                self.assertEqual(uninstall(packages[0]).returncode, 0)
                result = install(packages[1])
                self.assertEqual(result.returncode, 0, result.stderr)
                ready()
                self.assertIn(str(packages[1] / 'agent-relay'), unit.read_text())
                check_persisted(task_id)
                new_task_id = submit_and_wait('new revision task')
                self.assertNotEqual(new_task_id, task_id)
                self.assertEqual(uninstall(packages[1]).returncode, 0)
                result = install(packages[1], fail=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(unit.exists())
                self.assertIsNone(active[0])
                result = install(packages[0])
                self.assertEqual(result.returncode, 0, result.stderr)
                ready()
                self.assertIn(str(packages[0] / 'agent-relay'), unit.read_text())
                check_persisted(task_id)
                check_persisted(new_task_id)
                self.assertEqual(uninstall(packages[0]).returncode, 0)
                self.assertTrue((home / '.local/state/agent-relay-native-service').is_dir())
                self.assertEqual((old_python_state / 'keep').read_text(), 'unchanged')
                self.assertEqual(token.read_text(), 'fixture-owner-token\n')
            finally:
                if active[0] is not None:
                    active[0].terminate()
                    try:
                        active[0].wait(timeout=8)
                    except subprocess.TimeoutExpired:
                        active[0].kill()
                        active[0].wait(timeout=5)
                server.shutdown()
                thread.join(timeout=5)
                server.server_close()
                self.assertTrue(all(child.poll() is not None for child in children))
                self.assertTrue(manager_log)


if __name__ == '__main__':
    unittest.main()
