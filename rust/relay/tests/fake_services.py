import json
import os
import plistlib
import pty
import select
import shlex
import shutil
import signal
import socketserver
import subprocess
import sys
import threading
import time

from earlier_installers import definition

FORWARD = '''#!{python}
import json, os, socket, sys
s = socket.socket(socket.AF_UNIX)
s.connect({control!r})
s.sendall(json.dumps({{'args': sys.argv[1:], 'caller': os.getppid()}}).encode() + b'\\n')
status, output = json.loads(s.makefile('rb').readline())
sys.stdout.write(output)
sys.exit(status)
'''


def starts(args):
    return bool({'bootstrap', 'load', 'restart', 'kickstart'} & {*args}) or {'enable', '--now'} <= {*args}


class Services:
    def __init__(self, test, root, home, platform=None):
        self.home, self.mac = home, (platform or os.uname().sysname) == 'Darwin'
        self.running, self.disabled, self.log, self.extra, self.loaded_from = {}, set(), [], {}, {}
        self.broken, self.instead, self.before = False, lambda program: None, lambda args, caller: None
        self.folder = root / 'fake-bin'
        self.folder.mkdir(mode=0o700)
        self.folder.chmod(0o700)
        control = root / 's'
        services = self

        class Handler(socketserver.StreamRequestHandler):
            def handle(self):
                asked = json.loads(self.rfile.readline())
                self.wfile.write(json.dumps(services.answer(asked['args'], asked['caller'])).encode() + b'\n')

        server = socketserver.UnixStreamServer(str(control), Handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        test.addCleanup(server.server_close)
        test.addCleanup(server.shutdown)
        test.addCleanup(lambda: [self.stop(name) for name in list(self.running)])
        for name in ('launchctl', 'systemctl'):
            self.command(name, FORWARD.format(python=sys.executable, control=str(control)))
        self.command('uname', f'#!/bin/sh\necho {"Darwin" if self.mac else "Linux"}\n')
        (self.folder / 'python3').symlink_to(sys.executable)

    def command(self, name, body):
        (self.folder / name).write_text(body)
        (self.folder / name).chmod(0o755)

    def environment(self, **extra):
        path = f'{self.folder}:/usr/bin:/bin'
        for name in ('launchctl', 'systemctl'):
            if shutil.which(name, path=path) != str(self.folder / name):
                raise AssertionError(f'{name} is not the fake one')
        manager = self.folder / ('launchctl' if self.mac else 'systemctl')
        return {'HOME': str(self.home), 'PATH': path, 'AGENT_RELAY_TEST_SERVICE_MANAGER': str(manager), **extra}

    def definition(self, name):
        return definition(self.home, name, self.mac)

    def read(self, name):
        if self.mac:
            data = plistlib.loads(self.definition(name).read_bytes())
            return {'command': data['ProgramArguments'], 'cwd': data.get('WorkingDirectory'),
                    'env': data.get('EnvironmentVariables', {}), 'log': data.get('StandardOutPath')}
        found = {'command': None, 'cwd': None, 'env': {}, 'log': None}
        for line in self.definition(name).read_text().splitlines():
            key, _, value = line.partition('=')
            value = value.replace('%%', '%')
            if key == 'ExecStart':
                found['command'] = shlex.split(value)
            elif key == 'WorkingDirectory':
                found['cwd'] = value
            elif key == 'StandardOutput':
                found['log'] = value.removeprefix('append:')
            elif key == 'Environment':
                name, _, value = shlex.split(value)[0].partition('=')
                found['env'][name] = value
        return found

    def start(self, name):
        if name in self.running:
            return
        if 'update' in name:
            self.running[name] = None
            return
        wanted = self.read(name)
        command = wanted['command']
        if other := self.instead(command[0]):
            command = [str(other), *command[1:]]
        env = {'HOME': str(self.home), 'PATH': '/usr/bin:/bin:/usr/sbin:/sbin', **wanted['env'], **self.extra}
        log = open(wanted['log'] or os.devnull, 'ab')
        with log:
            self.running[name] = subprocess.Popen(command, env=env, cwd=wanted['cwd'] or '/', stdout=log, stderr=log)

    def stop(self, name):
        if child := self.running.pop(name, None):
            child.terminate()
            child.wait(timeout=8)

    def orders(self):
        asks = ('print', 'print-disabled', 'show', 'is-active', 'is-enabled')
        return [line for line in self.log if not set(line.split()) & set(asks)]

    def kill_caller(self, number, at=lambda args: starts(args) and 'native' in args[-1]):
        def before(args, caller):
            if at(args):
                self.before = lambda args, caller: None
                os.kill(caller, number)
                return 1, ''
        self.before = before

    def answer(self, args, caller):
        self.log.append(' '.join(args))
        if answer := self.before(args, caller):
            return answer
        words = [a for a in args if not a.startswith('--')]
        verb, name = words[0], words[-1].rsplit('/', 1)[-1].removesuffix('.plist')
        path = self.loaded_from.get(name, self.definition(name))
        if verb == 'print' and words[-1] == f'gui/{os.getuid()}':
            return 0, ''
        if verb == 'print':
            shown = f'{words[-1]} = {{\n\tactive count = 1\n\tpath = {path}\n\tstate = running\n}}\n'
            return (0, shown) if name in self.running or name in self.loaded_from else (113, '')
        if verb == 'show':
            known = name in self.running or name in self.loaded_from or path.exists()
            return 0, f'LoadState={"loaded" if known else "not-found"}\nFragmentPath={path if known else ""}\n'
        if verb in ('is-active', 'is-enabled'):
            return (0 if name in self.running else 3), ''
        if verb == 'print-disabled':
            return 0, ''.join(f'"{name}" => disabled\n' for name in self.disabled)
        if starts(args):
            if self.mac and name in self.disabled:
                return 1, ''
            self.disabled.discard(name)
            if verb in ('restart', 'kickstart'):
                self.stop(name)
            elif self.mac and name in self.running:
                return 5, ''
            if not ('native' in name and self.broken):
                self.start(name)
        elif verb in ('bootout', 'unload'):
            self.stop(name)
        elif verb == 'enable':
            self.disabled.discard(name)
        elif verb == 'disable':
            self.disabled.add(name)
            if '--now' in args:
                self.stop(name)
        return 0, ''


def in_terminal(args, env, answer='yes', during=None, timeout=90):
    master, slave = pty.openpty()
    child = subprocess.Popen([str(a) for a in args], env=env, stdin=slave, stdout=slave, stderr=slave, close_fds=True)
    os.close(slave)
    shown, answered, deadline = b'', 0, time.monotonic() + timeout
    try:
        while time.monotonic() < deadline:
            if select.select([master], [], [], .1)[0]:
                try:
                    chunk = os.read(master, 4096)
                except OSError:
                    break
                if not chunk:
                    break
                shown += chunk
            if answered < shown.count(b'Type yes to continue'):
                os.write(master, answer.encode() + b'\n')
                answered += 1
            if during:
                during(shown.decode(errors='replace'))
        else:
            raise AssertionError('no end in time: ' + shown.decode(errors='replace'))
        status = child.wait(timeout=10)
    finally:
        if child.poll() is None:
            child.send_signal(signal.SIGKILL)
            child.wait(timeout=10)
        os.close(master)
    return subprocess.CompletedProcess(args, status, shown.decode(errors='replace').replace('\r\n', '\n'), '')
