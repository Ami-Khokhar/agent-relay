"""Exercise the agent entry point from outside the checkout."""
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


class ReviewMetricsTests(unittest.TestCase):
    def test_later_success_does_not_erase_first_round_changes(self):
        import json
        script = Path(__file__).resolve().parents[1] / "scripts" / "review_metrics.py"

        def comment(round_number, outcome, author="github-actions"):
            data = json.dumps({"round": round_number, "outcome": outcome})
            return {"author": {"login": author}, "body": f"<!-- pr-gatekeeper {data} -->"}

        sample = [
            {"comments": [comment(2, "MERGE"), comment(1, "CHANGES")]},
            {"comments": [comment(1, "MERGE")]},
            {"comments": [comment(1, "HUMAN")]},
            {"comments": [comment(1, "MERGE", "someone-else")]},
            {"comments": [comment(3, "MERGE")]},
        ]
        result = subprocess.run([sys.executable, str(script)], input=json.dumps(sample),
                                capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout), {
            "MERGE": 1, "HUMAN": 1, "CHANGES": 1, "unknown": 2, "first_pass_percent": 33.3})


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
