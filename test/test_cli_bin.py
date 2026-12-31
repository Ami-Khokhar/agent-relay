"""The agent-relay command on PATH and what it reports."""
from __future__ import annotations

import os
import json
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PYTHON = sys.executable
INSTALL_SERVICE = os.path.join(ROOT, "scripts", "install-service.sh")
CLI = os.path.join(ROOT, "src", "cli.py")


def _fake_checkout(checkout):
    """A checkout whose src/ is complete enough for the command to run."""
    shutil.copytree(os.path.join(ROOT, "src"), os.path.join(checkout, "src"))
    shutil.copytree(os.path.join(ROOT, "config"), os.path.join(checkout, "config"))


def _fake_checkout_with_test(checkout, body):
    """A fake checkout whose test/ makes setup.sh's self-test take its real branch."""
    _fake_checkout(checkout)
    os.makedirs(os.path.join(checkout, "test"))
    with open(os.path.join(checkout, "test", "test_ok.py"), "w", encoding="utf-8") as handle:
        handle.write(body)


def _installer_env(tmp, checkout):
    """Stub uname and launchctl; HOME is tmp so the command lands there."""
    stubs = os.path.join(tmp, "stubs")
    os.makedirs(stubs)
    for name, body in (("uname", "echo Darwin\n"),
                       ("launchctl", "exit 0\n")):
        stub = os.path.join(stubs, name)
        with open(stub, "w", encoding="utf-8") as handle:
            handle.write(f"#!/bin/sh\n{body}")
        os.chmod(stub, 0o755)
    return {**os.environ, "HOME": tmp, "AGENT_RELAY_DIR": checkout,
            "AGENT_RELAY_RUNTIME": "python",
            "AGENT_RELAY_PYTHON": PYTHON,
            "PATH": f"{stubs}:{os.environ['PATH']}"}


def _linux_installer_env(tmp, checkout):
    """Stub uname and systemctl for the systemd --user install path."""
    stubs = os.path.join(tmp, "stubs")
    os.makedirs(stubs)
    for name, body in (("uname", "echo Linux\n"),
                       ("systemctl", "exit 0\n")):
        stub = os.path.join(stubs, name)
        with open(stub, "w", encoding="utf-8") as handle:
            handle.write(f"#!/bin/sh\n{body}")
        os.chmod(stub, 0o755)
    return {**os.environ, "HOME": tmp, "AGENT_RELAY_DIR": checkout,
            "AGENT_RELAY_RUNTIME": "python",
            "AGENT_RELAY_PYTHON": PYTHON,
            "PATH": f"{stubs}:{os.environ['PATH']}"}


class SessionsCliTests(unittest.TestCase):
    def test_sessions_lifecycle_against_authenticated_relay(self):
        from relay_helpers import Relay, TOKEN
        state = tempfile.TemporaryDirectory()
        self.addCleanup(state.cleanup)
        relay = Relay([], env={"AGENT_RELAY_STATE_DIR": state.name})
        self.addCleanup(relay.close)
        checkout = os.path.join(state.name, "checkout")
        _fake_checkout(checkout)
        env = {**_installer_env(state.name, checkout), "AGENT_RELAY_URL": relay.base, "AGENT_RELAY_TOKEN": TOKEN}
        installed = subprocess.run(["bash", INSTALL_SERVICE, "--no-update-timer"], env=env,
                                   cwd=ROOT, capture_output=True, text=True, timeout=30)
        self.assertEqual(installed.returncode, 0, installed.stderr)
        command = os.path.join(state.name, ".local", "bin", "agent-relay")
        def run(*args):
            result = subprocess.run([command, "sessions", *args], env=env,
                                    capture_output=True, text=True, timeout=15)
            self.assertEqual(result.returncode, 0, result.stderr)
            return json.loads(result.stdout)
        created = run("create", "Alpha & Beta")
        session_id = created["sessionId"]
        self.assertEqual(created["name"], "Alpha & Beta")
        self.assertEqual([s["sessionId"] for s in run("list", "Alpha & Beta")["sessions"]], [session_id])
        self.assertEqual(run("rename", session_id, "New name")["name"], "New name")
        self.assertIn(session_id, [s["sessionId"] for s in run("list")["sessions"]])
        bad = subprocess.run([command, "sessions", "rename"], env=env,
                             capture_output=True, text=True, timeout=15)
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn("usage:", bad.stderr)


