import contextlib
import importlib.util
import io
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest
import unittest.mock

from helper import ROOT

VERIFY = ROOT / 'scripts/verify.py'
RUNNER = ROOT / 'scripts/ci_tests.py'
RECORDING_TOOL = '#!/bin/sh\necho "${0##*/} $*" >> "$RECORD"\n[ "${0##*/}" != "$FAILS" ]\n'


def load_verify():
    spec = importlib.util.spec_from_file_location('verify_under_test', VERIFY)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class Checks(unittest.TestCase):
    def verify(self, *args, fails='', tools=('cargo', 'node')):
        with tempfile.TemporaryDirectory() as folder:
            record = Path(folder) / 'record'
            record.touch()
            for tool in tools:
                (Path(folder) / tool).write_text(RECORDING_TOOL)
                (Path(folder) / tool).chmod(0o755)
            env = {**os.environ, 'PATH': f'{folder}:/usr/bin:/bin', 'RECORD': str(record), 'FAILS': fails}
            done = subprocess.run([sys.executable, str(VERIFY), *args], cwd=folder, env=env, capture_output=True,
                                  text=True, timeout=60)
            return done, record.read_text().splitlines()

    def test_fast_checks_documents_and_pages_and_says_what_it_left_out(self):
        done, ran = self.verify('fast')
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertEqual([line.split()[:2] for line in ran], [['node', '--test']])
        self.assertIn('rust/tests/overlay.test.cjs', ran[0])
        self.assertIn('rust/relay/tests/console-trace.test.cjs', ran[0])
        self.assertIn('Did not run: artifactd, relay.', done.stdout)

    def test_a_failure_is_named_and_the_other_checks_still_run(self):
        done, ran = self.verify('fast', 'artifactd', 'relay', fails='cargo')
        self.assertEqual(done.returncode, 1)
        self.assertEqual([line.split()[0] for line in ran], ['node', 'cargo', 'cargo'])
        self.assertIn('passed fast', done.stdout)
        self.assertIn('FAILED cargo test --locked --manifest-path rust/Cargo.toml', done.stdout)
        self.assertIn('FAILED cargo test --locked --manifest-path rust/relay/Cargo.toml', done.stdout)
        self.assertNotIn('Did not run', done.stdout)

    def test_a_missing_tool_is_reported_and_never_counted_as_checked(self):
        done, _ = self.verify('fast', tools=())
        self.assertIn('not checked: node --test', done.stdout)
        done, _ = self.verify('artifactd', tools=())
        self.assertEqual(done.returncode, 1)
        self.assertIn('cargo is not installed', done.stdout)

    def test_the_checks_see_no_settings_of_a_relay_and_no_link_in_their_temporary_folder(self):
        with tempfile.TemporaryDirectory() as folder:
            real, link = Path(folder).resolve() / 'real', Path(folder) / 'link'
            real.mkdir()
            link.symlink_to(real)
            node = Path(folder) / 'node'
            node.write_text('#!/bin/sh\necho "seen $TMPDIR ${AGENT_RELAY_URL-none} ${A2A_RELAY_TOKEN-none}"\n')
            node.chmod(0o755)
            env = {**os.environ, 'PATH': f'{folder}:/usr/bin:/bin', 'TMPDIR': str(link), 'AGENT_RELAY_URL': 'http://x',
                   'A2A_RELAY_TOKEN': 'x'}
            done = subprocess.run([sys.executable, str(VERIFY), 'fast'], env=env, capture_output=True, text=True, timeout=60)
            self.assertRegex(done.stdout, rf'seen {re.escape(str(real))}/\w+ none none\n')

    def test_a_test_that_leaves_a_file_behind_fails_its_check(self):
        with tempfile.TemporaryDirectory() as folder:
            cargo = Path(folder) / 'cargo'
            cargo.write_text('#!/bin/sh\ntouch "$TMPDIR/forgotten"\n')
            cargo.chmod(0o755)
            env = {**os.environ, 'PATH': f'{folder}:/usr/bin:/bin', 'TMPDIR': folder}
            done = subprocess.run([sys.executable, str(VERIFY), 'artifactd'], env=env, capture_output=True, text=True, timeout=60)
            self.assertEqual(done.returncode, 1)
            self.assertIn('left these behind in its temporary folder: forgotten', done.stdout)
            self.assertEqual(os.listdir(folder), ['cargo'])

    def test_an_unknown_check_is_refused_and_names_the_way_to_one_test(self):
        for args in (('typo',), ('src/teams.py',), ('fast', '--changed', 'rust/src/main.rs'), ('--changed',)):
            with self.subTest(args=args):
                done, ran = self.verify(*args)
                self.assertEqual((done.returncode, ran), (2, []), done.stdout)
        self.assertIn('python3 scripts/ci_tests.py FILE -k TEXT', self.verify('typo')[0].stderr)

    def test_changed_paths_name_the_checks_that_they_need(self):
        both = 'fast artifactd relay'
        for paths, needed in ((['GLOSSARY.md'], 'fast'), (['docs/decisions.md', '../elsewhere'], 'fast'), (['docs/what-relay-offers.txt'], 'fast relay'),
                              (['rust/relay/src/mcp/mod.rs'], 'fast relay'), (['rust/relay/tests/helper.py'], 'fast relay'),
                              (['rust/relay/build.rs'], 'fast relay'), (['rust/src/web/view.html'], both), (['rust/Cargo.lock'], both),
                              (['rust/build_revision.rs'], both), (['rust/development_build.rs'], both),
                              (['.github/workflows/agent-checks.yml'], both)):
            with self.subTest(paths=paths):
                done, ran = self.verify('--changed', *paths)
                self.assertEqual((done.stdout.strip(), ran), (needed, []), done.stderr)

    def test_every_file_that_a_relay_test_reads_needs_the_relay_check(self):
        read = {path for test in (ROOT / 'rust/relay/tests').glob('*.py')
                for path in re.findall(r"""ROOT / ['"]([\w./-]+)""", test.read_text())} - {'docs'}
        self.assertLessEqual({'README.md', 'rust/Cargo.toml', 'skills', 'src/server.py'}, read)
        self.assertEqual([path for path in sorted(read) if 'relay' not in load_verify().checks_for(path)], [])

    def test_every_file_compiled_into_the_relay_needs_the_relay_check(self):
        build = (ROOT / 'rust/relay/build.rs').read_text()
        compiled = re.findall(r'"(.+)"', build.split('&[')[1])
        self.assertIn('skills/agent-relay', compiled)
        for path in compiled:
            with self.subTest(path=path):
                self.assertIn('relay', load_verify().checks_for(path + '/file' if (ROOT / path).is_dir() else path))


