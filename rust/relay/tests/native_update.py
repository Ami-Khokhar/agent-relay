"""Exercise the owner native package update workflow with two builds and a fake manager."""
import hashlib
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
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[3]
INSTALLER = ROOT / 'scripts/install-native-service.sh'
DEFAULT_BINARY = ROOT / 'rust/relay/target/debug/agent-relay'
FILES = (('agent-relay', 0o755), ('LICENSE', 0o644), ('README.txt', 0o644),
         ('install-native-service.sh', 0o755), ('SHA256SUMS', 0o644))


def write_private(path, data, mode=0o600):
    path.write_bytes(data if isinstance(data, bytes) else data.encode())
    path.chmod(mode)


def make_package(directory, binary):
    directory.mkdir(mode=0o700)
    directory.chmod(0o700)
    files = {'agent-relay': binary, 'LICENSE': b'fixture license\n',
             'README.txt': b'fixture readme\n', 'install-native-service.sh': INSTALLER.read_bytes()}
    files['SHA256SUMS'] = ''.join(f'{hashlib.sha256(v).hexdigest()}  {k}\n' for k, v in files.items()).encode()
    for name, mode in FILES:
        write_private(directory / name, files[name], mode)


def probe_revision(binary):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        agents = root / 'agents.json'
        write_private(agents, json.dumps({'agents': [{'id': 'echo', 'type': 'command', 'command': '/bin/echo'}]}))
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
        env = {'HOME': str(root), 'PATH': '/usr/bin:/bin', 'AGENT_RELAY_HOST': '127.0.0.1',
               'AGENT_RELAY_PORT': str(port), 'AGENT_RELAY_STATE_DIR': str(root / 'native'),
               'XDG_STATE_HOME': str(root / 'xdg'), 'AGENT_RELAY_AGENTS_FILE': str(agents),
               'AGENT_RELAY_TOKEN': 'probe'}
        proc = subprocess.Popen([str(binary), 'serve'], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 10
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
            while time.monotonic() < deadline:
                if proc.poll() is not None:
                    raise AssertionError(f'probe binary exited with {proc.returncode}')
                try:
                    with opener.open(f'http://127.0.0.1:{port}/healthz', timeout=2) as response:
                        revision = json.load(response)['revision']['commit']
                    if revision:
                        return revision
                except (OSError, urllib.error.URLError, KeyError):
                    time.sleep(0.05)
            raise AssertionError('probe binary reported no verified revision')
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)


