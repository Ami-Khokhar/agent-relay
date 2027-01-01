import contextlib
import json
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.error
import urllib.request

from earlier_installers import write_native, write_native_artifacts, write_python
from fake_services import Services, in_terminal
from helper import BINARY, ROOT, artifactd_binary, free_port
from native_update import make_package, probe_revision, write_private

NEXT = 'b' * 40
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
        self.state = self.home / '.local/state/agent-relay-native-service'
        self.gate = self.root / 'gate'
        self.agent = self.home / '.local/bin/fixture-agent'
        self.agent.parent.mkdir(parents=True)
        self.agent.write_text(
            f'#!/bin/sh\ncase "$1" in wait) while [ ! -e {self.gate} ]; do sleep 0.05; done;; esac\necho "answer to $1"\n')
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
        seen = []

        def release(shown):
            if 'Waiting for 1 running' in shown and not self.gate.exists():
                seen.append((self.running(), self.request('/v1/tasks/' + busy)['status']))
                self.gate.touch()

        result = self.install('next', during=release)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(seen, [(self.commit, 'running')])
        for text in (f'commit {self.commit[:12]} on port {self.port}', f'commit {NEXT[:12]}'):
            self.assertIn(text, result.stdout)
        self.assertEqual(self.running(), NEXT)
        self.assertEqual(self.request('/healthz', port=self.artifacts_port)['revision']['commit'], NEXT)
        self.assertEqual(self.history(), {earlier: 'completed', busy: 'completed'})
        self.assertEqual(self.services.definition(RELAY).read_bytes(), definition)
        for name in ('agent-relay', 'artifactd', 'README.txt'):
            self.assertEqual((self.package / name).read_bytes(), (self.builds / 'next' / name).read_bytes())
        update = self.state / 'xdg/agent-relay/update'
        for name in ('transaction.json', 'admission-barrier.json', 'acquisition-intent.json', 'candidate'):
            self.assertFalse((update / name).exists(), name)
        self.submit('after')

    def test_a_program_that_does_not_start_gives_way_to_the_earlier_one(self):
        self.installed()
        earlier = self.submit('before')
        self.services.refuses = lambda program: NEXT.encode() in Path(program).read_bytes()
        files = self.files()
        result = self.install('next')
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('the new relay was not installed', result.stdout)
        self.assertIn(f'Running now: commit {self.commit[:12]}', result.stdout)
        self.assertEqual(self.running(), self.commit)
        self.assert_same_files(files)
        self.assertEqual(self.history(), {earlier: 'completed'})
        self.submit('after')
        self.services.refuses = None
        self.assertEqual(self.install('next').returncode, 0)
        self.assertEqual(self.running(), NEXT)

    def test_an_update_that_was_cut_off_is_repaired_by_the_next_run(self):
        self.installed()
        earlier = self.submit('before')
        self.services.kill_caller = signal.SIGKILL
        self.assertEqual(self.install('next').returncode, -signal.SIGKILL)
        result = self.install('next')
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn('An earlier update was interrupted', result.stdout)
        self.assertEqual(self.running(), NEXT)
        self.assertEqual(self.history(), {earlier: 'completed'})

    def test_only_the_owner_in_a_terminal_replaces_a_relay(self):
        self.installed()
        program = str(self.builds / 'next/agent-relay')

        def without_terminal():
            return subprocess.run([program, 'install'], env=self.env, stdin=subprocess.DEVNULL,
                                  capture_output=True, text=True, timeout=30)

        self.refused(without_terminal, 'typed yes in a terminal')
        self.refused(lambda: self.install('next', answer='y'), 'not confirmed')
        for name in ('AGENT_RELAY_WORKER_TOKEN', 'AGENT_RELAY_TEAM_TOKEN', 'AGENT_RELAY_PARENT_TASK_ID'):
            for verb in ('install', 'uninstall'):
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
        self.refused(lambda: self.install('next'), str(path))
        self.refused(lambda: in_terminal(uninstall, self.env), str(path))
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

    def test_a_relay_of_the_earlier_installer_is_replaced(self):
        self.register()
        self.package.parent.mkdir(parents=True)
        make_package(self.package, (self.builds / 'this/agent-relay').read_bytes(),
                     artifactd=(self.builds / 'this/artifactd').read_bytes(), **{'install-native-service.sh': b'script\n'})
        self.services.start(write_native(self.home, self.package / 'agent-relay', self.port,
                                         self.config / 'token', self.config / 'agents.json'))
        self.services.start(write_native_artifacts(self.home, self.package / 'artifactd', self.artifacts_port,
                                                   free_port()))
        self.wait(self.running)
        for name in ('AGENT_RELAY_PORT', 'AGENT_ARTIFACTS_PORT', 'AGENT_ARTIFACTS_CONTENT_PORT'):
            del self.env[name]
        result = self.install('next')
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(self.running(), NEXT)
        self.assertEqual(self.request('/healthz', port=self.artifacts_port)['revision']['commit'], NEXT)
        self.submit('found by its bare name')
        self.assertFalse((self.package / 'install-native-service.sh').exists())
        self.assertIn('Nothing was changed', self.install('next').stdout)

    def test_a_relay_that_does_not_run_is_started_by_the_new_build(self):
        self.installed()
        earlier = self.submit('before')
        self.services.stop(RELAY)
        result = self.install('next')
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn('does not run now', result.stdout)
        self.assertEqual((self.running(), self.history()), (NEXT, {earlier: 'completed'}))

    def switched(self):
        self.register()
        package = self.root / 'dist'
        make_package(package, (self.builds / 'this/agent-relay').read_bytes())
        shutil.copy2(ROOT / 'scripts/install-native-service.sh', package)
        registry = self.config / 'agents.json'
        write_private(registry, registry.read_text().replace(self.agent.name, str(self.agent)))
        for name in write_python(self.home, self.port, self.artifacts_port):
            self.services.start(name)
        self.wait(lambda: 'schema' not in self.request('/healthz'))
        task = self.submit('before the switch')
        done = subprocess.run([str(package / 'install-native-service.sh'), 'switch'], env=self.env,
                              capture_output=True, text=True, timeout=90)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn(SWITCHED, self.services.running)
        return package, task

    def test_a_relay_that_was_switched_from_python_is_taken_over(self):
        package, task = self.switched()
        record = self.home / '.local/state/agent-relay-switch/record.json'
        self.services.refuses = lambda program: NEXT.encode() in Path(program).read_bytes()
        kept = self.services.definition(SWITCHED).read_bytes()
        failed = self.install('next')
        self.assertNotEqual(failed.returncode, 0, failed.stdout)
        self.assertEqual((self.running(), self.services.definition(SWITCHED).read_bytes()), (self.commit, kept))
        self.assertTrue(record.exists() and self.services.definition(PYTHON).exists())
        self.assertFalse(self.services.definition(RELAY).exists() or self.package.exists())
        self.services.refuses = None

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
        self.refused(self.install, 'git checkout 3947264c', './install-native-service.sh switch')
        self.refused(lambda: in_terminal([self.builds / 'this/agent-relay', 'uninstall'], self.env), 'Python relay')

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
        self.assertIn(str(self.state), self.uninstall().stdout)
        self.assertEqual(self.install().returncode, 0)
        self.assertEqual(self.history(), {task: 'completed'})

    def test_uninstall_of_a_switched_relay_needs_no_python(self):
        package, task = self.switched()
        (self.services.folder / 'python3').unlink()
        self.services.command('python3', f'#!/bin/sh\ntouch {self.root}/python-ran\n')
        result = self.uninstall()
        self.assertIn(f'Left the program this relay ran: {package}', result.stdout)
        self.assertFalse((self.root / 'python-ran').exists())
        self.assertEqual(self.install('next').returncode, 0)
        self.assertEqual(self.history()[task], 'completed')

    def test_the_fakes_must_be_in_place(self):
        (self.services.folder / 'launchctl').unlink()
        with self.assertRaisesRegex(AssertionError, 'launchctl is not the fake one'):
            self.services.environment()


if __name__ == '__main__':
    unittest.main()
