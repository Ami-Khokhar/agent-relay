import contextlib
import http.server
import json
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.error
import urllib.request

from earlier_installers import write_native, write_native_artifacts, write_python, write_switched
from fake_services import Services, in_terminal, starts
from helper import BINARY, ROOT, artifactd_binary, free_port, probe_revision, steps_from_python
from native_update import DATA_SCHEMA, make_package, schema_binary, write_private

NEXT, OTHER, RESHAPED, REPAIRED, UNNAMED = 'b' * 40, 'c' * 40, 'd' * 40, 'e' * 40, 'z' * 40
MAC = sys.platform == 'darwin'
RELAY, ARTIFACTS, SWITCHED, PYTHON, PYTHON_ARTIFACTS, TIMER = (
    ('com.agent-relay.native', 'com.agent-relay.native.artifacts', 'com.agent-relay.native.switched',
     'com.agent-relay', 'com.agent-relay.artifacts', 'com.agent-relay.update') if MAC else
    ('agent-relay-native.service', 'agent-relay-native-artifacts.service', 'agent-relay-native-switched.service',
     'agent-relay.service', 'agent-relay-artifacts.service', 'agent-relay-update.timer'))


def with_commit(program, old, new, folder):
    copy = folder / program.name
    copy.write_bytes(program.read_bytes().replace(old.encode(), new.encode()))
    copy.chmod(0o755)
    if MAC:
        subprocess.run(['codesign', '--force', '--sign', '-', str(copy)], check=True, capture_output=True)
    return copy.read_bytes()


