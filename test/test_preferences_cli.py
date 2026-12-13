"""Owner preferences through the installed command and setup."""
import json
import os
import pty
import select
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CLI = ROOT / "src" / "cli.py"
SETUP = ROOT / "skills" / "agent-relay" / "scripts" / "setup.sh"


class PreferencesCliTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.path = Path(self.temp.name) / "preferences.json"
        self.env = {**os.environ, "HOME": self.temp.name,
                    "AGENT_RELAY_PREFERENCES_FILE": str(self.path)}

    def run_cli(self, *args, input_text=None):
        return subprocess.run([sys.executable, str(CLI), "preferences", *args],
                              env=self.env, input=input_text, capture_output=True, text=True, timeout=10)

    def terminal_cli(self, args, response):
        master, slave = pty.openpty()
        proc = subprocess.Popen([sys.executable, str(CLI), "preferences", *args],
                                env=self.env, stdin=slave, stdout=slave, stderr=slave)
        os.close(slave)
        output = b""
        try:
            while b'Type "yes" to confirm:' not in output:
                ready, _, _ = select.select([master], [], [], 10)
                if not ready:
                    self.fail("confirmation prompt did not appear")
                output += os.read(master, 4096)
            os.write(master, response.encode() + b"\n")
            proc.wait(timeout=10)
        finally:
            os.close(master)
            if proc.poll() is None:
                proc.kill()
                proc.wait()
        return proc.returncode

    def test_set_requires_terminal_and_explicit_confirmation(self):
        result = self.run_cli("set", "concurrency", "7", input_text="yes\n")
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(self.path.exists())
        self.assertNotEqual(self.terminal_cli(["set", "concurrency", "7"], "no"), 0)
        self.assertFalse(self.path.exists())
        self.assertEqual(self.terminal_cli(["set", "--session", "s1", "concurrency", "7"], "yes"), 0)
        scoped = json.loads(self.run_cli("show", "--session", "s1").stdout)
        default = json.loads(self.run_cli("show").stdout)
        self.assertEqual(scoped["concurrency"], 7)
        self.assertFalse(default["configured"])

    def test_noninteractive_setup_initializes_once_and_preserves_existing_users(self):
        env = {**self.env, "AGENT_RELAY_SOURCE": str(ROOT), "AGENT_RELAY_SKIP_SELF_TEST": "1"}
        first = subprocess.run(["bash", str(SETUP)], env=env, stdin=subprocess.DEVNULL,
                               capture_output=True, text=True, timeout=15)
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(json.loads(self.run_cli("show").stdout)["profile"], "medium")
        before = self.path.read_bytes()
        again = subprocess.run(["bash", str(SETUP)], env=env, stdin=subprocess.DEVNULL,
                               capture_output=True, text=True, timeout=15)
        self.assertEqual(again.returncode, 0, again.stderr)
        self.assertEqual(self.path.read_bytes(), before)

    def test_interactive_setup_accepts_medium_with_one_enter(self):
        env = {**self.env, "AGENT_RELAY_SOURCE": str(ROOT), "AGENT_RELAY_SKIP_SELF_TEST": "1"}
        master, slave = pty.openpty()
        proc = subprocess.Popen(["bash", str(SETUP)], env=env, stdin=slave, stdout=slave, stderr=slave)
        os.close(slave)
        output = b""
        try:
            while b"Press Enter for Medium" not in output:
                ready, _, _ = select.select([master], [], [], 10)
                self.assertTrue(ready, "setup prompt did not appear")
                output += os.read(master, 4096)
            os.write(master, b"\n")
            proc.wait(timeout=10)
            self.assertEqual(proc.returncode, 0)
            self.assertEqual(json.loads(self.run_cli("show").stdout)["profile"], "medium")
        finally:
            os.close(master)
            if proc.poll() is None:
                proc.kill()
                proc.wait()

    def test_pending_summary_and_approval_refusals(self):
        script = "import delegation_preferences as p; print(p.propose({'profile':'aggressive'}, 'More capacity')['id'])"
        result = subprocess.run([sys.executable, "-c", script], cwd=ROOT / "src", env=self.env,
                                capture_output=True, text=True, check=True)
        proposal_id = result.stdout.strip()
        self.assertIn("ready for review: 1", self.run_cli().stdout)
        review = json.loads(self.run_cli("proposals").stdout)[0]
        self.assertFalse(review["stale"])
        self.assertIn(proposal_id, review["approveCommand"])
        self.assertNotEqual(self.terminal_cli(["approve", proposal_id], "no"), 0)
        self.assertIn("ready for review: 1", self.run_cli().stdout)
        subprocess.run([sys.executable, "-c", "import delegation_preferences as p; p.set_policy({'profile':'medium'})"],
                       cwd=ROOT / "src", env=self.env, check=True)
        self.assertIn("ready for review: 0", self.run_cli().stdout)
        self.assertTrue(json.loads(self.run_cli("proposals").stdout)[0]["stale"])
        self.assertNotEqual(self.run_cli("approve", proposal_id).returncode, 0)
        self.assertEqual(json.loads(self.run_cli("show").stdout)["profile"], "medium")

    def test_setup_preserves_an_existing_unconfigured_installation(self):
        registry = Path(self.temp.name) / ".config" / "agent-relay" / "agents.json"
        registry.parent.mkdir(parents=True)
        registry.write_text('{"agents": []}', encoding="utf-8")
        env = {**self.env, "AGENT_RELAY_SOURCE": str(ROOT), "AGENT_RELAY_SKIP_SELF_TEST": "1"}
        result = subprocess.run(["bash", str(SETUP)], env=env, stdin=subprocess.DEVNULL,
                                capture_output=True, text=True, timeout=15)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(self.path.exists())

    def test_discovery_uses_registered_agent_ids(self):
        registry = Path(self.temp.name) / "agents.json"
        registry.write_text(json.dumps({"agents": [{"id": "worker", "command": "worker"}]}), encoding="utf-8")
        env = {**self.env, "AGENT_RELAY_AGENTS_FILE": str(registry)}
        result = subprocess.run([sys.executable, "-c", "import preferences_cli; print(preferences_cli._agents())"],
                                cwd=ROOT / "src", env=env, capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), "['worker']")

    def test_delegated_process_cannot_initialize_preferences(self):
        env = {**self.env, "AGENT_RELAY_PARENT_TASK_ID": "task-1"}
        result = subprocess.run([sys.executable, "-c", "import preferences_cli; preferences_cli.wizard(initial=True)"],
                                cwd=ROOT / "src", env=env, capture_output=True, text=True, timeout=10)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(self.path.exists())

    def test_help_lists_commands_and_proposal_output_escapes_control_characters(self):
        help_text = self.run_cli("--help").stdout
        for command in ("wizard", "set", "reset", "proposals", "approve", "dismiss", "history"):
            self.assertIn(command, help_text)
        result = self.run_cli("set", "routing", '{"light":"\\u001b[2J"}', input_text="yes\n")
        self.assertNotIn("\x1b", result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