class Documents(unittest.TestCase):
    def problems(self, **documents):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / 'rust/relay/src/messages').mkdir(parents=True)
            (root / 'rust/relay/src/service.rs').touch()
            (root / 'rust/relay/src/messages/delivery.rs').write_text('pub(crate) fn claim(id: &str) -> [&str; 2] { ["queue_full", "unknown_task"] }\n')
            places = {'AGENTS': 'AGENTS.md', 'skill': '.agents/skills/check-it/SKILL.md', 'decision': 'docs/decisions/keep-it.md',
                      'replaced': 'docs/decisions/superseded/keep-it.md'}
            for name, text in {'AGENTS': 'ok\n', **documents}.items():
                path = root / places[name]
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text)
            return load_verify().check_docs(root)

    def test_a_missing_file_a_missing_link_and_a_missing_function_are_named_with_their_document(self):
        self.assertEqual(self.problems(skill='Read `rust/relay/src/messages/delivery.rs` and `service.rs`.\n'
                                             '- `rust/relay/src/messages/delivery.rs`: `claim`, `a value`\n'), [])
        self.assertEqual(self.problems(AGENTS='See [gone](docs/gone.md), [out](../out.md) and `rust/relay/src/gone.rs`.\n'), [
            'AGENTS.md: missing link target docs/gone.md', 'AGENTS.md: link escapes the repository: ../out.md',
            'AGENTS.md: missing path rust/relay/src/gone.rs'])
        self.assertEqual(self.problems(skill='```sh\ngit log -- rust/relay/src/gone.rs\n```\n'), ['.agents/skills/check-it/SKILL.md: missing path rust/relay/src/gone.rs'])
        self.assertEqual(self.problems(skill='```sh\ngit status\n```\nThen read `rust/relay/src/gone.rs` and not rust/relay/src/prose.rs.\n'), [
            '.agents/skills/check-it/SKILL.md: missing path rust/relay/src/gone.rs'])
        for listed in ('- `rust/relay/src/messages/delivery.rs`: `claim`, `renamed`\n', '| `rust/relay/src/messages/delivery.rs` | `renamed` |\n'):
            self.assertEqual(self.problems(skill=listed), [
                '.agents/skills/check-it/SKILL.md: no function renamed in rust/relay/src/messages/delivery.rs'])

    def test_a_decision_names_code_that_exists_until_another_one_replaces_it(self):
        named = '# Keep it\n\n- Status: accepted\n- Code: `rust/relay/src/%s`\n'
        self.assertEqual(self.problems(decision=named % 'messages/', replaced=named % 'gone.rs'), [])
        self.assertEqual(self.problems(decision=named % 'gone.rs'), ['docs/decisions/keep-it.md: missing path rust/relay/src/gone.rs'])
        for text in ('The updater (src/gone.py) did this.\n', 'Only `src/gone.py` did this.\n', '- Code: `src/gone.py`\n\nRead src/gone.py.\n'):
            self.assertEqual(self.problems(decision=text, replaced=text), ['docs/decisions/keep-it.md: missing path src/gone.py'])

    def test_an_error_code_or_a_setting_that_no_program_knows_is_named(self):
        text = 'A full store answers `429 queue_full`.\n\n| Status | `error` |\n| --- | --- |\n| 404 | `unknown_task`, `{}` |\n'
        self.assertEqual(self.problems(AGENTS=text.format('queue_full')), [])
        self.assertEqual(self.problems(AGENTS=text.format('task_gone')), ['AGENTS.md: no program answers task_gone'])
        self.assertEqual(self.problems(AGENTS='Raise `A2A_RELAY_MAX_ROOMS`.\n'), ['AGENTS.md: no program reads A2A_RELAY_MAX_ROOMS'])


