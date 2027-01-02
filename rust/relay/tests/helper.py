import atexit
import contextlib
import functools
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, HTTPServer, ThreadingHTTPServer
import json
import os
from pathlib import Path
import random
import re
import shutil
import signal
import socket
import socketserver
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
import uuid

ROOT = Path(__file__).resolve().parents[3]
FIXTURES = Path(__file__).resolve().parent / 'fixtures'
PYTHON = sys.executable
TOKEN = 'integration-test-token'
RUN = 'RELAY_TEST_RUN'
CHOSEN_BINARY = 'AGENT_RELAY_NATIVE_BIN'
NOBODY = 'http://127.0.0.1:1'
OWN_TOKEN = object()
VERSION = re.search(r'^version = "([^"]+)"', (ROOT / 'rust/relay/Cargo.toml').read_text(), re.M).group(1)


def bind_without_a_name_lookup(server):
    socketserver.TCPServer.server_bind(server)
    server.server_name, server.server_port = server.server_address[:2]


HTTPServer.server_bind = bind_without_a_name_lookup
TARGET = Path(os.environ.get('CARGO_TARGET_DIR') or ROOT / 'rust/relay/target').absolute()
BINARY = Path(os.environ.get(CHOSEN_BINARY) or TARGET / 'debug/agent-relay').absolute()


def start_private_run():
    if Path(os.environ.get(RUN, '/nowhere')).is_dir():
        return
    for name, folder in (('CARGO_HOME', '.cargo'), ('RUSTUP_HOME', '.rustup')):
        os.environ.setdefault(name, str(Path.home() / folder))
    for name in list(os.environ):
        if name.startswith(('AGENT_RELAY_', 'AGENT_ARTIFACTS_', 'A2A_', 'XDG_')) and name != CHOSEN_BINARY:
            del os.environ[name]
    run = Path(tempfile.mkdtemp(prefix='r-')).resolve()
    (run / 'home').mkdir()
    tempfile.tempdir = str(run)
    os.environ.update({RUN: str(run), 'HOME': str(run / 'home'), 'TMPDIR': str(run), 'A2A_RELAY_PORT': '1',
                       'A2A_RELAY_AUTOSTART': '0', 'AGENT_ARTIFACTS_URL': NOBODY, 'PYTHONDONTWRITEBYTECODE': '1'})
    cleaner = subprocess.Popen([PYTHON, '-IS', __file__, str(run), str(os.getsid(0))],
                               stdin=subprocess.PIPE, env={}, start_new_session=True)
    atexit.register(cleaner.communicate)


def processes_of(run, session):
    found = {}
    if sys.platform != 'darwin':
        for process in Path('/proc').glob('[0-9]*'):
            with contextlib.suppress(OSError):
                if (f'={run}/' in (process / 'environ').read_text(errors='replace')
                        or (os.readlink(process / 'cwd').startswith(run) and os.getsid(int(process.name)) == session)):
                    found[int(process.name)] = (process / 'comm').read_text().strip()
        return found

    def lines(*command):
        return subprocess.run(command, capture_output=True, text=True, errors='replace').stdout.splitlines()
    for line in lines('/bin/ps', '-axwwE', '-o', 'pid=,command='):
        pid, _, command = line.strip().partition(' ')
        if f'={run}/' in command:
            found[int(pid)] = command.split(' ')[0]
    for line in lines('/usr/sbin/lsof', '-wa', '-u', str(os.getuid()), '-d', 'cwd', '-Fpcn'):
        if line[0] == 'p':
            pid = int(line[1:])
        elif line[0] == 'c':
            name = line[1:]
        elif line.startswith(f'n{run}'):
            with contextlib.suppress(OSError):
                if os.getsid(pid) == session:
                    found.setdefault(pid, name)
    return found


def clean_up_after(run, session):
    sys.stdin.buffer.read()
    for _ in range(100):
        left = processes_of(run, session)
        if not left:
            break
        for pid, name in left.items():
            print(f'stopped a process that the tests left running: {pid} {name}', file=sys.stderr)
            with contextlib.suppress(OSError):
                os.kill(pid, signal.SIGKILL)
        time.sleep(.05)
    shutil.rmtree(run, ignore_errors=True)


def free_port():
    while True:
        port = random.randrange(20000, 32000)
        with contextlib.suppress(OSError), socket.socket() as sock:
            sock.bind(('127.0.0.1', port))
            (Path(os.environ[RUN]) / 'ports' / str(port)).mkdir(parents=True)
            return port


