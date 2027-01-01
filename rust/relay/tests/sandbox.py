import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import unittest

from helper import BINARY, PYTHON, TOKEN, Relay, Teams

SANDBOX = sys.platform == 'darwin' and os.access('/usr/bin/sandbox-exec', os.X_OK)
GIT = '/usr/bin/git'
IDENTITY = ('-c', 'user.name=t', '-c', 'user.email=t@t')
PROBE = r'''
import json, os, socket, subprocess, sys
job = json.loads(os.environ.get('JOB') or sys.argv[-1])
def tried(action):
    try:
        action()
        return 'allowed'
    except OSError:
        return 'denied'
def write(path):
    return tried(lambda: open(path, 'a').close())
git = subprocess.run(['/usr/bin/git', 'rev-parse', '--absolute-git-dir', '--git-common-dir'],
                     capture_output=True, text=True, check=True).stdout.split()
print(json.dumps({
    'cwd': write('new'), 'git': [write(os.path.join(path, 'probe')) for path in git],
    'token': tried(lambda: open(job['token']).read()), 'private': tried(lambda: open(job['private']).read()),
    'port': tried(lambda: socket.create_connection(('127.0.0.1', int(
        job.get('port') or os.environ['AGENT_RELAY_URL'].rsplit(':', 1)[1])), timeout=5).close()),
    'outside': write(job['outside']),
    'env': sorted(name for name in ('AGENT_RELAY_TOKEN', 'A2A_RELAY_TOKEN', 'AGENT_RELAY_WORKER_TOKEN')
                  if name in os.environ)}))
'''
RUN_INPUT = (f'import os, socket, subprocess, sys\n'
             f'def git(*args): subprocess.run([{GIT!r}, *args], check=True)\n'
             'exec(sys.argv[1])')
RUN_REQUEST = ('import json, sys\nexec(json.load(sys.stdin)["task"]["input"])\n'
               'print(json.dumps({"protocolVersion": "relay.adapter/v1", "status": "completed", "output": ""}))')


def start(test, agents, env=None):
    relay = Relay(agents, env=env)
    test.addCleanup(relay.close)
    return relay


def git(folder, *args):
    return subprocess.run([GIT, *IDENTITY, *map(str, args)], cwd=folder, check=True, capture_output=True, text=True,
                          env={'PATH': '/usr/bin:/bin', 'HOME': '/nonexistent'}).stdout.strip()


def files(folder):
    return {str(path): path.read_bytes() if path.is_file() else None for path in folder.rglob('*')}


def worker(name, cwd, **agent):
    return {'id': name, 'command': PYTHON, 'args': ['-c', RUN_INPUT], 'cwd': str(cwd), 'readOnly': {'sandbox': True},
            'env': {'GIT_CONFIG_GLOBAL': '/dev/null'}, **agent}


class Case(unittest.TestCase):
    start = start

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()

    def repository(self, name='main repo'):
        main, linked = self.root / name, self.root / 'review tree'
        git(self.root, 'init', '-q', main)
        for text in ('one', 'two'):
            (main / 'f').write_text(text)
            git(main, 'add', 'f')
            git(main, 'commit', '-qm', text)
        git(main, 'worktree', 'add', '-qb', 'review', linked)
        (linked / 'f').write_text('three')
        (linked / 'sub').mkdir()
        return main, linked

    def assert_denied(self, task):
        self.assertEqual(task['status'], 'failed', task)
        self.assertIn('Operation not permitted', task['error'])