class Offers(unittest.TestCase):
    YES = 'https://github.com/Ami-Khokhar/agent-relay/issues/7#issuecomment-1'

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root, self.verify = Path(folder.name), load_verify()
        self.git('init', '-q', '-b', 'main')

    def git(self, *args):
        subprocess.run(['git', '-c', 'user.name=x', '-c', 'user.email=x@example.com', *args], cwd=self.root, check=True, capture_output=True)

    def offers(self, *lines):
        path = self.root / self.verify.OFFERS
        path.parent.mkdir(exist_ok=True)
        path.write_text('\n'.join(lines) + '\n')
        self.git('add', '.')
        self.git('commit', '-q', '--allow-empty', '-m', 'x')

    def on_main(self, *lines):
        self.git('checkout', '-q', '-B', 'main')
        self.offers(*lines)
        self.git('update-ref', 'refs/remotes/origin/main', 'HEAD')
        self.git('checkout', '-q', '-B', 'work')

    def taken(self):
        before = self.verify.offers_on_main(self.root)
        self.assertIsNotNone(before)
        return ' '.join(self.verify.check_offers(self.root, before))

    def test_what_main_offers_goes_only_with_a_link_to_the_yes_of_the_owner(self):
        self.on_main('command agent-relay ask', 'tool of worker: wait_task')
        self.offers('tool of owner: new_tool', 'tool of worker: wait_task', 'command agent-relay ask')
        self.assertEqual(self.taken(), '')
        self.offers('command agent-relay ask')
        example = re.search('gone .*', self.taken())[0]
        gone = 'gone tool of worker: wait_task '
        for record in ((), (example,), (gone.strip(),), (gone + 'yes#1',), (gone + self.YES.split('#')[0],), (gone + self.YES.split('#')[0] + '#design',),
                       (gone + self.YES.replace('agent-relay', 'another'),), (gone.replace('worker', 'owner') + self.YES,)):
            with self.subTest(record=record):
                self.offers('command agent-relay ask', *record)
                self.assertIn('takes it away:\n  tool of worker: wait_task\nAsk the owner', self.taken())
        self.offers('command agent-relay ask', gone + self.YES)
        self.assertEqual(self.taken(), '')
        (self.root / self.verify.OFFERS).unlink()
        self.assertIn('command agent-relay ask\n  tool of worker: wait_task', self.taken())

    def test_an_old_yes_does_not_count_again(self):
        old = 'gone tool of worker: wait_task ' + self.YES
        self.on_main('tool of worker: wait_task', old)
        self.offers(old)
        self.assertIn('takes it away:\n  tool of worker: wait_task', self.taken())
        self.offers(old, old.replace('comment-1', 'comment-2'))
        self.assertEqual(self.taken(), '')
        self.offers('tool of worker: wait_task')
        self.assertEqual(self.taken(), '')

    def test_a_branch_behind_main_takes_nothing_away(self):
        self.on_main('command agent-relay ask')
        self.git('checkout', '-q', 'main')
        self.offers('command agent-relay ask', 'command agent-relay new')
        self.git('update-ref', 'refs/remotes/origin/main', 'HEAD')
        self.git('checkout', '-q', 'work')
        self.assertEqual(self.taken(), '')

    def test_a_merge_is_compared_with_main_and_a_checkout_without_main_says_so(self):
        self.assertIsNone(self.verify.offers_on_main(self.root))
        self.offers('command agent-relay ask')
        self.git('checkout', '-q', '-b', 'work')
        self.offers()
        self.offers()
        self.assertIsNone(self.verify.offers_on_main(self.root))
        self.git('checkout', '-q', 'main')
        self.git('commit', '-q', '--allow-empty', '-m', 'main goes on')
        self.git('merge', '-q', '--no-ff', '-m', 'merge', 'work')
        self.assertIn('takes it away:\n  command agent-relay ask', self.taken())
        self.git('update-ref', 'refs/remotes/origin/main', 'HEAD')
        self.assertIn('takes it away:\n  command agent-relay ask', self.taken())
        with unittest.mock.patch.dict(os.environ, PATH=str(self.root)):
            self.assertIsNone(self.verify.offers_on_main(self.root))

    def test_the_fast_check_stops_for_it_and_names_a_comparison_that_it_could_not_make(self):
        self.verify.ROOT, self.verify.commands = self.root, lambda check: []
        self.assertEqual(self.verify.run('fast'), ([], ['what this branch takes away: found no docs/what-relay-offers.txt on main']))
        self.on_main('command agent-relay ask')
        self.assertEqual(self.verify.run('fast'), ([], []))
        self.offers()
        with contextlib.redirect_stderr(io.StringIO()) as said:
            problems, _ = self.verify.run('fast')
        self.assertEqual(len(problems), 1)
        self.assertIn('takes it away:\n  command agent-relay ask', said.getvalue())

    def test_the_list_holds_each_address_that_a_guide_names(self):
        (self.root / 'docs/decisions').mkdir(parents=True)
        (self.root / 'docs/decisions/old.md').write_text('`POST /v1/of-the-past`\n')
        (self.root / 'docs/guide.md').write_text('`GET /v1/teams/{id}/inbox?unread=1`, `POST /v1/teams/:id` and `DELETE /v1/tasks/TASK_ID`\n')
        self.offers('address DELETE /v1/tasks/x', 'address GET /v1/teams/x/inbox', 'address POST /v1/not-in-a-guide', 'address POST /v1/teams/x')
        self.assertEqual(self.verify.check_offers(self.root, ''), [])
        self.offers('address DELETE /v1/tasks/x', 'address POST /v1/teams/x/inbox')
        problem, = self.verify.check_offers(self.root, '')
        self.assertTrue(problem.endswith('so add it:\n  address GET /v1/teams/x/inbox\n  address POST /v1/teams/x'), problem)