def call(url, method, path, body=None, token=None, headers=None, timeout=10):
    data = body.encode() if isinstance(body, str) else (
        None if body is None else json.dumps(body, separators=(',', ':')).encode())
    headers = {**({'Content-Type': 'application/json'} if data is not None else {}),
               **({'Authorization': 'Bearer ' + token} if token else {}), **(headers or {})}
    request = urllib.request.Request(url + path, data=data, method=method, headers=headers)
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return response.status, json.loads(response.read() or b'null')
    except urllib.error.HTTPError as error:
        with error:
            return error.code, json.loads(error.read() or b'null')


class Service:
    def __init__(self, command, folder, env, port):
        self.command, self.folder, self.env, self.port = command, Path(folder), env, port
        self.base = f'http://127.0.0.1:{port}'
        self.proc = None

    def start(self):
        with (self.folder / 'service.log').open('a') as log:
            self.proc = subprocess.Popen(self.command, cwd=self.folder, env=self.env, stdin=subprocess.DEVNULL,
                                         stdout=log, stderr=log)
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(f'{self.command[0]} exited with {self.proc.returncode}: {self.output()}')
            try:
                if self.answers():
                    return
            except (OSError, ValueError, http.client.HTTPException):
                pass
            time.sleep(.02)
        self.stop()
        raise RuntimeError(f'{self.command[0]} did not answer within 15 s: {self.output()}')

    def answers(self):
        return call(self.base, 'GET', '/healthz')[0] < 500

    def output(self):
        return (self.folder / 'service.log').read_text(errors='replace')

    def stop(self):
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.kill()

    def kill(self):
        self.proc.kill()
        self.proc.wait()


class Relay(Service):
    def __init__(self, agents, folder=None, token=TOKEN, port=None, env=None, files=None, binary=BINARY):
        folder = Path(folder or tempfile.mkdtemp()).resolve()
        folder.mkdir(exist_ok=True)
        port = port or free_port()
        self.token, self.config = token, folder / 'agents.json'
        for name, text in (files or {}).items():
            (folder / name).write_bytes(text.encode())
        self.write_registry(agents)
        settings = {
            'HOME': folder / 'home', 'XDG_STATE_HOME': folder / 'xdg-state', 'XDG_CONFIG_HOME': folder / 'xdg-config',
            'AGENT_RELAY_STATE_DIR': folder / 'state', 'AGENT_RELAY_AGENTS_FILE': self.config,
            'AGENT_RELAY_PREFERENCES_FILE': folder / 'preferences.json', 'AGENT_ARTIFACTS_DIR': folder / 'artifacts',
            'AGENT_RELAY_TOKEN': token, 'AGENT_RELAY_PORT': port,
            'AGENT_RELAY_SYSCTL': '', 'AGENT_RELAY_PMSET': '', **(env or {})}
        super().__init__([str(binary), 'serve'], folder, without_none({**os.environ, **settings}), port)
        self.state = Path(self.env.get('AGENT_RELAY_STATE_DIR', folder))
        self.start()

    def answers(self):
        return self.request('GET', '/v1/status')[0] < 500

    def write_registry(self, agents):
        document = agents if isinstance(agents, dict) and 'agents' in agents else {
            'agents': agents if isinstance(agents, list) else [agents]}
        self.config.write_text(json.dumps(document))

    def reload(self):
        return self.request('POST', '/v1/admin/reload')

    def request(self, method, path, body=None, token=OWN_TOKEN, headers=None, timeout=10):
        return call(self.base, method, path, body, self.token if token is OWN_TOKEN else token, headers, timeout)

    def submit(self, **body):
        return self.request('POST', '/v1/tasks', body)

    def wait_task(self, task_id, timeout=10):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            task = self.request('GET', f'/v1/tasks/{task_id}')[1]
            if task.get('status') not in ('queued', 'running'):
                return task
            time.sleep(.02)
        raise AssertionError(f'task did not finish: {task}')

    def run_task(self, **body):
        return self.wait_task(self.submit(**body)[1]['id'])

    def close(self):
        self.stop()
        shutil.rmtree(self.folder, ignore_errors=True)


def probe_revision(binary):
    relay = Relay({'id': 'echo', 'command': '/bin/echo'}, binary=binary)
    try:
        return relay.request('GET', '/healthz')[1]['revision']['commit']
    finally:
        relay.close()


def copy_python_state(folder):
    shutil.copytree(FIXTURES / 'python-state', folder, dirs_exist_ok=True)
    for path in Path(folder).rglob('*'):
        path.chmod(0o700 if path.is_dir() else 0o600)