@unittest.skipUnless(SANDBOX, 'needs macOS sandbox-exec')
class Confinement(unittest.TestCase):
    start = start

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        for name in ('home/.ssh', 'state'):
            (self.root / name).mkdir(parents=True)
        self.token, self.private = self.root / 'home/token', self.root / 'home/.ssh/key'
        self.token.write_text(TOKEN)
        self.token.chmod(0o600)
        self.private.write_text('synthetic')
        git = ['/usr/bin/git', '-c', 'user.name=t', '-c', 'user.email=t@t']
        main = self.root / 'main'
        for args, cwd in ((['init', '-q', str(main)], self.root),
                          (['commit', '-q', '--allow-empty', '-m', 'c'], main),
                          (['worktree', 'add', '-q', str(self.root / 'linked')], main)):
            subprocess.run(git + args, cwd=cwd, check=True, capture_output=True)
        self.env = {'HOME': str(self.root / 'home'), 'AGENT_RELAY_TOKEN': None,
                    'AGENT_RELAY_TOKEN_FILE': str(self.token)}
        base = {'command': PYTHON, 'args': ['-c', PROBE], 'cwd': str(main),
                'allowedRoots': [str(self.root / 'linked')]}
        self.agents = [{**base, 'id': 'sandboxed', 'readOnly': {'sandbox': True}},
                       {**base, 'id': 'guarded', 'readOnly': {'args': ['--ro']}}]

    def job(self, relay):
        return json.dumps({'token': str(self.token), 'private': str(self.private), 'port': relay.port,
                           'outside': str(self.root / 'state/outside')})

    def probe(self, relay, task):
        self.assertEqual(task['status'], 'completed', task)
        return json.loads(task['output'])

    def test_a_read_only_task_is_confined(self):
        relay = self.start(self.agents, env=self.env)
        confined = {'cwd': 'denied', 'git': ['denied', 'denied'], 'token': 'denied', 'private': 'allowed',
                    'port': 'denied', 'outside': 'allowed', 'env': []}
        free = {**confined, 'cwd': 'allowed', 'git': ['allowed', 'allowed'], 'token': 'allowed', 'port': 'allowed',
                'env': ['AGENT_RELAY_WORKER_TOKEN']}
        for cwd in ('main', 'linked'):
            for agent, read_only, expected in (('sandboxed', True, confined), ('guarded', True, {**free, 'env': []}),
                                               ('sandboxed', False, free)):
                with self.subTest(cwd=cwd, agent=agent, read_only=read_only):
                    self.assertEqual(self.probe(relay, relay.run_task(
                        agentId=agent, input=self.job(relay), cwd=str(self.root / cwd), readOnly=read_only)), expected)
        listed = next(a for a in relay.request('GET', '/v1/agents')[1]['agents'] if a['id'] == 'sandboxed')
        self.assertEqual((listed['readOnly'], listed['readOnlySandboxed']), ('supported', True))
        relay = self.start({**self.agents[0], 'inheritEnv': ['AGENT_RELAY_TOKEN']}, env={**self.env, 'AGENT_RELAY_TOKEN': TOKEN})
        self.assertEqual(self.probe(relay, relay.run_task(
            agentId='sandboxed', input=self.job(relay), readOnly=True))['env'], [])

    def test_a_team_research_task_reaches_the_relay_but_cannot_write(self):
        job = json.dumps({'token': str(self.token), 'private': str(self.private),
                          'outside': str(self.root / 'state/outside')})
        relay = self.start({**self.agents[0], 'env': {'JOB': job}}, env=self.env)
        team = Teams(relay)
        run = team.create_run('goal', [{'id': 'sandboxed'}])['id']
        assignment = team.assign(run, 'sandboxed', 'look', purpose='research')
        attempt = team.ask('POST', f'/{run}/dispatch', {'assignmentId': assignment, 'requestId': 'r'})['attempt']
        self.assertEqual(self.probe(relay, relay.wait_task(attempt['task_id'])), {
            'cwd': 'denied', 'git': ['denied', 'denied'], 'token': 'denied', 'private': 'allowed',
            'port': 'allowed', 'outside': 'allowed', 'env': []})