class Commands(unittest.TestCase):
    def problems(self, place, command):
        files = {'rust/relay/src/releases/mod.rs': 'mod swap;\n', 'rust/relay/src/releases/swap.rs': '#[test]\nfn swaps() {}\n',
                 'rust/relay/src/setup.rs': 'fn run() {}\n', 'rust/relay/tests/helper.py': 'def free_port(): pass\n',
                 'rust/relay/tests/projects.py': 'class Projects:\n    def test_the_owner_moves_a_folder(self): pass\n',
                 'rust/relay/tests/status.py': 'class Status:\n    def test_it_is_short(self): pass\n', place: command}
        with tempfile.TemporaryDirectory() as folder:
            for name, text in files.items():
                path = Path(folder) / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text)
            return load_verify().check_commands(Path(folder))

    def test_a_command_for_rust_tests_names_a_module_that_has_some(self):
        for place, command in (('.github/workflows/checks.yml', '      - run: %s\n'), ('AGENTS.md', 'Run `%s`.\n'), ('docs/guide.md', '```sh\n%s\n```\n')):
            command %= 'cargo test --locked --manifest-path rust/relay/Cargo.toml %s'
            for name in ('', '--bin agent-relay', 'releases::swap', 'releases::', '<substring>', '--bin agent-relay \\\n  swap:: -- --list'):
                with self.subTest(place=place, name=name):
                    self.assertEqual(self.problems(place, command % name), [])
            for name in ('release_swap', 'releases::gone', 'setup::'):
                with self.subTest(place=place, name=name):
                    self.assertEqual(self.problems(place, command % name), [f'{place}: no module with a test is named {name}'])

    def test_a_command_for_python_tests_names_a_file_and_a_test_that_exist(self):
        command = '```sh\npython3 scripts/ci_tests.py %s   # one file, one name\n```\n'
        for args in ('', 'projects', '--jobs 2 projects status', 'projects -k moves', '-k moves', '<file> -k <substring>'):
            with self.subTest(args=args):
                self.assertEqual(self.problems('AGENTS.md', command % args), [])
        for args, reason in (('projects -k moved', 'no test in projects has moved in its name'),
                             ('status -k moves', 'no test in status has moves in its name'),
                             ('-k moved', 'no test in any file has moved in its name'),
                             ('projects gone', 'no test file is named gone'), ('helper projects', 'no test file is named helper')):
            with self.subTest(args=args):
                self.assertEqual(self.problems('AGENTS.md', command % args), [f'AGENTS.md: {reason}'])