@functools.lru_cache(maxsize=None)
def recorded_answers():
    return json.loads((FIXTURES / 'recorded-answers.json').read_text())


def assert_recorded_answer(test, name, actual, **places):
    text = json.dumps(actual)
    for place, value in places.items():
        text = text.replace(str(value), place)
    test.assertEqual(json.loads(text), recorded_answers()[name])


def steps_from_python():
    section = (ROOT / 'README.md').read_text().split('### You still run the Python relay\n')[1]
    return section.split('```bash\n')[1].split('```')[0].splitlines()


def without_none(env):
    return {name: str(value) for name, value in env.items() if value is not None}


class Teams:
    def __init__(self, relay):
        self.relay = relay

    def ask(self, method, path, body=None, token=OWN_TOKEN):
        status, answer = self.relay.request(method, '/v1/teams' + path, body, token)
        assert status < 300, (method, path, status, answer)
        return answer

    def token(self, run, participant):
        return self.ask('POST', f'/{run}/credentials', {'participantId': participant})['token']

    def create_run(self, objective, participants, limits=None):
        return self.ask('POST', '', {'objective': objective, 'participants': participants, 'limits': limits or {}})['team']

    def list_runs(self):
        return self.ask('GET', '')['teams']

    def get_run(self, run):
        return self.ask('GET', f'/{run}')['team']

    def list_attempts(self, run):
        return self.ask('GET', f'/{run}/attempts')['attempts']

    def list_inbox(self, run, participant):
        token = OWN_TOKEN if participant == 'lead' else self.token(run, participant)
        return self.ask('GET', f'/{run}/inbox?unreadOnly=true', token=token)['events']

    def assign(self, run, participant, text, **options):
        body = {'participantId': participant, 'assignment': text, **options}
        return next(item['id'] for item in self.ask('POST', f'/{run}/assignments', body)['team']['assignments']
                    if item['participant_id'] == participant)

    def set_phase(self, run, phase, spec=None, **options):
        self.ask('POST', f'/{run}/phase', {'phase': phase, **({'spec': spec} if spec else {}), **options})

    def start_build(self, run):
        self.set_phase(run, 'specification', 'Approved', approved=True)
        self.set_phase(run, 'build')

    def post_message(self, run, sender, recipient, text, **options):
        token = OWN_TOKEN if sender == 'lead' else self.token(run, sender)
        events = self.ask('POST', f'/{run}/messages', {'recipientId': recipient, 'body': text, **options}, token)['team']['events']
        return next(event['id'] for event in reversed(events) if event['body'] == text)


def owned_worktree(state, run, participant):
    digests = [hashlib.sha256(name.encode()).hexdigest()[:20] for name in (run, participant)]
    return Path(state).joinpath('worktrees', *digests)


class Doorway:
    def __init__(self, folder, profiles=None, advertised=None):
        self.folder, self.profiles = Path(folder), profiles or dict.fromkeys(advertised or ())
        self.folder.mkdir(mode=0o700, exist_ok=True)
        self.env = {**os.environ, 'AGENT_RELAY_TOKEN': TOKEN, 'HTTP_PROXY': NOBODY, 'http_proxy': NOBODY,
                    'NO_PROXY': '', 'no_proxy': ''}
        if profiles is not None:
            self.write_private('lab-profiles.json', json.dumps(profiles))
        if advertised is not None:
            self.write_private('inbox-profiles.json', json.dumps(advertised))

    def write_private(self, name, text):
        path = self.folder / name
        path.write_text(text)
        path.chmod(0o600)

    def command(self, *args):
        return [str(BINARY), 'doorway', '--state', str(self.folder), *map(str, args)]

    def run(self, *args, **env):
        return subprocess.run(self.command(*args), env={**self.env, **env}, capture_output=True, text=True, timeout=12)

    def serve(self, command):
        port = free_port()
        service = Service(self.command(command, '--port', port), self.folder, self.env, port)
        service.start()
        return service

    def add_key(self, command, name, *profiles):
        result = self.run(command, name, *profiles)
        assert result.returncode == 0, result.stderr
        token = result.stdout.strip()
        return token, token.split('.')[0].removeprefix('relay_')

    def create_database(self):
        self.add_key('key-add' if (self.folder / 'lab-profiles.json').exists() else 'inbox-key-add', 'unused', *self.profiles)
        self.read('DELETE FROM keys')

    def database(self):
        db = sqlite3.connect(self.folder / 'lab.sqlite3', isolation_level=None, timeout=3)
        db.row_factory = sqlite3.Row
        return db

    def read(self, query, *values):
        with contextlib.closing(self.database()) as db:
            return db.execute(query, values).fetchone()

    def status(self, job):
        return self.read('SELECT status FROM jobs WHERE id=?', job)[0]

    def add_job(self, principal, profile, request_id, job=None, created=None):
        job, created = job or uuid.uuid4().hex, created or int(time.time())
        self.read("INSERT INTO jobs VALUES(?,?,?,?,?,?,?,'pending',NULL)", job, principal, profile, request_id,
                  fingerprint(self.profiles[profile]), created, created + 900)
        return job

    def approval(self, job):
        row = self.read('SELECT * FROM jobs WHERE id=?', job)
        effective = {**self.profiles[row['profile']], 'readOnly': True, 'requestId': 'doorway-' + job}
        return effective, fingerprint([job, row['principal'], row['profile'], row['request_id'], effective])


