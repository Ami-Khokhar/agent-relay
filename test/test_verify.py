"""Exercise the agent entry point from outside the checkout."""
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


class VerifyTests(unittest.TestCase):
    def verify(self, *args):
        script = Path(__file__).resolve().parents[1] / "scripts" / "verify.py"
        with tempfile.TemporaryDirectory() as cwd:
            return subprocess.run([sys.executable, str(script), *args], cwd=cwd,
                                  capture_output=True, text=True, timeout=30)

    def test_source_path_selects_neighboring_tests_once(self):
        result = self.verify("src/doorway_poll.py", "doorway", "-k", "test_removed_profiles_do_not_fill_the_pull_batch")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Ran 1 test ", result.stderr)

    def test_bad_name_or_empty_filter_cannot_pass(self):
        for args in [("typo",), ("fast", "-k", "missing_test_zzzz")]:
            with self.subTest(args=args):
                result = self.verify(*args)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("error:", result.stderr)

    @unittest.skipIf(sys.platform == "darwin", "Mac runs the enforcement fixture")
    def test_skipped_only_selection_fails(self):
        result = self.verify("test/test_queued_reload.py", "-k", "queued_sandboxed_task")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no tests executed", result.stderr)

    def test_native_without_binary_names_the_build_command(self):
        env = {**os.environ, "AGENT_RELAY_NATIVE_BIN": "/no/such/agent-relay"}
        script = Path(__file__).resolve().parents[1] / "scripts" / "verify.py"
        result = subprocess.run([sys.executable, str(script), "native"],
                                capture_output=True, text=True, timeout=10, env=env)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("cargo build --locked --manifest-path rust/relay/Cargo.toml", result.stderr)

    def load_verify(self):
        import importlib.util
        script = Path(__file__).resolve().parents[1] / "scripts" / "verify.py"
        spec = importlib.util.spec_from_file_location("verify_under_test", script)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module

    def test_current_docs_and_skills_have_live_references(self):
        errors = self.load_verify().check_docs(Path(__file__).resolve().parents[1])
        self.assertEqual(errors, [])

    def test_doc_drift_names_the_file_and_broken_reference(self):
        module = self.load_verify()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "docs").mkdir()
            (root / "AGENTS.md").write_text("See [missing](docs/no-such.md) and `src/gone.py`.\n",
                                            encoding="utf-8")
            (root / "docs" / "development.md").write_text("ok\n", encoding="utf-8")
            errors = module.check_docs(root)
        self.assertTrue(errors)
        joined = "\n".join(errors)
        self.assertIn("AGENTS.md", joined)
        self.assertIn("docs/no-such.md", joined)
        self.assertIn("src/gone.py", joined)

    def test_stale_delivery_symbol_is_reported(self):
        module = self.load_verify()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            skill = root / ".agents" / "skills" / "verify-message-delivery"
            skill.mkdir(parents=True)
            (root / "src").mkdir()
            (root / "src" / "teams.py").write_text("def list_inbox():\n    pass\n", encoding="utf-8")
            (root / "src" / "artifact_store.py").write_text("def inbox():\n    pass\n", encoding="utf-8")
            (root / "AGENTS.md").write_text("ok\n", encoding="utf-8")
            (root / "docs").mkdir()
            (root / "docs" / "development.md").write_text("ok\n", encoding="utf-8")
            skill.joinpath("SKILL.md").write_text(
                "Covered functions:\n- `src/teams.py`: `missing_delivery_symbol`\n",
                encoding="utf-8")
            errors = module.check_docs(root)
        joined = "\n".join(errors)
        self.assertIn("verify-message-delivery/SKILL.md", joined)
        self.assertIn("missing_delivery_symbol", joined)