class RelayTests(unittest.TestCase):
    def run_tests(self, *args, relay='any file', cargo=None, seconds=None, **files):
        with tempfile.TemporaryDirectory() as folder:
            script, tests = Path(folder) / 'scripts/ci_tests.py', Path(folder) / 'rust/relay/tests'
            script.parent.mkdir()
            tests.mkdir(parents=True)
            limit = re.search('SECONDS_FOR_A_TEST = .+', RUNNER.read_text())[0]
            script.write_text(RUNNER.read_text().replace(limit, f'SECONDS_FOR_A_TEST = {seconds}') if seconds else RUNNER.read_text())
            (tests / 'helper.py').write_text('from pathlib import Path\nBINARY = Path(__file__).parent / "relay"\n')
            (tests / 'relay').write_text(relay)
            for name, body in files.items():
                (tests / f'{name}.py').write_text(
                    f'import unittest\nclass Check(unittest.TestCase):\n    def test_{name}(self):\n        {body}\n')
            env = {name: value for name, value in os.environ.items() if name != 'AGENT_RELAY_NATIVE_BIN'}
            (Path(folder) / 'cargo').write_text(f'#!/bin/sh\n{cargo or "exit 0"}\n')
            (Path(folder) / 'cargo').chmod(0o755)
            env['PATH'] = f'{folder}:{env["PATH"]}'
            done = subprocess.run([sys.executable, str(script), '--jobs', '2', *args], capture_output=True, text=True,
                                  timeout=60, env={**env, 'RELAY': str(tests / 'relay')})
            return done.returncode, done.stdout + done.stderr

    def test_every_file_runs_and_a_failure_is_shown_and_fails_the_run(self):
        code, shown = self.run_tests(first='pass', second='pass')
        self.assertEqual(code, 0, shown)
        self.assertIn('2 tests in', shown)
        code, shown = self.run_tests(first='pass', second="self.fail('intentional')")
        self.assertEqual(code, 1)
        self.assertIn('AssertionError: intentional', shown)
        self.assertIn('FAILED second.Check.test_second', shown)

    def test_a_file_or_a_name_without_a_test_that_runs_fails_the_run(self):
        for files, args, reason in (({'first': 'pass', 'hidden': 'pass\ndel Check'}, (), 'no test ran for: hidden'),
                                    ({'first': 'pass'}, ('absent',), 'no such test file: absent'),
                                    ({'first': 'pass'}, ('-k', 'absent'), 'no test ran for: absent'),
                                    ({'first': "self.skipTest('not here')"}, (), '0 tests in')):
            with self.subTest(reason=reason):
                code, shown = self.run_tests(*args, **files)
                self.assertNotEqual(code, 0)
                self.assertIn(reason, shown)

    def test_the_relay_is_built_first_and_no_test_runs_against_an_old_one(self):
        reads_it = "self.assertEqual(__import__('helper').BINARY.read_text(), 'new\\n')"
        code, shown = self.run_tests(relay='old', cargo='echo new > "$RELAY"', first=reads_it)
        self.assertEqual(code, 0, shown)
        code, shown = self.run_tests(relay='old', cargo='echo "error: broken source"; exit 101', first='pass')
        self.assertEqual(code, 2)
        self.assertIn('error: broken source', shown)
        self.assertIn('no test ran', shown)
        code, shown = self.run_tests('--binary', __file__, cargo='echo built', first='pass')
        self.assertEqual((code, 'built' in shown), (0, False), shown)

    def test_a_test_that_ends_its_process_or_hangs_is_named(self):
        for body, seconds in (("__import__('os')._exit(3)", None), ("__import__('time').sleep(50)", 1)):
            with self.subTest(body=body):
                code, shown = self.run_tests(seconds=seconds, first='pass', second=body)
                self.assertEqual(code, 1)
                self.assertIn('a test process ended early', shown)
                self.assertIn('FAILED second.Check.test_second', shown)