def doorway_tool(service, token, name, **arguments):
    status, answer = call(service.base, 'POST', '/mcp', {
        'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call', 'params': {'name': name, 'arguments': arguments}}, token)
    return json.loads(answer['result']['content'][0]['text']) if status == 200 else status


def fingerprint(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(',', ':')).encode()).hexdigest()


class Artifactd(Service):
    def __init__(self, folder):
        folder = Path(folder).resolve()
        folder.mkdir(exist_ok=True)
        port, content_port = free_port(), free_port()
        self.content = f'http://127.0.0.1:{content_port}'
        env = without_none({**os.environ, 'AGENT_ARTIFACTS_DIR': folder, 'AGENT_ARTIFACTS_PORT': port,
                            'AGENT_ARTIFACTS_CONTENT_PORT': content_port, 'AGENT_ARTIFACTS_URL': None})
        super().__init__([str(artifactd_binary()), 'serve'], folder, env, port)
        self.start()

    def ask(self, method, path, body=None):
        status, answer = call(self.base, method, path, body, headers={'X-Artifacts-Client': '1'})
        assert status in (200, 201), (method, path, status, answer)
        return answer

    def publish(self, html, slug):
        return self.ask('POST', '/v1/publish', {'html': html, 'slug': slug})

    def add_comment(self, slug, body, **options):
        return self.ask('POST', f'/v1/artifacts/{slug}/comments', {'body': body, **options})

    def reply(self, comment, body, author):
        return self.ask('POST', f'/v1/comments/{comment}/reply', {'body': body, 'author': author})


@functools.lru_cache(maxsize=None)
def artifactd_binary():
    chosen = os.environ.get('RELAY_ARTIFACTD_BINARY')
    if chosen:
        return Path(chosen).absolute()
    target = Path(os.environ.get('CARGO_TARGET_DIR') or ROOT / 'rust/target').absolute()
    subprocess.run(['cargo', 'build', '--locked', '--quiet', '--manifest-path', str(ROOT / 'rust/Cargo.toml')],
                   check=True, timeout=1200)
    return target / 'debug/artifactd'


def close_admission(folder, transaction='txn-test', revision='b' * 40, phase='prepared', **journal):
    state = Path(folder)
    (state / 'update').mkdir(mode=0o700, parents=True, exist_ok=True)
    state.chmod(0o700)
    binding = {'device': 'a' * 32, 'root': hashlib.sha256(str(state.resolve()).encode()).hexdigest()}
    record = {'transactionId': transaction, 'phase': phase, 'revision': revision, 'binding': binding}
    records = state / 'update/transaction.json', state / 'update/admission-barrier.json'
    for path, text in (
            (state / 'device-id', binding['device']),
            (records[0], json.dumps({'schema': 'agent-relay.update-transaction/v1', 'evidence': [], **journal, **record})),
            (records[1], json.dumps({'schema': 'agent-relay.update-barrier/v1', **record}))):
        path.write_text(text)
        path.chmod(0o600)
    return records


def start_http_server(handler):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def handle_any(self):
            handler(self)

        do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = do_CONNECT = handle_any

    server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, args=(.02,), daemon=True).start()
    return server, server.server_address[1]


def stop_http_server(server):
    server.shutdown()
    server.server_close()


def send_json(request, status, value):
    body = value if isinstance(value, bytes) else json.dumps(value).encode()
    request.send_response(status)
    request.send_header('Content-Type', 'application/json')
    request.send_header('Content-Length', str(len(body)))
    request.end_headers()
    request.wfile.write(body)


if __name__ == '__main__':
    clean_up_after(sys.argv[1], int(sys.argv[2]))
else:
    start_private_run()