class NativeUpdate(unittest.TestCase):
    def test_owner_commands_reject_worker_and_team_contexts(self):
        commands = [['release', 'prepare-native', '--tag', '1.2.3', '--package', '/nonexistent'],
                    ['release', 'apply-native', '--transaction-id', 'txn-test'],
                    ['release', 'status-native'], ['release', 'recover-native', 'txn-test']]
        for context in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
            with self.subTest(context=context), tempfile.TemporaryDirectory() as tmp:
                env = os.environ.copy()
                for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
                    env.pop(key, None)
                env.update(HOME=tmp, XDG_STATE_HOME=str(Path(tmp) / 'xdg'), **{context: 'fixture'})
                for args in commands:
                    result = subprocess.run([str(DEFAULT_BINARY), *args], env=env, capture_output=True, text=True, timeout=10)
                    self.assertNotEqual(result.returncode, 0, args)
                    self.assertIn('available only to the relay owner', result.stderr)
                self.assertEqual(list(Path(tmp).iterdir()), [])

    def test_owner_workflow_success_and_rollback(self):
        previous, target = os.environ.get('RELAY_PREVIOUS_NATIVE_BINARY'), os.environ.get('RELAY_NATIVE_BINARY')
        if bool(previous) != bool(target):
            self.fail('set both RELAY_PREVIOUS_NATIVE_BINARY and RELAY_NATIVE_BINARY, or neither')
        for scenario in ('success', 'rollback', 'interrupted', 'uncertain'):
            with self.subTest(scenario=scenario), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp).resolve()
                home = root / 'home'
                home.mkdir(mode=0o700)
                home.chmod(0o700)
                platform = 'linux' if sys.platform.startswith('linux') else 'macos'
                arch = {'x86_64': 'x86_64', 'amd64': 'x86_64', 'arm64': 'arm64', 'aarch64': 'arm64'}[os.uname().machine]
                if previous:
                    old_bytes, new_bytes = Path(previous).read_bytes(), Path(target).read_bytes()
                    self.assertNotEqual(old_bytes, new_bytes, 'the two builds must differ')
                else:
                    old_bytes = DEFAULT_BINARY.read_bytes()
                    new_bytes = old_bytes + b'\n# native update test build\n'
                old_package, candidate = root / 'old-package', root / 'candidate-package'
                make_package(old_package, old_bytes)
                make_package(candidate, new_bytes)
                token, agents = home / 'token', home / 'agents.json'
                write_private(token, 'fixture-owner-token\n')
                write_private(agents, json.dumps({'agents': [{'id': 'echo', 'type': 'command', 'command': '/bin/echo'}]}))
                with socket.socket() as sock:
                    sock.bind(('127.0.0.1', 0))
                    port = sock.getsockname()[1]
                fake_bin = root / 'fake-bin'
                fake_bin.mkdir()
                fake_bin.chmod(0o700)
                control = root / 'manager.sock'
                manager_log, failed_starts, failed_binaries, children = [], [], [], []
                active, fail_next, interrupt = [None], [False], [False]
                trigger = root / 'interrupt-apply'
                guard = threading.Lock()
                service_state = home / '.local/state/agent-relay-native-service'
                daemon_env = {'HOME': str(home), 'PATH': '/usr/bin:/bin', 'AGENT_RELAY_HOST': '127.0.0.1',
                              'AGENT_RELAY_PORT': str(port), 'AGENT_RELAY_STATE_DIR': str(service_state),
                              'XDG_STATE_HOME': str(service_state / 'xdg'), 'AGENT_RELAY_AGENTS_FILE': str(agents),
                              'AGENT_RELAY_TOKEN_FILE': str(token)}

                def stop_active():
                    child = active[0]
                    active[0] = None
                    if child is not None:
                        child.terminate()
                        try:
                            child.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            child.kill()
                            child.wait(timeout=5)

                def start_active():
                    stop_active()
                    child = subprocess.Popen([str(old_package / 'agent-relay'), 'serve'], env=daemon_env,
                                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                    with guard:
                        active[0] = child
                        children.append(child)

                def restart():
                    if interrupt[0]:
                        stop_active()
                        return 0, ''
                    if not fail_next[0]:
                        start_active()
                        return 0, ''
                    fail_next[0] = False
                    # The old daemon exits here, so its in-memory pause is lost.
                    stop_active()
                    with socket.socket() as blocker:
                        blocker.bind(('127.0.0.1', 0))
                        blocker.listen()
                        child_env = dict(daemon_env, AGENT_RELAY_PORT=str(blocker.getsockname()[1]))
                        broken = subprocess.Popen([str(old_package / 'agent-relay'), 'serve'], env=child_env,
                                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                        try:
                            code = broken.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            broken.kill()
                            code = broken.wait(timeout=5)
                    with guard:
                        children.append(broken)
                        failed_starts.append(code)
                        failed_binaries.append((old_package / 'agent-relay').read_bytes())
                    return 1, ''

                class Manager(socketserver.StreamRequestHandler):
                    def handle(self):
                        args = json.loads(self.rfile.readline())['args']
                        manager_log.append(args)
                        status, output = 0, ''
                        if args[:2] == ['--user', 'restart'] or args[:1] == ['kickstart']:
                            status, output = restart()
                        elif args[:3] == ['--user', 'show', 'agent-relay-native.service']:
                            output = 'not-found\n' if active[0] is None else 'loaded\n'
                        elif args[:3] in (['--user', 'enable', '--now'], ['--user', 'disable', '--now']):
                            (start_active if 'enable' in args else stop_active)()
                        elif args[:1] == ['bootstrap']:
                            start_active()
                        elif args[:1] == ['bootout']:
                            stop_active()
                        elif args[:1] == ['print'] and args[-1].endswith('/com.agent-relay.native'):
                            status = 0 if active[0] is not None else 1
                        self.wfile.write(json.dumps({'status': status, 'output': output}).encode() + b'\n')

                server = socketserver.UnixStreamServer(str(control), Manager)
                thread = threading.Thread(target=server.serve_forever, daemon=True)
                thread.start()
                manager = fake_bin / ('systemctl' if platform == 'linux' else 'launchctl')
                manager.write_text(
                    f'#!{sys.executable}\n'
                    'import json, os, signal, socket, sys\n'
                    f's = socket.socket(socket.AF_UNIX)\ns.connect({str(control)!r})\n'
                    "s.sendall(json.dumps({'args': sys.argv[1:]}).encode() + b'\\n')\n"
                    "r = json.loads(s.makefile('rb').readline())\n"
                    f'trigger = {str(trigger)!r}\n'
                    "if os.path.exists(trigger) and (sys.argv[1:3] == ['--user', 'restart'] or sys.argv[1:2] == ['kickstart']):\n"
                    '    os.unlink(trigger)\n'
                    '    os.kill(os.getppid(), signal.SIGKILL)\n'
                    '    sys.exit(137)\n'
                    "sys.stdout.write(r['output'])\nsys.exit(r['status'])\n")
                manager.chmod(0o755)
                env = os.environ.copy()
                for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID',
                            'A2A_RELAY_TOKEN', 'A2A_RELAY_TOKEN_FILE'):
                    env.pop(key, None)
                env.update(HOME=str(home), PATH=str(fake_bin) + os.pathsep + os.environ['PATH'],
                           XDG_STATE_HOME=str(root / 'unrelated-shell-xdg'),
                           AGENT_RELAY_URL=f'http://127.0.0.1:{port}', AGENT_RELAY_TOKEN='fixture-owner-token',
                           AGENT_RELAY_TEST_SERVICE_MANAGER=str(manager))
                try:
                    installed = subprocess.run([str(old_package / 'install-native-service.sh'), 'install',
                                                '--token-file', str(token), '--agents-file', str(agents),
                                                '--port', str(port)], env=env, capture_output=True, text=True, timeout=15)
                    self.assertEqual(installed.returncode, 0, installed.stderr)
                    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

                    def request(method, path, body=None):
                        req = urllib.request.Request(f'http://127.0.0.1:{port}{path}', method=method,
                            headers={'Authorization': 'Bearer fixture-owner-token', 'Content-Type': 'application/json'},
                            data=json.dumps(body).encode() if body is not None else None)
                        try:
                            with opener.open(req, timeout=3) as response:
                                return response.status, json.load(response)
                        except urllib.error.HTTPError as exc:
                            return exc.code, json.loads(exc.read())

                    def wait_ready(revision=None):
                        deadline = time.monotonic() + 10
                        while time.monotonic() < deadline:
                            if active[0] is not None and active[0].poll() is not None:
                                self.fail('native daemon exited during startup')
                            try:
                                status, body = request('GET', '/v1/agents')
                                commit = body.get('revision', {}).get('commit') if status == 200 else None
                                if commit and (revision is None or commit == revision):
                                    return commit
                            except (OSError, urllib.error.URLError):
                                pass
                            time.sleep(0.05)
                        self.fail('native daemon did not become ready with a verified build revision')

                    def submit(text):
                        status, body = request('POST', '/v1/tasks', {'agentId': 'echo', 'input': text})
                        self.assertIn(status, (200, 202))
                        task_id = body['id']
                        deadline = time.monotonic() + 8
                        while time.monotonic() < deadline:
                            if request('GET', '/v1/tasks/' + task_id)[1]['status'] == 'completed':
                                return task_id
                            time.sleep(0.05)
                        self.fail('task did not complete')

                    def cli(*args, check=None):
                        result = subprocess.run([str(old_package / 'agent-relay'), *args], env=env,
                                                capture_output=True, text=True, timeout=45)
                        if check is not None:
                            self.assertEqual(result.returncode, check, result.stdout + result.stderr)
                        return result

                    def prepare():
                        result = cli('release', 'prepare-native', '--tag', '1.2.3', '--package', str(candidate),
                                     '--identity', str(root / 'identity.json'), '--manifest', str(root / 'manifest.json'), check=0)
                        transaction = json.loads(result.stdout)['transactionId']
                        status = json.loads(cli('release', 'status-native', check=0).stdout)['transaction']
                        self.assertEqual((status['transactionId'], status['phase']), (transaction, 'prepared'))
                        self.assertIn('recover-native', status['next'])
                        return transaction

                    prior_commit = wait_ready()
                    target_commit = probe_revision(Path(target)) if previous else prior_commit
                    self.assertRegex(target_commit, r'^[0-9a-f]{40}$')
                    manifest_files = [{'path': f'native/{platform}-{arch}/{name}', 'mode': f'100{mode & 0o777:o}',
                                       'sha256': hashlib.sha256((candidate / name).read_bytes()).hexdigest()}
                                      for name, mode in FILES]
                    manifest = {'schema': 'agent-relay.update/v1', 'repository': 'Ami-Khokhar/agent-relay',
                                'version': '1.2.3', 'tag': '1.2.3', 'commit': target_commit, 'files': manifest_files}
                    raw_manifest = json.dumps(manifest, separators=(',', ':')).encode()
                    write_private(root / 'manifest.json', raw_manifest)
                    identity = {'repository': 'Ami-Khokhar/agent-relay', 'releaseId': 1, 'tag': '1.2.3',
                                'commit': target_commit, 'assetId': 2,
                                'manifestDigest': hashlib.sha256(raw_manifest).hexdigest(),
                                'publishedAt': '2026-01-01T00:00:00Z', 'assetUpdatedAt': '2026-01-01T00:00:00Z'}
                    write_private(root / 'identity.json', json.dumps(identity))
                    first_task = submit('before update')
                    if scenario == 'success':
                        recover_tx = prepare()
                        recovered = cli('release', 'recover-native', recover_tx, '--wait-seconds', '5', check=0)
                        self.assertEqual(json.loads(recovered.stdout)['phase'], 'rolled_back')
                        self.assertIsNone(json.loads(cli('release', 'status-native', check=0).stdout)['transaction'])
                        submit('after prepared rollback')
                        transaction = prepare()
                        applied = cli('release', 'apply-native', '--transaction-id', transaction, '--wait-seconds', '5', check=0)
                        self.assertEqual(json.loads(applied.stdout)['phase'], 'activated')
                        self.assertEqual(request('GET', '/v1/agents')[1]['revision']['commit'], target_commit)
                        self.assertEqual((old_package / 'agent-relay').read_bytes(), new_bytes)
                        self.assertIsNone(json.loads(cli('release', 'status-native', check=0).stdout)['transaction'])
                        self.assertNotEqual(submit('after successful update'), first_task)
                    elif scenario == 'rollback':
                        transaction = prepare()
                        fail_next[0] = True
                        failed = cli('release', 'apply-native', '--transaction-id', transaction, '--wait-seconds', '2')
                        self.assertNotEqual(failed.returncode, 0)
                        self.assertIn('activation failed', failed.stderr)
                        self.assertEqual(failed_binaries, [new_bytes])
                        self.assertTrue(failed_starts and failed_starts[0] != 0)
                        self.assertEqual((old_package / 'agent-relay').read_bytes(), old_bytes)
                        self.assertIsNone(json.loads(cli('release', 'status-native', check=0).stdout)['transaction'])
                        self.assertEqual(wait_ready(prior_commit), prior_commit)
                        self.assertIsNone(active[0].poll())
                        self.assertFalse((old_package / '.agent-relay-native-swap').exists())
                        submit('after failed update rollback')
                        restarts = [a for a in manager_log if a[:2] == ['--user', 'restart'] or a[:1] == ['kickstart']]
                        self.assertGreaterEqual(len(restarts), 2)
                    else:
                        transaction = prepare()
                        interrupt[0] = True
                        trigger.write_text('interrupt\n')
                        killed = subprocess.run([str(old_package / 'agent-relay'), 'release', 'apply-native',
                                                 '--transaction-id', transaction, '--wait-seconds', '2'],
                                                env=env, capture_output=True, text=True, timeout=45)
                        interrupt[0] = False
                        self.assertLess(killed.returncode, 0)
                        self.assertEqual((old_package / 'agent-relay').read_bytes(), new_bytes)
                        update = service_state / 'xdg/agent-relay/update'
                        journal, barrier = update / 'transaction.json', update / 'admission-barrier.json'
                        swap = old_package / '.agent-relay-native-swap'
                        backup = swap / 'old'
                        self.assertTrue(journal.exists() and barrier.exists() and backup.exists())
                        self.assertEqual(json.loads(cli('release', 'status-native', check=0).stdout)['transaction']['transactionId'], transaction)
                        if scenario == 'uncertain':
                            start_active()
                            self.assertEqual(wait_ready(target_commit), target_commit)
                            refused = cli('release', 'recover-native', transaction, '--wait-seconds', '2')
                            self.assertNotEqual(refused.returncode, 0)
                            self.assertIn('retry recovery', refused.stderr)
                            self.assertTrue(journal.exists() and barrier.exists() and backup.exists())
                            self.assertEqual((old_package / 'agent-relay').read_bytes(), new_bytes)
                            self.assertEqual(json.loads(cli('release', 'status-native', check=0).stdout)['transaction']['transactionId'], transaction)
                            stop_active()
                        recovered = cli('release', 'recover-native', transaction, '--wait-seconds', '5', check=0)
                        self.assertEqual(json.loads(recovered.stdout)['phase'], 'rolled_back')
                        self.assertEqual((old_package / 'agent-relay').read_bytes(), old_bytes)
                        self.assertFalse(swap.exists() and journal.exists() and barrier.exists())
                        self.assertIsNone(json.loads(cli('release', 'status-native', check=0).stdout)['transaction'])
                        self.assertEqual(wait_ready(prior_commit), prior_commit)
                        submit('after interrupted activation recovery')
                        self.assertTrue(any('restart' in ' '.join(a) or 'kickstart' in ' '.join(a) for a in manager_log))
                finally:
                    subprocess.run([str(old_package / 'install-native-service.sh'), 'uninstall'],
                                   env=env, capture_output=True, text=True, timeout=15)
                    stop_active()
                    server.shutdown()
                    thread.join(timeout=5)
                    server.server_close()
                    self.assertTrue(all(child.poll() is not None for child in children))


if __name__ == '__main__':
    unittest.main()