class ChangedPathTests(unittest.TestCase):
    relay = [
        "cargo test --locked --manifest-path rust/relay/Cargo.toml",
        "cargo build --locked --manifest-path rust/relay/Cargo.toml",
        "python3 scripts/verify.py native",
    ]
    artifact = ["cargo test --locked --manifest-path rust/Cargo.toml"]

    def verify(self, *args):
        script = Path(__file__).resolve().parents[1] / "scripts" / "verify.py"
        with tempfile.TemporaryDirectory() as cwd:
            return subprocess.run([sys.executable, str(script), *args], cwd=cwd,
                                  capture_output=True, text=True, timeout=120,
                                  env={**os.environ, "PATH": cwd})

    def suggestions(self, *paths):
        result = self.verify("--changed", *paths)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("none were run", result.stdout)
        commands = [line.strip() for line in result.stdout.splitlines() if line.startswith("  ")]
        return commands, result.stderr

    def test_relay_sources_and_manifests_suggest_only_relay_checks(self):
        for path in ("rust/relay/src/mcp.rs", "rust/relay/Cargo.toml", "rust/relay/Cargo.lock"):
            with self.subTest(path=path):
                commands, errors = self.suggestions(path)
                self.assertEqual(commands, ["python3 scripts/verify.py fast", *self.relay])
                self.assertEqual(errors, "")

    def test_artifact_sources_and_manifests_suggest_only_artifact_checks(self):
        for path in ("rust/src/main.rs", "rust/Cargo.toml", "rust/Cargo.lock"):
            with self.subTest(path=path):
                commands, errors = self.suggestions(path)
                self.assertEqual(commands, ["python3 scripts/verify.py fast", *self.artifact])
                self.assertEqual(errors, "")

    def test_files_compiled_into_the_relay_suggest_relay_checks(self):
        for path in ("skills/agent-relay/SKILL.md", "config/agents.example.json", "pyproject.toml"):
            with self.subTest(path=path):
                commands, errors = self.suggestions(path)
                self.assertEqual(commands, ["python3 scripts/verify.py fast", *self.relay])
                self.assertEqual(errors, "")

    def test_ci_checks_the_relay_when_a_file_compiled_into_it_changes(self):
        root = Path(__file__).resolve().parents[1]
        build = (root / "rust/relay/build.rs").read_text(encoding="utf-8")
        workflow = (root / ".github/workflows/agent-checks.yml").read_text(encoding="utf-8")
        relay_filter = re.search(r"grep -Eq '(.+)' .*\n\s+echo 'relay=true'", workflow)[1]
        for path in re.findall(r'"(.+)"', build.split("&[")[1]):
            with self.subTest(path=path):
                self.assertRegex(path + "/file" if (root / path).is_dir() else path, relay_filter)

    def test_pages_also_suggest_the_page_tests(self):
        for path, crate in (("rust/relay/src/web/console/console.js", self.relay),
                            ("rust/src/web/view.html", self.artifact)):
            with self.subTest(path=path):
                commands, errors = self.suggestions(path)
                self.assertEqual(commands, ["python3 scripts/verify.py fast", *crate,
                                            "node --test rust/tests/*.test.cjs rust/relay/tests/*.test.cjs"])
                self.assertEqual(errors, "")

    def test_mixed_paths_combine_and_deduplicate_checks(self):
        commands, errors = self.suggestions(
            "rust/relay/src/main.rs", "./rust/relay/Cargo.toml", "rust/src/main.rs",
            "rust/build_revision.rs", "src/doorway_poll.py")
        self.assertEqual(commands, [
            "python3 scripts/verify.py fast", *self.relay, *self.artifact,
            "python3 scripts/verify.py src/doorway_poll.py"])
        self.assertEqual(errors, "")

    def test_unmapped_paths_are_named_and_do_not_hide_known_checks(self):
        unknown = ("unknown.txt", "rust/unknown.txt", "rust/relay/../unknown.txt",
                   "../rust/relay/src/main.rs", "/outside/rust/src/main.rs")
        commands, errors = self.suggestions("rust/src/main.rs", *unknown)
        self.assertEqual(commands, ["python3 scripts/verify.py fast", *self.artifact])
        self.assertEqual(len(errors.splitlines()), len(unknown))
        for path in unknown:
            self.assertIn(f"Unmapped path: {path}.", errors)

    def test_changed_mode_rejects_missing_paths_and_combined_execution(self):
        for args in (("--changed",), ("fast", "--changed", "rust/src/main.rs"),
                     ("--changed", "rust/src/main.rs", "-k", "anything"),
                     ("rust/relay/src/main.rs",)):
            with self.subTest(args=args):
                result = self.verify(*args)
                self.assertEqual(result.returncode, 2, result.stdout + result.stderr)

    def test_fast_reports_only_the_checks_it_runs(self):
        script = Path(__file__).resolve().parents[1] / "scripts" / "verify.py"
        result = subprocess.run(
            [sys.executable, str(script), "fast", "-k", "test_current_docs_and_skills_have_live_references"],
            capture_output=True, text=True, timeout=120)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("fast is a subset. Passed: Python syntax, documentation drift.",
                      result.stdout)
        self.assertIn("Running Python tests filtered by -k 'test_current_docs_and_skills_have_live_references':",
                      result.stdout)
        self.assertIn("test_verify", result.stdout)
        self.assertIn("This verification does not run Rust Cargo tests or native smoke tests.", result.stdout)