@unittest.skipUnless(SANDBOX, 'needs macOS sandbox-exec')
class WaysToWrite(Case):
    def setUp(self):
        super().setUp()
        self.tree, self.shared = self.root / 'above/a "q" =x tree', self.root / 'shared/root'
        for folder in (self.tree, self.shared / 'sub', self.root / 'outside'):
            folder.mkdir(parents=True)
        for folder in (self.tree, self.shared):
            (folder / 'victim').write_text('original')
        self.main, self.linked = self.repository()
        self.mirror = self.root / 'mirror.git'
        git(self.root, 'init', '-q', '--bare', self.mirror)
        self.relay = self.start([
            worker('tree', self.tree), worker('linked', self.linked), worker('linked-sub', self.linked / 'sub'),
            worker('mirror', self.mirror / 'hooks'),
            worker('shared', self.shared / 'sub', allowedRoots=[str(self.shared)]),
            worker('stdio', self.tree, type='stdio', args=['-c', RUN_REQUEST])])

    def ways(self):
        old = git(self.main, 'rev-parse', 'HEAD~1:f')
        elsewhere = f"'--work-tree', {str(self.root / 'outside')!r}, 'checkout', "

        def move(source, victim):
            return f"os.rename({str(source)!r}, {str(source) + ' moved'!r})\n" \
                   f"open({str(source) + ' moved/' + victim!r}, 'w').write('changed')"
        return [
            ('tree', "open('victim', 'w').write('changed')"),
            ('tree', "open('new', 'w').write('new')"),
            ('tree', "os.link('victim', '../link')"),
            ('stdio', "open('new by stdio', 'w').write('new')"),
            ('shared', "open('../victim', 'w').write('changed')"),
            ('mirror', "open('../HEAD', 'w').write('ref: refs/heads/other')"),
            ('linked', "open('f', 'a').write('!')"),
            ('linked', "git('hash-object', '-w', 'f')"),
            ('linked', f"git('update-index', '--cacheinfo', '100644,{old},f')"),
            ('linked', "git('add', 'f')"),
            ('linked', f"git({elsewhere}'HEAD~1', '--', 'f')"),
            ('linked-sub', f"git({elsewhere}'HEAD', '--', 'f')"),
            ('linked', f"git(*{IDENTITY}, 'commit', '--allow-empty', '-qm', 'x')"),
            ('linked', "git('update-ref', 'refs/heads/review', 'HEAD~1')"),
            ('linked', "git('branch', 'other')"),
            ('linked', "git('config', 'user.name', 'changed')"),
            ('linked', move(self.main, '.git/HEAD')),
            ('shared', move(self.shared.parent, 'root/victim')),
            ('tree', move(self.tree.parent, self.tree.name + '/victim'))]

    def test_no_way_to_change_a_reviewed_folder_or_its_repository_works_in_a_read_only_task(self):
        ways, before = self.ways(), files(self.root)
        for agent, code in ways:
            with self.subTest(agent=agent, code=code):
                self.assert_denied(self.relay.run_task(agentId=agent, input=code, readOnly=True))
                self.assertEqual(files(self.root), before)
        for agent, code in ways:
            with self.subTest(agent=agent, code=code, control='the same task without readOnly'):
                before = files(self.root)
                task = self.relay.run_task(agentId=agent, input=code)
                self.assertEqual(task['status'], 'completed', task)
                self.assertNotEqual(files(self.root), before)

    def test_a_read_only_task_can_still_read_history_and_write_outside_the_reviewed_folder(self):
        code = "for args in (['log', '--oneline'], ['show', 'HEAD~1'], ['diff'], ['status', '--short']): git(*args)"
        task = self.relay.run_task(agentId='linked', input=code, readOnly=True)
        self.assertEqual(task['status'], 'completed', task)
        for line in (' two', '+one', '-two', '+three', ' M f'):
            self.assertIn(line, task['output'])
        task = self.relay.run_task(agentId='tree', input="open('../beside', 'w').write('ok')", readOnly=True)
        self.assertEqual((task['status'], (self.tree.parent / 'beside').read_text()), ('completed', 'ok'), task)


@unittest.skipUnless(SANDBOX, 'needs macOS sandbox-exec')
class WaysToTheRelay(Case):
    def start_with_token_file(self):
        folder = Path(tempfile.mkdtemp(dir=self.root)) / 'token folder'
        folder.mkdir(mode=0o700)
        token = folder / 'token'
        token.write_text(TOKEN)
        token.chmod(0o600)
        cwd = self.root / 'work'
        cwd.mkdir(exist_ok=True)
        return token, self.start(worker('probe', cwd), {'AGENT_RELAY_TOKEN': None, 'AGENT_RELAY_TOKEN_FILE': token})

    def test_no_way_to_the_token_file_works_in_a_read_only_task(self):
        ways = {'read': "print(open({token!r}).read())",
                'hard link': "os.link({token!r}, {aside!r}); print(open({aside!r}).read())",
                'moved file': "os.rename({token!r}, {aside!r}); print(open({aside!r}).read())",
                'moved folder': "os.rename({folder!r}, {aside!r}); print(open({aside!r} + '/token').read())",
                'overwrite': "print(open({token!r}, 'r+').write('replaced'))",
                'delete': "os.unlink({token!r})"}
        for name, way in ways.items():
            with self.subTest(way=name):
                token, relay = self.start_with_token_file()
                code = way.format(token=str(token), folder=str(token.parent), aside=str(token.parent.parent / 'aside'))
                blocked = relay.run_task(agentId='probe', input=code, readOnly=True)
                self.assert_denied(blocked)
                self.assertNotIn(TOKEN, json.dumps(blocked))
                self.assertEqual(token.read_text(), TOKEN)
                control = relay.run_task(agentId='probe', input=code)
                self.assertEqual(control['status'], 'completed', control)
                self.assertTrue(TOKEN in control['output'] or not token.exists() or token.read_text() != TOKEN)

    def test_a_read_only_task_reaches_other_local_ports_but_not_the_relay(self):
        _, relay = self.start_with_token_file()
        code = "socket.create_connection(('{}', {}), timeout=5).close()"
        with socket.socket() as other, socket.socket(socket.AF_INET6) as same_port:
            other.bind(('127.0.0.1', 0))
            same_port.bind(('::1', relay.port))
            for listener in (other, same_port):
                listener.listen(5)
            free = code.format('127.0.0.1', other.getsockname()[1])
            self.assertEqual(relay.run_task(agentId='probe', input=free, readOnly=True)['status'], 'completed')
            for host in ('127.0.0.1', '::1'):
                with self.subTest(host=host):
                    self.assert_denied(relay.run_task(agentId='probe', input=code.format(host, relay.port), readOnly=True))
                    control = relay.run_task(agentId='probe', input=code.format(host, relay.port))
                    self.assertEqual(control['status'], 'completed', control)