class InstallerPutsTheCommandOnPathTests(unittest.TestCase):
    """scripts/install-service.sh installs a resolvable agent-relay command."""

    def test_the_installer_puts_the_command_on_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout = os.path.join(os.path.realpath(tmp), "checkout")
            _fake_checkout(checkout)
            env = _installer_env(tmp, checkout)
            result = subprocess.run(
                ["bash", INSTALL_SERVICE, "--no-update-timer"], env=env,
                cwd=ROOT, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            bin_dir = os.path.join(tmp, ".local", "bin")
            self.assertIn(f'export PATH="{bin_dir}:$PATH"', result.stdout)

            command = os.path.join(bin_dir, "agent-relay")
            self.assertTrue(os.path.exists(command))
            mode = os.stat(command).st_mode
            self.assertTrue(mode & stat.S_IXUSR)

            path_env = {**env, "PATH": f"{os.path.dirname(command)}:{env['PATH']}",
                        "HOME": tmp}
            result = subprocess.run(
                ["bash", "-c", "command -v agent-relay && agent-relay info"],
                env=path_env, cwd=ROOT, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout.splitlines()[0], command)
            self.assertIn(f"checkout: {checkout}", result.stdout)

    def test_info_reports_the_port_the_installer_used(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout = os.path.join(os.path.realpath(tmp), "checkout")
            _fake_checkout(checkout)
            env = {**_installer_env(tmp, checkout), "A2A_RELAY_PORT": "5001"}
            result = subprocess.run(
                ["bash", INSTALL_SERVICE, "--no-update-timer"], env=env,
                cwd=ROOT, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)

            command = os.path.join(tmp, ".local", "bin", "agent-relay")
            for name in ("AGENT_RELAY_URL", "A2A_RELAY_URL",
                         "AGENT_RELAY_PORT", "A2A_RELAY_PORT"):
                env.pop(name, None)
            env["PATH"] = f"{os.path.dirname(command)}:{env['PATH']}"
            result = subprocess.run(
                ["bash", "-c", "agent-relay info"], env=env,
                cwd=ROOT, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("relay: http://127.0.0.1:5001", result.stdout)

    def test_uninstall_removes_only_the_installers_wrapper(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout = os.path.join(os.path.realpath(tmp), "checkout")
            _fake_checkout(checkout)
            env = _installer_env(tmp, checkout)
            result = subprocess.run(
                ["bash", INSTALL_SERVICE, "--no-update-timer"], env=env,
                cwd=ROOT, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            command = os.path.join(tmp, ".local", "bin", "agent-relay")
            self.assertTrue(os.path.exists(command))

            result = subprocess.run(
                ["bash", INSTALL_SERVICE, "--uninstall"], env=env,
                cwd=ROOT, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse(os.path.exists(command))
            self.assertIn(f"removed {command}", result.stdout)

    def test_uninstall_leaves_a_foreign_file_alone(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = _installer_env(tmp, os.path.join(tmp, "checkout"))
            command = os.path.join(tmp, ".local", "bin", "agent-relay")
            os.makedirs(os.path.dirname(command))
            with open(command, "w", encoding="utf-8") as handle:
                handle.write("#!/bin/sh\necho not the installer\n")
            with open(command, encoding="utf-8") as handle:
                foreign = handle.read()

            result = subprocess.run(
                ["bash", INSTALL_SERVICE, "--uninstall"], env=env,
                cwd=ROOT, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            with open(command, encoding="utf-8") as handle:
                self.assertEqual(handle.read(), foreign)
            self.assertIn(f"left {command}", result.stdout)


    def test_install_refuses_to_replace_a_foreign_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout = os.path.join(os.path.realpath(tmp), "checkout")
            _fake_checkout(checkout)
            env = _installer_env(tmp, checkout)
            command = os.path.join(tmp, ".local", "bin", "agent-relay")
            os.makedirs(os.path.dirname(command))
            with open(command, "w", encoding="utf-8") as handle:
                handle.write("#!/bin/sh\necho not the installer\n")
            os.chmod(command, 0o755)
            with open(command, encoding="utf-8") as handle:
                foreign = handle.read()

            result = subprocess.run(
                ["bash", INSTALL_SERVICE, "--no-update-timer"], env=env,
                cwd=ROOT, capture_output=True, text=True, timeout=30)
            self.assertNotEqual(result.returncode, 0,
                                "install must not report success over a foreign file")
            self.assertIn("refusing to replace it", result.stderr)
            self.assertIn(command, result.stderr)
            with open(command, encoding="utf-8") as handle:
                self.assertEqual(handle.read(), foreign,
                                 "a foreign command is never truncated or replaced")


class ArtifactServiceInstallTests(unittest.TestCase):
    """The installer supervises the artifact service beside the relay."""

    def test_launchd_installs_and_uninstalls_the_artifact_job(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout = os.path.join(os.path.realpath(tmp), "checkout")
            _fake_checkout(checkout)
            env = _installer_env(tmp, checkout)
            result = subprocess.run(
                ["bash", INSTALL_SERVICE, "--no-update-timer"], env=env,
                cwd=ROOT, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            plist = os.path.join(tmp, "Library", "LaunchAgents",
                                 "com.agent-relay.artifacts.plist")
            self.assertTrue(os.path.exists(plist))
            with open(plist, encoding="utf-8") as handle:
                body = handle.read()
            self.assertIn(os.path.join(checkout, "src", "artifact_server.py"), body)
            self.assertIn("<string>43126</string>", body)
            self.assertIn("<string>43127</string>", body)
            self.assertIn("artifacts: http://127.0.0.1:43126", result.stdout)

            result = subprocess.run(
                ["bash", INSTALL_SERVICE, "--uninstall"], env=env,
                cwd=ROOT, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse(os.path.exists(plist))
            self.assertIn(f"removed {plist}", result.stdout)

    def test_systemd_installs_and_uninstalls_the_artifact_unit(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout = os.path.join(os.path.realpath(tmp), "checkout")
            _fake_checkout(checkout)
            env = _linux_installer_env(tmp, checkout)
            result = subprocess.run(
                ["bash", INSTALL_SERVICE, "--no-update-timer"], env=env,
                cwd=ROOT, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            unit = os.path.join(tmp, ".config", "systemd", "user",
                                "agent-relay-artifacts.service")
            self.assertTrue(os.path.exists(unit))
            with open(unit, encoding="utf-8") as handle:
                body = handle.read()
            self.assertIn(os.path.join(checkout, "src", "artifact_server.py"), body)
            self.assertIn("AGENT_ARTIFACTS_PORT=43126", body)
            self.assertIn("AGENT_ARTIFACTS_CONTENT_PORT=43127", body)
            self.assertIn("artifacts: http://127.0.0.1:43126", result.stdout)

            result = subprocess.run(
                ["bash", INSTALL_SERVICE, "--uninstall"], env=env,
                cwd=ROOT, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse(os.path.exists(unit))
            self.assertIn(f"removed {unit}", result.stdout)

    def test_doctor_reports_whether_the_artifact_ports_answer(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout = os.path.join(os.path.realpath(tmp), "checkout")
            _fake_checkout(checkout)
            env = _installer_env(tmp, checkout)
            listeners, ports = [], []
            try:
                for _ in range(2):
                    listener = socket.socket()
                    listener.bind(("127.0.0.1", 0))
                    listener.listen(1)
                    listeners.append(listener)
                    ports.append(listener.getsockname()[1])
                env["AGENT_ARTIFACTS_PORT"] = str(ports[0])
                env["AGENT_ARTIFACTS_CONTENT_PORT"] = str(ports[1])
                result = subprocess.run(
                    ["bash", INSTALL_SERVICE, "--doctor"], env=env,
                    cwd=ROOT, capture_output=True, text=True, timeout=30)
            finally:
                for listener in listeners:
                    listener.close()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn(f"artifact API: http://127.0.0.1:{ports[0]} answers", result.stdout)
            self.assertIn(f"artifact content: http://127.0.0.1:{ports[1]} answers",
                          result.stdout)
            self.assertIn("artifact state:", result.stdout)


class SetupPrintsArtifactsTests(unittest.TestCase):
    """skills/agent-relay/scripts/setup.sh names the artifact URL beside MCP."""

    def test_setup_prints_the_artifact_url_and_start_command(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout = os.path.join(os.path.realpath(tmp), "checkout")
            _fake_checkout(checkout)
            env = {**os.environ, "HOME": tmp, "AGENT_RELAY_SOURCE": checkout,
                   "AGENT_RELAY_RUNTIME": "python",
                   # This fake checkout has no test/, so the suite self-test would fail
                   # fast here; the flag makes the skip explicit rather than relying on
                   # discovery failing. A caller pointed at a real checkout waits about
                   # five minutes (the suite took 312s in CI), so it can skip too.
                   "AGENT_RELAY_SKIP_SELF_TEST": "1"}
            env.pop("AGENT_RELAY_PREFERENCES_FILE", None)
            result = subprocess.run(
                ["bash", os.path.join(ROOT, "skills", "agent-relay", "scripts",
                                      "setup.sh")],
                env=env, cwd=tmp, capture_output=True, text=True, timeout=60)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("self-test skipped (AGENT_RELAY_SKIP_SELF_TEST=1)", result.stdout)
            self.assertIn("Register the MCP server", result.stdout)
            self.assertIn("Artifacts (HTML review pages; no MCP registration):",
                          result.stdout)
            self.assertIn("http://127.0.0.1:43126", result.stdout)
            self.assertIn("http://127.0.0.1:43127", result.stdout)
            self.assertIn(os.path.join(checkout, "src", "artifact_server.py"),
                          result.stdout)

    def test_setup_selects_native_or_python_registration(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout = os.path.join(os.path.realpath(tmp), "checkout")
            _fake_checkout(checkout)
            env = {**os.environ, "HOME": tmp, "AGENT_RELAY_SOURCE": checkout,
                   "AGENT_RELAY_SKIP_SELF_TEST": "1"}
            env.pop("AGENT_RELAY_RUNTIME", None)
            setup = os.path.join(ROOT, "skills", "agent-relay", "scripts", "setup.sh")
            def run(*args):
                return subprocess.run(["bash", setup, *args], env=env, cwd=tmp,
                                      capture_output=True, text=True, timeout=60)
            native = run()
            self.assertEqual(native.returncode, 0, native.stderr)
            self.assertIn(f'command = "{tmp}/.local/bin/agent-relay"', native.stdout)
            self.assertIn('args = ["mcp"]', native.stdout)
            python = run("--python")
            self.assertEqual(python.returncode, 0, python.stderr)
            self.assertIn(f'args = ["{checkout}/src/mcp_server.py"]', python.stdout)
            unit = os.path.join(tmp, ".config/systemd/user/agent-relay.service")
            os.makedirs(os.path.dirname(unit))
            open(unit, "w").close()
            legacy = run()
            self.assertIn(f'args = ["{checkout}/src/mcp_server.py"]', legacy.stdout)
            env["AGENT_RELAY_RUNTIME"] = "native"
            self.assertIn('args = ["mcp"]', run().stdout)
            env.pop("AGENT_RELAY_RUNTIME", None)
            switched = os.path.join(tmp, ".config/systemd/user/agent-relay-native-switched.service")
            open(switched, "w").close()
            self.assertIn('args = ["mcp"]', run().stdout)
            os.unlink(switched)
            record = os.path.join(tmp, ".local/state/agent-relay-switch/record.json")
            os.makedirs(os.path.dirname(record))
            open(record, "w").close()
            self.assertIn('args = ["mcp"]', run().stdout)

    def test_setup_runs_the_self_test_when_the_variable_is_unset(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout = os.path.join(os.path.realpath(tmp), "checkout")
            _fake_checkout_with_test(checkout, "import unittest\n\n\n"
                                              "class Ok(unittest.TestCase):\n"
                                              "    def test_ok(self):\n"
                                              "        self.assertTrue(True)\n")
            env = {**os.environ, "HOME": tmp, "AGENT_RELAY_SOURCE": checkout}
            env.pop("AGENT_RELAY_PREFERENCES_FILE", None)
            env.pop("AGENT_RELAY_SKIP_SELF_TEST", None)
            result = subprocess.run(
                ["bash", os.path.join(ROOT, "skills", "agent-relay", "scripts",
                                      "setup.sh")],
                env=env, cwd=tmp, capture_output=True, text=True, timeout=60)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("self-test passed", result.stdout)

    def test_native_setup_works_without_python_and_python_flag_rejects_missing_python(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout = os.path.join(os.path.realpath(tmp), "checkout")
            shutil.copytree(os.path.join(ROOT, "config"), os.path.join(checkout, "config"))
            no_python_bin = os.path.join(tmp, "bin")
            os.makedirs(no_python_bin)
            for tool in ("bash", "cat", "cp", "dirname", "grep", "ln", "mkdir", "uname"):
                src_tool = shutil.which(tool)
                if src_tool:
                    os.symlink(src_tool, os.path.join(no_python_bin, tool))
            env = {
                "HOME": tmp,
                "PATH": no_python_bin,
                "AGENT_RELAY_SOURCE": checkout,
            }
            setup = os.path.join(ROOT, "skills", "agent-relay", "scripts", "setup.sh")
            native = subprocess.run(
                ["bash", setup], env=env, cwd=tmp,
                capture_output=True, text=True, timeout=60)
            self.assertEqual(native.returncode, 0, native.stderr)
            self.assertTrue(os.path.isfile(os.path.join(tmp, ".config", "agent-relay", "agents.json")))
            self.assertIn("self-test skipped (python3 not found; native runtime)", native.stdout)
            self.assertIn(f'command = "{tmp}/.local/bin/agent-relay"', native.stdout)
            self.assertIn('args = ["mcp"]', native.stdout)
            self.assertIn(f"{tmp}/.local/share/agent-relay-native/artifactd serve", native.stdout)
            self.assertNotIn("artifact_server.py", native.stdout)
            # Negative control: --python still requires Python 3.9+.
            legacy = subprocess.run(
                ["bash", setup, "--python"], env=env, cwd=tmp,
                capture_output=True, text=True, timeout=60)
            self.assertEqual(legacy.returncode, 1)
            self.assertIn("Python 3.9 or newer is required", legacy.stderr)

    def test_setup_warns_when_the_self_test_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout = os.path.join(os.path.realpath(tmp), "checkout")
            _fake_checkout_with_test(checkout, "import unittest\n\n\n"
                                              "class Broken(unittest.TestCase):\n"
                                              "    def test_broken(self):\n"
                                              "        self.fail('broken')\n")
            env = {**os.environ, "HOME": tmp, "AGENT_RELAY_SOURCE": checkout}
            env.pop("AGENT_RELAY_PREFERENCES_FILE", None)
            env.pop("AGENT_RELAY_SKIP_SELF_TEST", None)
            result = subprocess.run(
                ["bash", os.path.join(ROOT, "skills", "agent-relay", "scripts",
                                      "setup.sh")],
                env=env, cwd=tmp, capture_output=True, text=True, timeout=60)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("warning: self-test did not pass", result.stdout)


class InfoTests(unittest.TestCase):
    """agent-relay info names the four facts in one call."""

    def test_info_names_the_four_facts(self):
        token_file = os.path.join(ROOT, "test", "fixtures")
        env = {**os.environ,
               "AGENT_RELAY_URL": "http://127.0.0.1:49999",
               "AGENT_RELAY_TOKEN_FILE": token_file}
        result = subprocess.run(
            [PYTHON, CLI, "info"], env=env, cwd=ROOT,
            capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines(), [
            "relay: http://127.0.0.1:49999",
            "artifact: https://github.com/Ami-Khokhar/agent-relay/releases",
            f"token: {token_file}",
            f"checkout: {ROOT}",
        ])


if __name__ == "__main__":
    unittest.main()