class DeliveryModelScriptTests(unittest.TestCase):
    """tlc.sh with a stand-in Java, since CI has neither Java nor the checker."""

    def run_script(self, *args, jar=True, java_exit=0):
        script = Path(__file__).resolve().parents[1] / ".agents/skills/verify-message-delivery/scripts/tlc.sh"
        with tempfile.TemporaryDirectory() as directory:
            java = Path(directory) / "bin" / "java"
            java.parent.mkdir()
            java.write_text(f'#!/bin/sh\necho "$@"\nexit {java_exit}\n', encoding="utf-8")
            java.chmod(0o755)
            tools = Path(directory) / "tla2tools.jar"
            if jar:
                tools.touch()
            return subprocess.run(
                ["/bin/sh", str(script), *args], capture_output=True, text=True, timeout=10,
                env={**os.environ, "JAVA_HOME": directory, "TLA2TOOLS_JAR": str(tools)})

    def test_an_unknown_flag_is_refused(self):
        result = self.run_script("--no-such-variant")
        self.assertEqual((result.returncode, result.stdout), (2, ""))
        self.assertIn("usage:", result.stderr)

    def test_a_missing_checker_names_the_install_step(self):
        result = self.run_script(jar=False)
        self.assertEqual(result.returncode, 2)
        self.assertIn("install-tools.sh", result.stderr)

    def test_a_violation_keeps_the_checker_exit_code(self):
        result = self.run_script("--broken-expiry", java_exit=12)
        self.assertEqual(result.returncode, 12)
        self.assertIn("MessageDeliveryBrokenExpiry.cfg", result.stdout)


class ParallelDiscoveryTests(unittest.TestCase):
    def test_one_failing_module_fails_the_run_and_siblings_run_once(self):
        source = Path(__file__).resolve().parents[1] / "scripts" / "python_suite.py"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            script = root / "scripts" / source.name
            script.parent.mkdir()
            script.write_bytes(source.read_bytes())
            tests = root / "test"
            tests.mkdir()
            command = [sys.executable, str(script), "--jobs", "2"]
            empty = subprocess.run(command, capture_output=True, timeout=15)
            self.assertNotEqual(empty.returncode, 0)
            for name in ("first", "second"):
                (tests / f"test_{name}.py").write_text(
                    "import unittest\nclass Check(unittest.TestCase):\n"
                    f"    def test_example(self):\n        print('ran {name}')\n"
                    + ("        self.fail('intentional')\n" if name == "first" else ""),
                    encoding="utf-8")
            result = subprocess.run(command, capture_output=True, text=True, timeout=15)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("AssertionError: intentional", result.stdout)
            for name in ("first", "second"):
                self.assertEqual(result.stdout.splitlines().count(f"ran {name}"), 1)


class RelayRunnerTests(unittest.TestCase):
    def run_tests(self, *args, limit=None, **files):
        with tempfile.TemporaryDirectory() as directory:
            script = Path(directory) / "scripts" / "ci_tests.py"
            tests = Path(directory) / "rust/relay/tests"
            script.parent.mkdir()
            tests.mkdir(parents=True)
            source = (Path(__file__).resolve().parents[1] / "scripts" / "ci_tests.py").read_text(encoding="utf-8")
            script.write_text(source.replace("A_TEST = 240", f"A_TEST = {limit or 240}"), encoding="utf-8")
            (tests / "helper.py").write_text("from pathlib import Path\nBINARY = Path(__file__)\n", encoding="utf-8")
            for name, body in files.items():
                (tests / f"{name}.py").write_text(
                    f"import unittest\nclass Check(unittest.TestCase):\n    def test_{name}(self):\n        {body}\n",
                    encoding="utf-8")
            return subprocess.run([sys.executable, str(script), "--binary", sys.executable, "--jobs", "2", *args], capture_output=True, text=True,
                                  timeout=60)

    def test_every_file_runs_and_a_failure_is_shown_and_fails_the_run(self):
        good = self.run_tests(first="pass", second="pass")
        self.assertEqual(good.returncode, 0, good.stdout + good.stderr)
        self.assertIn("2 tests in", good.stdout)
        bad = self.run_tests(first="pass", second="self.fail('intentional')")
        self.assertEqual(bad.returncode, 1)
        self.assertIn("AssertionError: intentional", bad.stdout)
        self.assertIn("FAILED second.Check.test_second", bad.stdout)

    def test_a_file_or_a_name_without_a_test_that_runs_fails_the_run(self):
        hidden = "pass\ndel Check"
        for files, args, reason in (({"first": "pass", "hidden": hidden}, (), "no test ran for: hidden"),
                                    ({"first": "pass"}, ("absent",), "no such test file: absent"),
                                    ({"first": "pass"}, ("-k", "absent"), "no test ran for: absent"),
                                    ({"first": "self.skipTest('not here')"}, (), "0 tests in")):
            with self.subTest(reason=reason):
                result = self.run_tests(*args, **files)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(reason, result.stdout + result.stderr)

    def test_a_test_that_ends_its_process_or_hangs_is_named(self):
        for body, limit in (("__import__('os')._exit(3)", None), ("__import__('time').sleep(50)", 1)):
            with self.subTest(body=body):
                result = self.run_tests(limit=limit, first="pass", second=body)
                self.assertEqual(result.returncode, 1)
                self.assertIn("a test process ended early", result.stdout)
                self.assertIn("FAILED second.Check.test_second", result.stdout)


