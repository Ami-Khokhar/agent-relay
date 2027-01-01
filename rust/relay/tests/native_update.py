"""Exercise the owner native package update workflow with two builds and a fake manager."""
import fcntl
import hashlib
import http.client
import http.server
import calendar
import contextlib
import io
import json
import os
import pty
import sqlite3
from pathlib import Path
import signal
import socket
import socketserver
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import types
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
                    owner = types.SimpleNamespace(root=root, env=env, installed=old_package / 'agent-relay',
                                                  target_commit=target_commit)
                    NativeUpdateRegressions.approve_candidate(self, owner, '1.2.3', schema=1)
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
                        failed = cli('release', 'apply-native', '--transaction-id', transaction, '--wait-seconds', '5')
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



class _LoopbackProxy:
    """Loopback HTTP proxy used to inject prepared crash boundaries."""
    def __init__(self, proxy_port, real_port):
        self.real_port = real_port
        self.mode = 'pass'
        self.lock = threading.Lock()
        self.hit = threading.Event()
        self.release = threading.Event()
        self.records = []
        outer = self
        class Server(http.server.ThreadingHTTPServer):
            daemon_threads = True
            allow_reuse_address = True
            def handle_error(self, request, client_address):
                pass
        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = 'HTTP/1.1'
            def log_message(self, *args):
                pass
            def do_GET(self):
                outer.handle(self, 'GET')
            def do_POST(self):
                outer.handle(self, 'POST')
            def do_DELETE(self):
                outer.handle(self, 'DELETE')
        self.server = Server(('127.0.0.1', proxy_port), Handler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
    def reset(self, mode):
        with self.lock:
            self.mode = mode
        self.hit.clear()
        self.release.clear()
    def _close_without_response(self, handler):
        handler.close_connection = True
        try:
            handler.connection.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        try:
            handler.connection.close()
        except OSError:
            pass
    def handle(self, handler, method):
        length = int(handler.headers.get('Content-Length') or 0)
        body = handler.rfile.read(length) if length else None
        pathname = handler.path.split('?', 1)[0]
        drain_post = method == 'POST' and pathname == '/v1/admin/update/drain'
        with self.lock:
            mode = self.mode
        if drain_post and mode == 'hold_before':
            self.hit.set()
            self.release.wait(timeout=30)
            self._close_without_response(handler)
            return
        try:
            connection = http.client.HTTPConnection('127.0.0.1', self.real_port, timeout=15)
            headers = {k: v for k, v in handler.headers.items()
                       if k.lower() not in ('host', 'connection', 'proxy-connection', 'transfer-encoding', 'content-length')}
            if body is not None:
                headers['Content-Length'] = str(len(body))
            connection.request(method, handler.path, body=body, headers=headers)
            response = connection.getresponse()
            data = response.read()
            status, response_headers = response.status, response.getheaders()
            connection.close()
        except Exception:
            self._close_without_response(handler)
            return
        self.records.append((method, pathname, status))
        if drain_post and mode in ('withhold_after', 'drop_after'):
            self.hit.set()
            if mode == 'withhold_after':
                self.release.wait(timeout=30)
            self._close_without_response(handler)
            return
        try:
            handler.send_response(status)
            for key, value in response_headers:
                if key.lower() in ('transfer-encoding', 'connection', 'content-length'):
                    continue
                handler.send_header(key, value)
            handler.send_header('Content-Length', str(len(data)))
            handler.end_headers()
            handler.wfile.write(data)
        except OSError:
            handler.close_connection = True
    def close(self):
        self.release.set()
        try:
            self.server.shutdown()
        finally:
            self.thread.join(timeout=5)
            self.server.server_close()


def free_port(exclude=()):
    while True:
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
        if port not in exclude:
            return port


class NativeFixture:
    """Real native package fixture: fake service manager and optional crash proxy."""
    def __init__(self, test, root, installed_bytes, candidate_bytes, use_proxy=False):
        self.test = test
        self.root = root
        self.installed_bytes, self.candidate_bytes = installed_bytes, candidate_bytes
        self.home = root / 'home'
        self.home.mkdir(mode=0o700)
        self.home.chmod(0o700)
        self.platform = 'linux' if sys.platform.startswith('linux') else 'macos'
        self.arch = {'x86_64': 'x86_64', 'amd64': 'x86_64', 'arm64': 'arm64', 'aarch64': 'arm64'}[os.uname().machine]
        self.old_package, self.candidate_package = root / 'old-package', root / 'candidate-package'
        make_package(self.old_package, installed_bytes)
        make_package(self.candidate_package, candidate_bytes)
        self.installed = self.old_package / 'agent-relay'
        self.token, self.agents = self.home / 'token', self.home / 'agents.json'
        write_private(self.token, 'fixture-owner-token\n')
        write_private(self.agents, json.dumps({'agents': [{'id': 'echo', 'type': 'command', 'command': '/bin/echo'}]}))
        self.service_port = free_port()
        self.daemon_port = free_port((self.service_port,)) if use_proxy else self.service_port
        self.proxy = _LoopbackProxy(self.service_port, self.daemon_port) if use_proxy else None
        self.fake_bin = root / 'fake-bin'
        self.fake_bin.mkdir()
        self.fake_bin.chmod(0o700)
        self.control = root / 'manager.sock'
        self.manager_log, self.children = [], []
        self.active = [None]
        self.on_restart = None
        self.artifact_manager = None
        self.guard = threading.Lock()
        self.trigger = root / 'interrupt-apply'
        self.service_state = self.home / '.local/state/agent-relay-native-service'
        self.update_dir = self.service_state / 'xdg/agent-relay/update'
        self.swap = self.old_package / '.agent-relay-native-swap'
        self.daemon_env = {'HOME': str(self.home), 'PATH': '/usr/bin:/bin', 'AGENT_RELAY_HOST': '127.0.0.1',
                           'AGENT_RELAY_PORT': str(self.daemon_port), 'AGENT_RELAY_STATE_DIR': str(self.service_state),
                           'XDG_STATE_HOME': str(self.service_state / 'xdg'), 'AGENT_RELAY_AGENTS_FILE': str(self.agents),
                           'AGENT_RELAY_TOKEN_FILE': str(self.token)}
        outer = self
        class Manager(socketserver.StreamRequestHandler):
            def handle(self):
                args = json.loads(self.rfile.readline())['args']
                outer.manager_log.append(args)
                status, output = 0, ''
                artifact = any('native-artifacts' in arg or 'native.artifacts' in arg for arg in args)
                if artifact and outer.artifact_manager is not None:
                    status, output = outer.artifact_manager(args)
                elif args[:2] == ['--user', 'restart'] or args[:1] == ['kickstart']:
                    if outer.trigger.exists():
                        outer.stop_active()
                    else:
                        outer.start_active()
                        if outer.on_restart is not None:
                            outer.on_restart()
                elif args[:3] == ['--user', 'show', 'agent-relay-native.service']:
                    output = 'not-found\n' if outer.active[0] is None else 'loaded\n'
                elif args[:3] in (['--user', 'enable', '--now'], ['--user', 'disable', '--now']):
                    (outer.start_active if 'enable' in args else outer.stop_active)()
                elif args[:1] == ['bootstrap']:
                    outer.start_active()
                elif args[:1] == ['bootout']:
                    outer.stop_active()
                elif args[:1] == ['print'] and args[-1].endswith('/com.agent-relay.native'):
                    status = 0 if outer.active[0] is not None else 1
                self.wfile.write(json.dumps({'status': status, 'output': output}).encode() + b'\n')
        self.server = socketserver.UnixStreamServer(str(self.control), Manager)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.manager = self.fake_bin / ('systemctl' if self.platform == 'linux' else 'launchctl')
        self.manager.write_text(
            f'#!{sys.executable}\n'
            'import json, os, signal, socket, sys\n'
            f's = socket.socket(socket.AF_UNIX)\ns.connect({str(self.control)!r})\n'
            "s.sendall(json.dumps({'args': sys.argv[1:]}).encode() + b'\\n')\n"
            "r = json.loads(s.makefile('rb').readline())\n"
            f'trigger = {str(self.trigger)!r}\n'
            "if os.path.exists(trigger) and (sys.argv[1:3] == ['--user', 'restart'] or sys.argv[1:2] == ['kickstart']):\n"
            '    os.unlink(trigger)\n'
            '    os.kill(os.getppid(), signal.SIGKILL)\n'
            '    sys.exit(137)\n'
            "sys.stdout.write(r['output'])\nsys.exit(r['status'])\n")
        self.manager.chmod(0o755)
        self.env = os.environ.copy()
        for key in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID',
                    'A2A_RELAY_TOKEN', 'A2A_RELAY_TOKEN_FILE', 'AGENT_RELAY_URL', 'A2A_RELAY_URL',
                    'AGENT_RELAY_TOKEN_FILE'):
            self.env.pop(key, None)
        self.env.update(HOME=str(self.home), PATH=str(self.fake_bin) + os.pathsep + os.environ['PATH'],
                        XDG_STATE_HOME=str(root / 'unrelated-shell-xdg'),
                        AGENT_RELAY_URL=f'http://127.0.0.1:{self.service_port}', AGENT_RELAY_TOKEN='fixture-owner-token',
                        AGENT_RELAY_TEST_SERVICE_MANAGER=str(self.manager))
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    def start_active(self):
        self.stop_active()
        child = subprocess.Popen([str(self.installed), 'serve'], env=self.daemon_env,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        with self.guard:
            self.active[0] = child
            self.children.append(child)
    def stop_active(self):
        with self.guard:
            child = self.active[0]
            self.active[0] = None
        if child is not None:
            if child.poll() is None:
                try:
                    os.kill(child.pid, signal.SIGCONT)
                except ProcessLookupError:
                    pass
                child.terminate()
                try:
                    child.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait(timeout=5)
    def install(self, artifacts=False):
        result = subprocess.run([str(self.old_package / 'install-native-service.sh'), 'install', '--token-file', str(self.token),
                                 '--agents-file', str(self.agents), '--port', str(self.service_port)] + (['--artifacts'] if artifacts else []),
                                env=self.env, capture_output=True, text=True, timeout=15)
        self.test.assertEqual(result.returncode, 0, result.stderr)
    def cleanup(self):
        try:
            subprocess.run([str(self.old_package / 'install-native-service.sh'), 'uninstall'],
                           env=self.env, capture_output=True, text=True, timeout=15)
        finally:
            self.stop_active()
            if self.proxy is not None:
                self.proxy.close()
            self.server.shutdown()
            self.thread.join(timeout=5)
            self.server.server_close()
            self.test.assertTrue(all(child.poll() is not None for child in self.children))
    def request(self, method, path, body=None):
        req = urllib.request.Request(f'http://127.0.0.1:{self.service_port}{path}', method=method,
            headers={'Authorization': 'Bearer fixture-owner-token', 'Content-Type': 'application/json'},
            data=json.dumps(body).encode() if body is not None else None)
        try:
            with self.opener.open(req, timeout=3) as response:
                return response.status, json.load(response)
        except urllib.error.HTTPError as exc:
            return exc.code, json.loads(exc.read())
    def wait_ready(self, revision=None):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if self.active[0] is not None and self.active[0].poll() is not None:
                self.test.fail('native daemon exited during startup')
            try:
                status, body = self.request('GET', '/v1/agents')
                commit = body.get('revision', {}).get('commit') if status == 200 else None
                if commit and (revision is None or commit == revision):
                    return commit
            except (OSError, urllib.error.URLError):
                pass
            time.sleep(0.05)
        self.test.fail('native daemon did not become ready with a verified build revision')
    def submit(self, text):
        status, body = self.request('POST', '/v1/tasks', {'agentId': 'echo', 'input': text})
        self.test.assertIn(status, (200, 202))
        task_id = body['id']
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            if self.request('GET', '/v1/tasks/' + task_id)[1]['status'] == 'completed':
                return task_id
            time.sleep(0.05)
        self.test.fail('task did not complete')
    def cli_result(self, *args, timeout=45):
        return subprocess.run([str(self.installed), *args], env=self.env,
                              capture_output=True, text=True, timeout=timeout)
    def cli(self, *args, check=0, timeout=45):
        result = self.cli_result(*args, timeout=timeout)
        if check is not None:
            self.test.assertEqual(result.returncode, check, result.stdout + result.stderr)
        return result
    def write_release(self, tag='1.2.3'):
        self.target_commit = probe_revision(self.candidate_package / 'agent-relay')
        manifest_files = [{'path': f'native/{self.platform}-{self.arch}/{name}', 'mode': f'100{mode & 0o777:o}',
                           'sha256': hashlib.sha256((self.candidate_package / name).read_bytes()).hexdigest()}
                          for name, mode in FILES + ((('artifactd', 0o755),) if (self.candidate_package / 'artifactd').exists() else ())]
        manifest = {'schema': 'agent-relay.update/v1', 'repository': 'Ami-Khokhar/agent-relay',
                    'version': tag, 'tag': tag, 'commit': self.target_commit, 'files': manifest_files}
        raw_manifest = json.dumps(manifest, separators=(',', ':')).encode()
        write_private(self.root / 'manifest.json', raw_manifest)
        identity = {'repository': 'Ami-Khokhar/agent-relay', 'releaseId': 1, 'tag': tag,
                    'commit': self.target_commit, 'assetId': 2,
                    'manifestDigest': hashlib.sha256(raw_manifest).hexdigest(),
                    'publishedAt': '2026-01-01T00:00:00Z', 'assetUpdatedAt': '2026-01-01T00:00:00Z'}
        write_private(self.root / 'identity.json', json.dumps(identity))
    def prepare_args(self, tag='1.2.3'):
        return ['release', 'prepare-native', '--tag', tag, '--package', str(self.candidate_package),
                '--identity', str(self.root / 'identity.json'), '--manifest', str(self.root / 'manifest.json')]
    def prepare(self, tag='1.2.3'):
        result = self.cli(*self.prepare_args(tag), check=0)
        transaction = json.loads(result.stdout)['transactionId']
        status = json.loads(self.cli('release', 'status-native', check=0).stdout)['transaction']
        self.test.assertEqual((status['transactionId'], status['phase']), (transaction, 'prepared'))
        self.test.assertIn('recover-native', status['next'])
        return transaction
    def interrupt_apply(self):
        transaction = self.prepare()
        self.trigger.write_text('interrupt\n')
        killed = self.cli_result('release', 'apply-native', '--transaction-id', transaction, '--wait-seconds', '2')
        self.trigger.unlink(missing_ok=True)
        self.test.assertLess(killed.returncode, 0, killed.stdout + killed.stderr)
        self.test.assertEqual(self.installed.read_bytes(), self.candidate_bytes)
        self.test.assertTrue((self.update_dir / 'transaction.json').exists())
        self.test.assertTrue((self.update_dir / 'admission-barrier.json').exists())
        self.test.assertTrue((self.swap / 'old').exists())
        return transaction
    def state_digests(self):
        paths = {'installed': self.installed, 'backup': self.swap / 'old',
                 'journal': self.update_dir / 'transaction.json',
                 'barrier': self.update_dir / 'admission-barrier.json',
                 'intent': self.update_dir / 'acquisition-intent.json'}
        return {name: hashlib.sha256(path.read_bytes()).hexdigest() for name, path in paths.items() if path.exists()}
    def directory_digests(self, directory):
        return {str(p.relative_to(directory)): hashlib.sha256(p.read_bytes()).hexdigest()
                for p in sorted(directory.rglob('*')) if p.is_file()}


class NativeUpdateRegressions(unittest.TestCase):
    def binaries(self):
        current = Path(os.environ.get('RELAY_NATIVE_BINARY') or DEFAULT_BINARY)
        return current

    def f1_fixture(self, root):
        current = self.binaries().read_bytes()
        return NativeFixture(self, root, current, current + b'\n# native update regression candidate\n')

    def test_recovery_refuses_unresponsive_live_daemon_and_preserves_state(self):
        with tempfile.TemporaryDirectory() as tmp:
            fixture = self.f1_fixture(Path(tmp).resolve())
            try:
                fixture.install()
                fixture.wait_ready()
                fixture.write_release()
                self.approve_candidate(fixture, '1.2.3', schema=1)
                transaction = fixture.interrupt_apply()
                fixture.stop_active()
                fixture.start_active()
                fixture.wait_ready()
                before = fixture.state_digests()
                child = fixture.active[0]
                self.assertIsNotNone(child)
                os.kill(child.pid, signal.SIGSTOP)
                try:
                    refused = fixture.cli_result('release', 'recover-native', transaction, '--wait-seconds', '2')
                    self.assertNotEqual(refused.returncode, 0, refused.stdout + refused.stderr)
                    self.assertIn('execution lock', refused.stderr)
                    self.assertIn('retry recovery', refused.stderr)
                    self.assertEqual(fixture.state_digests(), before)
                finally:
                    try:
                        os.kill(child.pid, signal.SIGCONT)
                    except ProcessLookupError:
                        pass
                self.assertEqual(json.loads(fixture.cli('release', 'status-native', check=0).stdout)['transaction']['transactionId'], transaction)
            finally:
                fixture.cleanup()

    def test_recovery_restores_stopped_daemon_and_allows_work(self):
        with tempfile.TemporaryDirectory() as tmp:
            fixture = self.f1_fixture(Path(tmp).resolve())
            try:
                fixture.install()
                fixture.wait_ready()
                fixture.write_release()
                self.approve_candidate(fixture, '1.2.3', schema=1)
                transaction = fixture.interrupt_apply()
                prior_commit = probe_revision(fixture.old_package / 'agent-relay')
                fixture.stop_active()
                recovered = fixture.cli('release', 'recover-native', transaction, '--wait-seconds', '5', check=0)
                self.assertEqual(json.loads(recovered.stdout)['phase'], 'rolled_back')
                self.assertEqual(fixture.installed.read_bytes(), fixture.installed_bytes)
                self.assertFalse((fixture.swap).exists() and (fixture.update_dir / 'transaction.json').exists() and (fixture.update_dir / 'admission-barrier.json').exists())
                self.assertIsNone(json.loads(fixture.cli('release', 'status-native', check=0).stdout)['transaction'])
                self.assertEqual(fixture.wait_ready(prior_commit), prior_commit)
                fixture.submit('after stopped daemon recovery')
            finally:
                fixture.cleanup()

    def test_recovery_refuses_foreign_drain_and_leaves_it_untouched(self):
        with tempfile.TemporaryDirectory() as tmp:
            fixture = self.f1_fixture(Path(tmp).resolve())
            try:
                fixture.install()
                fixture.wait_ready()
                fixture.write_release()
                self.approve_candidate(fixture, '1.2.3', schema=1)
                transaction = fixture.interrupt_apply()
                fixture.stop_active()
                fixture.start_active()
                revision = fixture.wait_ready()
                status, foreign = fixture.request('POST', '/v1/admin/update/drain', {
                    'transactionId': 'foreign-tx', 'revision': revision, 'requestId': 'foreign-req'})
                self.assertEqual(status, 200, foreign)
                capability = foreign['capability']
                before = fixture.state_digests()
                refused = fixture.cli_result('release', 'recover-native', transaction, '--wait-seconds', '2')
                self.assertNotEqual(refused.returncode, 0, refused.stdout + refused.stderr)
                self.assertIn('retry recovery', refused.stderr)
                self.assertEqual(fixture.state_digests(), before)
                query = f'/v1/admin/update/drain?transactionId=foreign-tx&revision={revision}&capability={capability}'
                status, held = fixture.request('GET', query)
                self.assertEqual((status, held['held'], held['transactionId']), (200, True, 'foreign-tx'))
                status, released = fixture.request('DELETE', '/v1/admin/update/drain', {
                    'transactionId': 'foreign-tx', 'revision': revision, 'capability': capability})
                self.assertEqual((status, released.get('released')), (200, True))
                self.assertEqual(fixture.request('GET', query)[1].get('error'), 'drain_not_held')
            finally:
                fixture.cleanup()

    def test_recovery_refuses_held_execution_lock_until_released(self):
        with tempfile.TemporaryDirectory() as tmp:
            fixture = self.f1_fixture(Path(tmp).resolve())
            try:
                fixture.install()
                fixture.wait_ready()
                fixture.write_release()
                self.approve_candidate(fixture, '1.2.3', schema=1)
                transaction = fixture.interrupt_apply()
                prior_commit = probe_revision(fixture.old_package / 'agent-relay')
                fixture.stop_active()
                lock_path = fixture.service_state / 'executions.lock'
                fd = os.open(lock_path, os.O_RDWR | os.O_CREAT, 0o600)
                try:
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    before = fixture.state_digests()
                    refused = fixture.cli_result('release', 'recover-native', transaction, '--wait-seconds', '2')
                    self.assertNotEqual(refused.returncode, 0, refused.stdout + refused.stderr)
                    self.assertIn('execution lock', refused.stderr)
                    self.assertIn('retry recovery', refused.stderr)
                    self.assertEqual(fixture.state_digests(), before)
                finally:
                    os.close(fd)
                recovered = fixture.cli('release', 'recover-native', transaction, '--wait-seconds', '5', check=0)
                self.assertEqual(json.loads(recovered.stdout)['phase'], 'rolled_back')
                self.assertEqual(fixture.installed.read_bytes(), fixture.installed_bytes)
                self.assertEqual(fixture.wait_ready(prior_commit), prior_commit)
                fixture.submit('after competing startup lock release')
            finally:
                fixture.cleanup()

    def f2_fixture(self, root):
        current_path = self.binaries()
        current = current_path.read_bytes()
        previous = os.environ.get('RELAY_PREVIOUS_NATIVE_BINARY')
        if previous:
            candidate = Path(previous).read_bytes()
            self.assertNotEqual(candidate, current, 'the two builds must differ')
        else:
            candidate = current + b'\n# native update regression candidate\n'
        return NativeFixture(self, root, current, candidate, use_proxy=True)

    def crash_prepare(self, fixture, mode):
        fixture.proxy.reset(mode)
        proc = subprocess.Popen([str(fixture.installed), *fixture.prepare_args()], env=fixture.env,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            self.assertTrue(fixture.proxy.hit.wait(timeout=15), 'drain POST boundary was not reached')
            deadline = time.monotonic() + 5
            intent_path = fixture.update_dir / 'acquisition-intent.json'
            while time.monotonic() < deadline and not intent_path.exists():
                time.sleep(0.02)
            self.assertTrue(intent_path.exists(), 'acquisition intent was not persisted before the boundary')
            proc.kill()
            proc.wait(timeout=5)
            stdout, stderr = proc.communicate(timeout=5)
            self.assertLess(proc.returncode, 0, stdout + stderr)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)
            fixture.proxy.reset('pass')
            fixture.proxy.release.set()
        intent = json.loads(intent_path.read_text())
        self.assertFalse((fixture.update_dir / 'transaction.json').exists())
        self.assertFalse((fixture.update_dir / 'admission-barrier.json').exists())
        return intent

    def test_crash_before_and_after_pause_recovers_with_public_cli(self):
        for scenario, mode in (('crash_before_pause', 'hold_before'),
                               ('crash_after_pause', 'withhold_after'),
                               ('lost_response_after_pause', 'drop_after')):
            with self.subTest(scenario=scenario), tempfile.TemporaryDirectory() as tmp:
                fixture = self.f2_fixture(Path(tmp).resolve())
                try:
                    fixture.install()
                    prior_commit = fixture.wait_ready()
                    fixture.write_release()
                    self.approve_candidate(fixture, '1.2.3', schema=1)
                    intent = self.crash_prepare(fixture, mode)
                    transaction, revision = intent['transactionId'], intent['revision']
                    self.assertEqual(revision, prior_commit)
                    if mode == 'hold_before':
                        self.assertFalse(any(r[0] == 'POST' and r[1] == '/v1/admin/update/drain' for r in fixture.proxy.records))
                    else:
                        self.assertTrue(any(r[0] == 'POST' and r[1] == '/v1/admin/update/drain' and r[2] == 200 for r in fixture.proxy.records))
                    before_status = fixture.directory_digests(fixture.update_dir)
                    status = json.loads(fixture.cli('release', 'status-native', check=0).stdout)['transaction']
                    self.assertEqual((status['transactionId'], status['phase'], status['revision']),
                                     (transaction, 'interrupted', revision))
                    self.assertEqual(status['next'], f'agent-relay release recover-native {transaction}')
                    self.assertEqual(fixture.directory_digests(fixture.update_dir), before_status)
                    recovered = fixture.cli('release', 'recover-native', transaction, '--wait-seconds', '5', check=0)
                    self.assertEqual(json.loads(recovered.stdout)['phase'], 'reconciled')
                    self.assertFalse((fixture.update_dir / 'acquisition-intent.json').exists())
                    self.assertIsNone(json.loads(fixture.cli('release', 'status-native', check=0).stdout)['transaction'])
                    fixture.submit('work after interrupted acquisition recovery')
                    cleared = fixture.cli('release', 'recover-native', transaction, '--wait-seconds', '5', check=0)
                    self.assertEqual(json.loads(cleared.stdout)['phase'], 'cleared')
                    self.assertIsNone(json.loads(fixture.cli('release', 'status-native', check=0).stdout)['transaction'])
                    if scenario == 'crash_after_pause':
                        second = fixture.prepare()
                        applied = fixture.cli('release', 'apply-native', '--transaction-id', second, '--wait-seconds', '5', check=0)
                        self.assertEqual(json.loads(applied.stdout)['phase'], 'activated')
                        self.assertEqual(fixture.installed.read_bytes(), fixture.candidate_bytes)
                        self.assertEqual(fixture.wait_ready(fixture.target_commit), fixture.target_commit)
                        fixture.submit('work after subsequent update')
                finally:
                    fixture.cleanup()

    def test_intent_recovery_refuses_and_preserves_foreign_drain(self):
        with tempfile.TemporaryDirectory() as tmp:
            fixture = self.f2_fixture(Path(tmp).resolve())
            try:
                fixture.install()
                revision = fixture.wait_ready()
                fixture.write_release()
                self.approve_candidate(fixture, '1.2.3', schema=1)
                status, foreign = fixture.request('POST', '/v1/admin/update/drain', {
                    'transactionId': 'foreign-tx', 'revision': revision, 'requestId': 'foreign-req'})
                self.assertEqual(status, 200, foreign)
                capability = foreign['capability']
                intent = self.crash_prepare(fixture, 'hold_before')
                transaction = intent['transactionId']
                before = fixture.state_digests()
                refused = fixture.cli_result('release', 'recover-native', transaction, '--wait-seconds', '2')
                self.assertNotEqual(refused.returncode, 0, refused.stdout + refused.stderr)
                self.assertIn('foreign drain', refused.stderr)
                self.assertIn('retry recovery', refused.stderr)
                self.assertEqual(fixture.state_digests(), before)
                query = f'/v1/admin/update/drain?transactionId=foreign-tx&revision={revision}&capability={capability}'
                status, held = fixture.request('GET', query)
                self.assertEqual((status, held['held'], held['transactionId']), (200, True, 'foreign-tx'))
                status, released = fixture.request('DELETE', '/v1/admin/update/drain', {
                    'transactionId': 'foreign-tx', 'revision': revision, 'capability': capability})
                self.assertEqual((status, released.get('released')), (200, True))
                self.assertEqual(fixture.request('GET', query)[1].get('error'), 'drain_not_held')
                recovered = fixture.cli('release', 'recover-native', transaction, '--wait-seconds', '5', check=0)
                self.assertEqual(json.loads(recovered.stdout)['phase'], 'reconciled')
                self.assertFalse((fixture.update_dir / 'acquisition-intent.json').exists())
                fixture.submit('work after foreign hold release')
            finally:
                fixture.cleanup()

    def _intent_digest(self, value):
        raw = json.dumps(value, sort_keys=True, separators=(',', ':'), ensure_ascii=True).encode()
        return hashlib.sha256(raw).hexdigest()

    def _serialize_intent(self, intent):
        return json.dumps(intent, separators=(',', ':'), ensure_ascii=True).encode()

    def _write_sized_intent(self, fixture, base, size, transaction_id=None, request_id=None):
        intent = json.loads(json.dumps(base))
        if transaction_id is not None:
            intent['transactionId'] = transaction_id
        if request_id is not None:
            intent['requestId'] = request_id
        intent['pad'] = ''
        base_len = len(self._serialize_intent(intent))
        self.assertGreater(size, base_len)
        intent['pad'] = 'a' * (size - base_len)
        data = self._serialize_intent(intent)
        self.assertEqual(len(data), size)
        write_private(fixture.update_dir / 'acquisition-intent.json', data)
        return intent, data

    @unittest.skipUnless(sys.platform.startswith('linux'), 'requires Linux PATH_MAX')
    def test_long_path_intent_recovers_through_public_cli(self):
        with tempfile.TemporaryDirectory() as tmp:
            fixture = self.f2_fixture(Path(tmp).resolve())
            try:
                directory = fixture.root
                for _ in range(14):
                    directory = directory / ('a' * 200)
                    directory.mkdir(mode=0o700)
                    directory.chmod(0o700)
                deep = directory / 'candidate-package'
                fixture.candidate_package.rename(deep)
                fixture.candidate_package = deep
                fixture.install()
                prior_commit = fixture.wait_ready()
                fixture.write_release()
                self.approve_candidate(fixture, '1.2.3', schema=1)
                intent = self.crash_prepare(fixture, 'withhold_after')
                intent_file = fixture.update_dir / 'acquisition-intent.json'
                raw = intent_file.read_bytes()
                self.assertGreater(len(raw), 4096)
                self.assertLessEqual(len(raw), 65536)
                self.assertEqual(intent['nativeBinding']['packagePath'], str(deep))
                self.assertEqual(intent['revision'], prior_commit)
                self.assertIn(('POST', '/v1/admin/update/drain', 200), fixture.proxy.records)
                self.assertFalse((fixture.update_dir / 'transaction.json').exists())
                self.assertFalse((fixture.update_dir / 'admission-barrier.json').exists())
                transaction = intent['transactionId']
                status = json.loads(fixture.cli('release', 'status-native', check=0).stdout)['transaction']
                self.assertEqual((status['transactionId'], status['phase'], status['revision']),
                                 (transaction, 'interrupted', prior_commit))
                self.assertEqual(status['next'], f'agent-relay release recover-native {transaction}')
                recovered = fixture.cli('release', 'recover-native', transaction, '--wait-seconds', '5', check=0)
                self.assertEqual(json.loads(recovered.stdout)['phase'], 'reconciled')
                self.assertFalse(intent_file.exists())
                self.assertIsNone(json.loads(fixture.cli('release', 'status-native', check=0).stdout)['transaction'])
                again = fixture.cli('release', 'recover-native', transaction, '--wait-seconds', '5', check=0)
                self.assertEqual(json.loads(again.stdout)['phase'], 'cleared')
                fixture.submit('work after long path intent recovery')
                self.assertNotEqual(fixture.prepare(), transaction)
            finally:
                fixture.cleanup()

    def test_persisted_large_intent_recovery_through_public_cli(self):
        with tempfile.TemporaryDirectory() as tmp:
            fixture = self.f2_fixture(Path(tmp).resolve())
            try:
                fixture.install()
                revision = fixture.wait_ready()
                fixture.write_release()
                self.approve_candidate(fixture, '1.2.3', schema=1)
                base = self.crash_prepare(fixture, 'hold_before')
                native = base['nativeBinding']
                self.assertEqual(self._intent_digest(native['identity']), native['identityDigest'])
                unsigned = {k: v for k, v in native.items() if k != 'bindingDigest'}
                self.assertEqual(self._intent_digest(unsigned), native['bindingDigest'])
                intent = json.loads(json.dumps(base))
                native = intent['nativeBinding']
                def refresh(path):
                    native['packagePath'] = path
                    native['identityDigest'] = self._intent_digest(native['identity'])
                    unsigned = {k: v for k, v in native.items() if k != 'bindingDigest'}
                    native['bindingDigest'] = self._intent_digest(unsigned)
                    intent['bindingDigest'] = native['bindingDigest']
                    return self._serialize_intent(intent)
                path = '/' + '/'.join(['a' * 200] * 14)
                data = refresh(path)
                delta = 4396 - len(data)
                if delta > 0:
                    path += 'a' * delta
                elif delta < 0:
                    path = path[:len(path) + delta]
                data = refresh(path)
                self.assertEqual(len(data), 4396)
                self.assertGreater(len(data), 4096)
                write_private(fixture.update_dir / 'acquisition-intent.json', data)
                transaction, request = intent['transactionId'], intent['requestId']
                status, held = fixture.request('POST', '/v1/admin/update/drain', {
                    'transactionId': transaction, 'revision': revision, 'requestId': request})
                self.assertEqual(status, 200, held)
                capability = held['capability']
                before = fixture.directory_digests(fixture.update_dir)
                status_result = fixture.cli('release', 'status-native', check=0)
                self.assertEqual(fixture.directory_digests(fixture.update_dir), before)
                current = json.loads(status_result.stdout)['transaction']
                self.assertEqual((current['transactionId'], current['phase'], current['revision']),
                                 (transaction, 'interrupted', revision))
                recovered = fixture.cli('release', 'recover-native', transaction, '--wait-seconds', '5', check=0)
                self.assertEqual(json.loads(recovered.stdout)['phase'], 'reconciled')
                self.assertFalse((fixture.update_dir / 'acquisition-intent.json').exists())
                query = f'/v1/admin/update/drain?transactionId={transaction}&revision={revision}&capability={capability}'
                self.assertEqual(fixture.request('GET', query)[1].get('error'), 'drain_not_held')
                self.assertIsNone(json.loads(fixture.cli('release', 'status-native', check=0).stdout)['transaction'])
                again = fixture.cli('release', 'recover-native', transaction, '--wait-seconds', '5', check=0)
                self.assertEqual(json.loads(again.stdout)['phase'], 'cleared')
                fixture.submit('work after persisted large intent recovery')
            finally:
                fixture.cleanup()

    def test_oversized_identity_rejected_before_pause_and_state(self):
        with tempfile.TemporaryDirectory() as tmp:
            fixture = self.f2_fixture(Path(tmp).resolve())
            try:
                fixture.install()
                fixture.wait_ready()
                fixture.write_release()
                self.approve_candidate(fixture, '1.2.3', schema=1)
                identity_path = fixture.root / 'identity.json'
                normal_identity = identity_path.read_bytes()
                identity = json.loads(normal_identity)
                empty = json.dumps(dict(identity, publishedAt=''), separators=(',', ':'), ensure_ascii=True).encode()
                identity['publishedAt'] = 'a' * (65500 - len(empty))
                padded = json.dumps(identity, separators=(',', ':'), ensure_ascii=True).encode()
                self.assertEqual(len(padded), 65500)
                self.assertLess(len(padded), 65536)
                write_private(identity_path, padded)
                with fixture.proxy.lock:
                    fixture.proxy.records.clear()
                refused = fixture.cli_result(*fixture.prepare_args())
                self.assertNotEqual(refused.returncode, 0, refused.stdout + refused.stderr)
                self.assertIn('acquisition intent is ', refused.stderr)
                self.assertIn('exceeding the 65536-byte limit', refused.stderr)
                self.assertIn('shorten the package or service paths and retry', refused.stderr)
                with fixture.proxy.lock:
                    records = list(fixture.proxy.records)
                self.assertFalse(any(method == 'POST' and path == '/v1/admin/update/drain'
                                     for method, path, status in records), records)
                for name in ('acquisition-intent.json', 'transaction.json', 'admission-barrier.json'):
                    self.assertFalse((fixture.update_dir / name).exists(), name)
                self.assertEqual(fixture.installed.read_bytes(), fixture.installed_bytes)
                fixture.submit('work after oversized prepare refusal')
                write_private(identity_path, normal_identity)
                self.assertTrue(fixture.prepare().startswith('update-'))
            finally:
                fixture.cleanup()

    def schema_binary(self, schema, dest):
        # Schema 1 is the default build (release_schema.rs falls back to 1
        # with no override), so reuse the already-built binary instead of a
        # second full cargo build into a separate target directory.
        if schema == 1 and os.environ.get('AGENT_RELAY_DATA_SCHEMA', '') in ('', '1') and DEFAULT_BINARY.exists():
            dest.write_bytes(DEFAULT_BINARY.read_bytes())
            dest.chmod(0o755)
            return dest
        env = os.environ.copy()
        env['AGENT_RELAY_DATA_SCHEMA'] = str(schema)
        target = ROOT / 'rust/relay/target' / f'schema-{schema}'
        env['CARGO_TARGET_DIR'] = str(target)
        subprocess.run(['cargo', 'build', '--locked', '--manifest-path',
                        str(ROOT / 'rust/relay/Cargo.toml')],
                       check=True, timeout=1200, env=env, capture_output=True)
        built = target / 'debug/agent-relay'
        dest.write_bytes(built.read_bytes())
        dest.chmod(0o755)
        return dest

    def test_schema_rollback_restores_runtime_data_and_admits_queued_work_once(self):
        previous = os.environ.get('RELAY_PREVIOUS_NATIVE_BINARY')
        target = os.environ.get('RELAY_NATIVE_BINARY')
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            old_bin, new_bin = root / 'schema1', root / 'schema2'
            if previous and target:
                old_bin.write_bytes(Path(previous).read_bytes())
                new_bin.write_bytes(Path(target).read_bytes())
            else:
                self.schema_binary(1, old_bin)
                self.schema_binary(2, new_bin)
            self.assertNotEqual(old_bin.read_bytes(), new_bin.read_bytes())
            fixture_root = root / 'fixture'
            fixture_root.mkdir(mode=0o700)
            fixture = NativeFixture(self, fixture_root, old_bin.read_bytes(), new_bin.read_bytes())
            try:
                fixture.install()
                prior = fixture.wait_ready()
                seeded = fixture.submit('seed before schema upgrade')
                health = json.loads(urllib.request.urlopen(urllib.request.Request(
                    f'http://127.0.0.1:{fixture.service_port}/healthz')).read())
                self.assertEqual(health['schema'], 1)
                schema_path = fixture.service_state / 'app-schema.json'
                self.assertEqual(json.loads(schema_path.read_text())['schema'], 1)
                fixture.write_release('1.3.0')
                self.approve_candidate(fixture, '1.3.0')
                artifact = fixture.candidate_package.parent / fixture.artifact_name
                write_private(artifact, fixture.artifact_bytes)
                transaction = fixture.prepare('1.3.0')
                queued_status, queued = fixture.request('POST', '/v1/tasks', {
                    'agentId': 'echo', 'input': 'queued during schema update', 'requestId': 'schema-queued-1'})
                self.assertEqual(queued_status, 202, queued)
                self.assertTrue(queued.get('durableQueued'))
                queued_id = queued['id']
                migrated = {'seen': False}

                def fail_after_schema_change():
                    deadline = time.monotonic() + 8
                    while time.monotonic() < deadline:
                        try:
                            body = json.loads(urllib.request.urlopen(
                                f'http://127.0.0.1:{fixture.daemon_port}/healthz', timeout=1).read())
                            if body.get('schema') == 2:
                                migrated['seen'] = True
                                break
                        except (OSError, urllib.error.URLError, ValueError):
                            time.sleep(0.05)
                    fixture.stop_active()
                    fixture.on_restart = None

                fixture.on_restart = fail_after_schema_change
                failed = fixture.cli('release', 'apply-native', '--transaction-id', transaction,
                                     '--wait-seconds', '3', check=None)
                fixture.on_restart = None
                self.assertNotEqual(failed.returncode, 0, failed.stdout + failed.stderr)
                self.assertTrue(migrated['seen'], 'schema 2 build must start and change schema before health fails')
                self.assertEqual(fixture.installed.read_bytes(), fixture.installed_bytes)
                self.assertEqual(fixture.wait_ready(prior), prior)
                restored = json.loads(urllib.request.urlopen(
                    f'http://127.0.0.1:{fixture.service_port}/healthz').read())
                self.assertEqual(restored['schema'], 1)
                self.assertEqual(json.loads(schema_path.read_text())['schema'], 1)
                with sqlite3.connect(fixture.service_state / 'executions.sqlite3') as db:
                    row = db.execute('SELECT id FROM tasks WHERE id=?', (seeded,)).fetchone()
                    self.assertIsNotNone(row)
                    cols = [r[1] for r in db.execute('PRAGMA table_info(tasks)')]
                    self.assertNotIn('schemaGeneration', cols)
                self.assertFalse((fixture.service_state / 'xdg/agent-relay/executions.sqlite3').exists())
                deadline = time.monotonic() + 8
                while time.monotonic() < deadline:
                    status, body = fixture.request('GET', '/v1/tasks/' + queued_id)
                    if status == 200 and body.get('status') == 'completed':
                        break
                    time.sleep(0.05)
                else:
                    self.fail('queued work was not admitted after rollback')
                again = fixture.request('POST', '/v1/tasks', {
                    'agentId': 'echo', 'input': 'queued during schema update', 'requestId': 'schema-queued-1'})
                self.assertEqual(again[1]['id'], queued_id)
                snap = fixture.service_state / 'xdg/agent-relay/update' / transaction / 'snapshot'
                self.assertFalse(snap.exists(), 'a finished update must not keep a copy of the task databases')
                self.assert_recorded(fixture, '1.3.0', 'failed')
            finally:
                fixture.cleanup()

    def test_no_update_without_an_approval(self):
        with tempfile.TemporaryDirectory() as tmp:
            fixture = self.approved_fixture(approve=False)
            store = fixture.update_dir.parent / 'release-notices.sqlite3'
            feed = Path(tmp).resolve()
            lookups = dict(fixture.env, AGENT_RELAY_RELEASE_TRUST_FILE=str(feed / 'trust.json'),
                           AGENT_RELAY_RELEASE_FEED_DIR=str(feed))

            def assert_refused(*args, env=fixture.env):
                restarts = len(fixture.manager_log)
                refused = subprocess.run([str(fixture.installed), *args], env=env,
                                         capture_output=True, text=True, timeout=45)
                self.assertNotEqual(refused.returncode, 0, refused.stdout)
                self.assertIn('not_approved: ', refused.stderr)
                self.assertIn('release approve-release', refused.stderr)
                self.assertEqual(fixture.installed.read_bytes(), fixture.installed_bytes)
                self.assertFalse(fixture.swap.exists())
                self.assertNotIn(['--user', 'restart'], [a[:2] for a in fixture.manager_log[restarts:]])
                self.assertNotIn(['kickstart'], [a[:1] for a in fixture.manager_log[restarts:]])
                return refused.stderr

            # No store, then a discovered release nobody approved.
            for _ in ('no store', 'noticed'):
                assert_refused(*fixture.prepare_args('1.3.0'))
                # The network route refuses before it looks the release up.
                assert_refused(*fixture.prepare_args('1.3.0')[:-4], env=lookups)
                self.assertFalse((feed / 'access.log').exists())
                self.assertFalse(fixture.update_dir.exists())
                self.approve_candidate(fixture, '1.3.0', schema=1, approve=False)
            # A transaction left by a version that did not ask: cancel only.
            self.approve_candidate(fixture, '1.3.0', schema=1)
            write_private(fixture.candidate_package.parent / fixture.artifact_name, fixture.artifact_bytes)
            transaction = fixture.prepare('1.3.0')
            store.unlink()
            stderr = assert_refused('release', 'apply-native', '--transaction-id', transaction)
            self.assertIn(f'release recover-native {transaction}', stderr)
            status = json.loads(fixture.cli('release', 'status-native').stdout)['transaction']
            self.assertEqual(status['phase'], 'prepared')
            recovered = fixture.cli('release', 'recover-native', transaction, '--wait-seconds', '5')
            self.assertEqual(json.loads(recovered.stdout)['phase'], 'rolled_back')
            self.assertIsNone(json.loads(fixture.cli('release', 'status-native').stdout)['transaction'])
            fixture.submit('after cancelling the unapproved update')

    def release_listing(self, fixture):
        return json.loads(fixture.cli('release', 'updates', '--json').stdout)

    def assert_recorded(self, fixture, version, state):
        listing = self.release_listing(fixture)
        self.assertIsNone(listing['approved'], listing)
        last = listing['lastUpdate']
        self.assertEqual((last['version'], last['state']), (version, state), listing)
        self.assertIn(f'Last update: "{version}" "{state}"', fixture.cli('release', 'updates').stdout)

    def approved_fixture(self, approve=True):
        """An installed relay with one approved, signed, not yet prepared release."""
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        old_bytes = DEFAULT_BINARY.read_bytes()
        fixture = NativeFixture(self, Path(tmp.name).resolve(), old_bytes, old_bytes + b'\n# approved update build\n')
        self.addCleanup(fixture.cleanup)
        fixture.install()
        fixture.wait_ready()
        fixture.write_release('1.3.0')
        if approve:
            self.approve_candidate(fixture, '1.3.0', schema=1)
            write_private(fixture.candidate_package.parent / fixture.artifact_name, fixture.artifact_bytes)
        return fixture

    def test_applied_update_is_recorded_and_frees_the_next_release(self):
        fixture = self.approved_fixture()
        # Cancelling a transaction that never activated keeps the approval.
        prepared = fixture.prepare('1.3.0')
        fixture.cli('release', 'recover-native', prepared, '--wait-seconds', '5')
        self.assertEqual(self.release_listing(fixture)['approved']['version'], '1.3.0')
        self.assertIsNone(self.release_listing(fixture)['lastUpdate'])
        transaction = fixture.prepare('1.3.0')
        self.approve_candidate(fixture, '1.4.0', schema=1, sequence=22, approve=False)
        self.assertEqual(self.release_listing(fixture)['pending'][0]['state'], 'newer_available')
        store = fixture.update_dir.parent / 'release-notices.sqlite3'
        with sqlite3.connect(store) as db:
            db.execute("CREATE TRIGGER refuse BEFORE UPDATE ON approvals "
                       "BEGIN SELECT RAISE(ABORT, 'injected store failure'); END")
        applied = fixture.cli('release', 'apply-native', '--transaction-id', transaction,
                              '--wait-seconds', '5', check=None)
        self.assertNotEqual(applied.returncode, 0, applied.stdout)
        self.assertIn('outcome could not be recorded: injected store failure', applied.stderr)
        self.assertEqual(fixture.installed.read_bytes(), fixture.candidate_bytes)
        with sqlite3.connect(store) as db:
            db.execute('DROP TRIGGER refuse')
        recovered = fixture.cli('release', 'recover-native', transaction, '--wait-seconds', '5')
        self.assertEqual(json.loads(recovered.stdout)['phase'], 'activated')
        self.assertEqual(fixture.installed.read_bytes(), fixture.candidate_bytes)
        self.assert_recorded(fixture, '1.3.0', 'activated')
        self.assertEqual(self.release_listing(fixture)['pending'][0]['state'], 'noticed')
        self.approve_candidate(fixture, '1.4.0', schema=1, sequence=22)
        self.assertEqual(self.release_listing(fixture)['approved']['version'], '1.4.0')

    def test_recovered_interrupted_update_is_recorded_as_failed(self):
        fixture = self.approved_fixture()
        prepare = fixture.prepare
        fixture.prepare = lambda: prepare('1.3.0')
        transaction = fixture.interrupt_apply()
        fixture.cli('release', 'recover-native', transaction, '--wait-seconds', '5')
        self.assertEqual(fixture.installed.read_bytes(), fixture.installed_bytes)
        self.assert_recorded(fixture, '1.3.0', 'failed')
        # Nothing retries or announces it; the owner can still approve it again.
        refused = fixture.cli(*fixture.prepare_args('1.3.0'), check=None)
        self.assertNotEqual(refused.returncode, 0, refused.stdout)
        self.assertIn('not_approved', refused.stderr)
        self.assertEqual(self.release_listing(fixture)['pending'], [])
        master, slave = pty.openpty()
        try:
            hinted = subprocess.run([str(fixture.installed), 'release', 'status-native'], env=fixture.env,
                                    stdin=slave, stderr=slave, stdout=subprocess.DEVNULL, timeout=30)
            self.assertEqual(hinted.returncode, 0)
            self.assertEqual(__import__('select').select([master], [], [], 0.2)[0], [])
        finally:
            os.close(master)
            os.close(slave)
        self.approve_candidate(fixture, '1.3.0', schema=1)
        transaction = prepare('1.3.0')
        fixture.cli('release', 'apply-native', '--transaction-id', transaction, '--wait-seconds', '5')
        self.assert_recorded(fixture, '1.3.0', 'activated')

    def approve_candidate(self, fixture, version, schema=2, sequence=21, approve=True,
                          artifact_bytes=b'schema-2 fixture artifact'):
        example = ROOT / 'rust/relay/target/debug/examples/release_metadata_fixture'
        if not example.exists():
            subprocess.run(['cargo', 'build', '--locked', '--manifest-path',
                            str(ROOT / 'rust/relay/Cargo.toml'), '--example',
                            'release_metadata_fixture'], check=True, timeout=1200, capture_output=True)
        machine = os.uname().machine
        arch = 'x86_64' if machine in ('x86_64', 'amd64') else 'aarch64'
        platform_name = ('linux' if sys.platform.startswith('linux') else 'macos') + '-' + arch
        pack_arch = 'x86_64' if arch == 'x86_64' else 'arm64'
        os_name = 'linux' if sys.platform.startswith('linux') else 'macos'
        fixture.artifact_name = f'agent-relay-native-{os_name}-{pack_arch}.tar.gz'
        fixture.artifact_bytes = artifact_bytes
        manifest = (fixture.root / 'manifest.json').read_bytes()
        now = calendar.timegm((2026, 12, 24, 12, 0, 0, 0, 0, 0))
        payload = {
            'schema': 'agent-relay.release-payload/v1',
            'repository': 'Ami-Khokhar/agent-relay',
            'sequence': sequence,
            'issuedAt': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime(now - 3600)),
            'expiresAt': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime(now + 7 * 86400)),
            'version': version, 'tag': version, 'commit': fixture.target_commit,
            'platform': platform_name,
            'artifact': {'name': fixture.artifact_name,
                         'sha256': hashlib.sha256(fixture.artifact_bytes).hexdigest(),
                         'size': len(fixture.artifact_bytes)},
            'manifest': {'name': 'agent-relay-manifest.json',
                         'sha256': hashlib.sha256(manifest).hexdigest()},
            'severity': 'routine', 'category': 'feature', 'affectedVersions': [],
            'notes': 'fixture release',
            'dataSchema': schema, 'readsDataSchemas': [schema],
        }
        payload_path = fixture.root / 'payload.json'
        payload_path.write_text(json.dumps(payload))
        out = subprocess.run([str(example), str(payload_path), '07' * 32],
                             capture_output=True, text=True, timeout=60, check=True).stdout
        envelope, trust = out.split('---TRUST---')
        feed = fixture.root / 'feed'
        feed.mkdir(mode=0o700, exist_ok=True)
        write_private(feed / 'agent-relay-release-metadata.json', envelope.strip())
        write_private(feed / 'releases.json', json.dumps([{'tag_name': version, 'assets': [
            {'name': 'agent-relay-release-metadata.json', 'id': 1},
            {'name': fixture.artifact_name, 'id': 2}]}]))
        write_private(feed / fixture.artifact_name, fixture.artifact_bytes)
        trust_path = fixture.root / 'trust.json'
        write_private(trust_path, trust.strip())
        env = dict(fixture.env)
        env.update(AGENT_RELAY_RELEASE_TRUST_FILE=str(trust_path),
                   AGENT_RELAY_RELEASE_FEED_DIR=str(feed),
                   AGENT_RELAY_RELEASE_NOW=str(now))
        check = subprocess.run([str(fixture.installed), 'release', 'updates', '--check', '--json',
                                '--installed', '1.2.0'], env=env, capture_output=True, text=True, timeout=60)
        self.assertEqual(check.returncode, 0, check.stderr)
        listing = json.loads(check.stdout)
        fixture.env.update(env)
        if not approve:
            return
        digest = (listing['pending'] or [listing['lastUpdate']])[0]['identityDigest']
        master, slave = pty.openpty()
        proc = subprocess.Popen(
            [str(fixture.installed), 'release', 'approve-release', '--identity-digest', digest],
            env=env, stdin=slave, stdout=slave, stderr=slave)
        os.close(slave)
        answers = iter([version, fixture.target_commit, 'approve'])
        out_buf = b''
        try:
            deadline = time.monotonic() + 20
            answered = 0
            while time.monotonic() < deadline and answered < 3:
                ready, _, _ = __import__('select').select([master], [], [], 0.2)
                if not ready:
                    continue
                try:
                    chunk = os.read(master, 4096)
                except OSError:
                    break
                if not chunk:
                    break
                out_buf += chunk
                if b'Type the exact' in chunk or b'Type the word approve' in chunk:
                    os.write(master, (next(answers) + '\n').encode())
                    answered += 1
        finally:
            proc.wait(timeout=10)
            os.close(master)
        self.assertEqual(proc.returncode, 0, out_buf.decode(errors='replace'))

    @contextlib.contextmanager
    def install_fixture(self, through_symlink=False):
        """An installed service with the next release approved and on the feed."""
        previous, target = os.environ.get('RELAY_PREVIOUS_NATIVE_BINARY'), os.environ.get('RELAY_NATIVE_BINARY')
        old = Path(previous or DEFAULT_BINARY).read_bytes()
        new = Path(target).read_bytes() if target else old + b'\n# native update test build\n'
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            fixture = NativeFixture(self, root, old, new)
            try:
                write_private(fixture.agents, json.dumps({'agents': [
                    {'id': 'echo', 'type': 'command', 'command': '/bin/echo'},
                    {'id': 'sleep', 'type': 'command', 'command': '/bin/sleep'}]}))
                fixture.install()
                fixture.prior = fixture.wait_ready()
                if through_symlink:
                    (root / 'bin').mkdir(mode=0o700)
                    (root / 'bin/agent-relay').symlink_to(fixture.installed)
                    fixture.installed = root / 'bin/agent-relay'
                fixture.write_release('1.3.0')
                stem = 'agent-relay-native-{}-{}'.format(fixture.platform, fixture.arch)
                packed = io.BytesIO()
                with tarfile.open(fileobj=packed, mode='w:gz', compresslevel=1) as archive:
                    archive.add(fixture.candidate_package, arcname=stem)
                self.approve_candidate(fixture, '1.3.0', schema=1, artifact_bytes=packed.getvalue())
                # What `prepare-native` asks GitHub for, served by the same feed.
                feed = root / 'feed'
                write_private(feed / 'release.json', json.dumps({
                    'tag_name': '1.3.0', 'draft': False, 'prerelease': False, 'id': 1, 'published_at': 'now',
                    'html_url': 'https://github.com/Ami-Khokhar/agent-relay/releases/tag/1.3.0',
                    'assets': [{'name': 'agent-relay-manifest.json', 'id': 3, 'updated_at': 'now'}]}))
                write_private(feed / 'ref.json', json.dumps({'object': {'type': 'commit', 'sha': fixture.target_commit}}))
                write_private(feed / 'agent-relay-manifest.json', (root / 'manifest.json').read_bytes())
                fixture.downloads = fixture.service_state / 'xdg/agent-relay/downloads'
                yield fixture
            finally:
                fixture.cleanup()

    def test_install_waits_for_work_then_runs_the_new_version(self):
        with self.install_fixture() as fixture:
            daemon = fixture.active[0]
            status, task = fixture.request('POST', '/v1/tasks', {'agentId': 'sleep', 'input': '8'})
            self.assertIn(status, (200, 202), task)

            def task_status():
                return fixture.request('GET', '/v1/tasks/' + task['id'])[1]['status']

            deferred = fixture.cli('release', 'install', '--wait-seconds', '1', check=None, timeout=120)
            self.assertNotEqual(deferred.returncode, 0, deferred.stdout)
            self.assertIn('no executable was swapped', deferred.stderr)
            self.assertEqual(task_status(), 'running')
            self.assertIsNone(daemon.poll())
            self.assertIs(fixture.active[0], daemon)
            self.assertEqual(fixture.installed.read_bytes(), fixture.installed_bytes)
            self.assertIsNone(json.loads(fixture.cli('release', 'status-native').stdout)['transaction'])

            done = fixture.cli('release', 'install', '--wait-seconds', '30', timeout=120)
            self.assertEqual(json.loads(done.stdout)['phase'], 'activated')
            # The restarted daemon does not list finished tasks; its database keeps them.
            with sqlite3.connect(fixture.service_state / 'executions.sqlite3') as db:
                row = db.execute('SELECT status, finishedAt FROM tasks WHERE id=?', (task['id'],)).fetchone()
            self.assertEqual(row[0], 'completed')
            self.assertEqual(fixture.installed.read_bytes(), fixture.candidate_bytes)
            self.assertIsNot(fixture.active[0], daemon)
            self.assertEqual(fixture.wait_ready(fixture.target_commit), fixture.target_commit)
            fixture.submit('after install')
            self.assertFalse(fixture.downloads.exists(), 'an installed release leaves no download')

    def test_install_of_an_unhealthy_release_ends_on_the_old_version(self):
        # The CLI is started through a symlink, as from a folder on PATH.
        with self.install_fixture(through_symlink=True) as fixture:
            started = []
            direct = subprocess.run([str(fixture.old_package / 'agent-relay'), 'release', 'updates', '--json'],
                                    env=fixture.env, capture_output=True, text=True, timeout=60)
            self.assertEqual(direct.returncode, 0, direct.stderr)
            self.assertIsNotNone(json.loads(direct.stdout)['approved'], 'a symlink is the same installation')

            def fail_new_version():
                if fixture.installed.read_bytes() == fixture.candidate_bytes:
                    started.append(True)
                    fixture.stop_active()

            fixture.on_restart = fail_new_version
            # A download left by an earlier release goes once this one is here.
            (fixture.downloads / ('0' * 64)).mkdir(parents=True, mode=0o700)
            fixture.downloads.chmod(0o700)
            failed = fixture.cli('release', 'install', '--wait-seconds', '5', check=None, timeout=120)
            fixture.on_restart = None
            self.assertNotEqual(failed.returncode, 0, failed.stdout)
            self.assertTrue(started, 'the new version must have been started')
            self.assertIn('The old version is running again', failed.stderr)
            self.assertEqual(fixture.installed.read_bytes(), fixture.installed_bytes)
            self.assertEqual(fixture.wait_ready(fixture.prior), fixture.prior)
            fixture.submit('after rollback')
            self.assertIsNone(json.loads(fixture.cli('release', 'status-native').stdout)['transaction'])
            self.assertEqual(len(list(fixture.downloads.iterdir())), 1)
            # The failed release needs a new approval before it is tried again.
            again = fixture.cli('release', 'install', check=None, timeout=120)
            self.assertNotEqual(again.returncode, 0, again.stdout)
            self.assertIn('not_approved', again.stderr)
            self.assertEqual(fixture.installed.read_bytes(), fixture.installed_bytes)

    def test_intent_limit_boundary_status_and_recovery(self):
        with tempfile.TemporaryDirectory() as tmp:
            fixture = self.f2_fixture(Path(tmp).resolve())
            try:
                fixture.install()
                revision = fixture.wait_ready()
                fixture.write_release()
                self.approve_candidate(fixture, '1.2.3', schema=1)
                base = self.crash_prepare(fixture, 'hold_before')
                self.assertEqual(base['revision'], revision)
                exact_tx, exact_req = base['transactionId'], base['requestId']
                _, exact_bytes = self._write_sized_intent(fixture, base, 65536, exact_tx, exact_req)
                self.assertEqual(len(exact_bytes), 65536)
                status, held = fixture.request('POST', '/v1/admin/update/drain', {
                    'transactionId': exact_tx, 'revision': revision, 'requestId': exact_req})
                self.assertEqual(status, 200, held)
                capability = held['capability']
                before = fixture.directory_digests(fixture.update_dir)
                status_result = fixture.cli('release', 'status-native', check=0)
                self.assertEqual(fixture.directory_digests(fixture.update_dir), before)
                current = json.loads(status_result.stdout)['transaction']
                self.assertEqual((current['transactionId'], current['phase'], current['revision']),
                                 (exact_tx, 'interrupted', revision))
                recovered = fixture.cli('release', 'recover-native', exact_tx, '--wait-seconds', '5', check=0)
                self.assertEqual(json.loads(recovered.stdout)['phase'], 'reconciled')
                self.assertFalse((fixture.update_dir / 'acquisition-intent.json').exists())
                query = f'/v1/admin/update/drain?transactionId={exact_tx}&revision={revision}&capability={capability}'
                self.assertEqual(fixture.request('GET', query)[1].get('error'), 'drain_not_held')
                foreign_id, foreign_req = 'foreign-tx', 'foreign-req'
                status, foreign = fixture.request('POST', '/v1/admin/update/drain', {
                    'transactionId': foreign_id, 'revision': revision, 'requestId': foreign_req})
                self.assertEqual(status, 200, foreign)
                foreign_capability = foreign['capability']
                over_tx, over_req = 'update-' + 'b' * 32, 'c' * 32
                _, over_bytes = self._write_sized_intent(fixture, base, 65537, over_tx, over_req)
                self.assertEqual(len(over_bytes), 65537)
                before = fixture.directory_digests(fixture.update_dir)
                refused_status = fixture.cli_result('release', 'status-native')
                self.assertNotEqual(refused_status.returncode, 0, refused_status.stdout + refused_status.stderr)
                self.assertIn('acquisition intent exceeds the 65536-byte limit', refused_status.stderr)
                self.assertIn('shorten the package or service paths and retry', refused_status.stderr)
                refused_recover = fixture.cli_result('release', 'recover-native', over_tx, '--wait-seconds', '2')
                self.assertNotEqual(refused_recover.returncode, 0, refused_recover.stdout + refused_recover.stderr)
                self.assertIn('acquisition intent exceeds the 65536-byte limit', refused_recover.stderr)
                self.assertIn('retry recovery after inspecting update state', refused_recover.stderr)
                self.assertEqual(fixture.directory_digests(fixture.update_dir), before)
                self.assertEqual((fixture.update_dir / 'acquisition-intent.json').read_bytes(), over_bytes)
                foreign_query = f'/v1/admin/update/drain?transactionId={foreign_id}&revision={revision}&capability={foreign_capability}'
                status, foreign_held = fixture.request('GET', foreign_query)
                self.assertEqual((status, foreign_held['held'], foreign_held['transactionId']), (200, True, foreign_id))
                status, released = fixture.request('DELETE', '/v1/admin/update/drain', {
                    'transactionId': foreign_id, 'revision': revision, 'capability': foreign_capability})
                self.assertEqual((status, released.get('released')), (200, True))
                self.assertEqual(fixture.request('GET', foreign_query)[1].get('error'), 'drain_not_held')
            finally:
                fixture.cleanup()

if __name__ == '__main__':
    unittest.main()