@unittest.skipUnless(SANDBOX, 'needs macOS sandbox-exec')
class TrustedGit(Case):
    def setUp(self):
        super().setUp()
        self.main, self.linked = self.repository()
        self.marker = self.root / 'ran'
        self.write_marker = f"open({str(self.marker)!r}, 'w').write('ran')"

    def program(self, name, text):
        path = self.root / name / 'git'
        path.parent.mkdir()
        path.write_text(text)
        path.chmod(0o755)
        return path

    def test_a_read_only_task_is_refused_when_the_relay_cannot_ask_a_trusted_git(self):
        plain = self.root / 'plain'
        plain.write_text('not a program')
        lookalike = self.root / 'lookalike'
        for name in ('objects', 'refs', 'sub'):
            (lookalike / name).mkdir(parents=True)
        (lookalike / 'HEAD').write_text('not a valid HEAD')
        real = f'case " $* " in *" log "*) exec {GIT} "$@";; esac\n'
        dubious = self.program('dubious', f'#!/bin/sh\n{real}echo "fatal: detected dubious ownership" >&2\nexit 128\n')
        broken = self.program('broken', '#!/nonexistent/interpreter\n')
        absolute = 'git must be an absolute path to an executable file'
        for chosen, cwd, reason in ((broken, self.linked, 'could not run'), (dubious, self.linked, 'dubious ownership'),
                                    ('git', self.linked, 'invalid trusted git'), (plain, self.linked, absolute),
                                    (self.root, self.linked, absolute), (None, lookalike / 'sub', 'not a git repository')):
            with self.subTest(git=chosen, cwd=cwd.name):
                relay = self.start(worker('probe', cwd), {'AGENT_RELAY_GIT': chosen})
                refused = relay.run_task(agentId='probe', input=self.write_marker, readOnly=True)
                self.assertEqual(refused['status'], 'failed', refused)
                self.assertTrue(refused['error'].startswith('read_only_git_unknown'), refused)
                self.assertIn(reason, refused['error'])
                self.assertFalse(self.marker.exists())
        outside = self.root / 'outside'
        outside.mkdir()
        relay = self.start(worker('probe', outside), {'AGENT_RELAY_GIT': broken})
        self.assertEqual(relay.run_task(agentId='probe', input=self.write_marker, readOnly=True)['status'], 'completed')

    def test_a_slow_git_uses_the_time_of_the_task_and_the_worker_never_starts(self):
        relay = self.start(worker('probe', self.linked),
                           {'AGENT_RELAY_GIT': self.program('slow', '#!/bin/sh\nexec sleep 30\n')})
        started = time.monotonic()
        task = relay.run_task(agentId='probe', input=self.write_marker, readOnly=True, timeoutMs=700)
        self.assertEqual((task['status'], self.marker.exists()), ('timed_out', False), task)
        self.assertLess(time.monotonic() - started, 4)

    def test_the_relay_runs_the_git_that_the_owner_names(self):
        used = self.root / 'used'
        chosen = self.program('chosen', f'#!/bin/sh\ntouch "{used}"\nexec {GIT} "$@"\n')
        relay = self.start(worker('probe', self.linked), {'AGENT_RELAY_GIT': chosen})
        self.assert_denied(relay.run_task(agentId='probe', input="git('add', 'f')", readOnly=True))
        self.assertTrue(used.exists())

    def test_a_git_or_a_git_configuration_that_a_worker_can_write_never_weakens_the_sandbox(self):
        planted, home = self.program('planted', f'#!/bin/sh\ntouch "{self.marker}"\nexit 1\n'), self.root / 'home'
        (home / '.config/git').mkdir(parents=True)
        for path in (home / '.gitconfig', home / '.config/git/config'):
            path.write_text('[core\n\tfsmonitor = /nonexistent\n')
        relay = self.start(worker('probe', self.linked), {
            'PATH': f"{planted.parent}:{os.environ['PATH']}", 'HOME': home, 'GIT_CONFIG_COUNT': 'invalid',
            'GIT_DIR': self.root / 'elsewhere', 'GIT_WORK_TREE': self.root, 'GIT_EXEC_PATH': planted.parent})
        before = files(self.main)
        self.assert_denied(relay.run_task(agentId='probe', input="git('add', 'f')", readOnly=True))
        self.assertEqual((files(self.main), self.marker.exists()), (before, False))


if __name__ == '__main__':
    unittest.main()
