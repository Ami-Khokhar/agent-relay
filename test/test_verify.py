"""Exercise the agent entry point from outside the checkout."""
import os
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
        result = self.verify("src/doorway_jev.py", "doorway", "-k", "test_conservative_thresholds")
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
        result = self.verify("mac")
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
        source = Path(__file__).resolve().parents[1] / "scripts" / "ci_tests.py"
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