class NativeFreshnessTests(unittest.TestCase):

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.bin = self.root / "path-bin"
        self.bin.mkdir()
        self.log = self.root / "cargo-args"
        cargo = self.bin / "cargo"
        cargo.write_text(
            "#!/bin/sh\n"
            f"printf '%s\\n' \"$*\" \"$CARGO_TARGET_DIR\" >> '{self.log}'\n"
            "[ -n \"$FAKE_CARGO_FAIL\" ] && { echo 'error: fake build failure' >&2; exit 101; }\n"
            "mkdir -p \"$CARGO_TARGET_DIR/debug\"\n"
            "printf '#!/bin/sh\\necho rebuilt\\n' > \"$CARGO_TARGET_DIR/debug/agent-relay\"\n"
            "chmod +x \"$CARGO_TARGET_DIR/debug/agent-relay\"\n",
            encoding="utf-8")
        cargo.chmod(0o755)

    def native(self, **extra):
        env = {k: v for k, v in os.environ.items() if k not in ("AGENT_RELAY_NATIVE_BIN", "CARGO_TARGET_DIR")}
        env.update(PATH=f"{self.bin}{os.pathsep}{os.environ.get('PATH', '')}", **extra)
        script = Path(__file__).resolve().parents[1] / "scripts" / "verify.py"
        return subprocess.run([sys.executable, str(script), "native", "-k", "no_such_native_test_zzzz"],
                              capture_output=True, text=True, timeout=60, env=env)

    def stale(self, target):
        binary = target / "debug" / "agent-relay"
        binary.parent.mkdir(parents=True, exist_ok=True)
        binary.write_text("#!/bin/sh\necho stale\n", encoding="utf-8")
        binary.chmod(0o755)
        return binary

    def test_native_rebuilds_an_existing_binary_before_smoke(self):
        target = self.root / "target"
        binary = self.stale(target)
        result = self.native(CARGO_TARGET_DIR=str(target))
        self.assertEqual(binary.read_text(encoding="utf-8"), "#!/bin/sh\necho rebuilt\n", result.stderr)
        self.assertIn(f"native binary: {binary} (rebuilt from this checkout; freshness established)", result.stdout)
        self.assertEqual(self.log.read_text(encoding="utf-8").splitlines(),
                         ["build --locked --manifest-path rust/relay/Cargo.toml --bin agent-relay", str(target)])

    def test_native_resolves_a_relative_custom_target_dir_from_the_checkout(self):
        relative = "ar958-relative-target"
        checkout = Path(__file__).resolve().parents[1]
        target = checkout / relative
        self.addCleanup(shutil.rmtree, target, True)
        binary = self.stale(target)
        result = self.native(CARGO_TARGET_DIR=relative)
        self.assertIn(f"native binary: {target / 'debug' / 'agent-relay'} (rebuilt", result.stdout)
        self.assertEqual(binary.read_text(encoding="utf-8"), "#!/bin/sh\necho rebuilt\n")

    def test_native_failed_rebuild_refuses_the_existing_binary(self):
        target = self.root / "target"
        binary = self.stale(target)
        result = self.native(CARGO_TARGET_DIR=str(target), FAKE_CARGO_FAIL="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("native rebuild failed; refusing to smoke-test the existing binary", result.stderr)
        self.assertIn("error: fake build failure", result.stderr)
        self.assertIn(f"CARGO_TARGET_DIR={target} cargo build --locked --manifest-path rust/relay/Cargo.toml", result.stderr)
        self.assertNotIn("Ran ", result.stderr)
        self.assertEqual(binary.read_text(encoding="utf-8"), "#!/bin/sh\necho stale\n")

    def test_native_external_override_is_reported_as_unverified(self):
        external = self.stale(self.root / "external")
        result = self.native(AGENT_RELAY_NATIVE_BIN=str(external))
        self.assertIn(f"native binary: {external.resolve()} (explicit AGENT_RELAY_NATIVE_BIN; "
                      "checkout freshness not established)", result.stdout)
        self.assertFalse(self.log.exists(), "an explicit external binary must not trigger a rebuild")
        self.assertEqual(external.read_text(encoding="utf-8"), "#!/bin/sh\necho stale\n")