class InstallScript(unittest.TestCase):
    def test_it_builds_the_checkout_and_runs_the_installer_of_that_build(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            (scripts := root / 'check out/scripts').mkdir(parents=True)
            (scratch := root / 'tmp').mkdir()
            (bin_folder := root / 'bin').mkdir()
            shutil.copy2(ROOT / 'scripts/install-service.sh', scripts)
            (scripts / 'package-native.sh').write_text(
                '#!/bin/sh\nset -e\nname=agent-relay-native-test\nmkdir "$2/$name"\n'
                'printf \'#!/bin/sh\\necho "ran $0 $*"\\nexit 7\\n\' > "$2/$name/agent-relay"\n'
                'chmod 755 "$2/$name/agent-relay"\ncd "$2"\ntar -czf "$name.tar.gz" "$name"\nrm -r "$name"\n')
            (scripts / 'package-native.sh').chmod(0o755)

            def run(*args):
                return subprocess.run(['bash', str(scripts / 'install-service.sh'), *args], capture_output=True, text=True,
                                      env={'PATH': f'{bin_folder}:/usr/bin:/bin', 'TMPDIR': str(scratch)}, timeout=30)

            self.assertIn('https://rustup.rs', run().stderr)
            (bin_folder / 'cargo').write_text('#!/bin/sh\n')
            (bin_folder / 'cargo').chmod(0o755)
            self.assertEqual(run('--python').returncode, 2)
            result = run()
            self.assertEqual(result.returncode, 7, result.stderr)
            self.assertRegex(result.stdout, r'ran \S+/agent-relay-native-test/agent-relay install\n')
            self.assertEqual(list(scratch.iterdir()), [])


class Installer(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        folder = tempfile.TemporaryDirectory()
        cls.addClassCleanup(folder.cleanup)
        cls.builds = Path(folder.name).resolve()
        cls.commit = probe_revision(BINARY)
        artifactd = artifactd_binary()
        make_package(cls.builds / 'this', BINARY.read_bytes(), artifactd=artifactd.read_bytes())
        (patched := cls.builds / 'patched').mkdir()
        make_package(cls.builds / 'next', with_commit(BINARY, cls.commit, NEXT, patched),
                     artifactd=with_commit(artifactd, cls.commit, NEXT, patched))
        reshaped = schema_binary(DATA_SCHEMA + 1, patched / 'reshaped')
        for name, commit in (('reshaped', RESHAPED), ('repaired', REPAIRED)):
            (own := patched / f'{name}-build').mkdir()
            make_package(cls.builds / name, with_commit(reshaped, cls.commit, commit, own),
                         artifactd=with_commit(artifactd, cls.commit, commit, own))

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        self.home = self.root / 'home'
        self.home.mkdir(mode=0o700)
        self.services = Services(self, self.root, self.home)
        self.port, self.artifacts_port = free_port(), free_port()
        self.config = self.home / '.config/agent-relay'
        self.package = self.home / '.local/share/agent-relay-native'
        self.command = self.home / '.local/bin/agent-relay'
        self.state = self.home / '.local/state/agent-relay'
        self.updates = self.state / 'update'
        self.gate = self.root / 'gate'
        self.agent = self.home / '.local/bin/fixture-agent'
        self.agent.parent.mkdir(parents=True)
        self.agent.write_text(
            f'#!/bin/sh\ncase "$1" in wait) while [ -e "$0" ] && [ ! -e {self.gate} ]; do sleep 0.05; done;; esac\necho "answer to $1"\n')
        self.agent.chmod(0o755)
        self.env = self.services.environment(
            AGENT_RELAY_PORT=str(self.port), AGENT_ARTIFACTS_PORT=str(self.artifacts_port),
            AGENT_ARTIFACTS_CONTENT_PORT=str(free_port()))
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def register(self):
        self.config.mkdir(parents=True, mode=0o700)
        write_private(self.config / 'agents.json', json.dumps({'agents': [
            {'id': 'worker', 'type': 'command', 'command': self.agent.name}]}))
        write_private(self.config / 'token', 'the-owner-token\n')

    def install(self, build='this', **terminal):
        return in_terminal([self.builds / build / 'agent-relay', 'install', '--wait-seconds', '10'], self.env, **terminal)

    def installed(self):
        self.register()
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stdout)

    def request(self, path, body=None, port=None):
        token = (self.config / 'token').read_text().strip()
        request = urllib.request.Request(
            f'http://127.0.0.1:{port or self.port}{path}', json.dumps(body).encode() if body else None,
            {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
        with self.opener.open(request, timeout=5) as response:
            return json.load(response)

    def wait(self, check):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            with contextlib.suppress(OSError):
                if answer := check():
                    return answer
            time.sleep(.05)
        self.fail('timed out')

    def submit(self, text, status='completed'):
        task = self.request('/v1/tasks', {'agentId': 'worker', 'input': text})['id']
        self.wait(lambda: self.request('/v1/tasks/' + task)['status'] == status)
        return task

    def history(self):
        return {task['id']: task['status'] for task in self.request('/v1/history/tasks')['tasks']}

    def running(self):
        return self.request('/v1/agents')['revision']['commit']

    def files(self):
        return {str(path): sorted(path.read_bytes().splitlines()) if path.is_file() else None
                for folder in ('.local/bin', '.local/share', 'Library/LaunchAgents', '.config')
                for path in sorted((self.home / folder).rglob('*')) if path.name != '.agent-relay-native-swap.lock'}

    def assert_same_files(self, before):
        after = self.files()
        self.assertEqual({name for name in {*before, *after} if before.get(name) != after.get(name)}, set())

    def start_instead_of(self, commit, program):
        self.services.instead = lambda wanted: program if commit.encode() in Path(wanted).read_bytes() else None

    def start_instead_of_next(self, program):
        self.start_instead_of(NEXT, program)

    def rollback(self, **terminal):
        program = self.command if self.command.exists() else self.builds / 'this/agent-relay'
        return in_terminal([program, 'rollback', '--wait-seconds', '10'], self.env, **terminal)

    def rolled_back(self, commit, artifacts_name_it=True):
        result = self.rollback()
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(self.running(), commit)
        self.assertEqual(self.request('/healthz', port=self.artifacts_port)['revision']['commit'],
                         commit if artifacts_name_it else None)
        self.assertEqual({path.name for path in self.updates.iterdir()} - {'transaction.lock', 'artifact-update.json', 'programs.json'}, {'previous'})
        return result.stdout

    def log_in_again(self):
        for name in list(self.services.running):
            self.services.stop(name)
        for name in (RELAY, SWITCHED, ARTIFACTS):
            if self.services.definition(name).exists():
                self.services.start(name)
        self.wait(self.running)

    def refused(self, run, *texts):
        files, orders, children = self.files(), self.services.orders(), dict(self.services.running)
        result = run()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        for text in texts:
            self.assertIn(text, result.stdout + result.stderr)
        self.assert_same_files(files)
        self.assertEqual(self.services.orders(), orders)
        self.assertEqual(self.services.running, children)

    def test_a_fresh_install_runs_both_services_and_a_second_one_changes_nothing(self):
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn(f'commit {self.commit[:12]} runs on port {self.port} and answers with its token', result.stdout)
        self.assertNotIn('Type yes', result.stdout)
        token = (self.config / 'token').read_text().strip()
        self.assertEqual((self.config / 'token').stat().st_mode & 0o777, 0o600)
        self.assertEqual(self.running(), self.commit)
        self.assertEqual(self.request('/healthz', port=self.artifacts_port)['revision']['commit'], self.commit)
        for name in (RELAY, ARTIFACTS):
            text = self.services.definition(name).read_text()
            self.assertNotIn(token, text + result.stdout)
            self.assertNotIn(str(ROOT), text)
            self.assertNotIn(str(self.builds), text)
            wanted = self.services.read(name)
            self.assertEqual(Path(wanted['log']).parent, self.state)
            self.assertIn(wanted['cwd'], (str(self.home), None))
        info = subprocess.run([str(self.command), 'info'], env={'HOME': str(self.home), 'PATH': '/usr/bin:/bin'},
                              capture_output=True, text=True, timeout=20)
        self.assertEqual(info.returncode, 0, info.stderr)
        self.assertIn(str(self.port), info.stdout)

        files, orders = self.files(), self.services.orders()
        again = self.install()
        self.assertEqual(again.returncode, 0, again.stdout)
        self.assertIn('Nothing was changed', again.stdout)
        self.assert_same_files(files)
        self.assertEqual(self.services.orders(), orders)

    def test_an_agent_is_found_by_its_bare_name(self):
        self.installed()
        task = self.submit('hello')
        self.assertIn('answer to hello', json.dumps(self.request('/v1/tasks/' + task)))

    def test_an_update_waits_for_work_and_keeps_everything(self):
        self.installed()
        earlier, busy = self.submit('before'), self.submit('wait', 'running')
        definition = self.services.definition(RELAY).read_bytes()
        seen, second = [], []

        def release(shown):
            if 'Waiting for 1 running' in shown and not self.gate.exists():
                seen.append((self.running(), self.request('/v1/tasks/' + busy)['status']))
                second.extend(in_terminal([self.builds / 'this/agent-relay', verb], self.env).stdout
                              for verb in ('install', 'uninstall'))
                self.gate.touch()

        result = self.install('next', during=release)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(['another install or uninstall' in text for text in second], [True, True], second)
        self.assertEqual(seen, [(self.commit, 'running')])
        for text in (f'commit {self.commit[:12]} on port {self.port}', f'commit {NEXT[:12]}'):
            self.assertIn(text, result.stdout)
        self.assertEqual(self.running(), NEXT)
        self.assertEqual(self.request('/healthz', port=self.artifacts_port)['revision']['commit'], NEXT)
        self.assertEqual(self.history(), {earlier: 'completed', busy: 'completed'})
        self.assertEqual(self.services.definition(RELAY).read_bytes(), definition)
        for name in ('agent-relay', 'artifactd', 'README.txt'):
            self.assertEqual((self.package / name).read_bytes(), (self.builds / 'next' / name).read_bytes())
        for name in ('transaction.json', 'admission-barrier.json', 'acquisition-intent.json', 'candidate'):
            self.assertFalse((self.updates / name).exists(), name)
        self.submit('after')

    def test_a_program_that_is_not_the_new_relay_gives_way_to_the_earlier_one(self):
        self.installed()
        tasks = {self.submit('before'): 'completed'}
        (folder := self.root / 'other').mkdir()
        with_commit(BINARY, self.commit, OTHER, folder)
        files = self.files()
        for program, reason in (('/usr/bin/false', 'it did not answer'),
                                (folder / BINARY.name, f'its last answer came from commit {OTHER}')):
            with self.subTest(reason=reason):
                self.start_instead_of_next(program)
                result = self.install('next')
                self.assertNotEqual(result.returncode, 0, result.stdout)
                for text in ('the new relay was not installed', reason, 'the earlier relay was put back'):
                    self.assertIn(text, result.stdout)
                self.assertRegex(result.stdout, f'Running now: version .+, commit {self.commit[:12]}')
                self.assertEqual(self.running(), self.commit)
                self.assert_same_files(files)
                self.assertEqual(self.history(), tasks)
                tasks[self.submit('after')] = 'completed'
        self.start_instead_of_next(None)
        self.assertEqual(self.install('next').returncode, 0)
        self.assertEqual(self.running(), NEXT)

    def test_an_update_that_was_cut_off_is_repaired_by_the_next_run(self):
        self.installed()
        earlier = self.submit('before')
        update = self.updates / 'transaction.json'
        for build, commit, moment in (('next', NEXT, lambda args: update.exists()), ('this', self.commit, starts)):
            with self.subTest(build=build):
                self.services.kill_caller(signal.SIGKILL, at=moment)
                self.assertEqual(self.install(build).returncode, -signal.SIGKILL)
                self.log_in_again()
                result = self.install(build)
                self.assertEqual(result.returncode, 0, result.stdout)
                self.assertIn('An earlier update was interrupted', result.stdout)
                self.assertEqual(self.running(), commit)
                self.assertEqual(self.history()[earlier], 'completed')
                self.submit('after')

    def test_an_update_that_cannot_be_undone_says_so_and_the_next_run_repairs_it(self):
        self.installed()
        silent = type('Silent', (http.server.BaseHTTPRequestHandler,), {'log_message': lambda *args: None})
        others = []

        def take_the_port(args, caller):
            if starts(args) and not others:
                self.services.stop(RELAY)
                others.append(http.server.ThreadingHTTPServer(('127.0.0.1', self.port), silent))
                threading.Thread(target=others[0].serve_forever, daemon=True).start()

        self.services.before = take_the_port
        result = self.install('next')
        others[0].shutdown()
        others[0].server_close()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        for text in ('does not say which commit it runs', f'port {self.port} does not accept', 'run this command again'):
            self.assertIn(text, result.stdout)
        self.assertEqual(self.install('next').returncode, 0)
        self.assertEqual(self.running(), NEXT)
        self.submit('after')

    def test_only_the_owner_in_a_terminal_replaces_a_relay(self):
        self.installed()
        program = str(self.builds / 'next/agent-relay')

        def without_terminal():
            return subprocess.run([program, 'install'], env=self.env, stdin=subprocess.DEVNULL,
                                  capture_output=True, text=True, timeout=30)

        self.refused(without_terminal, 'typed yes in a terminal')
        self.refused(lambda: self.install('next', answer='y'), 'not confirmed')
        for name in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
            for verb in ('install', 'rollback', 'uninstall'):
                with self.subTest(name=name, verb=verb):
                    self.refused(lambda: in_terminal([program, verb], dict(self.env, **{name: 'x'})),
                                 'available only to the relay owner')
        self.assertEqual(self.running(), self.commit)

    def test_a_foreign_service_is_left_alone(self):
        self.installed()
        uninstall = [self.builds / 'next/agent-relay', 'uninstall']
        path = self.services.definition(RELAY)
        text = path.read_text()
        path.write_text(text + '\n')
        self.refused(lambda: self.install('next'), str(path), 'Put its earlier text back')
        self.refused(lambda: in_terminal(uninstall, self.env), str(path), 'Put its earlier text back')
        path.write_text(text)
        elsewhere = self.root / 'real-home' / path.name
        self.services.loaded_from[RELAY] = elsewhere
        self.refused(lambda: self.install('next'), f'comes from {elsewhere}, not from {path}')
        self.refused(lambda: in_terminal(uninstall, self.env), f'comes from {elsewhere}, not from {path}')
        self.assertEqual(self.running(), self.commit)

    def test_a_fresh_install_leaves_a_service_loaded_from_another_path_alone(self):
        self.register()
        elsewhere = self.root / 'real-home/definition'
        self.services.loaded_from[RELAY] = elsewhere
        self.refused(self.install, f'comes from {elsewhere}')

    def run_earlier_installation(self):
        self.register()
        self.package.parent.mkdir(parents=True)
        make_package(self.package, (self.builds / 'this/agent-relay').read_bytes(),
                     artifactd=with_commit(self.builds / 'this/artifactd', self.commit, UNNAMED, self.root),
                     **{'install-native-service.sh': b'script\n'})
        self.services.start(write_native(self.home, self.package / 'agent-relay', self.port,
                                         self.config / 'token', self.config / 'agents.json'))
        self.services.start(write_native_artifacts(self.home, self.package / 'artifactd', self.artifacts_port,
                                                   free_port()))
        self.wait(self.running)

    def test_a_relay_of_the_earlier_installer_is_replaced(self):
        self.run_earlier_installation()
        for name in ('AGENT_RELAY_PORT', 'AGENT_ARTIFACTS_PORT', 'AGENT_ARTIFACTS_CONTENT_PORT'):
            del self.env[name]
        result = self.install('next')
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(self.running(), NEXT)
        self.assertEqual(self.request('/healthz', port=self.artifacts_port)['revision']['commit'], NEXT)
        self.submit('found by its bare name')
        self.assertFalse((self.package / 'install-native-service.sh').exists())
        self.assertIn('Nothing was changed', self.install('next').stdout)
        self.updates = self.home / '.local/state/agent-relay-native-service/xdg/agent-relay/update'
        self.rolled_back(self.commit, artifacts_name_it=False)
        self.rolled_back(NEXT)

    def test_folders_behind_a_link_are_served(self):
        folder = shutil.move(self.home / '.local', self.root / 'elsewhere')
        (self.home / '.local').symlink_to(folder)
        self.run_earlier_installation()
        for build, text in (('next', 'Running tasks finish first'), ('next', 'Nothing was changed'), ('this', 'answers')):
            result = self.install(build)
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertIn(text, result.stdout)
            self.submit('hello')
        self.assertEqual(self.running(), self.commit)
        self.uninstall()
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn('completed', self.history().values())

    def test_a_relay_that_does_not_run_is_started_by_the_new_build(self):
        self.installed()
        earlier = self.submit('before')
        self.services.stop(RELAY)
        result = self.install('next')
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn('does not run now', result.stdout)
        self.assertEqual((self.running(), self.history()), (NEXT, {earlier: 'completed'}))
        self.rolled_back(self.commit)

    def test_rollback_brings_the_version_before_back_and_a_second_one_undoes_it(self):
        self.installed()
        before = self.submit('before')
        self.assertIn(f'commit {self.commit[:12]}. To go back to it, run: agent-relay rollback', self.install('next').stdout)
        after = self.submit('after')
        history = {before: 'completed', after: 'completed'}

        shown = self.rolled_back(self.commit)
        for text in (f'Running now: version', f'commit {NEXT[:12]} on port {self.port}', 'Goes back to: version',
                     f'commit {self.commit[:12]}, replaced on', 'Tasks, teams, agents, token and port stay'):
            self.assertIn(text, shown)
        self.assertEqual(self.history(), history)
        for name in ('agent-relay', 'artifactd', 'README.txt', 'SHA256SUMS'):
            self.assertEqual(*(sorted((folder / name).read_bytes().splitlines())
                               for folder in (self.package, self.builds / 'this')), name)

        undo = shown.split('To go back to it, run: ')[1].splitlines()[0]
        self.assertEqual(undo, f'{self.updates}/previous/package/agent-relay rollback')
        history[self.submit('wait', 'running')] = 'completed'
        result = in_terminal(undo.split(), self.env, during=lambda shown: 'Waiting for 1 running' in shown and self.gate.touch())
        self.assertEqual(result.returncode, 0, result.stdout)
        for text in ('Waiting for 1 running', 'To go back to it, run: agent-relay rollback\n'):
            self.assertIn(text, result.stdout)
        self.assertEqual((self.running(), self.history()), (NEXT, history))
        self.rolled_back(self.commit)

    def test_rollback_changes_nothing_when_no_version_is_kept_or_nobody_says_yes(self):
        self.refused(self.rollback, 'no relay service is installed')
        self.installed()
        self.refused(self.rollback, 'no earlier version is kept')
        self.assertEqual(self.install('next').returncode, 0)
        self.refused(lambda: self.rollback(answer='no'), 'not confirmed')
        self.assertEqual(self.running(), NEXT)
        self.uninstall()
        self.assertFalse((self.updates / 'previous').exists())
        self.assertEqual(self.install().returncode, 0)
        self.refused(self.rollback, 'no earlier version is kept')

    def reshape(self):
        self.installed()
        before = self.submit('before')
        result = self.install('reshaped')
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn('The stored data changes its shape', result.stdout)
        return {before: 'completed'}

    def test_rollback_across_a_data_change_brings_the_data_from_before_and_says_so(self):
        old = self.reshape()
        new = {**old, self.submit('after'): 'completed'}
        self.refused(lambda: self.rollback(answer='no'), 'not confirmed')
        shown = self.rolled_back(self.commit)
        for text in ('cannot read the data that is stored now', 'It is 0 minutes old', 'Work recorded since then is lost'):
            self.assertIn(text, shown)
        self.assertEqual(self.history(), old)
        old[self.submit('with the old version')] = 'completed'
        self.rolled_back(RESHAPED)
        self.assertEqual(self.history(), new)
        self.rolled_back(self.commit)
        self.assertEqual(self.history(), old)

    def test_work_that_only_a_rollback_kept_is_never_removed_without_a_word(self):
        old = self.reshape()
        new = {**old, self.submit('after'): 'completed'}
        self.rolled_back(self.commit)
        warning = ('This removes work', f'commit {RESHAPED[:12]}', 'To bring it back, answer no and run `agent-relay rollback`')
        self.refused(lambda: self.install('next', answer='no'), 'not confirmed', *warning)
        self.services.stop(RELAY)
        self.refused(lambda: self.install('next', answer='no'), 'not confirmed', *warning)
        self.services.start(RELAY)
        self.wait(self.running)

        self.assertIn('with the data that the last rollback set aside', self.uninstall().stdout)
        self.assertEqual(self.install().returncode, 0)
        self.assertEqual(self.history(), old)
        self.rolled_back(RESHAPED)
        self.assertEqual(self.history(), new)

        self.rolled_back(self.commit)
        shown = self.install('next')
        self.assertEqual(shown.returncode, 0, shown.stdout)
        self.assertIn('This removes work', shown.stdout)
        self.assertNotIn('This removes work', self.install('this', answer='no').stdout)
        self.assertEqual(self.history(), old)

    def comes_back_over(self, build, commit):
        old = self.reshape()
        new = {**old, self.submit('after'): 'completed'}
        self.rolled_back(self.commit)
        self.uninstall()
        shown = self.install(build)
        self.assertEqual(shown.returncode, 0, shown.stdout)
        self.assertIn('changes its shape, and no installed version is there', shown.stdout)
        self.assertEqual((self.running(), self.history()), (commit, old))
        for version, history in ((RESHAPED, new), (commit, old), (RESHAPED, new)):
            self.assertIn('The data that was set aside on', self.rolled_back(version))
            self.assertEqual(self.history(), history)

    def test_work_that_a_rollback_set_aside_comes_back_over_another_version_of_its_shape(self):
        self.comes_back_over('repaired', REPAIRED)

    def test_work_that_a_rollback_set_aside_comes_back_over_the_same_version(self):
        self.comes_back_over('reshaped', RESHAPED)

    def started_last(self, commit):
        start = self.state / 'app-schema.json'
        record = json.loads(start.read_text())
        write_private(start, json.dumps({**record, 'revision': {**record['revision'], 'commit': commit}}))

    def test_the_kept_version_has_the_name_of_its_program_and_not_of_the_last_one_that_ran(self):
        old = self.reshape()
        new = {**old, self.submit('after'): 'completed'}
        for other in (None, NEXT):
            with self.subTest(other):
                self.services.stop(RELAY)
                self.started_last(other)
                self.rolled_back(self.commit)
                self.assertEqual(self.history(), old)
                self.rolled_back(RESHAPED)
                self.assertEqual(self.history(), new)

    def test_a_version_that_names_no_commit_does_not_replace_the_one_that_is_kept(self):
        self.installed()
        self.assertEqual(self.install('next').returncode, 0)
        kept = (self.updates / 'previous/version.json').read_bytes()
        self.services.stop(RELAY)
        self.started_last(None)
        (self.updates / 'programs.json').unlink()
        shown = self.install()
        self.assertEqual(shown.returncode, 0, shown.stdout)
        self.assertIn('names no commit, so `agent-relay rollback` cannot bring it back', shown.stdout)
        self.assertEqual((self.updates / 'previous/version.json').read_bytes(), kept)

    def test_a_replacement_that_was_cut_off_before_the_start_is_started_by_the_next_run(self):
        self.reshape()
        self.services.stop(RELAY)
        self.services.kill_caller(signal.SIGKILL, at=lambda args: 'bootstrap' in args or 'restart' in args or 'start' in args)
        self.assertEqual(self.rollback().returncode, -signal.SIGKILL)
        repaired = self.rollback()
        self.assertEqual(repaired.returncode, 0, repaired.stdout)
        self.assertRegex(repaired.stdout, f'commit {self.running()[:12]} (runs )?on port')

    def test_a_newer_build_by_hand_does_not_change_the_data_of_the_installed_relay(self):
        self.installed()
        task = self.submit('before')
        self.services.stop(RELAY)
        refused = self.run_command('serve', program=self.builds / 'reshaped/agent-relay')
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn('`agent-relay install` saves a copy first', refused.stderr)
        self.services.start(RELAY)
        self.assertEqual(self.wait(self.running), self.commit)
        self.assertEqual(self.history(), {task: 'completed'})

    def test_a_rollback_that_fails_returns_to_the_version_that_ran_with_its_data(self):
        self.reshape()
        self.submit('after')
        history = self.history()
        kept = (self.updates / 'previous/version.json').read_bytes()
        for stopped in (False, True):
            with self.subTest(stopped=stopped):
                if stopped:
                    self.services.stop(RELAY)
                self.start_instead_of(self.commit, '/usr/bin/false')
                result = self.rollback()
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertEqual((self.wait(self.running), self.history()), (RESHAPED, history))
                self.assertEqual((self.updates / 'previous/version.json').read_bytes(), kept)
                self.start_instead_of(self.commit, None)
        self.rolled_back(self.commit)

    def test_a_version_that_stopped_working_can_be_left(self):
        old = self.reshape()
        new = {**old, self.submit('after'): 'completed'}
        self.services.stop(RELAY)
        self.assertIn('does not run now', self.rolled_back(self.commit))
        self.assertEqual(self.history(), old)
        self.assertEqual(list((self.state / 'replaced').glob('*/*')), [])
        self.rolled_back(RESHAPED)
        self.assertEqual(self.history(), new)

    def test_a_rollback_that_was_cut_off_is_repaired_by_the_next_run(self):
        old = self.reshape()
        new = {**old, self.submit('after'): 'completed'}
        for stopped in (False, True):
            for moment in (lambda args: 'bootstrap' in args or 'restart' in args, lambda args: 'bootout' in args or 'stop' in args):
                with self.subTest(stopped=stopped):
                    if stopped:
                        self.services.stop(RELAY)
                    self.services.kill_caller(signal.SIGKILL, at=moment)
                    self.assertEqual(self.rollback().returncode, -signal.SIGKILL)
                    self.log_in_again()
                    repaired = self.rollback()
                    self.assertEqual(repaired.returncode, 0, repaired.stdout)
                    self.assertEqual(self.history(), {self.commit: old, RESHAPED: new}[self.running()])
                    self.assertRegex(repaired.stdout, f'commit {self.running()[:12]} (runs )?on port')
                    if self.running() != self.commit:
                        self.rolled_back(self.commit)
                        self.assertEqual(self.history(), old)
                    self.rolled_back(RESHAPED)
                    self.assertEqual(self.history(), new)

    def test_an_older_build_is_not_installed_over_newer_data(self):
        self.reshape()
        self.refused(self.install, 'a newer version wrote the data', 'agent-relay rollback')
        self.assertEqual(self.running(), RESHAPED)

    def run_command(self, *args, program=None, **options):
        return subprocess.run([str(program or self.command), *args], env=self.env, capture_output=True, text=True,
                              timeout=60, **options)

    def ask_as_an_agent(self, calls=1):
        call = {'jsonrpc': '2.0', 'method': 'tools/call', 'params': {'name': 'list_sessions', 'arguments': {}}}
        with subprocess.Popen([str(self.command), 'mcp'], env=self.env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              text=True) as agent:
            for number in range(calls):
                agent.stdin.write(json.dumps({**call, 'id': number}) + '\n')
            agent.stdin.flush()
            answers = [json.loads(agent.stdout.readline())['result'] for _ in range(calls)]
            agent.stdin.close()
        answer = answers[0]
        self.assertEqual({bool(other.get('isError')) for other in answers}, {bool(answer.get('isError'))})
        return bool(answer.get('isError')), answer['content'][0]['text']

    def test_an_agent_waits_for_the_installed_relay_and_never_starts_another(self):
        self.installed()
        self.assertEqual(self.ask_as_an_agent()[0], False)
        states = {path.name for path in self.state.parent.iterdir()}
        self.services.stop(RELAY)
        starting = threading.Timer(2, self.services.start, [RELAY])
        starting.start()
        self.assertEqual(self.ask_as_an_agent()[0], False)
        starting.join()

        self.services.stop(RELAY)
        self.start_instead_of(self.commit, '/usr/bin/false')
        self.services.start(RELAY)
        with (self.state / 'relay.log').open('a') as log:
            log.write('Error: the disk is full\n')
        begun = time.monotonic()
        failed, text = self.ask_as_an_agent(calls=4)
        self.assertTrue(failed)
        self.assertLess(time.monotonic() - begun, 30, 'calls at the same time wait together')
        for part in (RELAY, f'127.0.0.1:{self.port}', '`agent-relay diagnose` shows the reason', 'second history'):
            self.assertIn(part, text)
        with self.assertRaises(OSError):
            self.running()
        self.assertEqual({path.name for path in self.state.parent.iterdir()}, states)
        shown = self.run_command('diagnose').stdout
        for part in (f'No relay answers on http://127.0.0.1:{self.port}', 'Error: the disk is full', 'agent-relay install'):
            self.assertIn(part, shown)
        self.start_instead_of(self.commit, None)
        self.assertEqual(in_terminal([self.command, 'install'], self.env).returncode, 0)
        self.assertEqual(self.ask_as_an_agent()[0], False)

    def test_diagnose_says_which_version_runs_and_which_one_rollback_brings_back(self):
        self.installed()
        shown = self.run_command('diagnose').stdout
        version = self.request('/healthz')['revision']['version']
        for part in (f'Relay version {version}, commit {self.commit[:12]} runs on http://127.0.0.1:{self.port} since ',
                     'No earlier version is kept', f'State: {self.state}\n', f'Log: {self.state}/relay.log\n'):
            self.assertIn(part, shown)
        self.assertEqual(self.install('next').returncode, 0)
        shown = self.run_command('diagnose').stdout
        self.assertIn(f'Relay version {version}, commit {NEXT[:12]} runs on', shown)
        self.assertIn(f'`agent-relay rollback` brings back version {version}, commit {self.commit[:12]}, replaced on ', shown)
        kept = json.loads(self.run_command('diagnose', '--json').stdout)['layers']['service']['rollback']
        self.assertEqual(kept['revision']['commit'], self.commit)
        self.env['AGENT_RELAY_PORT'] = str(other := free_port())
        shown = self.run_command('diagnose', program=self.builds / 'next/agent-relay').stdout
        self.assertIn(f'The relay service listens on port {self.port}, and this asks port {other}', shown)
        said = self.run_command('status', program=self.builds / 'next/agent-relay').stderr
        self.assertIn(f'The relay service listens on port {self.port}, and this asks port {other}', said)
        self.assertNotIn('agent-relay install', said)

    @contextlib.contextmanager
    def relay_by_hand(self, **env):
        path = f'{self.agent.parent}:' + self.env['PATH']
        relay = subprocess.Popen([str(self.builds / 'this/agent-relay'), 'serve'], env={**self.env, 'PATH': path, **env},
                                 stderr=subprocess.PIPE, text=True)
        try:
            self.wait(self.running)
            yield relay
        finally:
            relay.terminate()
            relay.said = relay.communicate()[1]

    def test_a_relay_started_by_hand_and_the_installed_one_keep_one_history(self):
        self.register()
        with self.relay_by_hand() as relay:
            history = {self.submit('by hand'): 'completed'}
        self.assertTrue((self.state / 'executions.sqlite3').is_file())
        self.assertIn(f'state folder: {self.state})\n', relay.said)
        self.assertEqual(self.install().returncode, 0)
        self.assertEqual(self.history(), history)
        program = self.builds / 'this/agent-relay'
        other = subprocess.run([str(program), 'serve'], env={**self.env, 'AGENT_RELAY_PORT': str(free_port())},
                               capture_output=True, text=True, timeout=30)
        self.assertNotEqual(other.returncode, 0)
        self.assertIn(f'another relay already uses the state folder {self.state}', other.stderr)

    def test_history_in_the_earlier_default_folder_is_used_by_hand_and_by_an_install(self):
        self.register()
        earlier = self.home / '.local/state/agent-relay-native'
        with self.relay_by_hand(AGENT_RELAY_STATE_DIR=str(earlier)):
            history = {self.submit('before'): 'completed'}
        with self.relay_by_hand() as relay:
            self.assertEqual(self.history(), history)
            history[self.submit('after')] = 'completed'
        self.assertIn(f'state folder: {earlier})\n', relay.said)
        self.assertFalse((self.state / 'executions.sqlite3').exists())
        offline = json.loads(self.run_command('inspect', 'tasks', '--json', program=self.builds / 'this/agent-relay').stdout)
        self.assertEqual({task['id'] for task in offline['tasks']}, {*history})
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn(f'State: {earlier}\n', result.stdout)
        self.assertEqual(self.history(), history)
        self.assertEqual(self.install('next').returncode, 0)
        self.updates = self.state / 'update'
        self.rolled_back(self.commit)
        self.assertEqual(self.history(), history)

    def test_a_relay_started_by_hand_leaves_the_data_of_a_python_relay_alone(self):
        self.register()
        write_python(self.home, self.port)
        refused = self.run_command('serve', program=self.builds / 'this/agent-relay')
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn('the Python relay', refused.stderr)
        self.assertFalse((self.state / 'executions.sqlite3').exists())

    def switched(self):
        self.register()
        package = self.root / 'dist'
        make_package(package, (self.builds / 'this/agent-relay').read_bytes())
        write_python(self.home, self.port, self.artifacts_port)
        self.services.start(PYTHON_ARTIFACTS)
        self.services.start(write_switched(self.home, package / 'agent-relay', self.port))
        self.wait(self.running)
        task = self.submit('before')
        return package, task

    def test_a_relay_that_was_switched_from_python_is_taken_over(self):
        package, task = self.switched()
        record = self.home / '.local/state/agent-relay-switch/record.json'
        self.start_instead_of_next('/usr/bin/false')
        kept = self.services.definition(SWITCHED).read_bytes()
        failed = self.install('next')
        self.assertNotEqual(failed.returncode, 0, failed.stdout)
        self.assertEqual((self.running(), self.services.definition(SWITCHED).read_bytes()), (self.commit, kept))
        self.assertTrue(record.exists() and self.services.definition(PYTHON).exists())
        self.assertFalse(self.services.definition(RELAY).exists() or self.package.exists())
        self.start_instead_of_next(None)

        result = self.install('next')
        self.assertEqual(result.returncode, 0, result.stdout)
        shutil.rmtree(package)
        self.assertEqual(self.running(), NEXT)
        self.assertEqual(self.request('/healthz', port=self.artifacts_port)['revision']['commit'], NEXT)
        self.assertEqual(self.history()[task], 'completed')
        self.assertEqual(set(self.services.running), {RELAY, ARTIFACTS})
        moved = Path(result.stdout.split('Replaced files were moved to ')[1].splitlines()[0])
        names = {self.services.definition(name).name for name in (PYTHON, PYTHON_ARTIFACTS, TIMER)}
        self.assertLessEqual(names | {'record.json'}, {path.name for path in moved.iterdir()})
        for path in (record, *map(self.services.definition, (PYTHON, PYTHON_ARTIFACTS, TIMER, SWITCHED))):
            self.assertFalse(path.exists(), path)
        self.assertIn('Nothing was changed', self.install('next').stdout)

    def test_a_python_relay_is_named_with_its_next_step(self):
        self.register()
        for name in write_python(self.home, self.port):
            self.services.start(name)
        self.wait(lambda: self.request('/v1/agents'))
        self.refused(self.install, ''.join(f'  {step}\n' for step in steps_from_python()))
        self.refused(lambda: in_terminal([self.builds / 'this/agent-relay', 'uninstall'], self.env), 'Python relay')

    def cut_off_uninstall(self, relay, at):
        self.services.kill_caller(
            signal.SIGKILL, lambda args: relay not in self.services.running and at in ' '.join(args))
        result = in_terminal([self.builds / 'this/agent-relay', 'uninstall'], self.env)
        self.assertEqual(result.returncode, -signal.SIGKILL, result.stdout)
        self.assertNotIn(relay, self.services.running)

    def uninstall(self):
        result = in_terminal([self.builds / 'this/agent-relay', 'uninstall'], self.env)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(self.services.running, {})
        for name in (RELAY, ARTIFACTS, SWITCHED, PYTHON, PYTHON_ARTIFACTS, TIMER):
            self.assertFalse(self.services.definition(name).exists(), name)
        self.assertFalse(self.command.exists() or self.package.exists())
        for kept in (self.config / 'token', self.config / 'agents.json'):
            self.assertTrue(kept.exists())
            self.assertIn(str(kept), result.stdout)
        return result

    def test_uninstall_keeps_the_data_and_a_new_install_finds_it(self):
        self.installed()
        task = self.submit('before')
        self.cut_off_uninstall(RELAY, at=ARTIFACTS)
        self.assertIn(str(self.state), self.uninstall().stdout)
        self.assertEqual(self.install().returncode, 0)
        self.assertEqual(self.history(), {task: 'completed'})

    def test_uninstall_of_a_switched_relay_needs_no_python(self):
        package, task = self.switched()
        (self.services.folder / 'python3').unlink()
        self.services.command('python3', f'#!/bin/sh\ntouch {self.root}/python-ran\n')
        self.cut_off_uninstall(SWITCHED, at=PYTHON_ARTIFACTS)
        result = self.uninstall()
        self.assertIn(f'Left the program this relay ran: {package}', result.stdout)
        self.assertFalse((self.root / 'python-ran').exists())
        self.assertEqual(self.install('next').returncode, 0)
        self.assertEqual(self.history()[task], 'completed')

    def test_uninstall_does_not_cut_off_work_that_it_cannot_ask_about(self):
        self.installed()
        busy = self.submit('wait', 'running')
        relay = self.services.running[RELAY]
        relay.send_signal(signal.SIGSTOP)
        self.addCleanup(relay.send_signal, signal.SIGCONT)
        self.refused(lambda: in_terminal([self.builds / 'this/agent-relay', 'uninstall'], self.env),
                     f'does not answer on port {self.port}', 'Nothing was changed')
        relay.send_signal(signal.SIGCONT)
        self.gate.touch()
        self.wait(lambda: self.request('/v1/tasks/' + busy)['status'] == 'completed')

    def test_the_fakes_must_be_in_place(self):
        (self.services.folder / 'launchctl').unlink()
        with self.assertRaisesRegex(AssertionError, 'launchctl is not the fake one'):
            self.services.environment()


if __name__ == '__main__':
    unittest.main()
