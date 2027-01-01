"""Switch an old checkout service to a real native relay and back, under fake managers."""
import contextlib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import platform as host
import plistlib
import shlex
import shutil
import signal
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.request

from helper import BINARY, ROOT, close_admission, free_port

OLD_SERVICE = '''import http.server, json, os, signal, socket, subprocess, sys, urllib.error, urllib.request
config = os.path.expanduser("~/.config/agent-relay/")
with socket.socket() as probe:
    probe.bind(("127.0.0.1", 0))
    port = probe.getsockname()[1]
relay = subprocess.Popen([%r, "serve"], env={
    "AGENT_RELAY_STATE_DIR": os.path.expanduser("~/.local/state/agent-relay"), **os.environ,
    "AGENT_RELAY_PORT": str(port), "AGENT_RELAY_TOKEN_FILE": config + "token",
    "AGENT_RELAY_AGENTS_FILE": config + "agents.json"})
signal.signal(signal.SIGTERM, lambda *_: sys.exit())

class Front(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        headers = {name: self.headers[name] for name in ("Authorization", "Content-Type") if name in self.headers}
        request = urllib.request.Request("http://127.0.0.1:%%d%%s" %% (port, self.path), body or None, headers)
        try:
            answer = urllib.request.urlopen(request)
        except urllib.error.HTTPError as error:
            answer = error
        body = answer.read()
        if self.path == "/healthz":
            health = {**json.loads(body), "registry": config + "agents.json"}
            del health["schema"]
            body = json.dumps(health).encode()
        self.send_response(answer.status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    do_POST = do_GET

try:
    http.server.ThreadingHTTPServer(("127.0.0.1", int(os.environ["A2A_RELAY_PORT"])), Front).serve_forever()
finally:
    relay.terminate()
    relay.wait()
''' % str(BINARY)


def old_checkout(root):
    (source := root / 'checkout/src').mkdir(parents=True)
    (source / 'server.py').write_text(OLD_SERVICE)
    (source / 'cli.py').touch()
    (source / 'release_discovery.py').touch()
    return source.parent


class Services:
    """launchctl and systemctl for one temporary HOME: it really starts and stops the relays."""
    def __init__(self, home, platform):
        self.home, self.mac = home, platform == 'Darwin'
        self.running, self.disabled, self.log, self.extra = {}, set(), [], {}
        self.broken, self.kill_caller = False, None

    def definition(self, name):
        return self.home / (f'Library/LaunchAgents/{name}.plist' if self.mac else f'.config/systemd/user/{name}')

    def start(self, name):
        if name in self.running or 'update' in name or 'artifacts' in name:
            self.running.setdefault(name, None)
            return
        env = {'HOME': str(self.home), 'PATH': '/usr/bin:/bin'}
        if self.mac:
            data = plistlib.loads(self.definition(name).read_bytes())
            command, cwd = data['ProgramArguments'], data['WorkingDirectory']
            env.update(data['EnvironmentVariables'])
        else:
            for line in self.definition(name).read_text().splitlines():
                key, _, value = line.partition('=')
                if key == 'ExecStart':
                    command = shlex.split(value.replace('%%', '%'))
                elif key == 'WorkingDirectory':
                    cwd = value.replace('%%', '%')
                elif key == 'Environment':
                    pair = shlex.split(value.replace('%%', '%'))[0].split('=', 1)
                    env[pair[0]] = pair[1]
        self.running[name] = subprocess.Popen(command, env=dict(env, **self.extra), cwd=cwd, stdout=subprocess.DEVNULL,
                                              stderr=subprocess.DEVNULL)

    def stop(self, name):
        if child := self.running.pop(name, None):
            child.terminate()
            child.wait(timeout=8)

    def handle(self, args, caller):
        self.log.append(' '.join(args))
        words = [a for a in args if a not in ('--user', '--quiet', '--now')]
        verb = words[0]
        name = words[-1].rsplit('/', 1)[-1].removesuffix('.plist') if len(words) > 1 else ''
        native = 'native' in name
        if verb in ('print', 'is-active', 'is-enabled'):
            return 0 if name in self.running else 1
        if verb in ('bootstrap', 'load', 'enable') and native and self.kill_caller:
            os.kill(caller, self.kill_caller)
            self.kill_caller = None
            return 1
        if verb in ('bootstrap', 'load') or (verb == 'enable' and not self.mac):
            if self.mac and name in self.disabled:
                return 1
            self.disabled.discard(name)
            if not (native and self.broken):  # "broken": accepted by the manager, never answers
                self.start(name)
        elif verb in ('bootout', 'unload'):
            self.stop(name)
        elif verb == 'enable':
            self.disabled.discard(name)
        elif verb == 'disable':
            self.disabled.add(name)
            if not self.mac:
                self.stop(name)
        return 0