class DeliveryModel(unittest.TestCase):
    def run_script(self, *args, jar=True, java_exit=0):
        script = ROOT / '.agents/skills/verify-message-delivery/scripts/tlc.sh'
        with tempfile.TemporaryDirectory() as folder:
            java = Path(folder) / 'bin/java'
            java.parent.mkdir()
            java.write_text(f'#!/bin/sh\necho "$@"\nexit {java_exit}\n')
            java.chmod(0o755)
            tools = Path(folder) / 'tla2tools.jar'
            if jar:
                tools.touch()
            return subprocess.run(['/bin/sh', str(script), *args], capture_output=True, text=True, timeout=10,
                                  env={**os.environ, 'JAVA_HOME': folder, 'TLA2TOOLS_JAR': str(tools)})

    def test_an_unknown_flag_is_refused(self):
        result = self.run_script('--no-such-variant')
        self.assertEqual((result.returncode, result.stdout), (2, ''))
        self.assertIn('usage:', result.stderr)

    def test_a_missing_checker_names_the_install_step(self):
        result = self.run_script(jar=False)
        self.assertEqual(result.returncode, 2)
        self.assertIn('install-tools.sh', result.stderr)

    def test_a_violation_keeps_the_checker_exit_code(self):
        result = self.run_script('--broken-expiry', java_exit=12)
        self.assertEqual(result.returncode, 12)
        self.assertIn('MessageDeliveryBrokenExpiry.cfg', result.stdout)


if __name__ == '__main__':
    unittest.main()
