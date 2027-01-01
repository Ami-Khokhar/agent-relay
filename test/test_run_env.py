import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

from relay_helpers import send_json, start_http_server, stop_http_server

ROOT = Path(__file__).resolve().parents[1]
PROBE = """
import json, os, subprocess, sys, tempfile, unittest
class Probe(unittest.TestCase):
    def test_probe(self):
        from relay_helpers import PRINT_ARGV, PYTHON, ROOT, Relay
        seen = {**os.environ, "temp": tempfile.gettempdir()}
        client = subprocess.run([sys.executable, ROOT + "/src/cli.py", "status"], capture_output=True, timeout=20)
        self.assertIn(b"Relay: unavailable", client.stdout)
        Relay({"id": "echo", "command": PYTHON, "args": PRINT_ARGV},
              env={"AGENT_RELAY_STATE_DIR": None, "A2A_RELAY_STATE_DIR": None}).close()
        with open("seen.json", "w") as handle:
            json.dump(seen, handle)
"""
FORGETFUL = """
import os, signal, subprocess, sys, unittest
class Probe(unittest.TestCase):
    def test_probe(self):
        server = subprocess.Popen([sys.executable, "-m", "http.server", "0", "--bind", "127.0.0.1"],
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        with open("forgotten", "w") as handle:
            handle.write(str(server.pid))
        {ending}
"""
ENDINGS = {
    "normal end": "pass",
    "interrupt": "os.kill(os.getpid(), signal.SIGINT)",
    "terminate": "os.kill(os.getpid(), signal.SIGTERM)",
    "force-kill": "os.kill(os.getpid(), signal.SIGKILL)",
}
COMMANDS = {
    "unittest": ["-m", "unittest"],
    "discover": ["-m", "unittest", "discover", "-s", "test", "-p", "test_*.py"],
    "verify": ["scripts/verify.py", "test/test_probe.py"],
    "ci_tests": ["scripts/ci_tests.py", "--jobs", "1"],
}


class RunEnvironmentTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        base = Path(os.path.realpath(temp.name))
        self.home = base / "real home"
        self.home.mkdir()
        self.linked_home = base / "linked home"
        self.linked_home.symlink_to(self.home)
        self.runs = self.home / ".cache/agent-relay-tests"
        self.checkout = base / "a checkout"
        shutil.copytree(ROOT / "src", self.checkout / "src", ignore=shutil.ignore_patterns("__pycache__"))
        shutil.copytree(ROOT / "scripts", self.checkout / "scripts", ignore=shutil.ignore_patterns("__pycache__"))
        shutil.copytree(ROOT / "test", self.checkout / "test", ignore=shutil.ignore_patterns("__pycache__", "test_*"))
        self.write_probe()
        self.requests = []
        stand_in, port = start_http_server(self.answer)
        self.addCleanup(stop_http_server, stand_in)
        self.outer = {name: value for name, value in os.environ.items()
                      if name not in ("RELAY_TEST_RUN", "CARGO_HOME", "RUSTUP_HOME", "PYTHONUSERBASE")}
        self.outer.update({
            "HOME": str(self.linked_home), "XDG_STATE_HOME": str(self.home / "state"),
            "AGENT_RELAY_URL": f"http://127.0.0.1:{port}", "AGENT_ARTIFACTS_URL": f"http://127.0.0.1:{port}",
            "AGENT_RELAY_WORKER_TOKEN": "worker", "AGENT_RELAY_TEAM_TOKEN": "team",
            "AGENT_RELAY_PARENT_TASK_ID": "parent", "AGENT_RELAY_NOT_YET_INVENTED": "later",
            "AGENT_RELAY_NATIVE_BIN": "/chosen/agent-relay", "PYTHONDONTWRITEBYTECODE": "1"})

    def write_probe(self, first_line=""):
        (self.checkout / "test/test_probe.py").write_text(first_line + PROBE, encoding="utf-8")

    def answer(self, request):
        self.requests.append(request.path)
        send_json(request, 200, {})

    def start(self, command="unittest", **extra):
        return subprocess.run([sys.executable, *COMMANDS[command]], cwd=self.checkout, env={**self.outer, **extra},
                              capture_output=True, text=True, timeout=60)

    def seen(self, command="unittest", **extra):
        report = self.checkout / "seen.json"
        report.unlink(missing_ok=True)
        result = self.start(command, **extra)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertTrue(report.is_file(), "the command ran no test")
        return json.loads(report.read_text(encoding="utf-8"))

    def test_every_normal_command_is_private_and_contacts_no_relay(self):
        user_base = subprocess.check_output([sys.executable, "-m", "site", "--user-base"], env=self.outer, text=True)
        for command in COMMANDS:
            with self.subTest(command=command):
                self.write_probe("import relay_helpers" if command == "discover" else "")
                seen = self.seen(command)
                run, = self.runs.iterdir()
                self.assertEqual((seen["HOME"], seen["temp"]), (str(run / "home"), str(run / "tmp")))
                self.assertEqual({folder.stat().st_mode & 0o777 for folder in (run, *run.iterdir())}, {0o700})
                for name in ("AGENT_RELAY_WORKER_TOKEN", "AGENT_RELAY_TEAM_TOKEN", "AGENT_RELAY_PARENT_TASK_ID",
                             "AGENT_RELAY_NOT_YET_INVENTED", "XDG_STATE_HOME"):
                    self.assertNotIn(name, seen)
                self.assertEqual(seen["AGENT_RELAY_NATIVE_BIN"], "/chosen/agent-relay")
                self.assertEqual(seen["CARGO_HOME"], str(self.linked_home / ".cargo"))
                self.assertEqual(seen["RUSTUP_HOME"], str(self.linked_home / ".rustup"))
                self.assertEqual(seen["PYTHONUSERBASE"], user_base.strip())
                self.assertEqual(self.requests, [])
                self.assertEqual(list(self.home.iterdir()), [self.home / ".cache"])

    def test_a_forgotten_server_ends_with_its_run_and_fails_it(self):
        unrelated = subprocess.Popen([sys.executable, "-c", "import sys; sys.stdin.read()"], stdin=subprocess.PIPE)
        self.addCleanup(unrelated.communicate)
        for name, ending in ENDINGS.items():
            with self.subTest(ending=name):
                (self.checkout / "test/test_probe.py").write_text(FORGETFUL.replace("{ending}", ending), encoding="utf-8")
                result = self.start()
                forgotten = (self.checkout / "forgotten").read_text()
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f"stopped a process that the tests left running: {forgotten} ", result.stderr)
                with self.assertRaises(ProcessLookupError):
                    os.kill(int(forgotten), 0)
                self.assertIsNone(unrelated.poll())

    def test_a_marker_of_an_ended_run_leads_to_a_new_folder(self):
        ended = subprocess.Popen([sys.executable, "-c", ""])
        ended.wait()
        old, running, of_another_user = (self.runs / str(pid) for pid in (ended.pid, os.getpid(), 1))
        for folder in (old, running, of_another_user):
            (folder / "home").mkdir(parents=True)
        seen = self.seen(RELAY_TEST_RUN=str(old))
        self.assertNotEqual(seen["HOME"], str(old / "home"))
        self.assertFalse(old.exists())
        self.assertTrue(running.exists())
        self.assertTrue(of_another_user.exists())

    def test_a_test_that_loses_home_cannot_open_the_owners_files(self):
        with mock.patch.dict(os.environ, {}, clear=True), self.assertRaisesRegex(RuntimeError, "Keep HOME"):
            (Path.home() / ".config/agent-relay/absent").read_text()

    def test_a_blocked_cache_falls_back_to_the_checkout_and_then_stops(self):
        (self.home / ".cache").write_text("")
        fallback = self.checkout / ".test-run"
        subprocess.run(["git", "init", "-q", str(self.checkout)], check=True)
        seen = self.seen()
        self.assertEqual(Path(seen["HOME"]).parents[1], fallback)
        outside = subprocess.run(["git", "rev-parse"], cwd=seen["temp"], env=seen, capture_output=True)
        self.assertNotEqual(outside.returncode, 0)
        shutil.rmtree(fallback)
        fallback.write_text("")
        stopped = self.start()
        self.assertNotEqual(stopped.returncode, 0)
        self.assertIn(str(self.runs), stopped.stderr)
        self.assertIn(str(fallback), stopped.stderr)


if __name__ == "__main__":
    unittest.main()
