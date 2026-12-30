"""Switch a real Python relay to a real native relay and back, under fake managers."""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import plistlib
import shlex
import shutil
import signal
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
BINARY = Path(os.environ.get('RELAY_NATIVE_BINARY', ROOT / 'rust/relay/target/debug/agent-relay'))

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
        repo = root / 'repo'
        repo.mkdir()
        subprocess.run(['git', 'init', '-q', str(repo)], check=True)
        subprocess.run(['git', '-C', str(repo), 'config', 'user.email', 'switch@example.invalid'], check=True)
        subprocess.run(['git', '-C', str(repo), 'config', 'user.name', 'Switch Test'], check=True)
        (repo / 'README').write_text('switch fixture\n')
        subprocess.run(['git', '-C', str(repo), 'add', 'README'], check=True)
        subprocess.run(['git', '-C', str(repo), 'commit', '-qm', 'initial'], check=True)
        source_commit = subprocess.check_output(['git', '-C', str(repo), 'rev-parse', 'HEAD'], text=True).strip()
        agents = {'agents': [
            {'id': 'echo', 'type': 'command', 'command': sys.executable, 'args': [str(script), str(gate)]},
            {'id': 'editor', 'type': 'command', 'command': sys.executable, 'args': [str(script), str(gate)],
             'cwd': str(repo)},
        ]}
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
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0)); port = sock.getsockname()[1]
        self.assertNotEqual(port, 43124)
        env = {'HOME': str(home), 'PATH': f'{fake}:/usr/bin:/bin', 'A2A_RELAY_PORT': str(port),
               'AGENT_RELAY_DIR': str(ROOT), 'AGENT_RELAY_RUNTIME': 'python',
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
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

        def request(path, body=None):
            token = (config / 'token').read_text().strip()
            headers = {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'}
            data = None if body is None else json.dumps(body).encode()
            req = urllib.request.Request(f'http://127.0.0.1:{port}{path}', data, headers)
            try:
                with opener.open(req, timeout=5) as response:
                    return json.load(response)
            except urllib.error.HTTPError as error:
                raise AssertionError(f'{req.get_method()} {path} {error.code} {error.read().decode()}') from error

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

        wait(lambda: not native())
        first = done(submit('python-task'))

        def digest(value):
            return hashlib.sha256(value.encode()).hexdigest()[:20]

        created = request('/v1/teams', {'objective': 'Keep worktrees across switch',
                                        'participants': [{'id': 'codex', 'agentId': 'editor'},
                                                         {'id': 'scribe', 'agentId': 'editor'}]})
        run_id = created['team']['id']
        request('/v1/teams/' + run_id + '/phase',
                {'phase': 'specification', 'spec': 'Keep the worktree', 'approved': True})
        request('/v1/teams/' + run_id + '/phase', {'phase': 'build'})
        assigned = request('/v1/teams/' + run_id + '/assignments',
                           {'participantId': 'codex', 'assignment': 'edit'})
        assignment_id = assigned['team']['assignments'][-1]['id']
        dispatched = request('/v1/teams/' + run_id + '/dispatch', {
            'assignmentId': assignment_id, 'requestId': 'switch-worktree',
            'sourceRepo': str(repo), 'baseCommit': source_commit})
        wait(lambda: request('/v1/teams/' + run_id + '/attempts')['attempts'][0]['status'] == 'completed')
        worktree = state / 'worktrees' / digest(run_id) / digest('codex')
        self.assertTrue(worktree.is_dir(), dispatched)
        worktree_head = subprocess.check_output(['git', '-C', str(worktree), 'rev-parse', 'HEAD'], text=True).strip()
        exported = request('/v1/teams/' + run_id + '/history', {})
        self.assertTrue((state / 'team-history' / 'runs' / run_id / 'run.json').is_file(), exported)
        history_commit = exported['commit']

        def team_stores_intact():
            self.assertTrue(worktree.is_dir())
            self.assertEqual(subprocess.check_output(['git', '-C', str(worktree), 'rev-parse', 'HEAD'],
                                                     text=True).strip(), worktree_head)
            listed = subprocess.check_output(['git', '-C', str(repo), 'worktree', 'list', '--porcelain'],
                                             text=True)
            self.assertIn(str(worktree.resolve()), listed)
            again = request('/v1/teams/' + run_id + '/history', {})
            self.assertEqual(again['commit'], history_commit)
            self.assertFalse(again['changed'])
            team = request('/v1/teams/' + run_id)
            self.assertEqual(team['team']['id'], run_id)

        def dispatch_editor(participant, request_id):
            assigned = request('/v1/teams/' + run_id + '/assignments',
                               {'participantId': participant, 'assignment': 'edit'})
            assignment_id = next(item['id'] for item in assigned['team']['assignments']
                                 if item['participant_id'] == participant)
            request('/v1/teams/' + run_id + '/dispatch', {
                'assignmentId': assignment_id, 'requestId': request_id,
                'sourceRepo': str(repo), 'baseCommit': source_commit})
            wait(lambda: any(item.get('assignment_id') == assignment_id and item['status'] == 'completed'
                             for item in request('/v1/teams/' + run_id + '/attempts')['attempts']))
            path = state / 'worktrees' / digest(run_id) / digest(participant)
            self.assertTrue(path.is_dir(), participant)
            return path

        command = home / '.local/bin/agent-relay'
        python_command = command.read_bytes()
        self.assertIn(b'src/cli.py', python_command)

        def cli(*args):
            return subprocess.run([str(command), *args], env=env, capture_output=True, text=True, timeout=15)

        python_info = cli('info')
        self.assertEqual(python_info.returncode, 0, python_info.stderr)
        self.assertIn(f'checkout: {ROOT}', python_info.stdout)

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
        (state / 'update').mkdir(exist_ok=True)
        (state / 'update/admission-barrier.json').write_text('{}\n')
        refused('not proven')
        (state / 'update/admission-barrier.json').unlink()
        registry.write_text(json.dumps(dict(agents, unknownField=True))), refused('does not accept this setup')
        registry.write_text(json.dumps(agents))
        command.write_text('#!/bin/sh\necho foreign\n')
        command.chmod(0o755)
        refused('belongs to another installation')
        command.unlink()
        command.symlink_to('/bin/true')
        refused('is a symlink')
        command.unlink()
        command.write_bytes(python_command)
        command.chmod(0o755)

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
        self.assertEqual(command.read_bytes(), python_command)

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

        # The good path, with one history read by both runtimes.
        before = history()
        self.assertTrue({first, busy} <= before)
        result = run('switch')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(native())
        self.assertNotIn(python_id, services.running)
        self.assertNotIn(timer_id, services.running)
        self.assertEqual(before, history())
        team_stores_intact()
        scribe_tree = dispatch_editor('scribe', 'native-new-worktree')
        self.assertTrue(worktree.is_dir())
        native_history = request('/v1/teams/' + run_id + '/history', {})
        self.assertTrue(native_history['commit'])
        native_command = command.read_text()
        self.assertNotIn('src/cli.py', native_command)
        self.assertIn(str(package / 'agent-relay'), native_command)
        native_info = cli('info')
        self.assertEqual(native_info.returncode, 0, native_info.stderr)
        self.assertIn('checkout: none', native_info.stdout)
        self.assertIn(f'relay: http://127.0.0.1:{port}', native_info.stdout)
        mcp = subprocess.run([str(command), 'mcp'], env=dict(env, A2A_RELAY_AUTOSTART='0'),
                             input='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}\n',
                             capture_output=True, text=True, timeout=15)
        self.assertEqual(mcp.returncode, 0, mcp.stderr)
        self.assertIn('"protocolVersion"', mcp.stdout)
        second = done(submit('native-task'))  # admission is open, not only /healthz
        backups = list((home / '.local/state/agent-relay-switch').glob('backup-*/executions.sqlite3'))
        self.assertTrue(backups)
        self.assertEqual(backups[-1].parent.stat().st_mode & 0o777, 0o700)
        token = (config / 'token').read_text().strip()
        self.assertNotIn(token, result.stdout + result.stderr + native_unit.read_text())
        self.assertIn('Already switched', run('switch').stdout)
        for args in (['uninstall'], ['install', '--token-file', str(config / 'token'), '--agents-file', str(registry)]):
            self.assertIn('switch-back', run(*args).stderr)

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
        self.assertTrue(worktree.is_dir())
        self.assertTrue(scribe_tree.is_dir())
        python_history = request('/v1/teams/' + run_id + '/history', {})
        self.assertEqual(python_history['commit'], native_history['commit'])
        self.assertFalse(python_history['changed'])
        self.assertEqual(command.read_bytes(), python_command)
        restored_info = cli('info')
        self.assertEqual(restored_info.returncode, 0, restored_info.stderr)
        self.assertIn(f'checkout: {ROOT}', restored_info.stdout)
        self.assertTrue(before | {second, third} <= history())
        self.assertIn('nothing to do', run('switch-back').stdout)

if __name__ == '__main__':
    unittest.main()