class SwitchFromPython(unittest.TestCase):
    def test_switch_and_switch_back(self):
        for platform in ('Linux', 'Darwin'):
            with self.subTest(platform=platform):
                self.run_platform(platform)

    def run_platform(self, platform):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name).resolve()
        home = root / 'home'
        (config := home / '.config/agent-relay').mkdir(parents=True)
        gate = root / 'release-task'
        script = root / 'agent.py'
        script.write_text('import sys, time, pathlib\n'
                          'while sys.argv[-1].endswith("wait") and not pathlib.Path(sys.argv[1]).exists(): time.sleep(.05)\n'
                          'print(sys.argv[-1])\n')
        registry = config / 'agents.json'
        agents = {'agents': [{'id': 'echo', 'type': 'command', 'command': sys.executable,
                              'args': [str(script), str(gate)], 'allowedRoots': [str(root)]}]}
        registry.write_text(json.dumps(agents))
        (package := root / 'package').mkdir()
        installer = package / 'install-native-service.sh'
        shutil.copy2(ROOT / 'scripts/install-native-service.sh', installer)
        shutil.copy2(BINARY, package / 'agent-relay')

        services = Services(home, platform)
        control = Path(tempfile.mkdtemp(dir=root)) / 's'

        class Handler(socketserver.StreamRequestHandler):
            def handle(self):
                data = json.loads(self.rfile.readline())
                status = services.handle(data['args'], data['caller'])
                disabled = [f'"{name}" => disabled' for name in services.disabled]
                self.wfile.write(json.dumps([status, disabled]).encode() + b'\n')

        server = socketserver.UnixStreamServer(str(control), Handler)
        self.addCleanup(server.server_close)
        threading.Thread(target=server.serve_forever, daemon=True).start()

        self.addCleanup(server.shutdown)
        self.addCleanup(lambda: [services.stop(name) for name in list(services.running)])

        (fake := root / 'fake-bin').mkdir()
        (fake / 'python3').symlink_to(sys.executable)

        def command(name, body): (fake / name).write_text(body), (fake / name).chmod(0o755)
        command('uname', f'#!/bin/sh\necho {platform}\n')
        for name in ('launchctl', 'systemctl'):
            command(name, f'#!{sys.executable}\nimport json, os, socket, sys\ns = socket.socket(socket.AF_UNIX)\n'
                    f's.connect({str(control)!r})\n'
                    "s.sendall(json.dumps({'args': sys.argv[1:], 'caller': os.getppid()}).encode() + b'\\n')\n"
                    "status, disabled = json.loads(s.makefile('rb').readline())\n"
                    "print(*disabled if sys.argv[1] == 'print-disabled' else [], sep='\\n')\nsys.exit(status)\n")
        port = free_port()
        self.assertNotEqual(port, 43124)
        env = {'HOME': str(home), 'PATH': f'{fake}:/usr/bin:/bin', 'A2A_RELAY_PORT': str(port),
               'AGENT_RELAY_DIR': str(old_checkout(root)), 'AGENT_RELAY_RUNTIME': 'python',
               'AGENT_RELAY_PYTHON': sys.executable}
        def run(*args):
            return subprocess.run([str(installer), *args], env=env, capture_output=True, text=True, timeout=90)

        installed = subprocess.run(['bash', str(ROOT / 'scripts/install-service.sh')], env=env,
                                   capture_output=True, text=True, timeout=30)
        self.assertEqual(installed.returncode, 0, installed.stderr)
        python_id, timer_id, native_id = (
            ('com.agent-relay', 'com.agent-relay.update', 'com.agent-relay.native.switched') if platform == 'Darwin'
            else ('agent-relay.service', 'agent-relay-update.timer', 'agent-relay-native-switched.service'))
        if platform == 'Linux':
            services.start(timer_id)
        self.assertIn(timer_id, services.running)
        unit, native_unit = services.definition(python_id), services.definition(native_id)
        original, state = unit.read_bytes(), home / '.local/state/agent-relay'
        cli = home / '.local/bin/agent-relay'
        old_cli, old_mode = cli.read_bytes(), cli.stat().st_mode & 0o777
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

        def request(path, body=None):
            token = (config / 'token').read_text().strip()
            headers = {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'}
            req = urllib.request.Request(f'http://127.0.0.1:{port}{path}', None if body is None else json.dumps(body).encode(), headers)
            with opener.open(req, timeout=5) as response:
                return json.load(response)

        def wait(check):
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                with contextlib.suppress(OSError):
                    if check():
                        return
                time.sleep(.05)
            self.fail('timed out')

        def submit(text):
            task = request('/v1/tasks', {'agentId': 'echo', 'input': text})['id']
            wait(lambda: request('/v1/tasks/' + task)['status'] in ('running', 'completed'))
            return task

        def done(task):
            wait(lambda: request('/v1/tasks/' + task)['status'] == 'completed')
            return task

        def history(): return {row['id'] for row in request('/v1/history/tasks')['tasks']}
        def native(): return 'schema' in request('/healthz')

        def refused(text):
            before = len(services.log)
            result = run('switch')
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn(text, result.stderr)
            self.assertFalse(native_unit.exists())
            verbs = {word for line in services.log[before:] for word in line.split()}
            self.assertFalse(verbs & {'bootout', 'disable', 'bootstrap', 'enable'}, 'a refusal must change nothing')
            self.assertFalse((home / '.local/state/agent-relay-switch').exists())

        def restart_python(**extra):
            services.extra = extra
            services.stop(python_id)
            services.start(python_id)
            wait(lambda: not native())

        def python_restored():
            self.assertEqual((native_unit.exists(), native(), unit.read_bytes()), (False, False, original))
            self.assertLessEqual({python_id, timer_id}, set(services.running))
            self.assertNotIn(python_id, services.disabled)
            self.assertEqual(cli.read_bytes(), old_cli)
            self.assertEqual(cli.stat().st_mode & 0o777, old_mode)

        wait(lambda: not native())
        first = done(submit('python-task'))

        # Refusals: each leaves the Python service as it was.
        other = services.definition('com.agent-relay.native' if platform == 'Darwin' else 'agent-relay-native.service')
        other.write_text('installed')
        refused('already installed')
        other.unlink()
        restart_python(AGENT_RELAY_STATE_DIR=str(root / 'elsewhere'))
        refused('uses another state folder')
        restart_python()
        unit.rename(root / 'saved')
        refused('No Python service definition')
        unit.write_bytes(original.replace(b'server.py', b'server.py --extra', 1) if platform == 'Linux'
                         else original.replace(b'<key>RunAtLoad</key>', b'<key>Nice</key><integer>1</integer><key>RunAtLoad</key>'))
        refused('is not what scripts/install-service.sh writes')
        unit.write_bytes(original)
        busy = submit('wait')
        refused('1 running')
        gate.touch()
        done(busy)
        (state / 'worktrees/run').mkdir(parents=True)
        refused('not proven')
        shutil.rmtree(state / 'worktrees')
        registry.write_text(json.dumps(dict(agents, unknownField=True))), refused('does not accept this setup')
        registry.write_text(json.dumps(agents))

        # A worktree is carried only when the legacy dispatch provenance identifies
        # its run, participant, branch, base and exact managed path.
        git = shutil.which('git')
        self.assertIsNotNone(git)
        source = root / 'source-repo'
        source.mkdir()
        subprocess.run([git, '-C', str(source), 'init', '--quiet'], check=True)
        (source / 'base.txt').write_text('base\n')
        subprocess.run([git, '-C', str(source), 'add', 'base.txt'], check=True)
        subprocess.run([git, '-C', str(source), '-c', 'user.name=Switch Test',
                        '-c', 'user.email=switch@test.invalid', 'commit', '-qm', 'base'], check=True)
        base = subprocess.check_output([git, '-C', str(source), 'rev-parse', 'HEAD'], text=True).strip()
        team = '/v1/teams/' + request('/v1/teams', {
            'objective': 'Switch compatibility', 'participants': [{'id': 'worker', 'agentId': 'echo'}]})['team']['id']
        assigned = request(team + '/assignments', {'participantId': 'worker', 'assignment': 'edit source'})['team']
        request(team + '/phase', {'phase': 'specification', 'spec': 'Approved switch spec', 'approved': True})
        request(team + '/phase', {'phase': 'build'})
        request(team + '/dispatch', {'assignmentId': assigned['assignments'][0]['id'], 'sourceRepo': str(source), 'baseCommit': base})
        wait(lambda: request(team + '/attempts')['attempts'][0]['status'] == 'completed')
        worktree = request(team)['team']['provenance'][0]['worktree']
        carry = Path(worktree) / 'owner-edit.txt'
        history_export = request(team + '/history', {})

        history_repo = state / 'team-history'
        remote_repo = root / 'history-remote'
        remote_repo.mkdir()
        subprocess.run([git, '-C', str(remote_repo), 'init', '--bare', '--quiet'], check=True)
        subprocess.run([git, '-C', str(history_repo), 'remote', 'add', 'origin', str(remote_repo)], check=True)
        refused('dedicated history repository')
        subprocess.run([git, '-C', str(history_repo), 'remote', 'remove', 'origin'], check=True)

        carry.write_text('preserve this local edit\n')
        refused('clean managed worktree layout')
        subprocess.run([git, '-C', worktree, 'add', 'owner-edit.txt'], check=True)
        subprocess.run([git, '-C', worktree, '-c', 'user.name=Switch Test',
                        '-c', 'user.email=switch@test.invalid', 'commit', '-qm', 'owner edit'], check=True)
        worktree_head = subprocess.check_output(
            [git, '-C', str(worktree), 'rev-parse', 'HEAD'], text=True
        ).strip()

        switched = run('switch')
        self.assertEqual(switched.returncode, 0, switched.stdout + switched.stderr)
        self.assertTrue(native())
        restored = run('switch-back')
        self.assertEqual(restored.returncode, 0, restored.stdout + restored.stderr)
        python_restored()
        self.assertEqual(carry.read_text(), 'preserve this local edit\n')
        self.assertEqual(subprocess.check_output(
            [git, '-C', str(worktree), 'rev-parse', 'HEAD'], text=True
        ).strip(), worktree_head)
        self.assertEqual(subprocess.check_output(
            [git, '-C', str(state / 'team-history'), 'rev-parse', 'HEAD'], text=True
        ).strip(), history_export['commit'])
        self.assertEqual(request(team)['team']['objective'], 'Switch compatibility')

        # A native service that never answers is removed again.
        services.broken = True
        result = run('switch')
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn('did not give a healthy, authenticated answer', result.stderr)
        self.assertIn('The Python service is running again', result.stderr)
        python_restored()
        services.broken = False

        # Killed after Python stopped: the next run says what to do, switch-back does it.
        services.kill_caller = signal.SIGKILL
        self.assertEqual(run('switch').returncode, -signal.SIGKILL)
        self.assertNotIn(python_id, services.running)
        again = run('switch')
        self.assertEqual(again.returncode, 1)
        self.assertIn('was interrupted', again.stderr)
        self.assertIn('switch-back', again.stderr)
        result = run('switch-back')
        self.assertEqual(result.returncode, 0, result.stderr)
        python_restored()

        # A closed terminal: Python comes back, and a timer that its owner had turned off stays off.
        services.stop(timer_id)
        services.disabled.add(timer_id)
        services.kill_caller = signal.SIGHUP
        result = run('switch')
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn('Stopped by signal 1', result.stderr)
        self.assertIn(timer_id, services.disabled)
        self.assertNotIn(timer_id, services.running)
        services.disabled.discard(timer_id)
        services.start(timer_id)
        python_restored()

        # The good path, with one history read before and after the switch.
        before = history()
        self.assertTrue({first, busy} <= before)
        result = run('switch')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(native())
        record = json.loads((home / '.local/state/agent-relay-switch/record.json').read_text())
        self.assertEqual(record['native']['sha256'], hashlib.sha256(native_unit.read_bytes()).hexdigest())
        self.assertEqual(record['native']['registry'], str(registry))
        self.assertEqual(record['native']['binary'], str(package / 'agent-relay'))
        self.assertIn(b'switched by agent-relay native installer', cli.read_bytes())
        info = subprocess.run([str(cli), 'info'], env=env, capture_output=True, text=True, timeout=10)
        self.assertEqual(info.returncode, 0, info.stderr)
        self.assertIn(str(port), info.stdout)
        self.assertNotIn(python_id, services.running)
        self.assertNotIn(timer_id, services.running)
        self.assertEqual(before, history())
        second = done(submit('native-task'))  # admission is open, not only /healthz
        backups = list((home / '.local/state/agent-relay-switch').glob('backup-*/executions.sqlite3'))
        self.assertTrue(backups)
        self.assertEqual(backups[-1].parent.stat().st_mode & 0o777, 0o700)
        token = (config / 'token').read_text().strip()
        self.assertNotIn(token, result.stdout + result.stderr + native_unit.read_text())
        self.assertIn('Already switched', run('switch').stdout)
        for args in (['uninstall'], ['install', '--token-file', str(config / 'token'), '--agents-file', str(registry)]):
            self.assertIn('switch-back', run(*args).stderr)

        if platform == host.system():
            owner = dict(env, AGENT_RELAY_URL=f'http://127.0.0.1:{port}', AGENT_RELAY_TOKEN=token)

            def shell(command):
                return subprocess.run(['sh', '-c', command], env=owner, cwd=root, capture_output=True, text=True, timeout=30)

            revision = 'b' * 40
            for phase in ('activated', 'rolled_back'):
                _, barrier = close_admission(
                    state, '-python', revision, phase, inventory={'sourceRoot': str(ROOT)}, state=[],
                    drain={'revision': revision, 'capability': 'c' * 64})
                barrier.unlink()
                status = shell(f"'{cli}' release status-native")
                self.assertEqual(status.returncode, 0, status.stderr)
                named = json.loads(status.stdout)['transaction']['next']
                refused = shell(f"'{cli}' release recover-native -- -python")
                self.assertIn(named, refused.stderr)
                finished = shell(named)
                self.assertEqual(finished.returncode, 0, finished.stdout + finished.stderr)
                self.assertFalse((state / 'update/transaction.json').exists())

        # Native release transactions must finish before Python takes the state back.
        update = state / 'update'
        update.mkdir(mode=0o700, exist_ok=True)
        for name in ('transaction.json', 'acquisition-intent.json', 'admission-barrier.json'):
            marker = update / name
            marker.write_text('{}')
            blocked = run('switch-back')
            self.assertNotEqual(blocked.returncode, 0)
            self.assertIn('recover the native update', blocked.stderr)
            self.assertTrue(native())
            marker.unlink()
        with (update / 'transaction.lock').open('a+b') as lock:
            os.chmod(lock.name, 0o600)
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            blocked = run('switch-back')
            self.assertNotEqual(blocked.returncode, 0)
            self.assertIn('native update is active', blocked.stderr)
            self.assertTrue(native())

        gate.unlink()
        third = submit('wait')
        result = run('switch-back')
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn('1 running', result.stderr)
        self.assertIn(f'stop {native_id} first', result.stderr)
        self.assertTrue(native())
        gate.touch()
        done(third)
        result = run('switch-back')
        self.assertEqual(result.returncode, 0, result.stderr)
        python_restored()
        self.assertEqual(history(), before | {second, third})
        self.assertIn('nothing to do', run('switch-back').stdout)

        # An absent command is created for the switch, then removed again.
        cli.unlink()
        self.assertEqual(run('switch').returncode, 0)
        self.assertTrue(cli.is_file())
        self.assertEqual(run('switch-back').returncode, 0)
        self.assertFalse(cli.exists())

        # User commands are left alone, including edits made while switched.
        cli.write_text('#!/bin/sh\nexec echo src/cli.py custom\n')
        cli.chmod(0o700)
        self.assertEqual(run('switch').returncode, 0)
        self.assertEqual(cli.read_text(), '#!/bin/sh\nexec echo src/cli.py custom\n')
        self.assertEqual(run('switch-back').returncode, 0)
        self.assertEqual(cli.read_text(), '#!/bin/sh\nexec echo src/cli.py custom\n')
        cli.write_bytes(old_cli)
        cli.chmod(old_mode)
        self.assertEqual(run('switch').returncode, 0)
        cli.write_text('user changed this\n')
        result = run('switch-back')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('changed during the switch', result.stderr)
        self.assertEqual(cli.read_text(), 'user changed this\n')
        cli.write_bytes(old_cli)
        cli.chmod(old_mode)
        self.assertEqual(run('switch-back').returncode, 0)
        python_restored()

if __name__ == '__main__':
    unittest.main()
